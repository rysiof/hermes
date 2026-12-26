"""A stranger on the CAN bus: Linux's own CAN stack, through QEMU's can-host-socketcan.

The run moves into a user and network namespace of its own, where it can make a vcan interface with no
privileges, and QEMU's bus is joined to it there. A peer script, using Linux's sockets for raw CAN,
ISO-TP and J1939, runs alongside, and the run fails if it does. Nothing leaves the namespace, so runs
side by side can't see each other's frames.
"""

import atexit
import os
import signal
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


def start(command, **more):
    """Runs a peer in a process group of its own, so that what it starts can be ended with it: see `end`."""
    process = subprocess.Popen(
        command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, process_group=0, **more
    )
    # A terminal's interrupt only goes to the runner's own group.
    atexit.register(end, process)
    return process


def end(process):
    """Kills a peer that hasn't been waited for, and whatever it started and left."""
    if process.returncode is None:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass


def last_words(process, timeout):
    """What a peer says until it's over, and whether that was in time. It's over once nobody has its output open, and
    something it started can outlive it with that: a namespace's `sleep`, once for an hour."""
    try:
        return process.communicate(timeout=timeout)[0], True
    except subprocess.TimeoutExpired:
        end(process)
    try:
        return process.communicate(timeout=10)[0], False
    except subprocess.TimeoutExpired as still:
        return (still.output or b"").decode(errors="replace"), False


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
        self.process = start(python_command(script, INTERFACE))

    def finish(self):
        """Waits for the script, and says what it said."""
        if self.process is None:
            return self.problems
        self.output, in_time = last_words(self.process, self.timeout)
        if not in_time:
            self.problems.append("CAN peer: didn't finish")
        for line in self.output.splitlines():
            print(f"can_peer: {line}")
        if self.process.returncode not in (0, None) and not self.problems:
            last = self.output.strip().splitlines()[-1:] or ["no output"]
            self.problems.append(f"CAN peer failed: {last[0]}")
        return self.problems
