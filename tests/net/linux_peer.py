"""The other end of tests/net/linux_can.rs: Linux's own CAN stack, on the vcan interface QEMU's bus is joined to.

It waits for the image's hello frame, which says whether it's CAN FD, then:
  1. ISO-TP by Linux's CAN_ISOTP sockets: messages echoed back reversed, through and past 4095 bytes.
  2. UDS as a tester, over the same: what the image's server answers, response pending included.
  3. J1939 by Linux's CAN_J1939 sockets: 1000 bytes by RTS/CTS to the image, and its BAM and RTS/CTS back.
Exits non-zero, saying why, on anything that isn't as it should be.
"""

import socket
import struct
import sys
import threading
import time

INTERFACE = sys.argv[1] if len(sys.argv) > 1 else "vcan0"
HELLO_ID = 0x7FF
TESTER_ID = 0x7E0
ECU_ID = 0x7E8
SECRET = bytes([0xDE, 0xAD, 0xBE, 0xEF])

SOL_CAN_ISOTP = socket.SOL_CAN_BASE + socket.CAN_ISOTP
CAN_ISOTP_OPTS = 1
CAN_ISOTP_LL_OPTS = 5
CANFD_MTU = 72
CAN_MTU = 16
CANFD_BRS = 0x01


SEEN = []
# Set once the image has claimed its J1939 address, 0x30.
CLAIMED = threading.Event()


def sniff():
    """Every frame on the interface, as candump would show it, for saying what happened when something fails."""
    raw = socket.socket(socket.AF_CAN, socket.SOCK_RAW, socket.CAN_RAW)
    raw.setsockopt(socket.SOL_CAN_RAW, socket.CAN_RAW_FD_FRAMES, 1)
    raw.bind((INTERFACE,))
    while True:
        frame = raw.recv(CANFD_MTU)
        can_id, length = struct.unpack("=IB", frame[:5])
        ident = f"{can_id & 0x1FFFFFFF:08x}" if can_id & socket.CAN_EFF_FLAG else f"{can_id & 0x7FF:03x}"
        SEEN.append(f"{ident} [{length}] {frame[8:8 + length].hex(' ')}")
        if can_id & socket.CAN_EFF_FLAG and can_id & 0x1FFFFFFF == 0x18EEFF30:
            CLAIMED.set()
        del SEEN[:-40]


def fail(message):
    print(f"FAIL: {message}", flush=True)
    for line in SEEN[-40:]:
        print(f"  {line}", flush=True)
    sys.exit(1)


def say(message):
    print(message, flush=True)


def wait_for_hello():
    """The image's first frame, by a raw socket that takes CAN FD frames too."""
    raw = socket.socket(socket.AF_CAN, socket.SOCK_RAW, socket.CAN_RAW)
    raw.setsockopt(socket.SOL_CAN_RAW, socket.CAN_RAW_FD_FRAMES, 1)
    raw.bind((INTERFACE,))
    raw.settimeout(30)
    try:
        while True:
            frame = raw.recv(CANFD_MTU)
            can_id, length = struct.unpack("=IB", frame[:5])
            if can_id == HELLO_ID:
                return len(frame) == CANFD_MTU
    except socket.timeout:
        fail("no hello frame from the image")


def isotp_socket(fd):
    sock = socket.socket(socket.AF_CAN, socket.SOCK_DGRAM, socket.CAN_ISOTP)
    if fd:
        # struct can_isotp_ll_options: mtu, tx_dl, tx_flags.
        sock.setsockopt(SOL_CAN_ISOTP, CAN_ISOTP_LL_OPTS, struct.pack("=BBB", CANFD_MTU, 64, CANFD_BRS))
    sock.bind((INTERFACE, ECU_ID, TESTER_ID))
    sock.settimeout(10)
    return sock


def echoes(sock):
    # The first, again and again until the image is listening.
    first = b"hello"
    for _ in range(60):
        sock.send(first)
        sock.settimeout(0.5)
        try:
            if sock.recv(9000) == first[::-1]:
                break
        except socket.timeout:
            continue
    else:
        fail("the image never echoed")
    # Anything left of those.
    try:
        while True:
            sock.recv(9000)
    except socket.timeout:
        pass
    sock.settimeout(10)
    for size in (7, 62, 300, 4095, 5000, 8000):
        message = bytes((at * 7 + (at >> 8)) & 0xFF for at in range(size))
        sock.send(message)
        try:
            back = sock.recv(9000)
        except socket.timeout:
            fail(f"no echo of {size} bytes")
        if back != message[::-1]:
            fail(f"the echo of {size} bytes came back as {len(back)} bytes, not reversed")
        say(f"isotp: {size} bytes there and back")
    sock.send(b"end")


