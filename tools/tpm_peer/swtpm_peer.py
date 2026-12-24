"""swtpm as the TPM behind QEMU's `-tpmdev emulator`, and afterwards the judge of what the image did to it.

Run by the QEMU runner as a serial peer (see tools/qemu_runner/serial_peer.py): `--socket PATH` is where
swtpm's control channel listens, for `-chardev socket,id=chrtpm,path={serial_peer}`. QEMU hands swtpm its
data channel over that. Each `--extend TEXT` is something the image is expected to have measured into
`--pcr`, in order: SHA-256 of the text, extended into the SHA-256 bank.

The image ends with TPM2_Shutdown(STATE), which has swtpm keep its PCRs in its state directory. When QEMU
has gone, and swtpm with it, a second swtpm is started on the same state, this time spoken to directly:
TPM2_Startup(STATE) brings the PCRs back, TPM2_PCR_Read reads the one, and it's held against the value
worked out here with hashlib. So the image's SHA-256, its marshalling of PCR_Extend and the order of what
it extended are all checked by something that shares none of its code.
"""

import argparse
import hashlib
import os
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time

ALG_SHA256 = 0x000B
CC_STARTUP = 0x144
CC_PCR_READ = 0x17E
SU_STATE = 1


def say(text):
    print(text, flush=True)


def wait_for(path, process, seconds=20):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if os.path.exists(path):
            return True
        if process.poll() is not None:
            return False
        time.sleep(0.02)
    return False


def swtpm(state, *channels):
    return subprocess.Popen(
        ["swtpm", "socket", "--tpm2", "--tpmstate", f"dir={state}", *channels, "--terminate"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )


def command(line, code, body=b""):
    line.sendall(struct.pack(">HII", 0x8001, 10 + len(body), code) + body)
    head = line.recv(10, socket.MSG_WAITALL)
    if len(head) != 10:
        raise OSError("swtpm closed the line")
    _tag, size, rc = struct.unpack(">HII", head)
    rest = line.recv(size - 10, socket.MSG_WAITALL) if size > 10 else b""
    return rc, rest


def pcr_after_restart(state, pcr):
    """What the PCR holds once a fresh swtpm has started from the state the image's Shutdown left."""
    path = os.path.join(state, "direct")
    process = swtpm(state, "--server", f"type=unixio,path={path}", "--flags", "not-need-init")
    try:
        if not wait_for(path, process):
            return None, "swtpm didn't start a second time"
        with socket.socket(socket.AF_UNIX) as line:
            line.settimeout(20)
            line.connect(path)
            rc, _ = command(line, CC_STARTUP, struct.pack(">H", SU_STATE))
            if rc != 0:
                return None, f"TPM2_Startup(STATE) failed with {rc:#x}: the image didn't end with Shutdown(STATE)"
            select = bytearray(3)
            select[pcr // 8] = 1 << (pcr % 8)
            rc, rest = command(line, CC_PCR_READ, struct.pack(">IHB", 1, ALG_SHA256, 3) + bytes(select))
            if rc != 0 or len(rest) != 4 + 10 + 4 + 2 + 32:
                return None, f"TPM2_PCR_Read answered {rc:#x} with {len(rest)} bytes"
            return rest[-32:], None
    except OSError as error:
        return None, f"speaking to swtpm: {error}"
    finally:
        try:
            process.wait(10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--socket", required=True)
    parser.add_argument("--pcr", type=int, default=10)
    parser.add_argument("--extend", action="append", default=[])
    parser.add_argument("--data", action="append", default=[])
    args = parser.parse_args()

    if not shutil.which("swtpm"):
        say("PROBLEM swtpm isn't installed")
        say("READY")
        signal.sigwait({signal.SIGTERM})
        return 0

    stopped = []
    signal.signal(signal.SIGTERM, lambda *_: stopped.append(True))
    # Its own directory, removed however this ends. In /tmp, as a Unix socket goes in it and its path has to be
    # short.
    with tempfile.TemporaryDirectory(prefix="swtpm.", dir="/tmp", ignore_cleanup_errors=True) as state:
        judge(args, state, stopped)
    return 0


def judge(args, state, stopped):
    first = swtpm(state, "--ctrl", f"type=unixio,path={args.socket}")
    if not wait_for(args.socket, first):
        say(f"PROBLEM swtpm didn't start: {first.stderr.read() if first.poll() is not None else 'no socket'}")
    say("READY")
    while not stopped:
        time.sleep(0.05)

    # QEMU's gone, and swtpm goes when its control channel closes.
    try:
        first.wait(15)
    except subprocess.TimeoutExpired:
        first.terminate()
        first.wait()
        say("PROBLEM swtpm outlived QEMU")
    errors = first.stderr.read().strip()
    if errors:
        say(f"swtpm said: {errors}")

    value, problem = pcr_after_restart(state, args.pcr)
    if problem:
        say(f"PROBLEM {problem}")
        return
    expected = bytes(32)
    for text in args.extend:
        expected = hashlib.sha256(expected + hashlib.sha256(text.encode()).digest()).digest()
    say(f"PCR {args.pcr} is {value.hex()}")
    if value != expected:
        say(f"PROBLEM PCR {args.pcr} is {value.hex()}, and extending {args.extend} from zeros gives {expected.hex()}")


if __name__ == "__main__":
    sys.exit(main())
