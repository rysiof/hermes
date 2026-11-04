"""A peer on the far end of QEMU's `-netdev socket,connect=`, played by a Python script of the test's own.

The runner listens on a port of the loopback interface, which QEMU's arguments name as `{frame_port}`, and
hands the listening socket to the script, as `--fd N`. QEMU connects to it, and from then on each Ethernet
frame either way is a 32-bit big-endian length and that many bytes. The script ends when QEMU goes away,
and the run fails if it says so by its exit status: its last line says why.
"""

import os
import socket
import subprocess
import sys

import can_peer

BIND = "127.0.0.1"


class FramePeer:
    """The script, running for as long as the image does."""

    def __init__(self, script, timeout):
        self.problems = []
        self.timeout = timeout
        self.listener = socket.create_server((BIND, 0))
        self.port = self.listener.getsockname()[1]
        fd = self.listener.fileno()
        os.set_inheritable(fd, True)
        self.process = subprocess.Popen(
            can_peer.python_command(script, "--fd", str(fd)),
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            pass_fds=(fd,),
        )
        # The script has its own copy now.
        self.listener.close()

    def finish(self):
        """Waits for the script, and says what it said."""
        try:
            output, _ = self.process.communicate(timeout=self.timeout)
        except subprocess.TimeoutExpired:
            self.process.kill()
            output, _ = self.process.communicate()
            self.problems.append("frame peer: didn't finish")
        for line in output.splitlines():
            print(f"frame_peer: {line}")
        if self.process.returncode not in (0, None) and not self.problems:
            last = output.strip().splitlines()[-1:] or ["no output"]
            self.problems.append(f"frame peer failed: {last[0]}")
        sys.stdout.flush()
        return self.problems
