"""What the peers of tests/net's `*_stranger` tests share: someone else's program or library on the run's tap device,
192.0.2.1 and 2001:db8::1, and the image's word on how it went. See docs/DESIGN.md §7.82.

The image says things to UDP port 7000 there, `<number> <words>`, again until it's answered `<number> <answer>`; one
that's been answered already gets the same answer. `hello` is the first, as the stranger's ready before there's
anyone to answer it, and `done` is the last, and then the peer checks what the stranger
itself makes of it all, and exits non-zero, saying why, if anything isn't so.
"""

import os
import socket
import subprocess
import sys
import threading
import time

TAP = os.environ.get("HERMES_TAP", "tap0")
HOST4 = os.environ.get("HERMES_TAP_HOST", "192.0.2.1")
HOST6 = "2001:db8::1"
CONTROL_PORT = 7000


class Failed(Exception):
    pass


def check(condition, what):
    if not condition:
        raise Failed(what)
    print(f"ok: {what}", flush=True)


def add_ipv6():
    subprocess.run(["ip", "-6", "addr", "add", f"{HOST6}/64", "dev", TAP, "nodad"], check=True)


class Program:
    """One of the host's own programs, and what it logs."""

    def __init__(self, name, command):
        self.name = name
        self.lines = []
        self.process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            self.lines.append(line.rstrip())
            print(f"{self.name}: {line.rstrip()}", flush=True)

    def logged(self, *words):
        return [line for line in self.lines if all(word in line for word in words)]

    def stop(self):
        self.process.terminate()
        self.process.wait(5)


def converse(answer=lambda words: "ok", timeout=240):
    """Answers the image until it's done."""
    control = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    control.bind((HOST4, CONTROL_PORT))
    answered = {}
    deadline = time.monotonic() + timeout
    while True:
        control.settimeout(max(deadline - time.monotonic(), 0.001))
        try:
            message, sender = control.recvfrom(2048)
        except TimeoutError:
            raise Failed("the image never said it was done") from None
        number, _, text = message.decode().partition(" ")
        if number not in answered:
            print(f"image: {text}", flush=True)
            answered[number] = "ok" if text in ("hello", "done") else answer(text.split())
        control.sendto(f"{number} {answered[number]}".encode(), sender)
        if text == "done":
            # It may not have heard that, and it says it again a second later if so.
            control.settimeout(3)
            try:
                while True:
                    message, sender = control.recvfrom(2048)
                    control.sendto(f"{message.decode().partition(' ')[0]} ok".encode(), sender)
            except TimeoutError:
                return


def run(peer):
    """Runs `peer`, and exits with what it came to."""
    try:
        peer()
    except (Failed, OSError, subprocess.SubprocessError) as error:
        print(f"FAIL: {error}", flush=True)
        sys.exit(1)
    sys.exit(0)
