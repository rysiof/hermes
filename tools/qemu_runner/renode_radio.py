"""Runs several machines on one Renode, their radios on one IEEE 802.15.4 medium, as renode_run.py runs one:
node 0's console on stdout, an exit status by how node 0 ended, and the rest as renode_run.py has it. See
docs/DESIGN.md §7.50.

- Each node is a machine of its own, `nodeN`, made from the same platform with its own image, and with the
  nRF52840's FICR DEVICEID set to N + 1, so that each has an extended address of its own, as chips do.
- The other nodes' consoles are read too, and their lines go to stdout as `nodeN: ...`, between node 0's.
- A SLIP radio of Renode's own, `CreateSlipRadio`, on the same medium and channel, hears every frame that
  goes on the air and writes it to a pcap file, link type 195 (IEEE 802.15.4 with its FCS), for a check on
  the host to decode.
- It sends only what `--inject` gives it, frames made elsewhere, each when node 0 prints a line with a text
  in it. Renode's SLIP radio passes on what's written to it as it is, its END byte and all, without undoing
  SLIP's escapes, so a frame given here mustn't have 0xC0 in it.

This is the least that runs two nodes: a multi-machine mode for the runner in general, with BLE's medium
too, is another branch's.
"""

import argparse
import os
import re
import select
import struct
import subprocess
import sys
import tempfile
import threading
import time
import tty

import renode_run

# Renode's nRF52840 has its RADIO here; the medium connects machines' radios by their channels.
RADIO = "sysbus.radio"
FICR_DEVICEID = 0x10000060
SLIP_END, SLIP_ESC, SLIP_ESC_END, SLIP_ESC_ESC = 0xC0, 0xDB, 0xDC, 0xDD
LINKTYPE_IEEE802_15_4_WITHFCS = 195


def ble_channel(channel):
    """The channel Renode's NRF52840_Radio says it's on, which the medium matches radios by: Renode takes its
    FREQUENCY for a BLE channel, so an 802.15.4 channel that's on BLE's 2 MHz grid has a number, and the rest
    are all -1."""
    mhz = 2405 + 5 * (channel - 11)
    if mhz == 2402:
        return 37
    if mhz == 2426:
        return 38
    if mhz == 2480:
        return 39
    if mhz % 2 or not 2404 <= mhz <= 2478:
        return -1
    index = (mhz - 2404) // 2
    return index if mhz < 2426 else index - 1


def script(platform, images, console, ptys, sniffer, channel, listening, commands):
    lines = [
        'emulation CreateIEEE802_15_4Medium "air"',
        # A frame from one machine reaches another at the next sync of their time, which a quantum of 100 µs
        # keeps well inside an acknowledgement's wait.
        'emulation SetGlobalQuantum "0.0001"',
        "emulation SetGlobalAdvanceImmediately true",
    ]
    for index, (image, pty) in enumerate(zip(images, ptys)):
        lines += [
            f'mach create "node{index}"',
            f"machine LoadPlatformDescription @{platform}",
            f"sysbus LoadELF @{image}",
            f'sysbus Tag <{FICR_DEVICEID:#x}, {FICR_DEVICEID + 3:#x}> "DEVICEID[0]" {index + 1:#x}',
            f'sysbus Tag <{FICR_DEVICEID + 4:#x}, {FICR_DEVICEID + 7:#x}> "DEVICEID[1]" 0x0',
            f"connector Connect {RADIO} air",
            *commands,
            f'emulation CreateUartPtyTerminal "console{index}" "{pty}" true',
            f"connector Connect {console} console{index}",
        ]
    lines += [
        f'emulation CreateSlipRadio "sniffer" "{sniffer}"',
        "connector Connect sniffer air",
        f"sniffer Channel {ble_channel(channel)}",
        f'python "import time, System; [time.sleep(0.01) for _ in iter(lambda: System.IO.File.Exists(r\'{listening}\'), True)]"',
        "start",
    ]
    return "\n".join(lines) + "\n"


