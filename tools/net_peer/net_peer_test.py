"""The peer on its own, as a test that fails because of this would be hard to read through QEMU."""

import socket
import struct
import unittest
import zlib

import net_peer


class StreamBytes(unittest.TestCase):
    def test_first_bytes_are_as_the_rust_expects(self):
        # 1 goes to 270369, then 67634689, then 2647435461, by xorshift32's three steps.
        self.assertEqual(net_peer.stream_bytes(3, 1), bytes([270369 & 255, 67634689 & 255, 2647435461 & 255]))


class Usernet(unittest.TestCase):
    TEXT = """Hub -1 (n0):
  Protocol[State]    FD  Source Address  Port   Dest. Address  Port RecvQ SendQ
  TCP[HOST_FORWARD]   4       127.0.0.1 45545       10.0.2.15  8080     0     0
  UDP[HOST_FORWARD]   5       127.0.0.1 40000       10.0.2.15  9000     0     0
"""

    def test_it_finds_both(self):
        self.assertEqual(net_peer.parse_usernet(self.TEXT), {("tcp", 8080): 45545, ("udp", 9000): 40000})


class Dns(unittest.TestCase):
    def query(self, name, qtype=1):
        return struct.pack("!HHHHHH", 7, 0x100, 1, 0, 0, 0) + net_peer.dns_name_bytes(name) + struct.pack("!HH", qtype, 1)

    def test_a_name_it_knows(self):
        answer = net_peer.dns_answer(self.query("host.test"))
        self.assertEqual(answer[:2], b"\0\x07")
        self.assertEqual(struct.unpack("!H", answer[6:8])[0], 1)
        self.assertEqual(answer[-4:], bytes([192, 0, 2, 10]))

    def test_a_name_it_doesnt(self):
        answer = net_peer.dns_answer(self.query("nope.test"))
        self.assertEqual(answer[3] & 15, 3)


class Services(unittest.TestCase):
    def setUp(self):
        self.peer = net_peer.Peer()

    def tearDown(self):
        self.assertEqual(self.peer.problems, [])

    def test_source_and_sink_agree_with_each_other(self):
        with socket.create_connection(("127.0.0.1", self.peer.source.port)) as source:
            source.sendall(b"5000 9\n")
            got = bytearray()
            while chunk := source.recv(65536):
                got += chunk
        data = bytes(got[:5000])
        self.assertEqual(data, net_peer.stream_bytes(5000, 9))
        self.assertEqual(bytes(got[5000:]), f"crc={zlib.crc32(data):08x}\n".encode())
        with socket.create_connection(("127.0.0.1", self.peer.sink.port)) as sink:
            sink.sendall(b"5000 9\n" + data)
            answer = sink.recv(100)
        self.assertEqual(answer, f"crc={zlib.crc32(data):08x} n=5000\n".encode())

    def test_the_port_is_in_the_mac(self):
        mac = self.peer.mac().split(":")
        self.assertEqual(int(mac[4], 16) << 8 | int(mac[5], 16), self.peer.control.port)

    def test_control_says_where_things_are(self):
        with socket.create_connection(("127.0.0.1", self.peer.control.port)) as control:
            control.sendall(b"ports\n")
            line = net_peer.read_line(control)
        self.assertIn(f"echo={self.peer.echo.port} ", line)


if __name__ == "__main__":
    unittest.main()
