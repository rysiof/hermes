"""The relay between a USB device's QEMU and the test's, with either of them first: see usbredir_peer.py."""

import contextlib
import os
import socket
import tempfile
import threading
import unittest

import usbredir_peer


class RelayTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="relay.", dir="/tmp")
        self.addCleanup(directory.cleanup)
        self.paths = {name: os.path.join(directory.name, name) for name in ("host", "device")}
        listeners = []
        for path in self.paths.values():
            listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.addCleanup(listener.close)
            listener.bind(path)
            listener.listen(1)
            listeners.append(listener)
        # Only the relay, with no machine behind it.
        self.peer = usbredir_peer.DevicePeer.__new__(usbredir_peer.DevicePeer)
        self.peer.moved = [0, 0]
        relay = threading.Thread(target=self.peer._relay, args=listeners, daemon=True)
        relay.start()
        self.addCleanup(relay.join, 10)

    def connect(self, name):
        end = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(end.close)
        end.settimeout(10)
        end.connect(self.paths[name])
        return end

    def receive(self, end, length):
        got = b""
        while len(got) < length:
            data = end.recv(length - len(got))
            self.assertTrue(data, f"closed after {got!r}")
            got += data
        return got

    def wait_until_moved(self, side, count):
        """The relay has read that much from a side: what it does with it, it does before it reads again."""
        pause = threading.Event()
        for _ in range(1000):
            if self.peer.moved[side] == count:
                return
            pause.wait(0.01)
        self.fail(f"the relay has read {self.peer.moved} bytes")

    def test_a_device_that_speaks_before_the_host_is_there_is_heard_from_its_first_byte(self):
        device = self.connect("device")
        device.sendall(b"hello")
        self.wait_until_moved(1, 5)
        host = self.connect("host")
        self.assertEqual(self.receive(host, 5), b"hello")
        device.sendall(b"info")
        self.assertEqual(self.receive(host, 4), b"info")
        host.sendall(b"reset")
        self.assertEqual(self.receive(device, 5), b"reset")

    def test_a_host_is_held_until_the_device_has_spoken(self):
        host = self.connect("host")
        host.sendall(b"hello")
        self.wait_until_moved(0, 5)
        device = self.connect("device")
        device.settimeout(0.3)
        with self.assertRaises(TimeoutError):
            device.recv(1)
        device.settimeout(10)
        device.sendall(b"HELLO")
        self.assertEqual(self.receive(device, 5), b"hello")
        self.assertEqual(self.receive(host, 5), b"HELLO")

    def test_a_device_is_read_while_it_takes_nothing(self):
        """As a PL011's QEMU, which takes nothing from its socket until what its guest writes has all gone."""
        count = 20_000
        host, device = self.connect("host"), self.connect("device")
        device.sendall(b"!")
        self.assertEqual(self.receive(host, 1), b"!")
        host.settimeout(0.3)
        sent = 0
        with contextlib.suppress(TimeoutError):
            # A byte at a time, as a UART writes, until there's no room between here and there.
            while sent < count:
                sent += host.send(b"h")
        host.settimeout(10)
        for _ in range(5_000):
            self.assertEqual(device.send(b"d"), 1)
        self.assertEqual(self.receive(host, 5_000), b"d" * 5_000)
        self.assertEqual(self.receive(device, sent), b"h" * sent)


if __name__ == "__main__":
    unittest.main()
