"""A second machine for a USB device: a Hermes image whose device controller's bus is usbredir's protocol on its
second serial port, in a QEMU of its own, beside the test's QEMU, whose `usb-redir` plugs the device into one of
its host controllers. See docs/DESIGN.md §7.64.

Both QEMUs connect to sockets here, the test's at `{usbredir}` in its arguments, as `-chardev
socket,id=redir,path={usbredir} -device usb-redir,chardev=redir,...`, and the device's as its second
`-serial unix:...`, and what one sends goes to the other as it is, once the other can take it. For the test's
QEMU that's when it has connected: on a busy host the device can be the first to speak, and its hello has to
reach `usb-redir`, which takes what follows by what the hello said. For the device it's when it has said
something. `usb-redir` says hello as soon as it's connected, and a PL011 that's sent a byte before its machine
has finished starting loses it when the machine is reset, so the device would never see the first byte of the
hello. Once the device has said its own hello, its UART's ready.

Nothing here waits for either to take what it's sent: each is always read, and what the other has no room for is kept.
A PL011's QEMU waits in the middle of a guest's write for its socket to have room, and takes nothing from it meanwhile,
so that a relay waiting for that QEMU to take something, and so not reading, would never see the end of it.

The device's console is shown as `device: ...` lines; it fails the run by panicking, by a line with `FAIL`, by
ending before it's told to, or by not having printed each of the lines expected of it.
"""

import os
import selectors
import socket
import tempfile
import threading

from peer_machine import PeerMachine


class DevicePeer:
    def __init__(self, script, expected):
        # A Unix socket's path has to fit in 108 bytes, which Bazel's TEST_TMPDIR doesn't.
        self.directory = tempfile.mkdtemp(prefix="usbredir.", dir="/tmp")
        self.socket = os.path.join(self.directory, "host")
        self.moved = [0, 0]
        listeners = []
        for name in ("host", "device"):
            listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            listener.bind(os.path.join(self.directory, name))
            listener.listen(1)
            listeners.append(listener)
        self.relay = threading.Thread(target=self._relay, args=listeners, daemon=True)
        self.relay.start()
        self.machine = PeerMachine(
            script, ["-serial", "unix:" + os.path.join(self.directory, "device")], expected, name="device"
        )

    def substitute(self, arguments):
        return [argument.replace("{usbredir}", self.socket) for argument in arguments]

    def _relay(self, host_listener, device_listener):
        selector = selectors.DefaultSelector()
        selector.register(host_listener, selectors.EVENT_READ, "host listener")
        selector.register(device_listener, selectors.EVENT_READ, "device listener")
        ends = {}
        # What each has said that the other hasn't been given yet.
        held = {"host": bytearray(), "device": bytearray()}
        device_spoke = False

        def give(to, waiting):
            """What's held for a side, as much as it has room for now; the rest once `selector` says there's more."""
            try:
                sent = ends[to].send(waiting)
            except BlockingIOError:
                sent = 0
            except ConnectionError:
                # It's gone, which reading from it says next.
                sent = len(waiting)
            del waiting[:sent]
            events = selectors.EVENT_READ | (selectors.EVENT_WRITE if waiting else 0)
            selector.modify(ends[to], events, to)

        while True:
            for key, events in selector.select():
                what = key.data
                if what.endswith("listener"):
                    connection, _ = key.fileobj.accept()
                    connection.setblocking(False)
                    side = what.split()[0]
                    ends[side] = connection
                    selector.unregister(key.fileobj)
                    selector.register(connection, selectors.EVENT_READ, side)
                elif events & selectors.EVENT_READ:
                    try:
                        data = key.fileobj.recv(65536)
                    except ConnectionError:
                        data = b""
                    if not data:
                        # Either machine gone is the end of it.
                        for connection in ends.values():
                            connection.close()
                        return
                    self.moved[0 if what == "host" else 1] += len(data)
                    held[what] += data
                    device_spoke = device_spoke or what == "device"
                if held["device"] and "host" in ends:
                    give("host", held["device"])
                if held["host"] and device_spoke:
                    give("device", held["host"])

    def finish(self, timeout=10):
        """Stops the device's machine, and returns what was wrong with it."""
        problems = self.machine.finish(timeout)
        print(f"usbredir: {self.moved[0]} bytes from the host's QEMU, {self.moved[1]} from the device's", flush=True)
        return problems
