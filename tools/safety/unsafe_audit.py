#!/usr/bin/env python3
"""Every use of `unsafe` in the code that links into an image, per crate, held to a checked-in budget.

This is the Rust counterpart of a MISRA deviation record: each site is a place where the compiler's
guarantees are set aside and a `// SAFETY:` argument (enforced by clippy's undocumented_unsafe_blocks)
stands in for them. The budget in `docs/safety/unsafe_budget.toml` is the record. A crate over its budget
fails, and so does one under it, so that the budget always says exactly what is there and can only be
raised by a change a reviewer sees.

Counted, after comments and string literals are taken out: `unsafe {` blocks, `unsafe fn`, `unsafe impl`,
`unsafe trait`, `unsafe extern` blocks and `#[unsafe(...)]` attributes; and, as cargo-geiger doesn't but
an assessor will ask, `asm!` and `global_asm!`, reported but not budgeted. A site in a `macro_rules!` body
counts where it's written, so kcore, which forbids unsafe code, has two: `#[unsafe(link_section)]` in
`device!`, which expands in the crate using it.

    unsafe_audit.py [--root DIR] [--update] [--markdown]
"""

import argparse
import os
import pathlib
import re
import sys
import tomllib

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import starlark  # noqa: E402

BUDGET_FILE = "docs/safety/unsafe_budget.toml"
SCOPE = ("arch", "boot", "drivers", "kernel", "lib")
RUST_RULES = ("rust_library", "hermes_rust_library", "rust_binary", "hermes_rust_binary")
KINDS = ("block", "fn", "impl", "trait", "extern", "attr")
PATTERNS = {
    "block": re.compile(r"\bunsafe\s*\{"),
    "fn": re.compile(r"\bunsafe\s+(?:extern\s+\"[^\"]*\"\s+)?fn\b"),
    "impl": re.compile(r"\bunsafe\s+impl\b"),
    "trait": re.compile(r"\bunsafe\s+trait\b"),
    "extern": re.compile(r"\bunsafe\s+extern\s*(?:\"[^\"]*\"\s*)?\{"),
    "attr": re.compile(r"#\[\s*unsafe\s*\("),
}
ASM = re.compile(r"\b(?:global_)?asm!\s*[({\[]")
FORBID = re.compile(r"#!\[\s*forbid\s*\([^)]*\bunsafe_code\b")
RAW = re.compile(r'b?r(#*)"')
CHAR = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'")


def strip(text):
    """The code with comments, string and char literals blanked, so only real tokens are counted.
    A string becomes `""`, which keeps `extern "C"` matchable, and every newline is kept, so line
    numbers stay those of the source."""
    out, i, n = [], 0, len(text)

    def elide(start, end, placeholder=""):
        out.append(placeholder + "\n" * text.count("\n", start, end))

    while i < n:
        c = text[i]
        word_before = i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_")
        if text.startswith("//", i):
            j = text.find("\n", i)
            i = n if j < 0 else j
        elif text.startswith("/*", i):
            start, depth, i = i, 1, i + 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif text.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    i += 1
            elide(start, i, " ")
        elif not word_before and (m := RAW.match(text, i)):
            end = text.find('"' + m[1], m.end())
            start, i = i, n if end < 0 else end + 1 + len(m[1])
            elide(start, i, '""')
        elif c == '"' or (c == "b" and not word_before and text.startswith('b"', i)):
            start = i
            i += 2 if c == "b" else 1
            while i < n and text[i] != '"':
                i += 2 if text[i] == "\\" else 1
            i += 1
            elide(start, i, '""')
        elif c == "'" and (m := CHAR.match(text, i)):
            i = m.end()
            out.append("' '")
        else:
            out.append(c)
            i += 1
    return "".join(out)


def count(text):
    code = strip(text)
    counts = {kind: len(pattern.findall(code)) for kind, pattern in PATTERNS.items()}
    # `unsafe extern "C" fn` is a fn, and `unsafe extern {` a block of declarations, not both.
    counts["asm"] = len(ASM.findall(code))
    return counts, bool(FORBID.search(code))


