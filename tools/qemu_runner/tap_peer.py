"""A stranger on the Ethernet: a program on Linux's own network stack, at the far end of a tap device.

The run moves into a user and network namespace of its own, where it can make a tap device with no privileges,
and QEMU's network is that device: `-netdev tap,id=n0,ifname=tap0,script=no,downscript=no`. Linux has
192.0.2.1/24 on it, and the image is meant to take 192.0.2.2. A peer program, such as ptp4l run by a script, or
a Python client, runs on that interface alongside, and the run fails if it does. Nothing leaves the namespace,
so runs side by side can't see each other's frames, and nothing a peer does to it reaches the host.
"""

import os
import subprocess
import sys

INTERFACE = "tap0"
HOST_ADDRESS = "192.0.2.1"
GUEST_ADDRESS = "192.0.2.2"
INSIDE = "HERMES_TAP_NAMESPACE"


def inside():
    return os.environ.get(INSIDE) == "1"


def reexec():
    """Runs this same command again in a namespace of its own, and returns how it ended."""
    env = dict(os.environ, **{INSIDE: "1"})
    command = ["unshare", "--user", "--map-root-user", "--net", "--", sys.executable, *sys.argv]
    try:
        return subprocess.run(command, env=env, check=False).returncode
    except OSError as error:
        print(f"FAIL: can't make a namespace for the tap peer: {error}", file=sys.stderr)
        return 1


def make_interface():
    """The tap device, with the host's address on it. Returns what went wrong, if anything."""
    for command in (
        ["ip", "link", "set", "lo", "up"],
        ["ip", "tuntap", "add", INTERFACE, "mode", "tap"],
        ["ip", "addr", "add", f"{HOST_ADDRESS}/24", "dev", INTERFACE],
        ["ip", "link", "set", INTERFACE, "up"],
    ):
        done = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, check=False)
        if done.returncode != 0:
            return f"{' '.join(command)}: {done.stdout.strip()}"
    return None


class Peer:
    """The peer program, running for as long as the image does, and a little after."""

    def __init__(self, program, arguments, timeout):
        self.problems = []
        self.output = ""
        self.timeout = timeout
        self.process = None
        problem = make_interface()
        if problem:
            self.problems.append(f"tap peer: {problem}")
            return
        env = dict(os.environ, HERMES_TAP=INTERFACE, HERMES_TAP_HOST=HOST_ADDRESS, HERMES_TAP_GUEST=GUEST_ADDRESS)
        self.process = subprocess.Popen(
            [os.path.abspath(program), *arguments],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            env=env,
        )

    def finish(self):
        """Waits for the program, and says what it said."""
        if self.process is None:
            return self.problems
        try:
            self.output, _ = self.process.communicate(timeout=self.timeout)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.output, _ = self.process.communicate()
            self.problems.append("tap peer: didn't finish")
        for line in self.output.splitlines():
            print(f"tap_peer: {line}")
        if self.process.returncode not in (0, None) and not self.problems:
            last = self.output.strip().splitlines()[-1:] or ["no output"]
            self.problems.append(f"tap peer failed: {last[0]}")
        return self.problems
