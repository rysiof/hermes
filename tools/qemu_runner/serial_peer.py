"""The far end of a serial line QEMU gives the image through a socket chardev, as a USB serial adapter's
other end would be: `-chardev socket,id=...,fd={serial_peer_fd}`.

It answers each line it's sent with `HOST: ` and the line in capitals, so that what comes back can only have
been read and written by something other than the image, and keeps everything it was sent, for the run's
verdict to look in. It doesn't speak first: a USB serial adapter forgets what came before it was reset."""

import socket
import threading

REPLY_PREFIX = b"HOST: "


class Peer:
    def __init__(self):
        self.ours, self.theirs = socket.socketpair()
        self.received = bytearray()
        self.lines = 0
        self.lock = threading.Lock()
        threading.Thread(target=self.run, daemon=True).start()

    def fd(self):
        """QEMU's end, for it to inherit."""
        return self.theirs.fileno()

    def run(self):
        partial = b""
        try:
            while chunk := self.ours.recv(65536):
                with self.lock:
                    self.received += chunk
                partial += chunk
                *lines, partial = partial.split(b"\n")
                for line in lines:
                    self.ours.sendall(REPLY_PREFIX + line.upper() + b"\n")
                    self.lines += 1
        except OSError:
            pass  # QEMU's gone, which is the end of the line.

    def problems(self, expected):
        """Each text in `expected`, with `\\n` for a newline, has to be in what the image sent."""
        with self.lock:
            received = bytes(self.received)
        found = []
        for text in expected:
            wanted = text.replace("\\n", "\n").encode()
            if wanted not in received:
                found.append(f"the serial peer never got {wanted!r}; it got {received[:200]!r}")
        return found
