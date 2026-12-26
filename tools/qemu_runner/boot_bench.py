"""A device's life, for testing updates: one flash, kept in a file across runs of QEMU, with the bootloader as
what QEMU starts, and a scenario in Python that powers it on, reads its console, talks SMP to it, and cuts
its power by killing QEMU when it's in the middle of something.

A scenario is a file with `run(m)`, where `m` is a `Machine`:

    def run(m):
        m.place("image-0", m.read_file("v1"))          # as a programmer would, before the first boot
        m.boot()
        m.expect(r"mcuboot: booting 1\\.0\\.0 .*")
        m.expect(r"app: running")
        m.cut_power_after(r"mcuboot: step 4 of \\d+")    # kill QEMU once this is seen
        m.boot()
        m.expect(r"mcuboot: swap .* resumed at step (\\d+) .*")

Anything raised fails the run; `m.check(condition, message)` says why. The flash's partitions come from the
board's devicetree, as compiled, and its trailers are read and written here from MCUboot's layout, not with
Hermes's code. The scenario's text, without SMP's lines, is what a sample's transcript is held to.
"""

import importlib.util
import os
import pty
import re
import select
import socket
import subprocess
import sys
import tempfile
import termios
import threading
import time
import tty
import json

import smp

# MCUboot's trailer, for an alignment of 8: the magic in the last 16 bytes, image_ok 8 before it.
BOOT_MAGIC = bytes.fromhex("77c295f360d2ef7f3552500f2cb67980")


class ScenarioFailure(Exception):
    pass


def partitions(edt_path):
    """Each partition's name, by `label` and by node label, to (offset in its flash, size)."""
    with open(edt_path, encoding="utf-8") as f:
        edt = json.load(f)
    out = {}
    for node in edt["nodes"]:
        if node.get("matching_compat") != "fixed-partitions" or not node.get("okay"):
            continue
        for part in edt["nodes"]:
            if part["path"].rsplit("/", 1)[0] != node["path"] or not part.get("okay"):
                continue
            reg = part["regs"][0]
            names = list(part.get("labels", []))
            if "label" in part.get("props", {}):
                names.append(part["props"]["label"]["value"])
            for name in names:
                out[name] = (reg["addr"], reg["size"])
    return out


def find_imgtool():
    """Where MCUboot's imgtool is installed for the host's python3, if it is."""
    import glob

    candidates = [os.environ.get("HERMES_IMGTOOL_PATH", "")]
    candidates += sorted(glob.glob("/home/*/.local/lib/python3*/site-packages"))
    candidates += sorted(glob.glob("/usr/lib*/python3*/site-packages")) + sorted(glob.glob("/usr/local/lib*/python3*/site-packages"))
    for path in candidates:
        if path and os.path.exists(os.path.join(path, "imgtool", "image.py")):
            return path
    return None


