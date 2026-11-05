#!/usr/bin/env python3
"""Holds the line and function coverage of the safety-relevant modules to the thresholds in
`docs/safety/coverage.toml`, from the LCOV report `bazel coverage` writes (see `ci/coverage.sh`).

Lines of test code are not counted: a `#[cfg(test)] mod` block, or a whole file declared as
`#[cfg(test)] mod name;`, is left out, so a module can't reach its threshold by covering its own tests.
Branch coverage is reported when the report has any (`BRDA` lines), which stable rustc's
`-C instrument-coverage` doesn't produce: see the safety manual.

    coverage_gate.py REPORT.lcov [--root DIR] [--markdown FILE]
"""

import argparse
import os
import pathlib
import re
import sys
import tomllib

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import unsafe_audit  # noqa: E402

CONFIG_FILE = "docs/safety/coverage.toml"
CFG_TEST = re.compile(r"^\s*#\[cfg\(test\)\]\s*$")
MOD_FILE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;")
MOD_BLOCK = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{")


def parse_lcov(text):
    """Per source file: {line: hits}, {line a function starts on: hits}, and [taken, total] of branches.
    Functions are counted by where they start, so a generic's instantiations count once, covered if any is."""
    files, current, starts = {}, None, {}
    for line in text.splitlines():
        if line.startswith("SF:"):
            current = files.setdefault(line[3:], {"lines": {}, "functions": {}, "branches": [0, 0]})
            starts = {}
        elif current is None:
            continue
        elif line.startswith("DA:"):
            number, hits = line[3:].split(",")[:2]
            current["lines"][int(number)] = current["lines"].get(int(number), 0) + int(hits)
        elif line.startswith("FNDA:"):
            hits, name = line[5:].split(",", 1)
            if name in starts:
                current["functions"][starts[name]] += int(hits)
        elif line.startswith("FN:"):
            number, name = line[3:].split(",", 1)
            starts[name] = int(number)
            current["functions"].setdefault(int(number), 0)
        elif line.startswith("BRDA:"):
            taken = line.rsplit(",", 1)[1]
            current["branches"][1] += 1
            current["branches"][0] += taken not in ("-", "0")
        elif line == "end_of_record":
            current = None
    return files


def test_lines(source):
    """Line numbers (1-based) inside `#[cfg(test)]` module blocks, and names of test-only module files."""
    lines = unsafe_audit.strip(source).splitlines()
    excluded, test_mods = set(), set()
    for index, line in enumerate(lines):
        if not CFG_TEST.match(line):
            continue
        following = index + 1
        while following < len(lines) and (not lines[following].strip() or lines[following].strip().startswith("#[")):
            following += 1
        if following >= len(lines):
            continue
        if m := MOD_FILE.match(lines[following]):
            test_mods.add(m[1])
        elif MOD_BLOCK.match(lines[following]):
            depth = 0
            for end in range(following, len(lines)):
                depth += lines[end].count("{") - lines[end].count("}")
                if depth == 0:
                    break
            excluded.update(range(index + 1, end + 2))
    return excluded, test_mods


def test_only_files(root, paths):
    """Files that are entirely test code: `name.rs` or `name/mod.rs` next to a `#[cfg(test)] mod name;`."""
    out = set()
    for path in paths:
        source_path = root / path
        if not source_path.exists():
            continue
        _, mods = test_lines(source_path.read_text(errors="replace"))
        directory = source_path.parent if source_path.name in ("mod.rs", "lib.rs", "main.rs") else source_path.with_suffix("")
        for name in mods:
            for candidate in (directory / f"{name}.rs", directory / name / "mod.rs"):
                if candidate.exists():
                    out.add(str(candidate.relative_to(root)))
    return out


def measure(root, report, modules):
    root = pathlib.Path(root)
    test_files = test_only_files(root, report)
    results = []
    for module in modules:
        prefix = module["path"]
        found = hit = functions = functions_hit = branches = branches_taken = 0
        files, uncovered = [], []
        for path, data in sorted(report.items()):
            if not (path == prefix or (prefix.endswith("/") and path.startswith(prefix))):
                continue
            if path in test_files:
                continue
            source = root / path
            excluded, _ = test_lines(source.read_text(errors="replace")) if source.exists() else (set(), set())
            lines = {n: h for n, h in data["lines"].items() if n not in excluded}
            found += len(lines)
            hit += sum(1 for h in lines.values() if h > 0)
            missed = sorted(n for n, h in lines.items() if h == 0)
            if missed:
                uncovered.append(f"{pathlib.Path(path).name}:{_ranges(missed)}")
            fns = {n: h for n, h in data["functions"].items() if n not in excluded}
            functions += len(fns)
            functions_hit += sum(1 for h in fns.values() if h > 0)
            branches_taken += data["branches"][0]
            branches += data["branches"][1]
            files.append(path)
        results.append(
            {
                **module,
                "files": files,
                "uncovered": uncovered,
                "lines": (hit, found),
                "functions": (functions_hit, functions),
                "branches": (branches_taken, branches),
            }
        )
    return results


def _ranges(numbers):
    """`[3, 4, 5, 9]` as `3-5,9`."""
    out, start, last = [], None, None
    for n in numbers + [None]:
        if start is not None and (n is None or n != last + 1):
            out.append(f"{start}-{last}" if last != start else str(start))
            start = None
        if n is not None and start is None:
            start = n
        last = n
    return ",".join(out)


def percent(pair):
    return 100.0 * pair[0] / pair[1] if pair[1] else 0.0


def check(results, gate):
    problems = []
    for r in results:
        if not r["files"]:
            problems.append(f"{r['path']}: not in the coverage report at all")
            continue
        for kind, key in (("line", "lines"), ("function", "functions")):
            minimum = r.get(f"min_{kind}", gate.get(f"min_{kind}", 0))
            value = percent(r[key])
            if value < minimum:
                problems.append(f"{r['path']}: {kind} coverage {value:.1f}% is under its threshold of {minimum}%")
    total = [sum(r["lines"][0] for r in results), sum(r["lines"][1] for r in results)]
    if percent(total) < gate.get("min_total_line", 0):
        problems.append(f"all safety modules: line coverage {percent(total):.1f}% is under {gate['min_total_line']}%")
    return problems, total


def render(results, total):
    lines = [
        "| Module | Files | Lines | Line % | Functions | Function % | Branches | Threshold (line/function) | Lines not run |",
        "|---|---|---|---|---|---|---|---|---|",
    ]
    for r in results:
        branches = f"{r['branches'][0]}/{r['branches'][1]}" if r["branches"][1] else "not measured"
        lines.append(
            f"| `{r['path']}` | {len(r['files'])} | {r['lines'][0]}/{r['lines'][1]} | {percent(r['lines']):.1f} "
            f"| {r['functions'][0]}/{r['functions'][1]} | {percent(r['functions']):.1f} | {branches} "
            f"| {r.get('min_line', '-')}/{r.get('min_function', '-')} | {' '.join(r['uncovered'])} |"
        )
    lines.append(f"\nAll safety modules: {total[0]}/{total[1]} lines, {percent(total):.1f}%.")
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("report")
    parser.add_argument("--root", default=os.environ.get("BUILD_WORKSPACE_DIRECTORY", "."))
    parser.add_argument("--markdown", help="also write the table here")
    args = parser.parse_args(argv)
    root = pathlib.Path(args.root)
    config = tomllib.loads((root / CONFIG_FILE).read_text())
    gate = config.get("gate", {})
    modules = [{**gate_defaults(gate), **m} for m in config.get("module", [])]
    results = measure(root, parse_lcov(pathlib.Path(args.report).read_text()), modules)
    problems, total = check(results, gate)
    table = render(results, total)
    print(table)
    if args.markdown:
        pathlib.Path(args.markdown).write_text(table + "\n")
    for problem in problems:
        print("coverage:", problem, file=sys.stderr)
    return 1 if problems else 0


def gate_defaults(gate):
    return {key: gate[key] for key in ("min_line", "min_function") if key in gate}


if __name__ == "__main__":
    sys.exit(main())
