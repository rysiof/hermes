"""Runs a test image, under QEMU or as a host process, and decides whether it passed.

A pass needs all of: the exit mechanism reporting success, a HERMES-TEST-END line
with failed=0, and as many HERMES-CASE lines as HERMES-TEST-BEGIN announced. An
image that dies early, hangs, or exits "successfully" without finishing fails.
"""

import argparse
import dataclasses
import difflib
import os
import re
import socket
import subprocess
import sys
import tempfile
import threading
import time
import xml.etree.ElementTree as ET

import log_decode

# QEMU exit status meaning success, per exit mechanism.
SUCCESS_STATUS = {
    "sifive_test": 0,
    "semihosting": 0,
    "isa_debug_exit": 3,  # (1 << 1) | 1
    "process": 0,
    # A machine turning itself off, rather than asking its emulator to stop.
    "power_off": 0,
}

BEGIN_RE = re.compile(r"HERMES-TEST-BEGIN suite=(\S+) cases=(\d+)")
CASE_RE = re.compile(r"HERMES-CASE name=(\S+) result=(PASS|FAIL|SKIP)(?: (.*))?")
END_RE = re.compile(r"HERMES-TEST-END passed=(\d+) failed=(\d+) skipped=(\d+)")


# An image asking for something from outside itself, as there's no other way to get it: the address
# to write to when that's been done, which of QEMU's interfaces to ask, and what to ask.
BENCH_RE = re.compile(r"HERMES-BENCH (0x[0-9a-f]+) (qtest|monitor) (.*)")
QOM_TYPE_RE = re.compile(r"\{type:([^}]+)\}")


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


def count_resets(log_path):
    """How many times QEMU's own log says a CPU was reset. It's the witness that a reset the image
    claims really happened, as nothing in the image can write to it."""
    try:
        with open(log_path, errors="replace") as log:
            return sum(1 for line in log if line.startswith("CPU Reset"))
    except FileNotFoundError:
        return 0


def check_resets(expected, log_path):
    """Compares the CPU resets QEMU logged with how many the test expected."""
    seen = count_resets(log_path)
    print(f"QEMU's log: {seen} CPU resets")
    if seen != expected:
        return [f"QEMU logged {seen} CPU resets, expected {expected}"]
    return []


def qom_path_of_type(tree, wanted):
    """The path of the first object of a type, in what `info qom-tree` prints. QOM's numbering of
    unnamed devices changes with QEMU's version, and tests shouldn't have to."""
    stack = []
    for line in tree.splitlines():
        found = re.match(r"(\s*)/(\S*) \((\S+)\)", line)
        if not found:
            continue
        depth = len(found[1]) // 2
        stack[depth:] = [found[2]]
        if found[3] == wanted:
            return "/" + "/".join(part for part in stack if part)
    return None


class Bench:
    """What an image can't do to itself: moving a line that's outside the machine, or a button.

    QEMU has two ways in. Its qtest protocol sets any GPIO input, and keeps working alongside TCG, and
    its monitor does what a person at its console could. An image asks by printing a line, then waits
    for the address it gave to change, which this writes through qtest when it's all done.
    """

    def __init__(self):
        self.qtest, self.qtest_theirs = socket.socketpair()
        self.monitor, self.monitor_theirs = socket.socketpair()
        self.qtest_file = self.qtest.makefile("rw")
        self.acks = 0
        self.problems = []
        self.qom_tree = None

    def qemu_args(self):
        qtest = self.qtest_theirs.fileno()
        monitor = self.monitor_theirs.fileno()
        return [
            # Asking for qtest otherwise means qtest's accelerator, with no CPU running.
            "-accel",
            "tcg",
            "-chardev",
            f"socket,id=bench-qtest,fd={qtest}",
            "-qtest",
            "chardev:bench-qtest",
            "-qtest-log",
            "none",
            "-chardev",
            f"socket,id=bench-monitor,fd={monitor}",
            "-mon",
            "chardev=bench-monitor,mode=readline",
        ]

    def fds(self):
        return [self.qtest_theirs.fileno(), self.monitor_theirs.fileno()]

    def started(self):
        self.qtest_theirs.close()
        self.monitor_theirs.close()
        self.read_monitor()

    def read_monitor(self):
        text = b""
        self.monitor.settimeout(10)
        while not text.endswith(b"(qemu) "):
            chunk = self.monitor.recv(65536)
            if not chunk:
                break
            text += chunk
        return text.decode("utf-8", "replace")

    def ask_monitor(self, command):
        self.monitor.sendall(command.encode() + b"\n")
        return self.read_monitor()

    def ask_qtest(self, command):
        command = QOM_TYPE_RE.sub(lambda found: self.resolve(found[1]), command)
        self.qtest_file.write(command + "\n")
        self.qtest_file.flush()
        answer = self.qtest_file.readline().strip()
        if not answer.startswith("OK"):
            raise RuntimeError(f"qtest said {answer!r} to {command!r}")
        return answer

    def resolve(self, qom_type):
        if self.qom_tree is None:
            self.qom_tree = self.ask_monitor("info qom-tree")
        path = qom_path_of_type(self.qom_tree, qom_type)
        if path is None:
            raise RuntimeError(f"nothing of type {qom_type} in the machine")
        return path

    def handle(self, line):
        request = BENCH_RE.search(line)
        if not request:
            return
        ack, interface, command = request[1], request[2], request[3].strip()
        try:
            if interface == "qtest":
                self.ask_qtest(command)
            else:
                self.ask_monitor(command)
            self.acks += 1
            self.ask_qtest(f"writel {ack} {self.acks:#x}")
        except (OSError, RuntimeError) as error:
            self.problems.append(f"the bench couldn't do {command!r}: {error}")