def request(sock, payload, expect_negative=None):
    """A UDS request, and its answer, through any response pending."""
    sock.send(payload)
    pending = 0
    while True:
        try:
            answer = sock.recv(9000)
        except socket.timeout:
            fail(f"no answer to {payload.hex()}")
        if len(answer) == 3 and answer[0] == 0x7F and answer[2] == 0x78:
            pending += 1
            continue
        if expect_negative is not None:
            if answer != bytes([0x7F, payload[0], expect_negative]):
                fail(f"{payload.hex()} got {answer.hex()}, not the negative response {expect_negative:#x}")
            return answer, pending
        if answer[0] != payload[0] + 0x40:
            fail(f"{payload.hex()} got {answer.hex()}")
        return answer, pending


def diagnose(sock):
    answer, _ = request(sock, bytes([0x22, 0xF1, 0x90]))
    if answer[3:] != b"WVWZZZ1JZXW000001":
        fail(f"VIN {answer[3:]!r}")
    say("uds: VIN read")
    request(sock, bytes([0x27, 0x01]), expect_negative=0x7F)
    answer, _ = request(sock, bytes([0x10, 0x03]))
    if answer[:2] != bytes([0x50, 0x03]):
        fail(f"session {answer.hex()}")
    answer, _ = request(sock, bytes([0x27, 0x01]))
    seed = answer[2:]
    request(sock, bytes([0x27, 0x02, 1, 2, 3, 4]), expect_negative=0x35)
    answer, _ = request(sock, bytes([0x27, 0x01]))
    seed = answer[2:]
    key = bytes(seed[at] ^ SECRET[at] ^ 1 for at in range(4))
    request(sock, bytes([0x27, 0x02]) + key)
    say("uds: unlocked by seed and key")
    request(sock, bytes([0x2E, 0xF1, 0x8C]) + b"FROM LINUX")
    answer, _ = request(sock, bytes([0x22, 0xF1, 0x8C]))
    if answer[3:] != b"FROM LINUX":
        fail(f"written and read back {answer[3:]!r}")
    answer, pending = request(sock, bytes([0x31, 0x01, 0x02, 0x02]))
    if pending == 0:
        fail("the routine never said it was pending")
    say(f"uds: a routine, after {pending} response pending")
    request(sock, bytes([0x99]), expect_negative=0x11)
    request(sock, bytes([0x11, 0x01]))
    say("uds: reset")


def j1939():
    # The image's claim of 0x30, which may have gone by already, and then time for it to stand.
    if not CLAIMED.wait(20):
        fail("the image never claimed 0x30")
    time.sleep(0.5)
    sock = socket.socket(socket.AF_CAN, socket.SOCK_DGRAM, socket.CAN_J1939)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    sock.bind((INTERFACE, socket.J1939_NO_NAME, socket.J1939_NO_PGN, 0x20))
    sock.settimeout(20)
    message = bytes((at * 3 + 1) & 0xFF for at in range(1000))
    sock.sendto(message, (INTERFACE, socket.J1939_NO_NAME, 0xEF00, 0x30))
    say("j1939: 1000 bytes sent to 0x30 by RTS/CTS")
    got = {}
    while len(got) < 2:
        try:
            data, address = sock.recvfrom(2000)
        except socket.timeout:
            fail(f"only {sorted(got)} came back")
        _, _, pgn, source = address
        if source == 0x30:
            got[pgn] = data
    if got.get(0xFECA) != bytes(at & 0xFF for at in range(100)):
        fail("the broadcast didn't come whole")
    if got.get(0xEF00) != message[::-1][:500]:
        fail("what came to 0x20 didn't come whole")
    say("j1939: a BAM of 100 bytes and 500 by RTS/CTS back")
    # That's all, which the image waits to hear.
    sock.sendto(b"\x00\x01", (INTERFACE, socket.J1939_NO_NAME, 0xEF00, 0x30))


def main():
    threading.Thread(target=sniff, daemon=True).start()
    fd = wait_for_hello()
    say(f"hello: {'CAN FD' if fd else 'classic CAN'}")
    try:
        sock = isotp_socket(fd)
        echoes(sock)
        diagnose(sock)
        j1939()
    except OSError as error:
        fail(f"{error}")
    say("done")


main()