class Machine:
    def __init__(self, qemu_command, kernel, flash_args, flash_size, layout, files, success_status, timeout):
        # A port on the host for QEMU's user network to forward UDP from, at {udp_port} in its arguments.
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
            probe.bind(("127.0.0.1", 0))
            self.udp_port = probe.getsockname()[1]
        self.qemu_command = [arg.replace("{udp_port}", str(self.udp_port)) for arg in qemu_command]
        self.kernel = kernel
        self.directory = os.environ.get("TEST_TMPDIR") or tempfile.mkdtemp()
        self.flash = os.path.join(self.directory, "flash.img")
        with open(self.flash, "wb") as f:
            f.write(b"\xff" * flash_size)
        self.flash_args = [arg.replace("{file}", self.flash) for arg in flash_args]
        self.layout = layout
        self.files = files
        self.success_status = success_status
        self.deadline = time.monotonic() + timeout
        self.process = None
        self.lines = []
        self.partial = b""
        self.cursor = 0
        self.frames = []
        self.condition = threading.Condition()
        self.runs = 0
        self.transcript = []
        self.reset_log = None
        self.tty = None
        self.tty_theirs = None

    # --- the flash, from outside, as a programmer sees it ---

    def partition(self, name):
        if name not in self.layout:
            raise ScenarioFailure(f"no partition {name!r} in the devicetree: {sorted(self.layout)}")
        return self.layout[name]

    def place(self, name, data, offset=0):
        """Writes `data` into a partition, from `offset`, as a programmer would: bits can go either way."""
        start, size = self.partition(name)
        self.check(offset + len(data) <= size, f"{len(data)} bytes don't fit in {name}")
        self._quiet()
        with open(self.flash, "r+b") as f:
            f.seek(start + offset)
            f.write(data)

    def read(self, name, offset=0, length=None):
        start, size = self.partition(name)
        length = size - offset if length is None else length
        with open(self.flash, "rb") as f:
            f.seek(start + offset)
            return f.read(length)

    def erase(self, name):
        self.place(name, b"\xff" * self.partition(name)[1])

    def request(self, name, permanent=False):
        """Asks for the image in `name` at the next boot, as imgtool's --pad does, and --confirm too."""
        size = self.partition(name)[1]
        self.place(name, BOOT_MAGIC, size - 16)
        if permanent:
            self.place(name, b"\x01", size - 24)

    def trailer(self, name):
        """(magic is MCUboot's, image_ok, copy_done), each flag as the byte that's there."""
        end = self.read(name, self.partition(name)[1] - 48)
        return end[-16:] == BOOT_MAGIC, end[-24], end[-32]

    def holds(self, name, data):
        return self.read(name, 0, len(data)) == data

    def read_file(self, name):
        with open(self.file(name), "rb") as f:
            return f.read()

    def file(self, name):
        if name not in self.files:
            raise ScenarioFailure(f"no file {name!r}: {sorted(self.files)}")
        return self.files[name]

    def path(self, name):
        """A place for a scenario's own files."""
        return os.path.join(self.directory, name)

    # --- QEMU ---

    def boot(self):
        """Powers on: QEMU from the start, with the flash as it is."""
        self._quiet()
        self.runs += 1
        self.reset_log = os.path.join(self.directory, f"resets.{self.runs}.log")
        command = self.qemu_command + self.flash_args + ["-d", "cpu_reset", "-D", self.reset_log, "-kernel", self.kernel]
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        print(f"--- power on, run {self.runs}", flush=True)
        self.transcript.append(f"--- power on, run {self.runs}")
        threading.Thread(target=self._pump, args=(self.process,), daemon=True).start()

    def _pump(self, process):
        fd = process.stdout.fileno()
        partial = b""
        while raw := os.read(fd, 65536):
            sys.stdout.write(raw.decode("utf-8", "replace"))
            sys.stdout.flush()
            if self.tty is not None:
                self._show(raw)
            partial += raw
            *lines, partial = partial.split(b"\n")
            with self.condition:
                for line in lines:
                    line = line.rstrip(b"\r")
                    if line.startswith(smp.FIRST) or line.startswith(smp.CONTINUATION):
                        self.frames.append(line)
                    else:
                        text = line.decode("utf-8", "replace")
                        self.lines.append(text)
                        self.transcript.append(text)
                self.condition.notify_all()
        with self.condition:
            self.condition.notify_all()

    def _quiet(self):
        """Nothing's to touch the flash file while QEMU has it."""
        if self.process is not None and self.process.poll() is None:
            raise ScenarioFailure("the flash is QEMU's while it runs: cut the power, or wait for the end, first")

    def _remaining(self, timeout):
        left = self.deadline - time.monotonic()
        if left <= 0:
            raise ScenarioFailure("the scenario ran out of time")
        return min(timeout, left)

    def expect(self, pattern, timeout=60):
        """Waits for a line matching `pattern`, all of it, after what's been looked at, and returns its match."""
        regex = re.compile(pattern)
        end = time.monotonic() + self._remaining(timeout)
        with self.condition:
            while True:
                while self.cursor < len(self.lines):
                    line = self.lines[self.cursor]
                    self.cursor += 1
                    if found := regex.fullmatch(line):
                        return found
                left = end - time.monotonic()
                if left <= 0 or (self.process.poll() is not None and self.cursor == len(self.lines)):
                    raise ScenarioFailure(f"no line matching {pattern!r}; last lines: {self.lines[-8:]!r}")
                self.condition.wait(min(left, 0.2))

    def expect_not(self, pattern):
        """No line so far since the last power on matches `pattern`."""
        regex = re.compile(pattern)
        start = max(i for i, line in enumerate(self.transcript) if line.startswith("--- power on"))
        for line in self.transcript[start:]:
            self.check(not regex.fullmatch(line), f"saw {line!r}, which shouldn't be")

    def cut_power(self):
        """Kills QEMU at once, as pulling the plug: what the flash has, it keeps, and nothing else."""
        if self.process is not None and self.process.poll() is None:
            self.process.kill()
        self.process.wait()
        print("--- power cut", flush=True)
        self.transcript.append("--- power cut")

    def cut_power_after(self, pattern, delay=0.0, timeout=60):
        """Cuts the power once a line matches, after `delay` seconds more of running."""
        found = self.expect(pattern, timeout)
        if delay:
            time.sleep(delay)
        self.cut_power()
        return found

    def wait_end(self, timeout=60):
        """Waits for the image to end the run, which it has to do as a test does."""
        try:
            status = self.process.wait(timeout=self._remaining(timeout))
        except subprocess.TimeoutExpired:
            self.cut_power()
            raise ScenarioFailure(f"the run didn't end; last lines: {self.lines[-8:]!r}")
        time.sleep(0.1)
        self.check(status == self.success_status, f"ended with status {status}, not {self.success_status}")
        self.transcript.append("--- the end of run")

    def resets(self):
        """CPU resets in QEMU's log of this run, which nothing in the image can write."""
        try:
            with open(self.reset_log, errors="replace") as log:
                return sum(1 for line in log if line.startswith("CPU Reset"))
        except FileNotFoundError:
            return 0

    def send(self, data):
        self.process.stdin.write(data)
        self.process.stdin.flush()

    def terminal(self):
        """The path of a pseudo-terminal that's the console, for a program of its own to have open: it's given what the
        image says from now on, and what it writes goes to the image, whichever run of QEMU that is. What nobody has
        read by the time there's no more room is let go: see `_show`."""
        ours, theirs = pty.openpty()
        tty.setraw(theirs)
        self.tty_theirs = theirs
        self.tty = ours

        def write():
            while data := os.read(self.tty, 4096):
                try:
                    self.send(data)
                except (BrokenPipeError, ValueError):
                    pass

        threading.Thread(target=write, daemon=True).start()
        return os.ttyname(theirs)

    def _show(self, data):
        """Writes to the terminal, which holds a few KiB. With no program there to read it, or one that has stopped, waiting
        for room would leave QEMU's output unread and the machine stuck in its UART, so it's emptied after a second."""
        for at in range(0, len(data), 1024):
            if not select.select([], [self.tty], [], 1)[1]:
                termios.tcflush(self.tty_theirs, termios.TCIFLUSH)
            os.write(self.tty, data[at : at + 1024])

    def check(self, condition, message):
        if not condition:
            raise ScenarioFailure(message)

    # --- SMP on the console ---

    def smp(self):
        return smp.Client(_ConsoleTransport(self))

    def smp_udp(self):
        """SMP to the image's UDP port 1337, through QEMU's forwarding from {udp_port} on the host."""
        return smp.Client(_UdpTransport(self))

    def smp_dtls(self, psk, cipher=None):
        """The same over DTLS (MCUMGR_TRANSPORT_UDP_DTLS), through `openssl s_client -dtls1_2` with the PSK
        `psk`, (identity, hex key), or none, and `cipher` if one's insisted on: a new session each time."""
        return smp.Client(smp.OpensslDtls(f"127.0.0.1:{self.udp_port}", psk=psk, cipher=cipher))

    # --- tools ---

    def imgtool(self, *args):
        """MCUboot's own imgtool, as the host has it."""
        path = find_imgtool()
        if path is None:
            raise ScenarioFailure("MCUboot's imgtool isn't installed for the host's python3: pip install --user imgtool")
        result = subprocess.run(
            ["/usr/bin/python3", "-m", "imgtool.main", *args], env=dict(os.environ, PYTHONPATH=path), capture_output=True, text=True
        )
        self.check(result.returncode == 0, f"imgtool {' '.join(args)}: {result.stdout}{result.stderr}")
        return result.stdout

    def run_tool(self, name, *args):
        result = subprocess.run([self.file(name), *args], capture_output=True, text=True)
        self.check(result.returncode == 0, f"{name} {' '.join(args)}: {result.stderr}")
        return result.stdout