def run_image(cmd, timeout, env=None, bench=None):
    process = subprocess.Popen(
        cmd,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        env=env,
        pass_fds=bench.fds() if bench else (),
    )
    chunks = []
    if bench:
        bench.started()

    def pump():
        for raw in process.stdout:
            line = raw.decode("utf-8", "replace")
            chunks.append(line)
            sys.stdout.write(line)
            sys.stdout.flush()
            if bench:
                bench.handle(line)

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


def sweep_seeds(cmd, args):
    """Reruns a simulator image under each seed, stopping at the first failure."""
    success = SUCCESS_STATUS[args.exit_kind]
    for seed in range(1, args.sim_seeds + 1):
        env = {**os.environ, "HERMES_SIM_SEED": str(seed)}
        process = subprocess.run(
            cmd,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=args.timeout,
            check=False,
        )
        output = process.stdout.decode("utf-8", "replace")
        problems = verdict(parse(output), process.returncode, success, False) + check_logs(args, output)
        if problems:
            print(output)
            print(f"Replay with: HERMES_SIM_SEED={seed} {args.image}", file=sys.stderr)
            return [f"HERMES_SIM_SEED={seed}: " + "; ".join(problems)]
    print(f"{args.sim_seeds} seeds passed")
    return []


def check_logs(args, output):
    """What the image logged has to come out of the host's decoder as exactly the expected text.
    Times and threads differ from run to run, so they're left out of what's compared."""
    problems = []
    if not args.log_expect and not args.telemetry_expect:
        return problems
    try:
        with open(args.image, "rb") as f:
            sections = log_decode.elf_sections(f.read())
        dictionary = None
        if log_decode.DICT_SECTION in sections:
            dictionary = log_decode.parse_dictionary(sections[log_decode.DICT_SECTION])
    except log_decode.DecodeError as error:
        return [f"the image's dictionary won't load: {error}"]
    result = log_decode.decode_stream(output, dictionary, only_logs=True, show_time=False, show_thread=False)
    if args.log_expect:
        with open(args.log_expect, encoding="utf-8") as f:
            expected = f.read().splitlines()
        if result.lines != expected:
            diff = difflib.unified_diff(expected, result.lines, "expected", "decoded", lineterm="")
            print("\n".join(diff), file=sys.stderr)
            problems.append(f"log differs from {args.log_expect}")
    if args.telemetry_expect:
        with open(args.telemetry_expect, encoding="utf-8") as f:
            expected = f.read().splitlines()
        found = log_decode.render_telemetry(result.telemetry)
        missing = [line for line in expected if line not in found]
        if missing:
            problems.append(f"telemetry is missing {missing}, among {found}")
    return problems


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


def prepare_disk(args):
    """Makes the disk image a test asked for, with host tools, and returns QEMU's arguments."""
    path = os.path.join(os.environ.get("TEST_TMPDIR", tempfile.gettempdir()), "disk.img")
    with open(path, "wb") as image:
        image.truncate(parse_size(args.disk_size))
    if args.disk_mkfs:
        subprocess.run(["mkfs.fat", "-F", args.disk_mkfs, path], check=True, stdout=subprocess.DEVNULL)
    for item in args.disk_put:
        name, text = item.split("=", 1)
        source = path + ".put"
        with open(source, "w") as f:
            f.write(text)
        subprocess.run(["mcopy", "-i", path, source, "::" + name], check=True)
    return path, [arg.replace("{file}", path) for arg in args.disk_arg]


def parse_size(text):
    units = {"K": 1 << 10, "M": 1 << 20, "G": 1 << 30}
    return int(text[:-1]) * units[text[-1]] if text[-1] in units else int(text)


