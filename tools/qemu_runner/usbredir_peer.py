"""A second machine for a USB device: a Hermes image whose device controller's bus is usbredir's protocol on its
second serial port, in a QEMU of its own, beside the test's QEMU, whose `usb-redir` plugs the device into one of
its host controllers. See docs/DESIGN.md §7.64.

Both QEMUs connect to sockets here, the test's at `{usbredir}` in its arguments, as `-chardev
socket,id=redir,path={usbredir} -device usb-redir,chardev=redir,...`, and the device's as its second
`-serial unix:...`, and what one sends goes to the other as it is, with one exception: what the test's QEMU
sends is held until the device's has said something. `usb-redir` says hello as soon as it's connected, and a
PL011 that's sent a byte before its machine has finished starting loses it when the machine is reset, so the
device would never see the first byte of the hello. Once the device has said its own hello, its UART's ready.

The device's console is shown as `device: ...` lines; it fails the run by panicking, by a line with `FAIL`, by
ending before it's told to, or by not having printed each of the lines expected of it.
"""

import os
import selectors
import signal
import socket
import subprocess
import tempfile
import threading


class DevicePeer:
    def __init__(self, script, expected):
        # A Unix socket's path has to fit in 108 bytes, which Bazel's TEST_TMPDIR doesn't.
        self.directory = tempfile.mkdtemp(prefix="usbredir.", dir="/tmp")
        self.socket = os.path.join(self.directory, "host")
        self.expected = list(expected)
        self.lines = []
        self.problems = []
        self.moved = [0, 0]
        listeners = []
        for name in ("host", "device"):
            listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            listener.bind(os.path.join(self.directory, name))
            listener.listen(1)
            listeners.append(listener)
        self.relay = threading.Thread(target=self._relay, args=listeners, daemon=True)
        self.relay.start()
        self.process = subprocess.Popen(
            [os.path.abspath(script), "-serial", "unix:" + os.path.join(self.directory, "device")],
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

    def substitute(self, arguments):
        return [argument.replace("{usbredir}", self.socket) for argument in arguments]

    def _read(self):
        for line in self.process.stdout:
            line = line.rstrip("\n")
            self.lines.append(line)
            print(f"device: {line}", flush=True)

    def _relay(self, host_listener, device_listener):
        selector = selectors.DefaultSelector()
        selector.register(host_listener, selectors.EVENT_READ, "host listener")
        selector.register(device_listener, selectors.EVENT_READ, "device listener")
        ends = {}
        held = bytearray()
        device_spoke = False
        while True:
            for key, _ in selector.select():
                what = key.data
                if what.endswith("listener"):
                    connection, _ = key.fileobj.accept()
                    side = what.split()[0]
                    ends[side] = connection
                    selector.unregister(key.fileobj)
                    selector.register(connection, selectors.EVENT_READ, side)
                    continue
                data = key.fileobj.recv(65536)
                if not data:
                    # Either machine gone is the end of it.
                    for connection in ends.values():
                        connection.close()
                    return
                if what == "host":
                    self.moved[0] += len(data)
                    held += data
                else:
                    self.moved[1] += len(data)
                    device_spoke = True
                    if "host" in ends:
                        ends["host"].sendall(data)
                if device_spoke and held and "device" in ends:
                    ends["device"].sendall(bytes(held))
                    held.clear()

    def finish(self, timeout=10):
        """Stops the device's machine, and returns what was wrong with it."""
        ended = self.process.poll()
        if ended is not None:
            self.problems.append(f"the device's machine ended by itself, with {ended}")
        else:
            os.killpg(self.process.pid, signal.SIGTERM)
            try:
                self.process.wait(timeout)
            except subprocess.TimeoutExpired:
                os.killpg(self.process.pid, signal.SIGKILL)
                self.process.wait()
        self.reader.join(timeout)
        print(f"usbredir: {self.moved[0]} bytes from the host's QEMU, {self.moved[1]} from the device's", flush=True)
        for line in self.lines:
            if "panicked" in line or "FAIL" in line:
                self.problems.append(f"the device said: {line}")
        for wanted in self.expected:
            if not any(wanted in line for line in self.lines):
                self.problems.append(f"the device never said {wanted!r}")
        return self.problems
