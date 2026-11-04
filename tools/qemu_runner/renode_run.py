"""Runs an image on Renode as if Renode were QEMU with `-serial stdio`: the console UART's bytes on stdout, stdin
to it, and an exit status by how the image ended, so that the rest of the runner judges a run on either the same way.

Renode has no `-serial stdio` and no exit status of its own: it keeps running once the image has finished. So this
starts it with its monitor on a pipe and its log to a file, puts the console UART on a pseudo-terminal that this reads
and writes raw, and only then starts the machine, so nothing the image prints comes before anyone's listening. The log
says when the image has ended:

- `semihosting`: Renode's `SemihostingHandler` logs the reason given to SYS_EXIT, which is what Hermes' Arm ports call.
  Only ADP_Stopped_ApplicationExit is success.
- `sifive_test`: Renode has no semihosting for RISC-V, so a board's platform has a finisher at QEMU's `sifive_test`
  address, a Python peripheral that logs what's written to it. 0x5555 is success, and 0x3333 with a code above it is
  that code, as on QEMU.

Then what's left on the terminal is read, and Renode is stopped. If this is killed, as the runner does at a timeout,
Renode goes with it.
"""

import argparse
import ctypes
import os
import re
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import tty

# What Renode logs when an image ends, for each way an image can end.
SEMIHOSTING_EXIT_RE = re.compile(r"Program exited with reason (\w+)\((0x[0-9a-fA-F]+)\)(?:.*?exit code:? *(-?\d+))?")
FINISHER_RE = re.compile(r"hermes-finisher: (0x[0-9a-fA-F]+)")
# A command in the script that failed, after which nothing will run.
ERROR_RE = re.compile(r"There was an error executing command|Error E\d+:|\[ERROR\]")

ADP_STOPPED_APPLICATION_EXIT = 0x20026
FINISHER_PASS = 0x5555
FINISHER_FAIL = 0x3333


def exit_status(kind, line):
    """The status QEMU would have ended with, from a line of Renode's log, or None if it doesn't say."""
    if kind == "semihosting":
        if m := SEMIHOSTING_EXIT_RE.search(line):
            reason = int(m[2], 16)
            code = int(m[3]) if m[3] else 0
            return 0 if reason == ADP_STOPPED_APPLICATION_EXIT and code == 0 else 1
    elif kind == "sifive_test":
        if m := FINISHER_RE.search(line):
            value = int(m[1], 16)
            if value & 0xFFFF == FINISHER_PASS:
                return 0
            if value & 0xFFFF == FINISHER_FAIL:
                return value >> 16
    return None


def script(platform, image, console, pty, listening, commands):
    """The monitor's commands that set the machine up, and start it once the file `listening` is there."""
    lines = [
        'mach create "hermes"',
        f"machine LoadPlatformDescription @{platform}",
        f"sysbus LoadELF @{image}",
        # Idle time passes at once, as with QEMU's -icount sleep=off, so that an hour asleep takes no time.
        "emulation SetGlobalAdvanceImmediately true",
        *commands,
        f'emulation CreateUartPtyTerminal "console" "{pty}" true',
        f"connector Connect {console} console",
        # Started once the terminal has someone on it, which that someone says by making this file.
        f'python "import time, System; [time.sleep(0.01) for _ in iter(lambda: System.IO.File.Exists(r\'{listening}\'), True)]"',
        "start",
    ]
    return "\n".join(lines) + "\n"


def _die_with_parent():
    # PR_SET_PDEATHSIG: Renode is killed when this process is, however that happens.
    ctypes.CDLL("libc.so.6", use_errno=True).prctl(1, signal.SIGKILL)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--renode", required=True, help="Renode's launcher, in its portable package.")
    parser.add_argument("--platform", required=True, help="The board's platform description, a .repl file.")
    parser.add_argument("--console", required=True, help="The console UART's name in the platform, as sysbus.usart2.")
    parser.add_argument("--image", required=True)
    parser.add_argument("--exit-kind", required=True, choices=["semihosting", "sifive_test"])
    parser.add_argument("--command", action="append", default=[], help="A monitor command, after loading.")
    parser.add_argument("--log", help="Where Renode's log goes. By default, the test's outputs, or a temporary file.")
    args = parser.parse_args()

    work = tempfile.mkdtemp(prefix="hermes-renode-", dir=os.environ.get("TEST_TMPDIR"))
    pty_path = os.path.join(work, "console")
    listening = os.path.join(work, "listening")
    resc = os.path.join(work, "run.resc")
    with open(resc, "w", encoding="utf-8") as f:
        f.write(script(os.path.abspath(args.platform), os.path.abspath(args.image), args.console, pty_path, listening, args.command))
    log_path = args.log or os.path.join(os.environ.get("TEST_UNDECLARED_OUTPUTS_DIR", work), "renode.log")

    env = dict(os.environ)
    # Its .NET needs no ICU this way, and its settings stay out of the home directory, which a test may not have.
    env["DOTNET_SYSTEM_GLOBALIZATION_INVARIANT"] = "1"
    env["HOME"] = work
    renode = subprocess.Popen(
        [
            os.path.abspath(args.renode),
            "--disable-gui",
            "--plain",
            "--port",
            "-1",
            "--config",
            os.path.join(work, "renode.config"),
            resc,
        ],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        env=env,
        cwd=work,
        preexec_fn=_die_with_parent,
    )

    ended = threading.Event()
    status = [None]
    setup_failed = threading.Event()

    def watch_log():
        with open(log_path, "wb") as log:
            for raw in renode.stdout:
                log.write(raw)
                log.flush()
                line = raw.decode("utf-8", "replace")
                if status[0] is None and (code := exit_status(args.exit_kind, line)) is not None:
                    status[0] = code
                    ended.set()
                elif not ended.is_set() and ERROR_RE.search(line):
                    sys.stderr.write("renode: " + line)
                    setup_failed.set()
        ended.set()

    threading.Thread(target=watch_log, daemon=True).start()

    deadline = time.monotonic() + 60
    while not os.path.exists(pty_path):
        if renode.poll() is not None or setup_failed.is_set() or time.monotonic() > deadline:
            sys.stderr.write(f"renode: the console never appeared; Renode's log is {log_path}\n")
            renode.kill()
            return 2
        time.sleep(0.05)
    fd = os.open(pty_path, os.O_RDWR | os.O_NOCTTY)
    tty.setraw(fd)

    def feed_input():
        try:
            while data := os.read(sys.stdin.fileno(), 4096):
                os.write(fd, data)
        except OSError:
            pass

    threading.Thread(target=feed_input, daemon=True).start()

    with open(listening, "w", encoding="utf-8"):
        pass

    out = sys.stdout.buffer
    quiet_since = None
    while True:
        ready, _, _ = select.select([fd], [], [], 0.05)
        if ready:
            try:
                data = os.read(fd, 65536)
            except OSError:
                data = b""
            if data:
                out.write(data)
                out.flush()
                quiet_since = None
                continue
        if ended.is_set():
            # What the image wrote before it ended may still be on its way through the terminal.
            if quiet_since is None:
                quiet_since = time.monotonic()
            elif time.monotonic() - quiet_since > 0.2:
                break
    renode.kill()
    renode.wait()
    if status[0] is None:
        sys.stderr.write(f"renode: ended without the image ending; Renode's log is {log_path}\n")
        return 2
    if "TEST_TMPDIR" not in os.environ and not log_path.startswith(work):
        shutil.rmtree(work, ignore_errors=True)
    return status[0]


if __name__ == "__main__":
    sys.exit(main())
