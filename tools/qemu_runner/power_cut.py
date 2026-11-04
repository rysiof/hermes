"""Losing power in the middle of writing, for real: the emulator is killed while the image writes to a
disk that outlives it, and started again on the same disk.

An image under test prints `HERMES-POWER-CUT-WINDOW` once it has checked what the last boot left and is
about to start writing, and `HERMES-POWER-CUT-DONE` if it gets through all of its writes. Each of the
first boots is killed at a moment after the window opens, chosen from a fixed seed so that a failure can
be replayed, with SIGKILL, which gives QEMU no chance to tidy anything up. What it had written to the
disk's file by then is all the next boot gets. The last boot is left alone, and is judged as any run is.

A cut only counts if it landed before the image said it was done: a run of cuts that all came too late
would prove nothing, so most of them have to land.
"""

import os
import random
import signal
import subprocess
import threading
import time

WINDOW_LINE = "HERMES-POWER-CUT-WINDOW"
DONE_LINE = "HERMES-POWER-CUT-DONE"
# What an earlier boot mustn't have printed, whatever happened to it after.
BAD_SIGNS = ("PANIC", "result=FAIL")


class Boot:
    """One boot that's to be cut short."""

    def __init__(self, cmd, delay, timeout, env=None):
        self.cmd = cmd
        self.delay = delay
        self.timeout = timeout
        self.env = env
        self.chunks = []
        self.window_at = None
        self.done_before_cut = False
        self.killed = False

    def run(self):
        process = subprocess.Popen(self.cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=self.env)
        opened = threading.Event()

        def pump():
            fd = process.stdout.fileno()
            partial = b""
            while raw := os.read(fd, 65536):
                self.chunks.append(raw)
                partial += raw
                *lines, partial = partial.split(b"\n")
                for line in lines:
                    text = line.decode("utf-8", "replace")
                    if WINDOW_LINE in text and self.window_at is None:
                        self.window_at = time.monotonic()
                        opened.set()
                    if DONE_LINE in text and not self.killed:
                        self.done_before_cut = True

        reader = threading.Thread(target=pump, daemon=True)
        reader.start()
        started = time.monotonic()
        while not opened.wait(0.02) and process.poll() is None and time.monotonic() - started < self.timeout:
            pass
        if opened.is_set():
            remaining = self.delay - (time.monotonic() - self.window_at)
            if remaining > 0:
                try:
                    process.wait(timeout=remaining)
                except subprocess.TimeoutExpired:
                    pass
        if process.poll() is None:
            self.killed = True
            process.send_signal(signal.SIGKILL)
        process.wait()
        reader.join(timeout=5)
        self.elapsed = time.monotonic() - started
        return self

    def output(self):
        return b"".join(self.chunks).decode("utf-8", "replace")

    def landed(self):
        """Whether the power went while the image was still writing."""
        return self.killed and self.window_at is not None and not self.done_before_cut


def delays(count, longest, seed):
    """When each cut comes, in seconds after the window opens: spread over all of it, the same every time."""
    chooser = random.Random(seed)
    return [chooser.uniform(0.0, longest) for _ in range(count)]


def run(cmd, count, longest, timeout, seed=1, env=None, echo=print):
    """Boots `count` times, cutting each short. Returns the problems found."""
    problems = []
    landed = 0
    for number, delay in enumerate(delays(count, longest, seed), 1):
        boot = Boot(cmd, delay, timeout, env).run()
        output = boot.output()
        echo(f"--- power cut {number} of {count}, {delay:.3f}s after the window: " + ("landed" if boot.landed() else "too late" if boot.done_before_cut else "no window"))
        echo(output)
        if boot.window_at is None:
            problems.append(f"boot {number} never opened its window for a power cut")
        for sign in BAD_SIGNS:
            if sign in output:
                problems.append(f"boot {number}, before its power cut, printed {sign!r}")
        landed += boot.landed()
    echo(f"power cuts: {landed} of {count} landed while writing")
    if count and landed * 2 < count:
        problems.append(f"only {landed} of {count} power cuts landed while the image was writing")
    return problems
