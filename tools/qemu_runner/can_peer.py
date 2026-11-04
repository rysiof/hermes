"""A stranger on the CAN bus: Linux's own CAN stack, through QEMU's can-host-socketcan.

The run moves into a user and network namespace of its own, where it can make a vcan interface with no
privileges, and QEMU's bus is joined to it there. A peer script, using Linux's sockets for raw CAN,
ISO-TP and J1939, runs alongside, and the run fails if it does. Nothing leaves the namespace, so runs
side by side can't see each other's frames.
"""

import os
import subprocess
import sys

INTERFACE = "vcan0"
INSIDE = "HERMES_CAN_NAMESPACE"


def inside():
    return os.environ.get(INSIDE) == "1"


def reexec():
    """Runs this same command again in a namespace of its own, and returns how it ended."""
    env = dict(os.environ, **{INSIDE: "1"})
    command = ["unshare", "--user", "--map-root-user", "--net", "--", sys.executable, *sys.argv]
    try:
        return subprocess.run(command, env=env, check=False).returncode
    except OSError as error:
        print(f"FAIL: can't make a namespace for the CAN peer: {error}", file=sys.stderr)
        return 1


# Runs a peer script as `python -I script args...` would, but with the runner's own imports to hand, so
# that a script can use what the runner has from PyPI, such as python-canopen. -I keeps out the rest: the
# user's site-packages, PYTHON* variables, and the script's directory.
_PRELUDE = """
import runpy, sys
sys.path[:0] = {paths!r}
sys.argv = sys.argv[1:]
runpy.run_path(sys.argv[0], run_name="__main__")
"""


def python_command(script, *args):
    """The command that runs a peer script with these arguments."""
    paths = [path for path in sys.path if path and os.path.isdir(path)]
    return [sys.executable, "-I", "-c", _PRELUDE.format(paths=paths), os.path.abspath(script), *args]


def make_interface():
    """A virtual CAN interface that takes CAN FD frames too. Returns what went wrong, if anything."""
    for command in (
        ["ip", "link", "add", INTERFACE, "type", "vcan"],
        ["ip", "link", "set", INTERFACE, "mtu", "72"],
        ["ip", "link", "set", INTERFACE, "up"],
    ):
        done = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, check=False)
        if done.returncode != 0:
            return f"{' '.join(command)}: {done.stdout.strip()}"
    return None


class Peer:
    """The peer script, running for as long as the image does."""

    def __init__(self, script, timeout):
        self.problems = []
        self.output = ""
        self.timeout = timeout
        self.process = None
        problem = make_interface()
        if problem:
            self.problems.append(f"CAN peer: {problem}")
            return
        self.process = subprocess.Popen(
            python_command(script, INTERFACE),
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )

    def finish(self):
        """Waits for the script, and says what it said."""
        if self.process is None:
            return self.problems
        try:
            self.output, _ = self.process.communicate(timeout=self.timeout)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.output, _ = self.process.communicate()
            self.problems.append("CAN peer: didn't finish")
        for line in self.output.splitlines():
            print(f"can_peer: {line}")
        if self.process.returncode not in (0, None) and not self.problems:
            last = self.output.strip().splitlines()[-1:] or ["no output"]
            self.problems.append(f"CAN peer failed: {last[0]}")
        return self.problems
