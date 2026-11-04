#!/usr/bin/env python3
"""Requirements to tests to boards, and failure modes to the mutations that show they're caught.

Requirements are TOML under `docs/safety/requirements/`. A test says what it verifies with a comment:

    // verifies: HRM-SCHED-001, HRM-SCHED-002     on the line(s) before a test's `fn`
    //! verifies: HRM-STACK-001                   anywhere in a file that is one test image as a whole

Which targets a test is in, and on which boards they run, comes from the BUILD files (see `starlark.py`).
The failure modes in `docs/safety/fmea.toml` name requirements and entries of `ci/mutation_test.py`.

This fails, listing every problem, when:
- a requirement has no test, or a test cites an ID no requirement has;
- a tagged file is in no test target, or a requirement names a target no BUILD file makes;
- a failure mode names an unknown requirement or mutation, or a mutation whose test verifies none of its
  requirements;
- with `--check-matrix FILE`, FILE isn't what this would write.

    traceability.py [--root DIR] [--out FILE] [--check-matrix FILE]
"""

import argparse
import ast
import pathlib
import re
import sys
import tomllib

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import starlark  # noqa: E402

REQUIREMENTS_DIR = "docs/safety/requirements"
FMEA_FILE = "docs/safety/fmea.toml"
MUTATIONS_FILE = "ci/mutation_test.py"
MATRIX_FILE = "docs/safety/TRACE_MATRIX.md"

ID_PATTERN = re.compile(r"^HRM-[A-Z]+-\d{3}$")
FM_PATTERN = re.compile(r"^FM-[A-Z]+-\d{2}$")
TAG = re.compile(r"^\s*//(?P<file>!)?/?\s*verifies:\s*(?P<ids>.*?)\s*$")
FN = re.compile(r"^\s*(?:pub\s+)?(?:async\s+)?fn\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)")
VERIFICATION_METHODS = {"test", "analysis", "inspection", "mutation"}
REQUIRED_FIELDS = ("id", "title", "statement", "rationale", "verification")
SCANNED = ("arch", "boot", "drivers", "kernel", "samples", "tests", "tools")


class Problems(list):
    def add(self, message):
        self.append(message)


def load_requirements(root, problems):
    requirements, areas = {}, []
    directory = root / REQUIREMENTS_DIR
    for path in sorted(directory.glob("*.toml")):
        data = tomllib.loads(path.read_text())
        area = data.get("area", path.stem)
        areas.append((data.get("order", 0), path.stem, area))
        for requirement in data.get("requirement", []):
            where = f"{path.relative_to(root)}: {requirement.get('id', '?')}"
            missing = [field for field in REQUIRED_FIELDS if not requirement.get(field)]
            if missing:
                problems.add(f"{where}: missing {', '.join(missing)}")
                continue
            if not ID_PATTERN.match(requirement["id"]):
                problems.add(f"{where}: an ID looks like HRM-AREA-001")
            if requirement["id"] in requirements:
                problems.add(f"{where}: the ID is used twice")
            unknown = set(requirement["verification"]) - VERIFICATION_METHODS
            if unknown:
                problems.add(f"{where}: unknown verification {sorted(unknown)}")
            requirement["area"] = path.stem
            requirements[requirement["id"]] = requirement
    if not requirements:
        problems.add(f"no requirements under {REQUIREMENTS_DIR}")
    return requirements, [(stem, area) for _, stem, area in sorted(areas)]


def scan_tags(root, problems):
    """Each tagged test case: (file, function or None for the whole file, [IDs])."""
    cases = []
    for top in SCANNED:
        for path in sorted((root / top).rglob("*.rs")):
            relative = path.relative_to(root)
            if any(part.startswith("bazel-") or part.startswith(".") for part in relative.parts):
                continue
            text = path.read_text(errors="replace")
            if "verifies:" not in text:
                continue
            lines = text.splitlines()
            for number, line in enumerate(lines):
                match = TAG.match(line)
                if not match:
                    continue
                ids = [part for part in re.split(r"[,\s]+", match["ids"]) if part]
                where = f"{relative}:{number + 1}"
                if not ids:
                    problems.add(f"{where}: a tag with no IDs")
                    continue
                if match["file"]:
                    cases.append((str(relative), None, ids, where))
                    continue
                function = _next_function(lines, number + 1)
                if function is None:
                    problems.add(f"{where}: a `// verifies:` tag has to come just before a test's `fn`")
                    continue
                cases.append((str(relative), function, ids, where))
    return cases


def _next_function(lines, start):
    for line in lines[start : start + 12]:
        stripped = line.strip()
        if not stripped or stripped.startswith("//") or stripped.startswith("#["):
            continue
        match = FN.match(line)
        return match["name"] if match else None
    return None


