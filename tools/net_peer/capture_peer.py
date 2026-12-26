"""tcpdump against the image's capture: run on a tap device by tools/qemu_runner/tap_peer.py, for
tests/net:capture.

    capture_peer.py

The image captures its interface's frames to UDP port 4242 here. Linux pings it and has it echo UDP while
its own packet socket watches the tap device; then the image stops, and what it captured is written as a pcap
file, which tcpdump has to read as those pings both ways and those datagrams both ways. (Not always ARP: the
first ARP can be the capture's own, which isn't captured, as it's asked for to send the capture.) Each captured ping
and echo has to be byte for byte one Linux saw go by.

The image says `hello` to port 7000 until it hears from it, stops capturing on `done`, and says `bye` until it
hears `heard`.
"""

import os
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

TAP = os.environ.get("HERMES_TAP", "tap0")
HOST = os.environ.get("HERMES_TAP_HOST", "192.0.2.1")
GUEST = os.environ.get("HERMES_TAP_GUEST", "192.0.2.2")
ETH_P_ALL = 0x0003


class Failed(Exception):
    pass


def check(condition, what):
    if not condition:
        raise Failed(what)
    print(f"ok: {what}", flush=True)


def ip_frame(frame):
    """An IPv4 frame without whatever padding came after its packet, or None."""
    if len(frame) < 34 or frame[12:14] != b"\x08\x00":
        return None
    return frame[: 14 + struct.unpack("!H", frame[16:18])[0]]


def is_test_traffic(frame):
    """An echo request or reply, or a datagram to or from the echo port."""
    header = 14 + (frame[14] & 0xF) * 4
    protocol = frame[23]
    if protocol == 1:
        return frame[header] in (0, 8)
    if protocol == 17:
        return 7 in struct.unpack("!HH", frame[header : header + 4])
    return False


def write_pcap(path, frames):
    with open(path, "wb") as out:
        out.write(struct.pack("<IHHiIII", 0xA1B2C3D4, 2, 4, 0, 0, 65535, 1))
        for index, frame in enumerate(frames):
            out.write(struct.pack("<IIII", index, 0, len(frame), len(frame)))
            out.write(frame)


def main():
    stop = threading.Event()
    try:
        collector = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        collector.bind((HOST, 4242))
        collector.settimeout(0.2)
        captured = []

        def collect():
            while not stop.is_set():
                try:
                    captured.append(collector.recv(2048))
                except TimeoutError:
                    pass

        watcher = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(ETH_P_ALL))
        watcher.bind((TAP, ETH_P_ALL))
        watcher.settimeout(0.2)
        seen = []

        def watch():
            while not stop.is_set():
                try:
                    seen.append(watcher.recv(2048))
                except TimeoutError:
                    pass

        threads = [threading.Thread(target=collect), threading.Thread(target=watch)]
        for thread in threads:
            thread.start()
        control = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        control.bind((HOST, 7000))
        control.settimeout(180)
        check(control.recvfrom(64)[0] == b"hello", "the image is there, capturing")
        control.sendto(b"go", (GUEST, 7001))
        done = subprocess.run(["ping", "-c", "3", "-i", "0.3", "-W", "2", GUEST], capture_output=True, text=True)
        check(done.returncode == 0, "Linux pings it")
        echo = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        echo.settimeout(2)
        for index in range(3):
            echo.sendto(f"datagram {index}".encode(), (GUEST, 7))
            check(echo.recv(64) == f"datagram {index}".encode(), f"and has it echo datagram {index}")
        control.settimeout(10)
        control.sendto(b"done", (GUEST, 7001))
        while control.recvfrom(64)[0] != b"bye":
            pass
        # The image waits for this, or QEMU could end with its last word still to be sent.
        control.sendto(b"heard", (GUEST, 7001))
        time.sleep(0.5)
        stop.set()
        for thread in threads:
            thread.join()

        with tempfile.TemporaryDirectory() as directory:
            path = os.path.join(directory, "capture.pcap")
            write_pcap(path, captured)
            # As root, which it is in the namespace, tcpdump would become a user the namespace hasn't got.
            read = subprocess.run(["tcpdump", "-Z", "root", "-nn", "-r", path], capture_output=True, text=True)
        print(read.stdout, flush=True)
        check(read.returncode == 0, f"tcpdump reads the {len(captured)} frames captured: {read.stderr.strip()}")
        lines = read.stdout.splitlines()

        def count(*words):
            return sum(all(word in line for word in words) for line in lines)

        check(count(f"{HOST} > {GUEST}", "ICMP echo request") == 3, "as Linux's three echo requests")
        check(count(f"{GUEST} > {HOST}", "ICMP echo reply") == 3, "and the image's three replies")
        check(count(f"> {GUEST}.7:", "UDP") == 3 and count(f"{GUEST}.7 >", "UDP") == 3, "and the datagrams both ways")
        check(count(".4242") == 0, "and none of the capture's own")
        linux_saw = {ip_frame(frame) for frame in seen} - {None}
        # The pings and the echoes: the control port's hellos can come before Linux's packet socket is open.
        ours = [frame for frame in (ip_frame(f) for f in captured) if frame and is_test_traffic(frame)]
        missing = [frame.hex() for frame in ours if frame not in linux_saw]
        check(len(ours) == 12 and not missing, f"each of the {len(ours)} pings and echoes captured is one Linux saw: {missing[:2]}")
    except (Failed, OSError) as error:
        print(f"FAIL: {error!r}", flush=True)
        return 1
    finally:
        # Or a run that fails waits for the threads until it's killed.
        stop.set()
    return 0


if __name__ == "__main__":
    sys.exit(main())