class Pcap:
    """Frames heard, as a pcap file of 802.15.4 PSDUs with their FCS."""

    def __init__(self, path):
        self.file = open(path, "wb")
        self.file.write(struct.pack("<IHHiIII", 0xA1B2C3D4, 2, 4, 0, 0, 65535, LINKTYPE_IEEE802_15_4_WITHFCS))
        self.count = 0

    def write(self, psdu):
        now = time.time()
        self.file.write(struct.pack("<IIII", int(now), int(now % 1 * 1e6), len(psdu), len(psdu)) + psdu)
        self.file.flush()
        self.count += 1


def unslip(raw):
    """A frame from Renode's SLIP radio: escaped, then four bytes of a CRC of its own, which a pty doesn't
    need and isn't checked. On the medium, Renode's nRF52840 RADIO puts the one byte of address it would
    have in BLE's mode and the PHR in front of the PSDU, and pads it to MAXLEN: what's taken off here."""
    if len(raw) < 4:
        return None
    out = bytearray()
    escaped = False
    for byte in raw[:-4]:
        if escaped:
            out.append({SLIP_ESC_END: SLIP_END, SLIP_ESC_ESC: SLIP_ESC}.get(byte, byte))
            escaped = False
        elif byte == SLIP_ESC:
            escaped = True
        else:
            out.append(byte)
    if len(out) < 2 or out[1] > len(out) - 2:
        return None
    return bytes(out[2 : 2 + out[1]])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--renode", required=True)
    parser.add_argument("--platform", required=True)
    parser.add_argument("--console", required=True)
    parser.add_argument("--image", required=True, help="Node 0's image, whose end is the run's.")
    parser.add_argument("--peer-image", action="append", default=[], help="Another node's, nodes 1 on.")
    parser.add_argument("--exit-kind", required=True, choices=["semihosting"])
    parser.add_argument("--channel", type=int, default=26, help="The 802.15.4 channel the sniffer listens on.")
    parser.add_argument("--capture", help="Where the pcap of what was on the air goes.")
    parser.add_argument(
        "--inject",
        action="append",
        default=[],
        help="TEXT=PSDU,PSDU...: when node 0 prints a line with TEXT in it, these PSDUs, in hex, go on the air.",
    )
    parser.add_argument("--command", action="append", default=[])
    parser.add_argument("--log")
    args = parser.parse_args()

    images = [args.image] + args.peer_image
    work = tempfile.mkdtemp(prefix="hermes-radio-", dir=os.environ.get("TEST_TMPDIR"))
    ptys = [os.path.join(work, f"console{i}") for i in range(len(images))]
    sniffer = os.path.join(work, "sniffer")
    listening = os.path.join(work, "listening")
    outputs = os.environ.get("TEST_UNDECLARED_OUTPUTS_DIR", work)
    capture = args.capture or os.path.join(outputs, "air.pcap")
    resc = os.path.join(work, "run.resc")
    with open(resc, "w", encoding="utf-8") as f:
        f.write(
            script(
                os.path.abspath(args.platform),
                [os.path.abspath(i) for i in images],
                args.console,
                ptys,
                sniffer,
                args.channel,
                listening,
                args.command,
            )
        )
    log_path = args.log or os.path.join(outputs, "renode.log")
    env = dict(os.environ, DOTNET_SYSTEM_GLOBALIZATION_INVARIANT="1", HOME=work)
    renode = subprocess.Popen(
        [os.path.abspath(args.renode), "--disable-gui", "--plain", "--port", "-1", "--config", os.path.join(work, "renode.config"), resc],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        env=env,
        cwd=work,
        preexec_fn=renode_run._die_with_parent,
    )
    ended = threading.Event()
    status = [None]
    setup_failed = threading.Event()
    # With more than one machine, Renode puts the machine's name in front of what its peripherals log.
    mine = re.compile(r"\bnode0[/:]")

    def watch_log():
        with open(log_path, "wb") as log:
            for raw in renode.stdout:
                log.write(raw)
                log.flush()
                line = raw.decode("utf-8", "replace")
                if status[0] is None and mine.search(line) and (code := renode_run.exit_status(args.exit_kind, line)) is not None:
                    status[0] = code
                    ended.set()
                elif not ended.is_set() and renode_run.ERROR_RE.search(line):
                    sys.stderr.write("renode: " + line)
                    setup_failed.set()
        ended.set()

    threading.Thread(target=watch_log, daemon=True).start()

    deadline = time.monotonic() + 90
    while not all(os.path.exists(p) for p in ptys + [sniffer]):
        if renode.poll() is not None or setup_failed.is_set() or time.monotonic() > deadline:
            sys.stderr.write(f"renode: the consoles never appeared; Renode's log is {log_path}\n")
            renode.kill()
            return 2
        time.sleep(0.05)
    fds = []
    for p in ptys + [sniffer]:
        fd = os.open(p, os.O_RDWR | os.O_NOCTTY)
        tty.setraw(fd)
        fds.append(fd)
    consoles, slip = fds[:-1], fds[-1]

    def feed_input():
        try:
            while data := os.read(sys.stdin.fileno(), 4096):
                os.write(consoles[0], data)
        except OSError:
            pass

    threading.Thread(target=feed_input, daemon=True).start()
    with open(listening, "w", encoding="utf-8"):
        pass

    pcap = Pcap(capture)
    out = sys.stdout.buffer
    partial = [b""] * len(consoles)
    raw_frame = bytearray()

    injections = []
    for spec in args.inject:
        text, _, frames = spec.partition("=")
        injections.append((text.encode(), [bytes.fromhex(f) for f in frames.split(",") if f]))

    def inject(line):
        for text, frames in list(injections):
            if text in line:
                injections.remove((text, frames))
                for psdu in frames:
                    # As the RADIO puts it on the medium: an address byte, the PHR, the PSDU.
                    raw = bytes([0, len(psdu)]) + psdu
                    if SLIP_END in raw:
                        sys.stderr.write(f"renode: can't inject {psdu.hex()}: Renode's SLIP radio would cut it at 0xC0\n")
                        continue
                    os.write(slip, raw + bytes([SLIP_END]))
                sys.stderr.write(f"renode: injected {len(frames)} frames on {text.decode()!r}\n")

    def take(index, data):
        partial[index] += data
        *lines, partial[index] = partial[index].split(b"\n")
        for line in lines:
            if index == 0:
                inject(line)
            out.write((f"node{index}: ".encode() if index else b"") + line + b"\n")
        out.flush()

    quiet_since = None
    while True:
        ready, _, _ = select.select(fds, [], [], 0.05)
        for fd in ready:
            try:
                data = os.read(fd, 65536)
            except OSError:
                data = b""
            if fd == slip:
                for byte in data:
                    if byte == SLIP_END:
                        if psdu := unslip(bytes(raw_frame)):
                            pcap.write(psdu)
                        raw_frame.clear()
                    else:
                        raw_frame.append(byte)
            elif data:
                take(consoles.index(fd), data)
                quiet_since = None
        if ended.is_set() and not ready:
            if quiet_since is None:
                quiet_since = time.monotonic()
            elif time.monotonic() - quiet_since > 0.2:
                break
    for index, rest in enumerate(partial):
        if rest:
            take(index, b"\n")
    renode.kill()
    renode.wait()
    sys.stderr.write(f"renode: {pcap.count} frames heard on the air, in {capture}\n")
    if status[0] is None:
        sys.stderr.write(f"renode: ended without node 0 ending; Renode's log is {log_path}\n")
        return 2
    return status[0]


if __name__ == "__main__":
    sys.exit(main())
