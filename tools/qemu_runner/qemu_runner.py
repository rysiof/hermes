"""Runs a test image, under QEMU or as a host process, and decides whether it passed.

A pass needs all of: the exit mechanism reporting success, a HERMES-TEST-END line
with failed=0, and as many HERMES-CASE lines as HERMES-TEST-BEGIN announced. An
image that dies early, hangs, or exits "successfully" without finishing fails.

A sample has no test lines. It passes with `--transcript` instead: by ending as it should, having
printed lines matching the transcript's, in order.
"""

import argparse
import dataclasses
import importlib.util
import difflib
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import threading
import time
import xml.etree.ElementTree as ET

import audio_check
import backtrace
import boot_bench
import can_peer
import coredump_check
import frame_peer
import log_decode
import net_peer
import power_cut
import host_tools
import tap_peer
import serial_peer
import echo_peer
import usbredir_peer
import ivshmem_server
import peer_machine

# QEMU exit status meaning success, per exit mechanism.
SUCCESS_STATUS = {
    "sifive_test": 0,
    "semihosting": 0,
    "ta0_shutdown": 0,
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
BENCH_RE = re.compile(r"HERMES-BENCH (0x[0-9a-f]+) (qtest|monitor|screen|qmp|golden|outputs) (.*)")
QOM_TYPE_RE = re.compile(r"\{type:([^}]+)\}")

# An image ready for the next of the files it's to be fed, on its console's input.
FEED_LINE = "HERMES-FEED"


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


def read_transcript(text):
    """The patterns of a transcript: one regular expression per line, for the whole of a line of output,
    or the end of one, as firmware may not have finished its own line. Blank lines and those starting with
    `#` are left out."""
    return [re.compile(f"(?:{line})$") for line in text.splitlines() if line.strip() and not line.startswith("#")]


def transcript_problems(patterns, output):
    """What's missing of a transcript, in order. Other lines may come between, as a sample's own
    threads and the kernel's messages do."""
    lines = iter(line.rstrip("\r") for line in output.splitlines())
    for index, pattern in enumerate(patterns):
        if not any(pattern.search(line) for line in lines):
            return [f"no line ending in a match for {pattern.pattern[3:-2]!r}, line {index + 1} of the transcript, after what came before it"]
    return []


def sample_verdict(patterns, output, status, success_status, timed_out):
    """Returns the list of reasons a sample's run failed; empty means it passed."""
    problems = []
    if timed_out:
        problems.append("timed out")
    elif status != success_status:
        problems.append(f"exit status {status}, expected {success_status}")
    return problems + transcript_problems(patterns, output)


def judge(args, output, status, timed_out):
    """The verdict on a run, as a test or as a sample by its transcript."""
    success = SUCCESS_STATUS[args.exit_kind]
    if getattr(args, "coredump", False):
        return coredump_check.verdict(args.image, output, status, success, timed_out)
    if args.transcript_patterns is not None:
        return sample_verdict(args.transcript_patterns, output, status, success, timed_out)
    return verdict(parse(output), status, success, timed_out)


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

    QEMU has three ways in. Its qtest protocol sets any GPIO input, and keeps working alongside TCG, its
    monitor does what a person at its console could, and QMP, the machine protocol, does what a program
    driving it would: input events with `input-send-event`, which the monitor has no command for. An image
    asks by printing a line, then waits for the address it gave to change, which this writes through qtest
    when it's all done.

    `golden` compares the screen, by QMP's `screendump`, with a reference PPM given by `--golden`.

    `outputs` reads a device's output lines, as qtest's `irq_intercept_out` reports them changing: QEMU then
    sends `IRQ raise n` and `IRQ lower n` lines whenever one does, among its answers.
    """

    def __init__(self, golden=()):
        self.qtest, self.qtest_theirs = socket.socketpair()
        self.monitor, self.monitor_theirs = socket.socketpair()
        self.qmp, self.qmp_theirs = socket.socketpair()
        self.qtest_file = self.qtest.makefile("rw")
        self.qmp_file = self.qmp.makefile("rw")
        self.acks = 0
        self.problems = []
        self.qom_tree = None
        # The output lines of the device being watched, by number, and whose they are.
        self.output_levels = {}
        self.watching = None
        # A reference's name is its file's, without the directory or `.ppm`.
        self.golden = {os.path.splitext(os.path.basename(path))[0]: path for path in golden}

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
            "-chardev",
            f"socket,id=bench-qmp,fd={self.qmp_theirs.fileno()}",
            "-mon",
            "chardev=bench-qmp,mode=control",
        ]

    def fds(self):
        return [self.qtest_theirs.fileno(), self.monitor_theirs.fileno(), self.qmp_theirs.fileno()]

    def started(self):
        self.qtest_theirs.close()
        self.monitor_theirs.close()
        self.qmp_theirs.close()
        self.read_monitor()
        self.qmp.settimeout(10)
        greeting = json.loads(self.qmp_file.readline())
        if "QMP" not in greeting:
            raise RuntimeError(f"QMP said {greeting!r}")
        self.ask_qmp({"execute": "qmp_capabilities"})

    def ask_qmp(self, command):
        """A QMP command, as an object or its JSON. Returns what it returned; events on the way are passed over."""
        if isinstance(command, str):
            command = json.loads(command)
        self.qmp_file.write(json.dumps(command) + "\n")
        self.qmp_file.flush()
        while True:
            line = self.qmp_file.readline()
            if not line:
                raise RuntimeError("QMP went away")
            answer = json.loads(line)
            if "error" in answer:
                raise RuntimeError(f"QMP said {answer['error']!r} to {command!r}")
            if "return" in answer:
                return answer["return"]

    def compare_screen(self, command):
        """Holds the screen to a reference: `<address> <name>` has the number of pixels that differ written at that
        address, as four bytes, little-endian. The reference's size is what's compared, from the top left, as a
        display's scanout can be bigger than what's drawn on it. A screen that differs is kept in the test's outputs,
        as `<name>.ppm`, and is a problem whatever the image makes of it."""
        address, name = command.split()
        if name not in self.golden:
            raise RuntimeError(f"no reference called {name}: --golden gave {sorted(self.golden)}")
        with tempfile.TemporaryDirectory() as directory:
            path = os.path.join(directory, "screen.ppm")
            self.ask_qmp({"execute": "screendump", "arguments": {"filename": path}})
            with open(path, "rb") as image:
                screen = read_ppm(image.read())
        with open(self.golden[name], "rb") as image:
            reference = read_ppm(image.read())
        differ = count_differences(screen, reference)
        outputs = os.environ.get("TEST_UNDECLARED_OUTPUTS_DIR")
        if differ and outputs:
            with open(os.path.join(outputs, f"{name}.ppm"), "wb") as image:
                image.write(write_ppm(*screen))
        if differ:
            self.problems.append(f"the screen differs from {name} in {differ} pixels")
        for index, value in enumerate(differ.to_bytes(4, "little")):
            self.ask_qtest(f"writeb {int(address, 16) + index:#x} {value:#x}")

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
        while answer.startswith("IRQ "):
            self.note_output(answer)
            answer = self.qtest_file.readline().strip()
        if not answer.startswith("OK"):
            raise RuntimeError(f"qtest said {answer!r} to {command!r}")
        return answer

    def note_output(self, line):
        """`IRQ raise n` or `IRQ lower n`, from an intercepted device."""
        _, change, number = line.split()
        self.output_levels[int(number)] = 1 if change == "raise" else 0

    def read_outputs(self, command):
        """`<address> <qom-path>`: the device's output lines, a bit each from line 0, written at that address as
        eight bytes, little-endian. The first asks QEMU to intercept them, which then reports each change, so a line
        reads as low until it's first raised after that; qtest intercepts one device's lines only."""
        address, path = command.split()
        path = QOM_TYPE_RE.sub(lambda found: self.resolve(found[1]), path)
        if self.watching is None:
            self.ask_qtest(f"irq_intercept_out {path}")
            self.watching = path
        elif self.watching != path:
            raise RuntimeError(f"already watching {self.watching}'s outputs")
        # Any answer comes after the changes the image made before asking, which are read on the way to it.
        self.ask_qtest(f"readb {address}")
        mask = sum(1 << number for number, level in self.output_levels.items() if level)
        for index, value in enumerate(mask.to_bytes(8, "little")):
            self.ask_qtest(f"writeb {int(address, 16) + index:#x} {value:#x}")

    def resolve(self, qom_type):
        if self.qom_tree is None:
            self.qom_tree = self.ask_monitor("info qom-tree")
        path = qom_path_of_type(self.qom_tree, qom_type)
        if path is None:
            raise RuntimeError(f"nothing of type {qom_type} in the machine")
        return path

    def read_screen(self, command):
        """What's on QEMU's own view of the display, for an image to compare: `<address> <x> <y>` has the
        red, green and blue of that pixel written at that address."""
        address, x, y = command.split()
        with tempfile.TemporaryDirectory() as directory:
            path = os.path.join(directory, "screen.ppm")
            said = self.ask_monitor(f"screendump {path}")
            if not os.path.exists(path):
                raise RuntimeError(f"no screen: {said!r}")
            with open(path, "rb") as image:
                content = image.read()
        fields = content.split(maxsplit=4)
        if fields[0] != b"P6" or fields[3] != b"255":
            raise RuntimeError(f"what's this? {fields[:4]}")
        width = int(fields[1])
        pixels = content[len(content) - width * int(fields[2]) * 3 :]
        at = (int(y) * width + int(x)) * 3
        for index, value in enumerate(pixels[at : at + 3]):
            self.ask_qtest(f"writeb {int(address, 16) + index:#x} {value:#x}")

    def handle(self, line):
        request = BENCH_RE.search(line)
        if not request:
            return
        ack, interface, command = request[1], request[2], request[3].strip()
        # Where a command such as the monitor's `memsave` can put a file for a peer to read afterwards.
        command = command.replace("{tmpdir}", os.environ.get("TEST_TMPDIR", tempfile.gettempdir()))
        try:
            if interface == "qtest":
                self.ask_qtest(command)
            elif interface == "screen":
                self.read_screen(command)
            elif interface == "qmp":
                self.ask_qmp(command)
            elif interface == "golden":
                self.compare_screen(command)
            elif interface == "outputs":
                self.read_outputs(command)
            else:
                self.ask_monitor(command)
            self.acks += 1
            self.ask_qtest(f"writel {ack} {self.acks:#x}")
        except (OSError, RuntimeError, ValueError) as error:
            self.problems.append(f"the bench couldn't do {command!r}: {error}")


def read_ppm(content):
    """A binary PPM's width, height and pixels, as QEMU's `screendump` writes them."""
    fields = content.split(maxsplit=4)
    if fields[0] != b"P6" or fields[3] != b"255":
        raise RuntimeError(f"what's this? {fields[:4]}")
    width, height = int(fields[1]), int(fields[2])
    return width, height, content[len(content) - width * height * 3 :]


def write_ppm(width, height, pixels):
    return b"P6\n%d %d\n255\n" % (width, height) + pixels


def count_differences(screen, reference):
    """How many of the reference's pixels the screen has otherwise, from the top left. All of them if it's smaller."""
    width, height, pixels = screen
    ref_width, ref_height, ref_pixels = reference
    if width < ref_width or height < ref_height:
        return ref_width * ref_height
    differ = 0
    for y in range(ref_height):
        row = pixels[y * width * 3 : (y * width + ref_width) * 3]
        ref_row = ref_pixels[y * ref_width * 3 : (y + 1) * ref_width * 3]
        if row != ref_row:
            differ += sum(row[i : i + 3] != ref_row[i : i + 3] for i in range(0, len(row), 3))
    return differ


class Terminal:
    """What someone would see on a terminal given this stream, a line at a time: only as much of a
    terminal as the shell's line editing needs. It's what session tests compare with, so that the
    same text is expected however it came to be drawn."""

    ESCAPE_RE = re.compile(rb"\x1b\[([0-9;]*)([A-Za-z~])")

    def __init__(self):
        self.lines = []
        self.cells = []
        self.column = 0
        self.pending = b""

    def partial(self):
        """The line not yet ended by a newline, as it stands."""
        return "".join(self.cells)

    def _put(self, text):
        if self.column > len(self.cells):
            self.cells += [" "] * (self.column - len(self.cells))
        if self.column == len(self.cells):
            self.cells.append(text)
        else:
            self.cells[self.column] = text
        self.column += 1

    def _escape(self, parameter, command):
        count = int(parameter or "1") if parameter.isdigit() or not parameter else 1
        if command == "K":
            if parameter in ("", "0"):
                del self.cells[self.column :]
            elif parameter == "2":
                self.cells = []
        elif command == "C":
            self.column += count
        elif command == "D":
            self.column = max(0, self.column - count)
        elif command in ("J", "H"):
            self.cells = []
            self.column = 0

    def feed(self, data):
        """Takes in more of the stream, in chunks of any size."""
        data = self.pending + data
        self.pending = b""
        index = 0
        while index < len(data):
            byte = data[index]
            if byte == 0x1b:
                if m := self.ESCAPE_RE.match(data, index):
                    self._escape(m[1].decode(), m[2].decode())
                    index = m.end()
                    continue
                if len(data) - index < 16 and re.fullmatch(rb"\x1b(\[[0-9;]*)?", data[index:]):
                    self.pending = data[index:]
                    return
                index += 1
            elif byte == 0x0a:
                self.lines.append(self.partial())
                self.cells = []
                self.column = 0
                index += 1
            elif byte == 0x0d:
                self.column = 0
                index += 1
            elif byte == 0x08:
                self.column = max(0, self.column - 1)
                index += 1
            elif byte < 0x20:
                index += 1
            else:
                self._put(chr(byte))
                index += 1


def parse_session(text):
    """A session's steps: what to send, and what must then appear, line by line.

        # A comment.
        > text      Sends this and a carriage return.
        >| text     Sends this alone. `\\r \\n \\t \\e \\xNN \\\\` work in both.
        < text      The next line of output is exactly this.
        <~ regex    The next line of output matches this, all of it.
        <* text     Ignores lines until one is this.
        <*~ regex   Ignores lines until one matches this, all of it. Good where a board's own
                    devices add to what's listed.
        <_ text     Waits for the line still being written to be exactly this. Good for a prompt.
    """
    steps = []
    for number, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        kind, separator, rest = line.partition(" ")
        if kind not in (">", ">|", "<", "<~", "<*", "<*~", "<_"):
            raise ValueError(f"session line {number}: can't make sense of {line!r}")
        if kind == ">":
            steps.append(("send", _unescape(rest) + b"\r"))
        elif kind == ">|":
            steps.append(("send", _unescape(rest)))
        elif kind == "<~":
            steps.append(("regex", re.compile(rest)))
        elif kind == "<*":
            steps.append(("seek", rest))
        elif kind == "<*~":
            steps.append(("seek_regex", re.compile(rest)))
        elif kind == "<_":
            steps.append(("partial", rest))
        else:
            steps.append(("line", rest))
    return steps


def _unescape(text):
    named = {b"r": b"\r", b"n": b"\n", b"t": b"\t", b"e": b"\x1b", b"\\": b"\\"}

    def replace(m):
        return bytes([int(m[2], 16)]) if m[2] else named[m[1]]

    return re.sub(rb"\\(?:([rnte\\])|x([0-9a-fA-F]{2}))", replace, text.encode())


class Session:
    """Plays a session against a stream of output. Once it's sent anything, every line from then on
    has to be accounted for, apart from the harness's own. Before that, there's no telling how much
    noise there'll be from booting, so it only looks for what it's told to."""

    def __init__(self, steps, write):
        self.steps = list(steps)
        self.write = write
        self.terminal = Terminal()
        self.at_line = 0
        self.at_step = 0
        self.strict = False
        self.problem = None

    def _describe(self, step):
        kind, value = step
        return f"{kind} {value.pattern if kind in ('regex', 'seek_regex') else value!r}"

    def finished(self):
        return self.at_step == len(self.steps)

    def _line_matches(self, kind, value, line):
        if kind in ("regex", "seek_regex"):
            return value.fullmatch(line) is not None
        return value == line

    def _advance(self):
        while not self.problem and not self.finished():
            kind, value = self.steps[self.at_step]
            if kind == "send":
                if not self.strict:
                    # What's out by now can't be a reply to anything.
                    self.at_line = len(self.terminal.lines)
                self.write(value)
                self.strict = True
                self.at_step += 1
            elif kind == "partial":
                if self.terminal.partial() != value:
                    return
                self.at_step += 1
            elif self.at_line == len(self.terminal.lines):
                return
            else:
                line = self.terminal.lines[self.at_line]
                self.at_line += 1
                if line.startswith("HERMES-"):
                    continue
                if self._line_matches(kind, value, line):
                    self.at_step += 1
                elif self.strict and kind not in ("seek", "seek_regex"):
                    self.problem = f"session expected {self._describe(self.steps[self.at_step])}, got {line!r}"

    def feed(self, data):
        """Takes in more output. Returns the problem with it if there is one."""
        self.terminal.feed(data)
        self._advance()
        return self.problem

    def verdict(self):
        if self.problem:
            return [self.problem]
        if not self.finished():
            lines = self.terminal.lines[-5:] + [self.terminal.partial()]
            return [f"session never got to {self._describe(self.steps[self.at_step])}; last seen {lines!r}"]
        return []


class Feeder:
    """Bytes for an image's input, a file at a time, each sent whole once the image prints a line saying it's
    ready for the next. They go in one write, so that what reads them finds them all there together. It's
    for streams no session could describe, such as a receiver's frames, which needn't be text."""

    def __init__(self, files, write):
        self.files = list(files)
        self.write = write
        self.sent = 0

    def handle(self, line):
        if line.strip() != FEED_LINE:
            return
        if self.sent < len(self.files):
            self.write(self.files[self.sent])
        self.sent += 1

    def problems(self):
        if self.sent > len(self.files):
            return [f"the image asked to be fed {self.sent} times, with only {len(self.files)} file(s) to give it"]
        if self.sent < len(self.files):
            return [f"the image asked to be fed {self.sent} times, with {len(self.files)} file(s) for it"]
        return []


def read_feeds(paths):
    feeds = []
    for path in paths:
        with open(path, "rb") as f:
            feeds.append(f.read())
    return feeds


# Descriptors every run of QEMU inherits, for peers made before it starts: see echo_peer.
EXTRA_FDS = []
# Where QEMU runs, if not here: the directory semihosting's relative paths name. See prepare_semihost.
RUN_DIR = None


def run_image(cmd, timeout, env=None, session_steps=None, echo=True, bench=None, monitor=None, feeds=None):
    """Runs an image to its end. With a session, returns that too, for what it made of the output.
    With `feeds`, the image is given each when it asks for it, and the problems with that are appended
    to what's returned. Without either, the image's input is empty, as ever."""
    fds = (bench.fds() if bench else []) + (monitor[0].fds() if monitor else []) + EXTRA_FDS
    process = subprocess.Popen(
        cmd,
        stdin=subprocess.PIPE if session_steps is not None or feeds else subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        env=env,
        pass_fds=fds,
        cwd=RUN_DIR,
    )
    chunks = []
    if monitor:
        # It's only a question of what QEMU has already done by the time it shows a prompt.
        threading.Thread(target=monitor[1], daemon=True).start()
    if bench:
        bench.started()
    session = None
    if session_steps is not None:

        def write(data):
            try:
                process.stdin.write(data)
                process.stdin.flush()
            except OSError:
                pass  # It's gone, which the verdict will say.

        session = Session(session_steps, write)
    feeder = None
    if feeds:

        def write_feed(data):
            try:
                process.stdin.write(data)
                process.stdin.flush()
            except OSError:
                pass  # It's gone, which the verdict will say.

        feeder = Feeder(feeds, write_feed)

    def pump():
        # All of the session happens on this thread, starting with anything it can send straight away.
        if session:
            session.feed(b"")
        fd = process.stdout.fileno()
        partial_line = b""
        while raw := os.read(fd, 65536):
            chunks.append(raw)
            if echo:
                sys.stdout.write(raw.decode("utf-8", "replace"))
                sys.stdout.flush()
            if bench or feeder:
                # It's asked by whole lines, which reads needn't line up with.
                partial_line += raw
                *lines, partial_line = partial_line.split(b"\n")
                for line in lines:
                    if bench:
                        bench.handle(line.decode("utf-8", "replace") + "\n")
                    if feeder:
                        feeder.handle(line.decode("utf-8", "replace"))
            if session and session.feed(raw):
                # No point in waiting for the rest.
                process.kill()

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
    if process.stdin:
        try:
            process.stdin.close()
        except OSError:
            pass
    output = b"".join(chunks).decode("utf-8", "replace")
    if session:
        return process.returncode, output, timed_out, session
    if feeder:
        return process.returncode, output, timed_out, feeder.problems()
    return process.returncode, output, timed_out


def run_image_with_raw_peer(cmd, timeout, raw_peer):
    """An image whose flood goes on until it says it's done with it, on its console."""

    def watch(line):
        if "HERMES-RAW-STOP" in line:
            raw_peer.stop.set()

    return run_image_watching(cmd, timeout, watch, raw_peer)


def run_image_watching(cmd, timeout, watch, raw_peer):
    process = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    chunks = []

    def pump():
        fd = process.stdout.fileno()
        partial = b""
        while raw := os.read(fd, 65536):
            chunks.append(raw)
            sys.stdout.write(raw.decode("utf-8", "replace"))
            sys.stdout.flush()
            partial += raw
            *lines, partial = partial.split(b"\n")
            for line in lines:
                watch(line.decode("utf-8", "replace"))

    reader = threading.Thread(target=pump, daemon=True)
    reader.start()
    timed_out = False
    try:
        process.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        process.kill()
        process.wait()
    raw_peer.stop.set()
    reader.join(timeout=5)
    return process.returncode, b"".join(chunks).decode("utf-8", "replace"), timed_out


def sweep_seeds(cmd, args, session_steps=None, feeds=None):
    """Reruns a simulator image under each seed, stopping at the first failure."""
    for seed in range(1, args.sim_seeds + 1):
        env = {**os.environ, "HERMES_SIM_SEED": str(seed)}
        if feeds:
            status, output, timed_out, feed_problems = run_image(cmd, args.timeout, env, echo=False, feeds=feeds)
            problems = feed_problems + judge(args, output, status, timed_out)
        elif session_steps is None:
            process = subprocess.run(
                cmd,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                timeout=args.timeout,
                check=False,
            )
            status, output = process.returncode, process.stdout.decode("utf-8", "replace")
            problems = judge(args, output, status, False)
        else:
            status, output, timed_out, session = run_image(cmd, args.timeout, env, session_steps, echo=False)
            problems = session.verdict() or judge(args, output, status, timed_out)
        problems += check_logs(args, output)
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


def check_backtrace(args, output):
    """Prints a backtrace the image printed, by name, and says what's wrong with it if it was expected."""
    if "backtrace:" in output:
        try:
            print("backtrace, by the image's symbols:\n" + backtrace.render(backtrace.symbolize(args.image, output)))
        except (OSError, ValueError) as error:
            print(f"the backtrace couldn't be looked up: {error}", file=sys.stderr)
    if not args.expect_backtrace:
        return []
    return backtrace.check(args.image, output, args.expect_backtrace.split(","))


def check_expected_failure(args, problems, output):
    """Harness self-test: a deliberately broken image must be reported as broken."""
    if trace_problems := check_backtrace(args, output):
        print("; ".join(trace_problems), file=sys.stderr)
        return 1
    if not any(args.expect_problem in p for p in problems):
        print(f"expected a problem with {args.expect_problem!r}, got {problems}", file=sys.stderr)
        return 1
    if args.expect_output and args.expect_output not in output:
        print(f"expected output containing {args.expect_output!r}", file=sys.stderr)
        return 1
    print(f"PASS: the broken image was reported: {problems}")
    return 0


def prepare_disk(args):
    """Makes the disk image a test asked for, with host tools, and returns QEMU's arguments. A disk the image
    opens by semihosting is a file of that name in QEMU's directory."""
    if args.disk_semihost:
        path = os.path.join(RUN_DIR, args.disk_semihost)
    else:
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
    for item in args.disk_put_file:
        name, source = item.split("=", 1)
        for depth in range(1, name.count("/") + 1):
            directory = "::" + "/".join(name.split("/")[:depth])
            subprocess.run(["mmd", "-D", "s", "-i", path, directory], check=False, stderr=subprocess.DEVNULL)
        subprocess.run(["mcopy", "-i", path, source, "::" + name], check=True)
    return path, [arg.replace("{file}", path) for arg in args.disk_arg]


def prepare_semihost(args):
    """A directory of the test's own for QEMU to run in, so that the paths an image opens by semihosting
    are in it, with the files `--semihost-put` asks for: the host's side of the image's files."""
    global RUN_DIR
    RUN_DIR = os.path.join(os.environ.get("TEST_TMPDIR", tempfile.gettempdir()), "semihost")
    os.makedirs(RUN_DIR, exist_ok=True)
    for item in args.semihost_put:
        name, text = item.split("=", 1)
        with open(os.path.join(RUN_DIR, name), "w", encoding="utf-8") as f:
            f.write(text)
    # What the command names, it names from here.
    args.image = os.path.abspath(args.image)
    if args.secure_image:
        args.secure_image = os.path.abspath(args.secure_image)


def check_semihost(args):
    """What the image left in the files it wrote on the host."""
    problems = []
    for item in args.semihost_expect:
        name, text = item.split("=", 1)
        path = os.path.join(RUN_DIR, name)
        try:
            with open(path, encoding="utf-8") as f:
                found = f.read()
        except OSError as error:
            problems.append(f"expected the image to have written {name} on the host: {error}")
            continue
        if found != text:
            problems.append(f"expected {name} on the host to hold {text!r}, and it holds {found!r}")
    return problems


def load_disk_peer(path):
    """A script that prepares a disk before the run and checks it after, with tools of its own: for
    filesystems that the host's FAT tools don't know. It has `prepare(path, args)` and `check(path, args)`,
    which returns a list of problems."""
    spec = importlib.util.spec_from_file_location("disk_peer", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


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


def elf_entry(path):
    """An ELF file's entry point, for QEMU's arguments to start at."""
    with open(path, "rb") as f:
        header = f.read(64)
    wide = header[4] == 2
    return int.from_bytes(header[24 : 24 + (8 if wide else 4)], "little")


def run_scenario(args):
    """A scenario's verdict: what it found wrong, and what's missing of the transcript, if there is one."""
    args.qemu_arg = [arg.replace("{entry}", hex(elf_entry(args.image))) for arg in args.qemu_arg]
    command = [args.qemu, "-nographic", "-monitor", "none", *["-serial", "null"] * args.console_serial, "-serial", "stdio", *args.qemu_arg]
    started = time.monotonic()
    problems, text = boot_bench.run(args, command, SUCCESS_STATUS[args.exit_kind])
    if args.transcript:
        with open(args.transcript, encoding="utf-8") as f:
            problems += transcript_problems(read_transcript(f.read()), text)
    elapsed = time.monotonic() - started
    if problems:
        print(f"FAIL after {elapsed:.2f}s: " + "; ".join(problems), file=sys.stderr)
        return 1
    print(f"PASS: the scenario in {elapsed:.2f}s")
    return 0


def air_capture():
    """Where renode_radio.py puts what it heard on the air."""
    return os.path.join(os.environ.get("TEST_UNDECLARED_OUTPUTS_DIR", tempfile.gettempdir()), "air.pcap")


def check_air(args):
    """What the air check found wrong with what went over the medium."""
    result = subprocess.run([args.air_check, "--pcap", air_capture(), *args.air_check_arg], capture_output=True, text=True)
    print(result.stdout, end="")
    if result.returncode != 0:
        return ["the air check: " + "; ".join(line for line in (result.stdout + result.stderr).splitlines() if line.startswith(("PROBLEM", "Traceback", "Error")))]
    return []


def renode_command(args):
    """What runs the image on Renode, as QEMU would be run: the console on stdout and stdin, and an exit status."""
    if args.renode_peer_image:
        return [
            sys.executable,
            os.path.join(os.path.dirname(os.path.abspath(__file__)), "renode_radio.py"),
            f"--renode={args.renode}",
            f"--platform={args.renode_platform}",
            f"--console={args.renode_console}",
            f"--image={args.image}",
            *[f"--peer-image={image}" for image in args.renode_peer_image],
            f"--capture={air_capture()}",
            *[f"--inject={spec}" for spec in args.renode_inject],
            f"--exit-kind={args.exit_kind}",
            *[f"--command={c}" for c in args.renode_command],
        ]
    return [
        sys.executable,
        os.path.join(os.path.dirname(os.path.abspath(__file__)), "renode_run.py"),
        f"--renode={args.renode}",
        f"--platform={args.renode_platform}",
        f"--console={args.renode_console}",
        f"--image={args.image}",
        f"--exit-kind={args.exit_kind}",
        *[f"--command={c}" for c in args.renode_command],
    ]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--qemu", help="The emulator. Without it the image runs as a host process.")
    parser.add_argument("--image", required=True, help="The image under test, whose log is decoded.")
    parser.add_argument(
        "--secure-image",
        help="A TrustZone-M Secure image for QEMU to start instead, with --image only loaded beside it, where its"
        " ELF says: the Secure image starts it in Non-secure state. See docs/DESIGN.md §7.40.",
    )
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
        help="Do what the image asks with HERMES-BENCH lines, through QEMU's qtest, monitor and QMP.",
    )
    parser.add_argument(
        "--golden",
        action="append",
        default=[],
        help="A reference PPM, for the bench's `golden` to compare the screen with, by its name without `.ppm`.",
    )
    parser.add_argument(
        "--transcript",
        help="Judge the run as a sample: it must end well, having printed lines matching this file's, in order.",
    )
    parser.add_argument("--session", help="A file saying what to feed the image's input, and what must come back.")
    parser.add_argument(
        "--expect-backtrace",
        help="Functions the image's backtrace has to name, in order, comma-separated: see backtrace.py.",
    )
    parser.add_argument(
        "--feed",
        action="append",
        default=[],
        help=f"A file of bytes for the image's input, sent whole when it prints {FEED_LINE}; one per time it does.",
    )
    parser.add_argument(
        "--net-peer",
        action="store_true",
        help="Run tools/net_peer alongside, for the image to reach. {peer_mac} in QEMU's arguments says where.",
    )
    parser.add_argument(
        "--net-raw-peer",
        action="store_true",
        help="Run tools/net_peer's frame-level peer for QEMU to connect to, at {raw_port} in its arguments.",
    )
    parser.add_argument(
        "--echo-peer",
        action="store_true",
        help="Give QEMU a serial line, at {echo_peer_fd} in its arguments, with tools/qemu_runner/echo_peer.py"
        " on the other end.",
    )
    parser.add_argument(
        "--echo-peer-expect",
        action="append",
        default=[],
        help="Text, with \\n for a newline, that the serial peer has to have been sent.",
    )
    parser.add_argument("--disk-arg", action="append", default=[], help="QEMU's arguments for the disk.")
    parser.add_argument(
        "--disk-semihost", help="The disk is this file in QEMU's directory, for the image to open by semihosting."
    )
    parser.add_argument("--disk-size")
    parser.add_argument("--disk-mkfs", help="Format the disk with mkfs.fat first, with this FAT size.")
    parser.add_argument("--disk-put", action="append", default=[], help="Copy NAME=text onto the disk first.")
    parser.add_argument("--disk-put-file", action="append", default=[], help="Copy a file onto the disk first, as NAME=path.")
    parser.add_argument("--disk-expect", action="append", default=[], help="NAME=text must be on the disk after.")
    parser.add_argument(
        "--disk-expect-listing", action="append", default=[], help="mdir must list NAME with this text, as NAME=text."
    )
    parser.add_argument("--disk-fsck", action="store_true", help="Run fsck.fat on the disk after.")
    parser.add_argument(
        "--semihost-put", action="append", default=[], help="NAME=text in QEMU's directory, for semihosting, first."
    )
    parser.add_argument(
        "--semihost-expect", action="append", default=[], help="NAME=text must be in QEMU's directory after."
    )
    parser.add_argument("--disk-peer", help="A script with prepare(path, args) and check(path, args) for the disk.")
    parser.add_argument("--disk-peer-arg", action="append", default=[], help="What the disk's script is told.")
    parser.add_argument(
        "--power-cuts",
        type=int,
        default=0,
        help=f"Kill the emulator this many times while the image writes, after it prints {power_cut.WINDOW_LINE},"
        " then judge one last boot on the same disk. See tools/qemu_runner/power_cut.py.",
    )
    parser.add_argument("--power-cut-longest", type=float, default=2.0, help="The latest a cut comes, in seconds after the window.")
    parser.add_argument(
        "--coredump",
        action="store_true",
        help="The image ends in a fatal error with a core dump on its console, which has to decode, by Zephyr's own"
        " parser too, to what the image said it would be: see tools/qemu_runner/coredump_check.py.",
    )
    parser.add_argument("--console-serial", type=int, default=0, help="Which of the machine's serial ports is the console.")
    parser.add_argument(
        "--audio-expect",
        help="Have QEMU record what's played to a WAV file, at {audio_wav} in its arguments, and check it against"
        " this file's tones afterwards: see tools/qemu_runner/audio_check.py.",
    )
    parser.add_argument(
        "--frame-peer",
        help="Run this script on the far end of QEMU's -netdev socket, at {frame_port} in its arguments.",
    )
    parser.add_argument(
        "--can-peer",
        help="Run in a namespace with a vcan interface, which QEMU's arguments join, and this script on it.",
    )
    parser.add_argument(
        "--scenario",
        help="A device's life in Python, with --image as the bootloader and a flash kept across runs of QEMU:"
        " see tools/qemu_runner/boot_bench.py.",
    )
    parser.add_argument("--scenario-file", action="append", default=[], help="A file for the scenario, as NAME=path.")
    parser.add_argument("--layout", help="The board's devicetree, compiled, for the flash's partitions.")
    parser.add_argument("--flash-size", help="How big the flash is.")
    parser.add_argument("--flash-arg", action="append", default=[], help="QEMU's arguments for the flash, with {file}.")
    parser.add_argument(
        "--tap-peer",
        help="Run in a namespace with a tap device, which QEMU's arguments take as tap0, and this program on it.",
    )
    parser.add_argument("--tap-peer-arg", action="append", default=[], help="An argument for the tap peer.")
    parser.add_argument(
        "--host-program", action="append", default=[], help="A program of the host's this can't do without: see host_tools.py."
    )
    parser.add_argument("--serial-peer", help="A script for the far end of a serial line or network: see serial_peer.py.")
    parser.add_argument("--serial-peer-arg", action="append", default=[], help="What the serial peer is told.")
    parser.add_argument("--serial-peer-data", action="append", default=[], help="A file the serial peer is given.")
    parser.add_argument(
        "--renode",
        help="Run on Renode instead, this launcher, through renode_run.py, which makes it look like QEMU to the rest"
        " of this: see docs/DESIGN.md §7.47.",
    )
    parser.add_argument("--renode-platform", help="The board's platform description for Renode, a .repl file.")
    parser.add_argument("--renode-console", help="The console UART's name in the platform, such as sysbus.usart2.")
    parser.add_argument("--renode-command", action="append", default=[], help="A monitor command, after loading.")
    parser.add_argument(
        "--renode-peer-image",
        action="append",
        default=[],
        help="Another node's image, in a machine of its own on the same 802.15.4 medium, through renode_radio.py:"
        " see docs/DESIGN.md §7.50.",
    )
    parser.add_argument(
        "--air-check",
        help="A program given --pcap, what renode_radio.py heard on the air, then each --air-check-arg; it fails the"
        " run by its exit status.",
    )
    parser.add_argument("--air-check-arg", action="append", default=[])
    parser.add_argument("--renode-inject", action="append", default=[], help="For renode_radio.py's --inject.")
    parser.add_argument(
        "--usbredir-device",
        help="A USB device's image, by its script, run in a QEMU of its own on {usbredir}: see usbredir_peer.py.",
    )
    parser.add_argument(
        "--usbredir-expect", action="append", default=[], help="A line the USB device's console has to include."
    )
    parser.add_argument(
        "--ivshmem",
        help="Serve shared memory of SIZE bytes with VECTORS doorbells to each peer, as SIZE:VECTORS: at"
        " {ivshmem_shm} and {ivshmem_socket} in QEMU's arguments and the peer machine's. See"
        " tools/ivshmem/ivshmem_server.py.",
    )
    parser.add_argument(
        "--peer-machine",
        help="Another image, by its script, in a QEMU of its own beside the test's: see peer_machine.py.",
    )
    parser.add_argument("--peer-machine-arg", action="append", default=[], help="An argument for its QEMU.")
    parser.add_argument(
        "--peer-machine-expect", action="append", default=[], help="A line the peer machine's console has to include."
    )
    parser.add_argument(
        "--host-peer",
        help="A program on the host beside the machines, given --host-peer-arg: see peer_machine.HostPeer.",
    )
    parser.add_argument("--host-peer-arg", action="append", default=[])
    args = parser.parse_args()
    lacking = host_tools.missing(args.host_program)
    if lacking:
        return host_tools.without(lacking)
    if args.scenario:
        return run_scenario(args)
    if args.can_peer and not can_peer.inside():
        return can_peer.reexec()
    if args.tap_peer and not tap_peer.inside():
        return tap_peer.reexec()
    args.transcript_patterns = None
    if args.transcript:
        with open(args.transcript, encoding="utf-8") as f:
            args.transcript_patterns = read_transcript(f.read())

    if args.semihost_put or args.semihost_expect or args.disk_semihost:
        prepare_semihost(args)

    disk = None
    disk_peer = load_disk_peer(args.disk_peer) if args.disk_peer else None
    if args.disk_arg or args.disk_semihost:
        disk, disk_args = prepare_disk(args)
        args.qemu_arg += disk_args
        if disk_peer:
            disk_peer.prepare(disk, args.disk_peer_arg)

    peer = None
    raw_peer = None
    peer_monitor = None
    if args.net_peer:
        peer = net_peer.Peer()
        args.qemu_arg = [arg.replace("{peer_mac}", peer.mac()).replace("{tftp_dir}", peer.directory) for arg in args.qemu_arg]
    serial = None
    if args.echo_peer:
        serial = echo_peer.Peer()
        EXTRA_FDS.append(serial.fd())
        args.qemu_arg = [arg.replace("{echo_peer_fd}", str(serial.fd())) for arg in args.qemu_arg]
    if args.net_raw_peer:
        raw_peer = net_peer.RawPeer()
        args.qemu_arg = [arg.replace("{raw_port}", str(raw_peer.port)) for arg in args.qemu_arg]
    frames = None
    if args.frame_peer:
        frames = frame_peer.FramePeer(args.frame_peer, args.timeout)
        args.qemu_arg = [arg.replace("{frame_port}", str(frames.port)) for arg in args.qemu_arg]

    line_peer = None
    if args.serial_peer:
        # `{image}` in what it's told is the image QEMU runs, for a peer such as GDB that reads it.
        peer_args = [arg.replace("{image}", os.path.abspath(args.image)) for arg in args.serial_peer_arg]
        line_peer = serial_peer.SerialPeer(args.serial_peer, peer_args, args.serial_peer_data)
        args.qemu_arg = line_peer.substitute(args.qemu_arg)

    usb_device = None
    if args.usbredir_device:
        usb_device = usbredir_peer.DevicePeer(args.usbredir_device, args.usbredir_expect)
        args.qemu_arg = usb_device.substitute(args.qemu_arg)

    shared = None
    peer_args = list(args.peer_machine_arg)
    host_peer_args = list(args.host_peer_arg)
    if args.ivshmem:
        size, vectors = (int(part, 0) for part in args.ivshmem.split(":"))
        shared = ivshmem_server.Server(size, vectors)

        def substitute(arguments):
            return [
                arg.replace("{ivshmem_shm}", shared.shm_path).replace("{ivshmem_socket}", shared.socket_path)
                for arg in arguments
            ]

        args.qemu_arg = substitute(args.qemu_arg)
        peer_args = substitute(peer_args)
        host_peer_args = substitute(host_peer_args)
    other_machine = None
    if args.peer_machine:
        other_machine = peer_machine.PeerMachine(args.peer_machine, peer_args, args.peer_machine_expect)
    host_peer = None
    if args.host_peer:
        host_peer = peer_machine.HostPeer(args.host_peer, host_peer_args)

    audio_wav = None
    if args.audio_expect:
        audio_wav = os.path.join(os.environ.get("TEST_TMPDIR", tempfile.gettempdir()), "audio.wav")
        args.qemu_arg = [arg.replace("{audio_wav}", audio_wav) for arg in args.qemu_arg]

    reset_log = None
    bench = None
    if args.qemu:
        monitor_args = ["-monitor", "none"]
        if peer:
            peer_monitor = net_peer.Monitor()
            monitor_args = peer_monitor.qemu_args()
        if args.bench:
            bench = Bench(args.golden)
            monitor_args = bench.qemu_args()
        if args.exit_kind == "power_off":
            # With -no-reboot a reset would end the run just as turning off does, and pass for it.
            # Without, it starts the image again, which never gets to the end.
            reset_args = []
        elif args.expect_cpu_resets is None:
            reset_args = ["-no-reboot"]
        else:
            reset_log = os.path.join(os.environ.get("TEST_TMPDIR", tempfile.gettempdir()), "resets.log")
            reset_args = ["-d", "cpu_reset", "-D", reset_log]
        cmd = [
            args.qemu,
            "-nographic",
            *monitor_args,
            *["-serial", "null"] * args.console_serial,
            "-serial",
            "stdio",
            *reset_args,
            *args.qemu_arg,
            *(
                ["-kernel", args.secure_image, "-device", f"loader,file={args.image}"]
                if args.secure_image
                else ["-kernel", args.image]
            ),
        ]
    elif args.renode:
        cmd = renode_command(args)
    else:
        cmd = [args.image]
    stranger = can_peer.Peer(args.can_peer, args.timeout) if args.can_peer else None
    if args.tap_peer:
        stranger = tap_peer.Peer(args.tap_peer, args.tap_peer_arg, args.timeout)
    session_steps = None
    if args.session:
        with open(args.session, encoding="utf-8") as f:
            session_steps = parse_session(f.read())
    if args.feed and session_steps is not None:
        parser.error("--feed and --session both want the image's input")
    feeds = read_feeds(args.feed)
    feed_problems = []
    cut_problems = []
    if args.power_cuts:
        cut_problems = power_cut.run(cmd, args.power_cuts, args.power_cut_longest, args.timeout)
        print("--- the last boot, left alone")
    started = time.monotonic()
    session = None
    if feeds:
        status, output, timed_out, feed_problems = run_image(cmd, args.timeout, bench=bench, feeds=feeds)
    elif session_steps is None:

        def learn_hostfwd():
            try:
                peer.set_hostfwd(peer_monitor.usernet())
            except OSError as error:
                peer.problem(f"QEMU's monitor: {error}")

        monitor = (peer_monitor, learn_hostfwd) if peer_monitor else None
        if raw_peer:
            status, output, timed_out = run_image_with_raw_peer(cmd, args.timeout, raw_peer)
        else:
            status, output, timed_out = run_image(cmd, args.timeout, bench=bench, monitor=monitor)
    else:
        status, output, timed_out, session = run_image(cmd, args.timeout, None, session_steps, bench=bench)
    elapsed = time.monotonic() - started

    result = parse(output)
    # What went wrong in a session says more than what that then did to the rest.
    problems = (session.verdict() if session else []) or judge(args, output, status, timed_out)
    problems += feed_problems + cut_problems
    if bench:
        problems += bench.problems
    if serial:
        problems += serial.problems(args.echo_peer_expect)
    if peer:
        problems += peer.problems
        for note in peer.notes:
            print(f"net_peer: {note}")
    if raw_peer:
        problems += raw_peer.problems
    if line_peer:
        problems += line_peer.finish()
    if stranger:
        problems += stranger.finish()
    if frames:
        problems += frames.finish()
    if usb_device:
        problems += usb_device.finish()
    if host_peer:
        problems += host_peer.finish()
    if other_machine:
        problems += other_machine.finish()
    if shared:
        print(f"ivshmem: peers {shared.connected()} came", flush=True)
        shared.close()
    if args.air_check:
        problems += check_air(args)
    log_problems = check_logs(args, output)

    if not problems and reset_log:
        problems = check_resets(args.expect_cpu_resets, reset_log)

    if not problems and not log_problems and args.sim_seeds:
        problems = sweep_seeds(cmd, args, session_steps, feeds)

    if not problems and disk:
        problems = check_disk(disk, args)
        if disk_peer:
            problems += disk_peer.check(disk, args.disk_peer_arg)

    if not problems and RUN_DIR:
        problems = check_semihost(args)

    if not problems and audio_wav:
        with open(args.audio_expect, encoding="utf-8") as f:
            problems = audio_check.check(audio_wav, f.read())
        if outputs := os.environ.get("TEST_UNDECLARED_OUTPUTS_DIR"):
            # For listening to, when it's wrong.
            if os.path.exists(audio_wav):
                with open(audio_wav, "rb") as source, open(os.path.join(outputs, "audio.wav"), "wb") as copy:
                    copy.write(source.read())

    if args.expect_problem:
        # An image meant to fail still has to log what it should, unless that's how it's meant to
        # fail: a panic's flush can only be seen from out here.
        if log_problems and not any(args.expect_problem in p for p in log_problems):
            print(f"expected a problem with {args.expect_problem!r}, but also {log_problems}", file=sys.stderr)
            return 1
        return check_expected_failure(args, problems + log_problems, output)

    problems += log_problems
    problems += check_backtrace(args, output)

    if path := os.environ.get("XML_OUTPUT_FILE"):
        write_junit(path, result, problems, output)

    if problems:
        print(f"FAIL after {elapsed:.2f}s: " + "; ".join(problems), file=sys.stderr)
        return 1
    if args.transcript_patterns is not None:
        print(f"PASS: all {len(args.transcript_patterns)} lines of the transcript in {elapsed:.2f}s")
    else:
        print(f"PASS: {len(result.cases)} case(s) in {elapsed:.2f}s")
    return 0


if __name__ == "__main__":
    sys.exit(main())
