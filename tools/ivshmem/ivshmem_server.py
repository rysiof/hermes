"""An ivshmem server, for QEMU's `ivshmem-doorbell`: written from QEMU's docs/specs/ivshmem-spec.rst, as
QEMU's own contrib/ivshmem-server isn't installed here. See docs/DESIGN.md §7.65.

The protocol is one way, server to client, on a Unix socket. Every message is a little-endian signed 64-bit
number, some with a file descriptor by SCM_RIGHTS. On connecting, a client is sent:

1. the protocol's version, 0;
2. its own ID, 0 to 65535;
3. -1, with the shared memory's descriptor;
4. for each peer already there, the peer's ID once for each of its vectors, each with that vector's eventfd,
   which the client writes to to interrupt it;
5. its own ID once for each of its vectors, each with an eventfd it's interrupted by.

Afterwards, a peer arriving is its ID with each of its eventfds, and a peer leaving its ID with none. Each peer
has the same number of vectors, the server's. The shared memory is a file of the server's, so that a host-side
peer (`ivshmem_client.py`) or a test can map it too.
"""

import os
import selectors
import socket
import struct
import tempfile
import threading

PROTOCOL_VERSION = 0
MAX_PEER = 0xFFFF


def send(connection, value, fd=None):
    """One message: `value`, and `fd` with it if there is one."""
    data = struct.pack("<q", value)
    if fd is None:
        connection.sendall(data)
    else:
        connection.sendmsg([data], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, struct.pack("i", fd))])


class Peer:
    def __init__(self, ident, connection, vectors):
        self.ident = ident
        self.connection = connection
        self.eventfds = [os.eventfd(0, os.EFD_NONBLOCK | os.EFD_CLOEXEC) for _ in range(vectors)]

    def close(self):
        for fd in self.eventfds:
            os.close(fd)
        self.connection.close()


class Server:
    """Serves on `<directory>/socket` with `<directory>/shm` of `size` bytes, in a thread of its own."""

    def __init__(self, size, vectors, directory=None):
        # A Unix socket's path has to fit in 108 bytes, which Bazel's TEST_TMPDIR doesn't.
        self.directory = directory or tempfile.mkdtemp(prefix="ivshmem.", dir="/tmp")
        self.socket_path = os.path.join(self.directory, "socket")
        self.shm_path = os.path.join(self.directory, "shm")
        self.size = size
        self.vectors = vectors
        with open(self.shm_path, "wb") as shm:
            shm.truncate(size)
        self.shm_fd = os.open(self.shm_path, os.O_RDWR | os.O_CLOEXEC)
        self.listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.listener.bind(self.socket_path)
        self.listener.listen(8)
        self.peers = {}
        self.next_id = 0
        # Who came and went, in order, for the test to look at: ("connect" | "disconnect", id).
        self.events = []
        self.lock = threading.Lock()
        self.stop_read, self.stop_write = os.pipe()
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.thread.start()

    def _new_id(self):
        # As QEMU's server: the next number not in use, going round at 65536.
        for _ in range(MAX_PEER + 1):
            ident = self.next_id
            self.next_id = (self.next_id + 1) % (MAX_PEER + 1)
            if ident not in self.peers:
                return ident
        return None

    def _connect(self, connection):
        ident = self._new_id()
        if ident is None:
            connection.close()
            return None
        peer = Peer(ident, connection, self.vectors)
        try:
            send(connection, PROTOCOL_VERSION)
            send(connection, ident)
            send(connection, -1, self.shm_fd)
            for other in self.peers.values():
                for fd in other.eventfds:
                    send(connection, other.ident, fd)
            for other in self.peers.values():
                for fd in peer.eventfds:
                    send(other.connection, ident, fd)
            for fd in peer.eventfds:
                send(connection, ident, fd)
        except OSError:
            peer.close()
            return None
        self.peers[ident] = peer
        with self.lock:
            self.events.append(("connect", ident))
        return peer

    def _disconnect(self, peer):
        del self.peers[peer.ident]
        peer.close()
        for other in self.peers.values():
            try:
                send(other.connection, peer.ident)
            except OSError:
                pass
        with self.lock:
            self.events.append(("disconnect", peer.ident))

    def _serve(self):
        selector = selectors.DefaultSelector()
        selector.register(self.listener, selectors.EVENT_READ, None)
        selector.register(self.stop_read, selectors.EVENT_READ, "stop")
        while True:
            for key, _ in selector.select():
                if key.data == "stop":
                    for peer in list(self.peers.values()):
                        peer.close()
                    self.peers.clear()
                    return
                if key.data is None:
                    connection, _ = self.listener.accept()
                    peer = self._connect(connection)
                    if peer:
                        selector.register(connection, selectors.EVENT_READ, peer)
                    continue
                # A client says nothing; anything readable is it going away.
                peer = key.data
                try:
                    data = peer.connection.recv(64)
                except OSError:
                    data = b""
                if not data:
                    selector.unregister(peer.connection)
                    self._disconnect(peer)

    def connected(self):
        with self.lock:
            return [ident for kind, ident in self.events if kind == "connect"]

    def close(self):
        os.write(self.stop_write, b"x")
        self.thread.join(5)
        self.listener.close()
        os.close(self.shm_fd)
        for path in (self.socket_path, self.shm_path):
            try:
                os.unlink(path)
            except OSError:
                pass
        try:
            os.rmdir(self.directory)
        except OSError:
            pass
