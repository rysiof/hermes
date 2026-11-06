#!/usr/bin/env python3
"""Keeps the safety manual's statements about the repository true.

- The profile table in `docs/safety/SAFETY_MANUAL.md` lists exactly the symbols `tests/safety/safety.conf` sets,
  each on or off as the `.conf` has it, and each is a symbol some Kconfig file defines.
- Every requirement ID the manual names exists.

    manual_check.py [--root DIR]
"""

import argparse
import os
import pathlib
import re
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import traceability  # noqa: E402

MANUAL = "docs/safety/SAFETY_MANUAL.md"
PROFILE = "tests/safety/safety.conf"
TABLE = re.compile(r"<!-- profile-table:.*?-->(.*?)<!-- end profile-table -->", re.S)
ROW = re.compile(r"^\|\s*`(\w+)`\s*\|\s*(on|off)\s*\|", re.M)
SET = re.compile(r"^CONFIG_(\w+)=(.*)$", re.M)
UNSET = re.compile(r"^# CONFIG_(\w+) is not set$", re.M)
DEFINED = re.compile(r"^\s*(?:menu)?config\s+(\w+)", re.M)
CITED = re.compile(r"\bHRM-[A-Z]+-\d{3}\b")


def profile(text):
    out = {name: ("off" if value == "n" else "on") for name, value in SET.findall(text)}
    out.update({name: "off" for name in UNSET.findall(text)})
    return out


def kconfig_symbols(root):
    symbols = set()
    paths = [root / "Kconfig", *root.glob("*/Kconfig*"), *root.glob("kernel/Kconfig*"), *root.glob("arch/**/Kconfig*")]
    for path in paths:
        if path.is_file():
            symbols |= set(DEFINED.findall(path.read_text(errors="replace")))
    return symbols


def check(root):
    root = pathlib.Path(root)
    problems = []
    manual = (root / MANUAL).read_text()
    match = TABLE.search(manual)
    if not match:
        return [f"{MANUAL}: no profile table between its markers"]
    table = dict(ROW.findall(match[1]))
    conf = profile((root / PROFILE).read_text())
    for name in sorted(table.keys() - conf.keys()):
        problems.append(f"{MANUAL}: {name} is in the profile table but {PROFILE} doesn't set it")
    for name in sorted(conf.keys() - table.keys()):
        problems.append(f"{MANUAL}: {PROFILE} sets {name}, which the profile table doesn't list")
    for name in sorted(table.keys() & conf.keys()):
        if table[name] != conf[name]:
            problems.append(f"{MANUAL}: says {name} is {table[name]}, {PROFILE} has it {conf[name]}")
    defined = kconfig_symbols(root)
    for name in sorted(conf.keys() - defined):
        problems.append(f"{PROFILE}: {name} is no Kconfig symbol")
    requirements, _ = traceability.load_requirements(root, traceability.Problems())
    for rid in sorted(set(CITED.findall(manual)) - requirements.keys()):
        problems.append(f"{MANUAL}: names {rid}, which no requirement has")
    return problems


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", default=os.environ.get("BUILD_WORKSPACE_DIRECTORY", "."))
    args = parser.parse_args(argv)
    problems = check(args.root)
    for problem in problems:
        print("manual:", problem, file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