class _ConsoleTransport:
    def __init__(self, machine):
        self.machine = machine
        self.reassembler = smp.Reassembler()

    def send(self, data):
        for line in smp.frames(data):
            self.machine.send(line)

    def receive(self, timeout):
        machine = self.machine
        end = time.monotonic() + machine._remaining(timeout)
        with machine.condition:
            while True:
                while machine.frames:
                    whole = self.reassembler.feed(machine.frames.pop(0))
                    if whole is not None:
                        return whole
                left = end - time.monotonic()
                if left <= 0 or machine.process.poll() is not None:
                    raise ScenarioFailure(f"no SMP answer; last lines: {machine.lines[-8:]!r}")
                machine.condition.wait(min(left, 0.2))


class _UdpTransport:
    def __init__(self, machine):
        self.machine = machine
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.peer = ("127.0.0.1", machine.udp_port)

    def send(self, data):
        self.socket.sendto(data, self.peer)

    def receive(self, timeout):
        self.socket.settimeout(self.machine._remaining(timeout))
        try:
            return self.socket.recvfrom(65536)[0]
        except TimeoutError:
            raise ScenarioFailure(f"no SMP answer on UDP; last lines: {self.machine.lines[-8:]!r}") from None


def run(args, qemu_command, success_status):
    """Runs a scenario. Returns its problems, and the text it saw, for a transcript."""
    files = dict(item.split("=", 1) for item in args.scenario_file)
    machine = Machine(
        qemu_command,
        args.image,
        args.flash_arg,
        parse_size(args.flash_size),
        partitions(args.layout),
        files,
        success_status,
        args.timeout,
    )
    spec = importlib.util.spec_from_file_location("scenario", args.scenario)
    scenario = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(scenario)
    problems = []
    try:
        scenario.run(machine)
    except (ScenarioFailure, smp.SmpError, smp.CborError, AssertionError, TimeoutError) as error:
        problems.append(f"{type(error).__name__}: {error}")
    finally:
        if machine.process is not None and machine.process.poll() is None:
            machine.cut_power()
    return problems, "\n".join(machine.transcript) + "\n"


def parse_size(text):
    units = {"K": 1 << 10, "M": 1 << 20, "G": 1 << 30}
    return int(text[:-1]) * units[text[-1]] if text[-1] in units else int(text)