def crates(root):
    """Each crate in scope: its name, root file and source files, from the BUILD files."""
    workspace = starlark.Workspace(root)
    found, owner = {}, {}
    for package in workspace.packages(SCOPE):
        for rule in workspace.rules(package):
            if rule.kind not in RUST_RULES:
                continue
            name = rule.kwargs.get("crate_name") or rule.name
            srcs = [starlark.resolve(package, s) for s in rule.kwargs.get("srcs", []) if isinstance(s, str)]
            srcs = [s for s in srcs if s and s.endswith(".rs") and (pathlib.Path(root) / s).exists()]
            if not srcs:
                continue
            crate_root = starlark.resolve(package, rule.kwargs["crate_root"]) if isinstance(rule.kwargs.get("crate_root"), str) else None
            if crate_root is None:
                crate_root = next((s for s in srcs if s.endswith(("/lib.rs", "/main.rs"))), srcs[0])
            label = f"//{package}:{rule.name}"
            for src in srcs:
                # A file in two crates' srcs (a library and its binary) counts once, for the first.
                owner.setdefault(src, label)
            found.setdefault(label, {"root": crate_root, "files": [], "crate": name})
    for src, label in owner.items():
        found[label]["files"].append(src)
    return {label: crate for label, crate in found.items() if crate["files"]}


def audit(root):
    root = pathlib.Path(root)
    report = {}
    for label, crate in sorted(crates(root).items()):
        totals = dict.fromkeys((*KINDS, "asm"), 0)
        files_with = 0
        forbids = False
        for src in sorted(crate["files"]):
            counts, forbid = count((root / src).read_text(errors="replace"))
            if src == crate["root"]:
                forbids = forbid
            for kind, value in counts.items():
                totals[kind] += value
            files_with += any(counts[k] for k in KINDS)
        totals["sites"] = sum(totals[k] for k in KINDS)
        report[label] = {**totals, "crate": crate["crate"], "files": len(crate["files"]), "files_with_unsafe": files_with, "forbid": forbids}
    return report


def render(report):
    lines = [
        "| Target | Crate | forbid(unsafe_code) | Files with unsafe | Blocks | fn | impl | trait | extern | attributes | Sites | asm! |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for label, r in report.items():
        lines.append(
            f"| `{label}` | {r['crate']} | {'yes' if r['forbid'] else ''} | {r['files_with_unsafe']}/{r['files']} | {r['block']} | {r['fn']} "
            f"| {r['impl']} | {r['trait']} | {r['extern']} | {r['attr']} | {r['sites']} | {r['asm']} |"
        )
    total = sum(r["sites"] for r in report.values())
    lines.append(f"\nTotal: {total} unsafe sites in {len(report)} crates.")
    return "\n".join(lines)


def check(report, budget):
    problems = []
    for label, r in report.items():
        allowed = budget.get(label)
        if allowed is None:
            problems.append(f"{label}: no budget in {BUDGET_FILE}; it has {r['sites']} unsafe sites")
        elif r["sites"] > allowed:
            problems.append(f"{label}: {r['sites']} unsafe sites, over its budget of {allowed}")
        elif r["sites"] < allowed:
            problems.append(f"{label}: {r['sites']} unsafe sites, under its budget of {allowed}: lower the budget to match")
    for label in budget:
        if label not in report:
            problems.append(f"{BUDGET_FILE}: {label} is no crate in scope")
    return problems


def budget_text(report):
    lines = [
        "# The unsafe sites each crate linked into an image may have: blocks, fns, impls, traits, extern blocks",
        "# and unsafe attributes. tools/safety/unsafe_audit.py fails over or under, so this is an exact record.",
        "# Raise a number only with the new site's `// SAFETY:` argument in the same change:",
        "#   bazel run //tools/safety:unsafe_audit -- --update",
        "",
        "[budget]",
    ]
    for label, r in report.items():
        lines.append(f'"{label}" = {r["sites"]}')
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", default=os.environ.get("BUILD_WORKSPACE_DIRECTORY", "."))
    parser.add_argument("--update", action="store_true", help=f"rewrite {BUDGET_FILE} to what's there")
    args = parser.parse_args(argv)
    root = pathlib.Path(args.root)
    report = audit(root)
    print(render(report))
    if args.update:
        (root / BUDGET_FILE).write_text(budget_text(report))
        return 0
    budget = tomllib.loads((root / BUDGET_FILE).read_text()).get("budget", {})
    problems = check(report, budget)
    for problem in problems:
        print("unsafe:", problem, file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