class Targets:
    """Every target the BUILD files make, and which test targets build each source file."""

    def __init__(self, root):
        self.workspace = starlark.Workspace(root)
        self.registry = self.workspace._load_bzl("//build:registry.bzl")
        self.labels = set()
        self.tests_of_file = {}
        self.boards = {}
        for package in self.workspace.packages():
            rules = self.workspace.rules(package)
            by_name = {rule.name: rule for rule in rules}
            for rule in rules:
                self._add(package, rule, by_name)

    def _add(self, package, rule, by_name):
        label = f"//{package}:{rule.name}"
        self.labels.add(label)
        if rule.kind not in starlark.TEST_KINDS:
            return
        srcs = list(rule.kwargs.get("srcs", []))
        if rule.kind == "rust_test" and isinstance(rule.kwargs.get("crate"), str):
            crate = by_name.get(rule.kwargs["crate"].lstrip(":"))
            if crate is not None:
                srcs += list(crate.kwargs.get("srcs", []))
            # A test run with a filter is a subset of the same crate's whole test: it adds nothing.
            if rule.kwargs.get("args"):
                return
        if rule.kind in ("hermes_test", "hermes_sample"):
            default = "EVERY_BOARD" if rule.kind == "hermes_sample" else "ALL_QEMU_BOARDS"
            boards = list(rule.kwargs.get("boards", self.registry[default]))
            names = {f"{label}_{board}": [board] for board in boards}
            names[label] = boards
        else:
            names = {label: ["host"]}
        for name, boards in names.items():
            self.labels.add(name)
            self.boards[name] = boards
        for src in srcs:
            if not isinstance(src, str):
                continue
            path = starlark.resolve(package, src)
            if path:
                self.tests_of_file.setdefault(path, set()).add(label)


def load_mutations(root):
    """`MUTATIONS` from ci/mutation_test.py, read without running it: name to target."""
    tree = ast.parse((root / MUTATIONS_FILE).read_text())
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(getattr(t, "id", None) == "MUTATIONS" for t in node.targets):
            return {entry[0]: entry[4] for entry in ast.literal_eval(node.value)}
    raise SystemExit(f"no MUTATIONS in {MUTATIONS_FILE}")


def load_fmea(root, problems):
    path = root / FMEA_FILE
    if not path.exists():
        problems.add(f"no {FMEA_FILE}")
        return []
    rows = tomllib.loads(path.read_text()).get("failure_mode", [])
    seen = set()
    for row in rows:
        for field in ("id", "item", "failure", "effect", "detection", "requirements", "mutations"):
            if not row.get(field):
                problems.add(f"{FMEA_FILE}: {row.get('id', '?')}: missing {field}")
        if row.get("id") in seen:
            problems.add(f"{FMEA_FILE}: {row['id']}: the ID is used twice")
        seen.add(row.get("id"))
        if row.get("id") and not FM_PATTERN.match(row["id"]):
            problems.add(f"{FMEA_FILE}: {row['id']}: an ID looks like FM-AREA-01")
    return rows


def build(root):
    root = pathlib.Path(root)
    problems = Problems()
    requirements, areas = load_requirements(root, problems)
    cases = scan_tags(root, problems)
    targets = Targets(root)
    mutations = load_mutations(root)
    fmea = load_fmea(root, problems)

    # Requirement to test cases, and to the targets they run in.
    verified = {rid: [] for rid in requirements}
    targets_of = {rid: set() for rid in requirements}
    for path, function, ids, where in cases:
        in_targets = targets.tests_of_file.get(path, set())
        if not in_targets:
            problems.add(f"{where}: {path} is tagged but no test target builds it")
        for rid in ids:
            if rid not in requirements:
                problems.add(f"{where}: cites {rid}, which no requirement has")
                continue
            verified[rid].append((path, function))
            targets_of[rid] |= in_targets
    for rid, requirement in requirements.items():
        for label in requirement.get("tests", []):
            if label not in targets.labels:
                problems.add(f"{rid}: names {label}, which no BUILD file makes")
            else:
                targets_of[rid].add(label)
        if "test" in requirement["verification"] and not verified[rid]:
            problems.add(f"{rid}: no test verifies it")

    # Every target a requirement's tests run in, with each board's own target, for mutations to match.
    expanded = {rid: _expand(labels, targets) for rid, labels in targets_of.items()}
    mutations_of = {rid: [] for rid in requirements}
    for row in fmea:
        for rid in row.get("requirements", []):
            if rid not in requirements:
                problems.add(f"{FMEA_FILE}: {row['id']}: names {rid}, which no requirement has")
        for name in row.get("mutations", []):
            if name not in mutations:
                problems.add(f"{FMEA_FILE}: {row['id']}: no mutation called {name!r} in {MUTATIONS_FILE}")
                continue
            target = mutations[name]
            known = [rid for rid in row.get("requirements", []) if rid in requirements]
            if not any(target in expanded[rid] for rid in known):
                problems.add(
                    f"{FMEA_FILE}: {row['id']}: mutation {name!r} is caught by {target}, which verifies none of {known}"
                )
            for rid in known:
                if target in expanded[rid]:
                    mutations_of[rid].append(name)
    for rid, requirement in requirements.items():
        if "mutation" in requirement["verification"] and not mutations_of[rid]:
            problems.add(f"{rid}: says it's verified by mutation, and no failure mode's mutation is caught by its tests")
    return {
        "requirements": requirements,
        "areas": areas,
        "verified": verified,
        "targets_of": targets_of,
        "targets": targets,
        "fmea": fmea,
        "mutations": mutations,
        "mutations_of": mutations_of,
        "cases": cases,
        "problems": problems,
    }


