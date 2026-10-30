"""Runs a test image under QEMU and decides whether it passed.

A pass needs all of: the exit mechanism reporting success, a HERMES-TEST-END line
with failed=0, and as many HERMES-CASE lines as HERMES-TEST-BEGIN announced. An
image that dies early, hangs, or exits "successfully" without finishing fails.
"""

import argparse
import dataclasses
import os
import re
import subprocess
import sys
import threading
import time
import xml.etree.ElementTree as ET

# QEMU exit status meaning success, per exit mechanism.
SUCCESS_STATUS = {
    "sifive_test": 0,
    "semihosting": 0,
    "isa_debug_exit": 3,  # (1 << 1) | 1
}

BEGIN_RE = re.compile(r"HERMES-TEST-BEGIN suite=(\S+) cases=(\d+)")
CASE_RE = re.compile(r"HERMES-CASE name=(\S+) result=(PASS|FAIL|SKIP)(?: (.*))?")
END_RE = re.compile(r"HERMES-TEST-END passed=(\d+) failed=(\d+) skipped=(\d+)")


@dataclasses.dataclass
class Result:
    suite: str | None = None
    announced: int | None = None
    cases: list = dataclasses.field(default_factory=list)
    end: tuple | None = None


def parse(output):
    result = Result()
    for line in output.splitlines():
        if m := BEGIN_RE.search(line):
            result.suite, result.announced = m[1], int(m[2])
        elif m := CASE_RE.search(line):
            result.cases.append((m[1], m[2], m[3] or ""))
        elif m := END_RE.search(line):
            result.end = (int(m[1]), int(m[2]), int(m[3]))
    return result


def verdict(result, status, success_status, timed_out):
    """Returns the list of reasons the run failed; empty means it passed."""
    problems = []
    if timed_out:
        problems.append("timed out")
    elif status != success_status:
        problems.append(f"exit status {status}, expected {success_status}")
    if result.announced is None:
        problems.append("no HERMES-TEST-BEGIN line")
    if result.end is None:
        problems.append("no HERMES-TEST-END line")
    elif result.end[1] != 0:
        problems.append(f"{result.end[1]} failed case(s)")
    if result.announced is not None and len(result.cases) != result.announced:
        problems.append(f"{len(result.cases)} case(s) reported, {result.announced} announced")
    failed = [c[0] for c in result.cases if c[1] == "FAIL"]
    if failed:
        problems.append("failed: " + ", ".join(failed))
    return problems


def write_junit(path, result, problems, output):
    suite = ET.Element("testsuite", name=result.suite or "unknown", tests=str(len(result.cases)))
    for name, outcome, detail in result.cases:
        case = ET.SubElement(suite, "testcase", name=name, classname=result.suite or "unknown")
        if outcome == "FAIL":
            ET.SubElement(case, "failure", message=detail)
        elif outcome == "SKIP":
            ET.SubElement(case, "skipped")
    if problems:
        case = ET.SubElement(suite, "testcase", name="runner", classname=result.suite or "unknown")
        ET.SubElement(case, "failure", message="; ".join(problems)).text = output
    root = ET.Element("testsuites")
    root.append(suite)
    ET.ElementTree(root).write(path, encoding="unicode")


def run_qemu(cmd, timeout):
    process = subprocess.Popen(
        cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
    )
    chunks = []

    def pump():
        for raw in process.stdout:
            line = raw.decode("utf-8", "replace")
            chunks.append(line)
            sys.stdout.write(line)
            sys.stdout.flush()

    reader = threading.Thread(target=pump, daemon=True)
    reader.start()
    timed_out = False
    try:
        process.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        process.kill()
        process.wait()
    reader.join(timeout=5)
    return process.returncode, "".join(chunks), timed_out


def check_expected_failure(args, problems, output):
    """Harness self-test: a deliberately broken image must be reported as broken."""
    if not any(args.expect_problem in p for p in problems):
        print(f"expected a problem with {args.expect_problem!r}, got {problems}", file=sys.stderr)
        return 1
    if args.expect_output and args.expect_output not in output:
        print(f"expected output containing {args.expect_output!r}", file=sys.stderr)
        return 1
    print(f"PASS: the broken image was reported: {problems}")
    return 0


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--qemu", required=True)
    parser.add_argument("--image", required=True)
    parser.add_argument("--exit-kind", required=True, choices=sorted(SUCCESS_STATUS))
    parser.add_argument("--timeout", type=float, default=30)
    parser.add_argument("--qemu-arg", action="append", default=[])
    parser.add_argument(
        "--expect-problem",
        help="Harness self-test: pass only if the run fails and reports this problem.",
    )
    parser.add_argument(
        "--expect-output",
        help="Harness self-test: also require this text in the image's output.",
    )
    args = parser.parse_args()

    cmd = [
        args.qemu,
        "-nographic",
        "-monitor",
        "none",
        "-serial",
        "stdio",
        "-no-reboot",
        *args.qemu_arg,
        "-kernel",
        args.image,
    ]
    started = time.monotonic()
    status, output, timed_out = run_qemu(cmd, args.timeout)
    elapsed = time.monotonic() - started

    result = parse(output)
    problems = verdict(result, status, SUCCESS_STATUS[args.exit_kind], timed_out)

    if args.expect_problem:
        return check_expected_failure(args, problems, output)

    if path := os.environ.get("XML_OUTPUT_FILE"):
        write_junit(path, result, problems, output)

    if problems:
        print(f"FAIL after {elapsed:.2f}s: " + "; ".join(problems), file=sys.stderr)
        return 1
    print(f"PASS: {len(result.cases)} case(s) in {elapsed:.2f}s")
    return 0


if __name__ == "__main__":
    sys.exit(main())
