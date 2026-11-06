"""linuxptp's ptp4l, at the far end of the run's tap device, first as grandmaster and then as a slave.

    ptp_peer.py PTP4L udp|l2|gptp

First ptp4l is a grandmaster that can't be anything else, with priority1 100, which the image's clock, at
128 or 248, follows. Once the image has had long enough, that ptp4l goes, and another starts that's only
a slave, with `free_running` so that it measures the image's clock without moving its own, at every Sync. The image's
Announces stop being answered, it takes over as grandmaster, and this ptp4l says how far the image's
clock is from the host's, which the first ptp4l served. That's an independent measure of what the image did.

Software timestamps on both ends: Linux's on the tap device and the image's own. Exits non-zero if the
second ptp4l never follows the image, or finds it further off than THRESHOLD_NS.
"""

import os
import re
import statistics
import subprocess
import sys
import tempfile
import threading
import time

FOLLOW_SECONDS = 45
MEASURE_SAMPLES = 64
SETTLE = 8
MEASURE_SECONDS = 30
THRESHOLD_NS = 1_000_000
INTERFACE = os.environ.get("HERMES_TAP", "tap0")

OFFSET = re.compile(r"master offset\s+(-?\d+) s(\d) freq\s+([+-]?\d+) path delay\s+(-?\d+)")
SELECTED = re.compile(r"selected best master clock (\S+)")

COMMON = """[global]
uds_address {dir}/{name}
uds_ro_address {dir}/{name}-ro
time_stamping software
logAnnounceInterval 0
logSyncInterval -3
logMinDelayReqInterval -3
announceReceiptTimeout 3
"""

MODES = {
    "udp": "network_transport UDPv4\ndelay_mechanism E2E\n",
    "l2": "network_transport L2\ndelay_mechanism E2E\n",
    # linuxptp's gPTP.cfg, but for the threshold on the neighbour's delay: 800 ns is a cable's, and between
    # software timestamps on QEMU and on Linux it's tens of microseconds.
    "gptp": """gmCapable 1
priority2 248
syncReceiptTimeout 3
neighborPropDelayThresh 10000000
min_neighbor_prop_delay -20000000
assume_two_step 1
path_trace_enabled 1
follow_up_info 1
transportSpecific 0x1
ptp_dst_mac 01:80:C2:00:00:0E
network_transport L2
delay_mechanism P2P
""",
}


class Ptp4l:
    """One ptp4l, its output read as it comes."""

    def __init__(self, binary, directory, name, mode, extra):
        path = os.path.join(directory, name + ".cfg")
        with open(path, "w", encoding="utf-8") as f:
            f.write(COMMON.format(dir=directory, name=name) + MODES[mode] + extra)
        self.lines = []
        self.process = subprocess.Popen(
            [binary, "-f", path, "-i", INTERFACE, "-m", "-l", "6"],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        for line in self.process.stdout:
            self.lines.append(line.rstrip())

    def stop(self):
        self.process.terminate()
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
        self.reader.join(timeout=5)


def wait_for_carrier(seconds):
    """Until QEMU has the tap open, which is when the image's network is there. Not by /sys, which is the
    host's network namespace's."""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        shown = subprocess.run(["ip", "-o", "link", "show", INTERFACE], capture_output=True, text=True, check=False)
        if "LOWER_UP" in shown.stdout:
            return True
        time.sleep(0.1)
    return False


def main():
    binary, mode = sys.argv[1], sys.argv[2]
    directory = tempfile.mkdtemp(prefix="ptp", dir="/tmp")
    if not wait_for_carrier(120):
        print("QEMU never opened the tap device")
        return 1
    grandmaster = Ptp4l(binary, directory, "gm", mode, "priority1 100\nserverOnly 1\n")
    time.sleep(FOLLOW_SECONDS)
    grandmaster.stop()
    roles = [line for line in grandmaster.lines if "assuming the grand master role" in line or "to MASTER" in line]
    print(f"grandmaster: {roles[-1] if roles else 'never became master'}")
    if not roles:
        print("\n".join(grandmaster.lines[-20:]))
        return 1

    slave = Ptp4l(binary, directory, "slave", mode, "priority1 255\nclientOnly 1\nfree_running 1\nfreq_est_interval -3\nsummary_interval -3\n")
    # A window of MEASURE_SAMPLES, the first few dropped, and another while there's time if that one's
    # median is too far: a host loaded enough to hold QEMU up between a frame and its timestamp, for
    # most of a window, puts milliseconds into it that aren't the image's clock. A clock that's off
    # stays off, and one that drifts gets further off, in every window.
    deadline = time.monotonic() + MEASURE_SECONDS
    samples = []
    windows = []
    while time.monotonic() < deadline:
        time.sleep(0.2)
        samples = [OFFSET.search(line) for line in slave.lines]
        samples = [m for m in samples if m]
        starts = range(0, len(samples) - MEASURE_SAMPLES + 1, MEASURE_SAMPLES)
        windows = [samples[start + SETTLE : start + MEASURE_SAMPLES] for start in starts]
        if windows and abs(statistics.median(int(m[1]) for m in windows[-1])) <= THRESHOLD_NS:
            break
    slave.stop()
    selected = [m[1] for m in map(SELECTED.search, slave.lines) if m]
    print(f"slave: followed {selected[-1] if selected else 'nobody'}")
    if len(samples) < 16:
        print(f"only {len(samples)} offsets measured")
        print("\n".join(slave.lines[-20:]))
        return 1
    # The first few of each are from before the delay's been measured enough to settle. Fewer than a
    # window, as the image may have stopped serving, is one window of what there is.
    if not windows:
        windows = [samples[SETTLE:]]
    medians = []
    for window in windows:
        offsets = [int(m[1]) for m in window]
        delays = [int(m[4]) for m in window]
        median = statistics.median(offsets)
        worst = max(offsets, key=abs)
        medians.append(median)
        print(
            f"slave: {len(offsets)} offsets from the image's clock, median {median:+.0f} ns, worst {worst:+d} ns,"
            f" path delay median {statistics.median(delays):.0f} ns"
        )
    if abs(medians[-1]) > THRESHOLD_NS:
        print(f"the image's clock is more than {THRESHOLD_NS} ns from the host's")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
