"""chronyd, the host's, as the NTP server of tests/net:sntp_stranger, unprivileged in the run's namespace: on port 123
one that serves this machine's clock, and on port 1123 one that has nothing to go by and says it isn't synchronized.
Neither touches the clock (`-x`). What time the image says it was is held to this machine's before and after it asked.
See stranger.py.
"""

import os
import tempfile
import time

import stranger
from stranger import Failed, Program, check

# chronyd makes up the bits of a timestamp below its clock's precision, which it finds to be a microsecond or better.
PRECISION = 1e-3


def chronyd(directory, name, *lines):
    path = os.path.join(directory, f"{name}.conf")
    with open(path, "w", encoding="ascii") as f:
        f.write("\n".join([*lines, "allow", "cmdport 0", f"pidfile {directory}/{name}.pid", "user root", ""]))
    return Program(f"chronyd {name}", ["chronyd", "-x", "-d", "-f", path])


class Clock:
    def __init__(self):
        self.asked = None
        self.told = 0

    def answer(self, words):
        now = time.time()
        if words[0] == "asking":
            self.asked = now
        elif words[0] == "time" and self.asked is not None:
            said = int(words[1]) + int(words[2]) / 2**32
            check(self.asked - PRECISION <= said <= now + PRECISION, f"{said:.6f}, between {self.asked:.6f} and {now:.6f}")
            self.told += 1
            self.asked = None
        else:
            raise Failed(f"not expected: {words}")
        return "ok"


def main():
    stranger.add_ipv6()
    with tempfile.TemporaryDirectory(prefix="chrony.") as directory:
        programs = [
            chronyd(directory, "serving", "port 123", "local stratum 10"),
            chronyd(directory, "lost", "port 1123"),
        ]
        clock = Clock()
        try:
            stranger.converse(clock.answer)
            check(clock.told == 2, "the image had the time over IPv4 and over IPv6")
        finally:
            for program in programs:
                program.stop()


if __name__ == "__main__":
    stranger.run(main)
