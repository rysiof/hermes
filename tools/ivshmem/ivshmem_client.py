"""A peer on an ivshmem server from the host, as QEMU's `ivshmem-doorbell` is one from a machine: it maps the
shared memory, rings other peers by writing to their eventfds, and is rung by its own. Written from QEMU's
docs/specs/ivshmem-spec.rst, as `ivshmem_server.py` is. See docs/DESIGN.md §7.65.
"""

import array
import mmap
import os
import select
import socket
import struct
import threading
import time


def receive(connection):
    """The next message: its number, and the descriptor that came with it or None. None at the end."""
    fds = array.array("i")
    data, ancillary, _, _ = connection.recvmsg(8, socket.CMSG_SPACE(4 * fds.itemsize))
    if len(data) == 0:
        return None
    while len(data) < 8:
        more = connection.recv(8 - len(data))
        if not more:
            return None
        data += more
    fd = None
    for level, kind, payload in ancillary:
        if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
            fds.frombytes(payload[: len(payload) - (len(payload) % fds.itemsize)])
            fd = fds[0]
            for extra in fds[1:]:
                os.close(extra)
    return struct.unpack("<q", data)[0], fd


class Client:
    def __init__(self, socket_path, vectors=1, timeout=10):
        """Connects, and waits for `vectors` of its own, which is what the protocol has no way to say."""
        self.connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.connection.connect(socket_path)
        self.connection.settimeout(timeout)
        version, _ = receive(self.connection)
        if version != 0:
            raise ValueError(f"the server speaks version {version}")
        self.ident, _ = receive(self.connection)
        minus_one, shm_fd = receive(self.connection)
        if minus_one != -1 or shm_fd is None:
            raise ValueError("the server sent no shared memory")
        size = os.fstat(shm_fd).st_size
        self.memory = mmap.mmap(shm_fd, size, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE)
        os.close(shm_fd)
        self.lock = threading.Lock()
        # Each peer's eventfds, by vector, and this client's own, once the server's sent them.
        self.peers = {}
        self.own = []
        self.connection.settimeout(None)
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()
        deadline = time.monotonic() + timeout
        while self.vectors() < vectors and time.monotonic() < deadline:
            time.sleep(0.01)

    def _read(self):
        while True:
            try:
                message = receive(self.connection)
            except OSError:
                return
            if message is None:
                return
            ident, fd = message
            with self.lock:
                if fd is None:
                    for old in self.peers.pop(ident, []):
                        os.close(old)
                elif ident == self.ident:
                    self.own.append(fd)
                else:
                    self.peers.setdefault(ident, []).append(fd)

    def vectors(self):
        with self.lock:
            return len(self.own)

    def peer_ids(self):
        with self.lock:
            return sorted(self.peers)

    def ring(self, peer, vector):
        """Interrupts `peer` on `vector`, as a machine's doorbell register does. False if it isn't there."""
        with self.lock:
            fds = self.peers.get(peer, [])
            if vector >= len(fds):
                return False
            os.eventfd_write(fds[vector], 1)
            return True

    def wait(self, timeout):
        """Waits for any of this client's vectors to be rung: the vectors that were, perhaps none."""
        with self.lock:
            own = list(self.own)
        if not own:
            time.sleep(timeout)
            return []
        ready, _, _ = select.select(own, [], [], timeout)
        rung = []
        for fd in ready:
            try:
                os.eventfd_read(fd)
            except BlockingIOError:
                continue
            rung.append(own.index(fd))
        return rung

    def read32(self, offset):
        return struct.unpack_from("<I", self.memory, offset)[0]

    def write32(self, offset, value):
        struct.pack_into("<I", self.memory, offset, value & 0xFFFFFFFF)

    def close(self):
        # A thread blocked reading the socket holds it open until it's shut down.
        try:
            self.connection.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.connection.close()
        self.reader.join(5)
        self.memory.close()
