"""A second machine beside the test's: a Hermes image, by its `hermes_image` script, in a QEMU of its own, with
arguments of the test's added to its command line. What it's for is in what those arguments connect it to: a
socket of usbredir's (`usbredir_peer.py`, §7.64), or memory and an ivshmem server shared with the test's
machine (§7.65).

Its console is shown as `<name>: ...` lines; it fails the run by panicking, by a line with `FAIL`, by ending
before it's told to, or by not having printed each of the lines expected of it.
"""

import os
import signal
import subprocess
import threading


class PeerMachine:
    def __init__(self, script, arguments, expected, name="peer"):
        self.name = name
        self.expected = list(expected)
        self.lines = []
        self.problems = []
        self.process = subprocess.Popen(
            [os.path.abspath(script), *arguments],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors="replace",
            bufsize=1,
            start_new_session=True,
        )
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        for line in self.process.stdout:
            line = line.rstrip("\n")
            self.lines.append(line)
            print(f"{self.name}: {line}", flush=True)

    def finish(self, timeout=10):
        """Stops the machine, and returns what was wrong with it."""
        ended = self.process.poll()
        if ended is not None:
            self.problems.append(f"the {self.name}'s machine ended by itself, with {ended}")
        else:
            os.killpg(self.process.pid, signal.SIGTERM)
            try:
                self.process.wait(timeout)
            except subprocess.TimeoutExpired:
                os.killpg(self.process.pid, signal.SIGKILL)
                self.process.wait()
        self.reader.join(timeout)
        for line in self.lines:
            if "panicked" in line or "FAIL" in line:
                self.problems.append(f"the {self.name} said: {line}")
        for wanted in self.expected:
            if not any(wanted in line for line in self.lines):
                self.problems.append(f"the {self.name} never said {wanted!r}")
        return self.problems


class HostPeer:
    """A program on the host that's a party of its own, such as a peer on the ivshmem server that maps the
    same memory: run beside the machines, its output shown as `<name>: ...` lines. It has to end by itself,
    with 0, by the time the test's machine has."""

    def __init__(self, program, arguments, name="host peer"):
        self.name = name
        self.lines = []
        self.process = subprocess.Popen(
            [os.path.abspath(program), *arguments],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors="replace",
            bufsize=1,
            start_new_session=True,
        )
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        for line in self.process.stdout:
            line = line.rstrip("\n")
            self.lines.append(line)
            print(f"{self.name}: {line}", flush=True)

    def finish(self, timeout=10):
        try:
            status = self.process.wait(timeout)
        except subprocess.TimeoutExpired:
            os.killpg(self.process.pid, signal.SIGKILL)
            self.process.wait()
            self.reader.join(timeout)
            return [f"the {self.name} never finished"]
        self.reader.join(timeout)
        return [] if status == 0 else [f"the {self.name} ended with {status}"]