def check_disk(path, args):
    """What other systems make of the disk the image has been using."""
    problems = []
    if args.disk_fsck:
        fsck = subprocess.run(["fsck.fat", "-n", path], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        print(fsck.stdout)
        if fsck.returncode != 0:
            problems.append(f"fsck.fat says the disk is damaged, status {fsck.returncode}")
    for item in args.disk_expect:
        name, text = item.split("=", 1)
        found = subprocess.run(["mtype", "-i", path, "::" + name], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        if found.returncode != 0 or found.stdout != text:
            problems.append(f"expected {name} to hold {text!r}, mtools found {found.stdout!r}")
    for item in args.disk_expect_listing:
        name, text = item.split("=", 1)
        found = subprocess.run(["mdir", "-i", path, "::" + name], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        if found.returncode != 0 or text not in found.stdout:
            problems.append(f"expected mdir to list {name} with {text!r}, and it said {found.stdout!r}")
    return problems


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--qemu", help="The emulator. Without it the image runs as a host process.")
    parser.add_argument("--image", required=True)
    parser.add_argument("--exit-kind", required=True, choices=sorted(SUCCESS_STATUS))
    parser.add_argument("--timeout", type=float, default=30)
    parser.add_argument("--qemu-arg", action="append", default=[])
    parser.add_argument(
        "--sim-seeds",
        type=int,
        default=0,
        help="Also run this many seeded interleavings. Only the simulator uses them.",
    )
    parser.add_argument(
        "--expect-problem",
        help="Harness self-test: pass only if the run fails and reports this problem.",
    )
    parser.add_argument(
        "--expect-output",
        help="Harness self-test: also require this text in the image's output.",
    )
    parser.add_argument(
        "--log-expect",
        help="What the image logs, decoded by tools/log_decode, must be exactly the text in this file.",
    )
    parser.add_argument(
        "--telemetry-expect",
        help="Each line in this file must be among the telemetry the image prints, as decoded.",
    )
    parser.add_argument(
        "--expect-cpu-resets",
        type=int,
        help="Let the machine reset, and check that QEMU's own log shows this many CPU resets.",
    )
    parser.add_argument(
        "--bench",
        action="store_true",
        help="Do what the image asks with HERMES-BENCH lines, through QEMU's qtest and monitor.",
    )
    parser.add_argument("--disk-arg", action="append", default=[], help="QEMU's arguments for the disk.")
    parser.add_argument("--disk-size")
    parser.add_argument("--disk-mkfs", help="Format the disk with mkfs.fat first, with this FAT size.")
    parser.add_argument("--disk-put", action="append", default=[], help="Copy NAME=text onto the disk first.")
    parser.add_argument("--disk-expect", action="append", default=[], help="NAME=text must be on the disk after.")
    parser.add_argument(
        "--disk-expect-listing", action="append", default=[], help="mdir must list NAME with this text, as NAME=text."
    )
    parser.add_argument("--disk-fsck", action="store_true", help="Run fsck.fat on the disk after.")
    args = parser.parse_args()

    disk = None
    if args.disk_arg:
        disk, disk_args = prepare_disk(args)
        args.qemu_arg += disk_args

    reset_log = None
    bench = None
    if args.qemu:
        monitor_args = ["-monitor", "none"]
        if args.bench:
            bench = Bench()
            monitor_args = bench.qemu_args()
        if args.expect_cpu_resets is None:
            reset_args = ["-no-reboot"]
        else:
            reset_log = os.path.join(os.environ.get("TEST_TMPDIR", tempfile.gettempdir()), "resets.log")
            reset_args = ["-d", "cpu_reset", "-D", reset_log]
        cmd = [
            args.qemu,
            "-nographic",
            *monitor_args,
            "-serial",
            "stdio",
            *reset_args,
            *args.qemu_arg,
            "-kernel",
            args.image,
        ]
    else:
        cmd = [args.image]
    started = time.monotonic()
    status, output, timed_out = run_image(cmd, args.timeout, bench=bench)
    elapsed = time.monotonic() - started

    result = parse(output)
    problems = verdict(result, status, SUCCESS_STATUS[args.exit_kind], timed_out)
    if bench:
        problems += bench.problems
    log_problems = check_logs(args, output)

    if not problems and reset_log:
        problems = check_resets(args.expect_cpu_resets, reset_log)

    if not problems and not log_problems and args.sim_seeds:
        problems = sweep_seeds(cmd, args)

    if not problems and disk:
        problems = check_disk(disk, args)

    if args.expect_problem:
        # An image meant to fail still has to log what it should, unless that's how it's meant to
        # fail: a panic's flush can only be seen from out here.
        if log_problems and not any(args.expect_problem in p for p in log_problems):
            print(f"expected a problem with {args.expect_problem!r}, but also {log_problems}", file=sys.stderr)
            return 1
        return check_expected_failure(args, problems + log_problems, output)

    problems += log_problems

    if path := os.environ.get("XML_OUTPUT_FILE"):
        write_junit(path, result, problems, output)

    if problems:
        print(f"FAIL after {elapsed:.2f}s: " + "; ".join(problems), file=sys.stderr)
        return 1
    print(f"PASS: {len(result.cases)} case(s) in {elapsed:.2f}s")
    return 0


if __name__ == "__main__":
    sys.exit(main())
