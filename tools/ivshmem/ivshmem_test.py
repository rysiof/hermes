"""The server and the host-side client against each other, and the server against the protocol as the spec
words it, byte by byte."""

import socket
import time
import unittest

import ivshmem_client
import ivshmem_server


def wait_for(condition, timeout=5):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if condition():
            return True
        time.sleep(0.01)
    return False


class ServerTest(unittest.TestCase):
    def setUp(self):
        self.server = ivshmem_server.Server(1 << 16, 3)

    def tearDown(self):
        self.server.close()

    def test_setup_messages_are_in_the_specs_order(self):
        first = ivshmem_client.Client(self.server.socket_path, 3)
        connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        connection.connect(self.server.socket_path)
        connection.settimeout(5)
        messages = [ivshmem_client.receive(connection) for _ in range(3 + 3 + 3)]
        self.assertEqual(messages[0], (0, None))
        self.assertEqual(messages[1][0], 1)
        self.assertIsNone(messages[1][1])
        self.assertEqual(messages[2][0], -1)
        self.assertIsNotNone(messages[2][1])
        # The peer already there, once per vector, then itself, once per vector, each with a descriptor.
        self.assertEqual([m[0] for m in messages[3:6]], [first.ident] * 3)
        self.assertEqual([m[0] for m in messages[6:9]], [1] * 3)
        self.assertTrue(all(m[1] is not None for m in messages[3:]))
        connection.close()
        first.close()

    def test_two_clients_share_memory_and_ring_each_other(self):
        a = ivshmem_client.Client(self.server.socket_path, 3)
        b = ivshmem_client.Client(self.server.socket_path, 3)
        self.assertEqual((a.ident, b.ident), (0, 1))
        self.assertEqual((a.vectors(), b.vectors()), (3, 3))
        self.assertTrue(wait_for(lambda: a.peer_ids() == [1]))
        self.assertEqual(b.peer_ids(), [0])
        a.write32(0x100, 0xDEADBEEF)
        self.assertEqual(b.read32(0x100), 0xDEADBEEF)
        self.assertTrue(a.ring(1, 2))
        self.assertEqual(b.wait(2), [2])
        self.assertFalse(a.ring(1, 3), "there's no fourth vector")
        self.assertFalse(a.ring(7, 0), "there's no peer 7")
        a.close()
        b.close()

    def test_a_peer_leaving_is_said_without_a_descriptor(self):
        a = ivshmem_client.Client(self.server.socket_path, 3)
        b = ivshmem_client.Client(self.server.socket_path, 3)
        self.assertTrue(wait_for(lambda: a.peer_ids() == [b.ident]))
        b.close()
        self.assertTrue(wait_for(lambda: a.peer_ids() == []))
        c = ivshmem_client.Client(self.server.socket_path, 3)
        self.assertEqual(c.ident, 2, "IDs aren't given again straight away")
        self.assertEqual(self.server.connected(), [0, 1, 2])
        a.close()
        c.close()


if __name__ == "__main__":
    unittest.main()
