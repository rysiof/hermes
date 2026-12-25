"""A peer on the host for what's at the far end of a serial line or a network: a Python script of the test's,
run alongside QEMU, which judges what it saw when told to stop.

The script is run as `python3 SCRIPT --socket PATH [args...] [--data PATH ...]`, with this runner's own
`sys.path`, so that what the runner can import it can too. It listens on PATH, a Unix socket, for QEMU's
`-serial unix:{serial_peer}`, and prints `READY key=value ...` once it does: each `{peer:key}` in QEMU's
arguments is then replaced by its value. `{image}` in its own arguments is the image's path. Its other
lines are shown as they come. When QEMU's finished it's sent SIGTERM, and the lines it prints `PROBLEM ...`
before ending are what it found wrong; so is ending badly.
"""

import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading

READY_TIMEOUT = 120


class SerialPeer:
    def __init__(self, script, args, data):
        # A Unix socket's path has to fit in 108 bytes, which Bazel's TEST_TMPDIR doesn't.
        self.directory = tempfile.mkdtemp(prefix="serial_peer.", dir="/tmp")
        self.socket = os.path.join(self.directory, "line")
        env = dict(os.environ, PYTHONPATH=os.pathsep.join(p for p in sys.path if p))
        command = [sys.executable, os.path.abspath(script), "--socket", self.socket, *args]
        for path in data:
            command += ["--data", os.path.abspath(path)]
        self.process = subprocess.Popen(
            command,
            cwd=self.directory,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
        )
        self.values = {}
        self.problems = []
        self.ready = threading.Event()
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()
        if not self.ready.wait(READY_TIMEOUT):
            self.problems.append("the serial peer never said it was ready")
        if self.process.poll() is not None and not self.ready.is_set():
            self.problems.append(f"the serial peer ended before it was ready, with {self.process.returncode}")

    def _read(self):
        for line in self.process.stdout:
            line = line.rstrip("\n")
            if line.startswith("READY"):
                for word in line.split()[1:]:
                    key, _, value = word.partition("=")
                    self.values[key] = value
                self.ready.set()
            elif line.startswith("PROBLEM "):
                self.problems.append("serial peer: " + line[len("PROBLEM ") :])
            else:
                print(f"serial_peer: {line}", flush=True)
        self.ready.set()

    def substitute(self, arguments):
        def one(argument):
            argument = argument.replace("{serial_peer}", self.socket)
            for key, value in self.values.items():
                argument = argument.replace("{peer:" + key + "}", value)
            return argument

        return [one(a) for a in arguments]

    def finish(self, timeout=30):
        """Tells it to stop and judge, and returns what it found wrong."""
        if self.process.poll() is None:
            self.process.send_signal(signal.SIGTERM)
        try:
            self.process.wait(timeout)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
            self.problems.append("the serial peer didn't stop when told")
        self.reader.join(5)
        shutil.rmtree(self.directory, ignore_errors=True)
        if self.process.returncode not in (0, -signal.SIGTERM) and not self.problems:
            self.problems.append(f"the serial peer ended with {self.process.returncode}")
        return self.problems

