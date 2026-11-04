"""What every serial peer script shares: its arguments, the Unix socket QEMU's `-serial unix:` connects to,
saying READY, and judging on SIGTERM. See `tools/qemu_runner/serial_peer.py` for the other side."""

import argparse
import os
import signal
import socket
import sys
import threading


class Line:
    """The serial line, once QEMU's connected: bytes written go to the guest's UART, and what it sends is
    given to `feed`."""

    def __init__(self, path):
        self.listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.listener.bind(path)
        self.listener.listen(1)
        self.connection = None
        self.write_lock = threading.Lock()
        self.feed = lambda data: None

    def write(self, data):
        with self.write_lock:
            if self.connection is not None:
                try:
                    self.connection.sendall(data)
                except OSError:
                    pass

    def serve(self, on_connect=None):
        def run():
            self.connection, _ = self.listener.accept()
            if on_connect:
                on_connect()
            while True:
                try:
                    data = self.connection.recv(4096)
                except OSError:
                    return
                if not data:
                    return
                self.feed(data)

        threading.Thread(target=run, daemon=True).start()


def arguments(extra=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--socket", required=True)
    parser.add_argument("--data", action="append", default=[])
    if extra:
        extra(parser)
    return parser.parse_args()


def say(text):
    print(text, flush=True)


def ready(**values):
    say("READY " + " ".join(f"{k}={v}" for k, v in values.items()))


def run_until_told(judge):
    """Waits for SIGTERM, then prints a PROBLEM line for each of what `judge()` returns, and ends."""
    done = threading.Event()
    signal.signal(signal.SIGTERM, lambda *_: done.set())
    while not done.wait(0.5):
        pass
    problems = judge()
    for problem in problems:
        say(f"PROBLEM {problem}")
    sys.stdout.flush()
    os._exit(1 if problems else 0)