def _expand(labels, targets):
    """A label, and the per-board targets a test suite of that name is made of."""
    out = set(labels)
    for label in labels:
        for board in targets.boards.get(label, []):
            out.add(f"{label}_{board}")
    return out


def render(result):
    requirements = result["requirements"]
    targets = result["targets"]
    all_targets = set().union(*result["targets_of"].values()) if requirements else set()
    all_boards = sorted({board for label in all_targets for board in targets.boards.get(label, [])})
    lines = [
        "# Trace matrix",
        "",
        "Generated by `tools/safety/traceability.py` from `docs/safety/requirements/`, the `verifies:` tags in tests, the",
        "BUILD files and `docs/safety/fmea.toml`. Don't edit it: `bazel run //tools/safety:trace -- --write` rewrites it,",
        "and `//tools/safety:repo_test` fails when it's out of date.",
        "",
        f"- Requirements: {len(requirements)}",
        f"- Tagged test cases: {len({(p, f) for p, f, _, _ in result['cases']})}",
        f"- Test targets: {len(all_targets)}, on {len(all_boards)} boards (`host` is the build machine)",
        f"- Failure modes: {len(result['fmea'])}, shown caught by {len({m for row in result['fmea'] for m in row.get('mutations', [])})} mutations",
        "",
    ]
    for stem, area in result["areas"]:
        rows = [r for r in requirements.values() if r["area"] == stem]
        if not rows:
            continue
        lines += [f"## {area}", "", "| ID | Requirement | Verified by | Targets | Boards | Mutations |", "|---|---|---|---|---|---|"]
        for requirement in rows:
            rid = requirement["id"]
            cases = sorted({f"`{p}`" + (f" `{f}`" if f else "") for p, f in result["verified"][rid]})
            labels = sorted(result["targets_of"][rid])
            boards = sorted({b for label in labels for b in targets.boards.get(label, [])})
            lines.append(
                "| {} | {} | {} | {} | {} | {} |".format(
                    rid,
                    requirement["title"],
                    "<br>".join(cases) or "-",
                    "<br>".join(f"`{label}`" for label in labels) or "-",
                    f"{len(boards)}: " + ", ".join(boards) if boards else "-",
                    len(result["mutations_of"][rid]),
                )
            )
        lines.append("")
    lines += ["## Failure modes", "", "| ID | Item | Failure | Requirements | Mutations |", "|---|---|---|---|---|"]
    for row in result["fmea"]:
        lines.append(
            "| {} | {} | {} | {} | {} |".format(
                row["id"],
                row["item"],
                row["failure"],
                ", ".join(row.get("requirements", [])),
                "<br>".join(f"`{m}`" for m in row.get("mutations", [])),
            )
        )
    lines.append("")
    return "\n".join(lines)


def find_root(start):
    """The workspace: from `bazel run`, where it was run; from a test, through a data file's link."""
    for candidate in [pathlib.Path(start).resolve(), *pathlib.Path(start).resolve().parents]:
        if (candidate / "MODULE.bazel").exists() and (candidate / REQUIREMENTS_DIR).is_dir():
            return candidate
    raise SystemExit(f"no workspace with {REQUIREMENTS_DIR} above {start}")


def main(argv=None):
    import os

    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", default=os.environ.get("BUILD_WORKSPACE_DIRECTORY", "."))
    parser.add_argument("--out", help="write the matrix here")
    parser.add_argument("--write", action="store_true", help=f"write the matrix to {MATRIX_FILE}")
    parser.add_argument("--check-matrix", help="fail unless this file is the matrix as it would be written")
    args = parser.parse_args(argv)
    root = find_root(args.root)
    result = build(root)
    matrix = render(result)
    problems = result["problems"]
    if args.out:
        pathlib.Path(args.out).write_text(matrix)
    if args.write:
        (root / MATRIX_FILE).write_text(matrix)
    if args.check_matrix:
        path = pathlib.Path(args.check_matrix)
        if not path.exists() or path.read_text() != matrix:
            problems.add(f"{args.check_matrix} is out of date: run `bazel run //tools/safety:trace -- --write`")
    for problem in problems:
        print("trace:", problem, file=sys.stderr)
    requirements = result["requirements"]
    print(
        f"trace: {len(requirements)} requirements, {len(result['cases'])} tags, "
        f"{sum(1 for r in requirements if result['verified'][r])} verified, {len(result['fmea'])} failure modes, "
        f"{len(problems)} problems"
    )
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
