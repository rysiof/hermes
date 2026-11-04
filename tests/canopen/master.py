"""The master on the far end of tests/canopen/peer.rs: python-canopen 2.4.1, on Linux's own CAN stack, given the
node's own EDS, kernel/kcore/src/can/canopen/node.eds. None of this repository's CANopen code is in it.

In order: SDO, expedited, segmented and block, both ways, and the aborts CiA 301 has for what's refused; reading
the PDOs' configuration and changing one, by python-canopen's own sequence; NMT, and heartbeats; SYNC, with TPDOs
on it; RPDOs and what the node makes of them; EMCY for an RPDO that's too short, and for a heartbeat it watches
that stops; storing and restoring the dictionary across resets. Then it writes "finished" to the node's label.
Exits non-zero, saying why, on anything that isn't as it should be.
"""

import sys
import threading
import time

import canopen
from canopen.nmt import NmtError
from canopen.sdo.exceptions import SdoAbortedError

INTERFACE = sys.argv[1] if len(sys.argv) > 1 else "vcan0"
EDS = "kernel/kcore/src/can/canopen/node.eds"
NODE_ID = 5
SEEN = []


def say(message):
    print(message, flush=True)


def fail(message):
    say(f"FAIL: {message}")
    for line in SEEN[-30:]:
        say(f"  {line}")
    sys.exit(1)


def expect(what, got, wanted):
    if got != wanted:
        fail(f"{what}: {got!r}, not {wanted!r}")


def expect_abort(what, code, action):
    try:
        action()
    except SdoAbortedError as error:
        if error.code != code:
            fail(f"{what}: abort 0x{error.code:08x}, not 0x{code:08x}")
        return
    fail(f"{what}: no abort, where 0x{code:08x} was due")


def wait_emcy(node, code, since, timeout=5):
    """An EMCY with this code among those since the log was this long, as it may come before anyone waits."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        for error in node.emcy.log[since:]:
            if error.code == code:
                return error
        time.sleep(0.02)
    return None


def sniff(message):
    SEEN.append(f"{message.arbitration_id:03x} [{message.dlc}] {bytes(message.data).hex(' ')}")
    del SEEN[:-60]


def boot(network, node):
    """Waits for the node's boot-up message, asking for one by resetting its communication now and then, as it
    may have sent its first before this was listening."""
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        try:
            node.nmt.wait_for_bootup(2)
            return
        except NmtError:
            network.send_message(0, [0x82, NODE_ID])
    fail("no boot-up message")


def sdo(node):
    expect("vendor", node.sdo[0x1018][1].raw, 0x48524D53)
    expect("device type", node.sdo[0x1000].raw, 0x000F0191)
    # 15 bytes, so segmented.
    expect("device name", node.sdo[0x1008].raw, "Hermes I/O node")
    node.sdo["Label"].raw = "set by python-canopen"
    expect("label", node.sdo["Label"].raw, "set by python-canopen")
    node.sdo["Parameter"].raw = 1000
    expect("parameter", node.sdo["Parameter"].raw, 1000)

    expect_abort("a read-only value written", 0x06010002, lambda: node.sdo.download(0x1000, 0, b"\1\0\0\0"))
    expect_abort("an object that isn't there", 0x06020000, lambda: node.sdo.upload(0x5555, 0))
    expect_abort("a subindex that isn't there", 0x06090011, lambda: node.sdo.upload(0x1018, 9))
    expect_abort("past the high limit", 0x06090031, lambda: node.sdo.download(0x2001, 0, (1001).to_bytes(2, "little")))
    expect_abort("too short", 0x06070013, lambda: node.sdo.download(0x2001, 0, b"\1"))
    expect_abort("too long", 0x06070012, lambda: node.sdo.download(0x2002, 0, b"x" * 33))
    expect_abort("storing without the signature", 0x08000020, lambda: node.sdo.download(0x1010, 1, b"nope"))
    say("sdo: expedited, segmented, and its aborts")

    blob = bytes((x * 7 + 3) & 0xFF for x in range(1000))
    with node.sdo.open(0x2003, 0, "wb", size=len(blob), block_transfer=True, request_crc_support=True) as stream:
        stream.write(blob)
    with node.sdo.open(0x2003, 0, "rb", block_transfer=True, request_crc_support=True) as stream:
        back = stream.read()
    expect("1000 bytes by block, there and back", back, blob)
    expect("and segmented", node.sdo.upload(0x2003, 0), blob)
    say("sdo: block download and upload, with CRCs")


def pdos(network, node):
    node.tpdo.read()
    node.rpdo.read()
    expect("TPDO 2's COB-ID", node.tpdo[2].cob_id, 0x280 + NODE_ID)
    expect("TPDO 2's type", node.tpdo[2].trans_type, 1)
    expect("TPDO 2's map", [(var.index, var.subindex) for var in node.tpdo[2].map], [(0x2000, 0), (0x2200, 0)])
    expect("TPDO 3 enabled", node.tpdo[3].enabled, False)

    # TPDO 3: the setpoint and offset, by event every 50 ms, set up as python-canopen does it.
    node.tpdo[3].clear()
    node.tpdo[3].add_variable(0x2100)
    node.tpdo[3].add_variable(0x2101)
    node.tpdo[3].trans_type = 255
    node.tpdo[3].event_timer = 50
    node.tpdo[3].enabled = True
    node.tpdo[3].save()
    expect("TPDO 3's map, read back", node.sdo[0x1A02][0].raw, 2)
    expect("TPDO 3's first", node.sdo[0x1A02][1].raw, 0x21000010)

    # The rules python-canopen's own sequence keeps to, broken.
    expect_abort("a map changed in use", 0x08000022, lambda: node.sdo.download(0x1A02, 1, (0x20000020).to_bytes(4, "little")))
    expect_abort("a COB-ID changed in use", 0x06090030, lambda: node.sdo.download(0x1802, 1, (0x3A0).to_bytes(4, "little")))
    node.sdo.download(0x1802, 1, (0x80000385).to_bytes(4, "little"))
    expect_abort("an entry with sub-index 0 set", 0x08000022, lambda: node.sdo.download(0x1A02, 1, (0x20000020).to_bytes(4, "little")))
    node.sdo.download(0x1A02, 0, b"\0")
    expect_abort("a value that can't be mapped", 0x06040041, lambda: node.sdo.download(0x1A02, 1, (0x20010010).to_bytes(4, "little")))
    node.sdo.download(0x1A02, 1, (0x20000020).to_bytes(4, "little"))
    node.sdo.download(0x1A02, 2, (0x22000020).to_bytes(4, "little"))
    node.sdo.download(0x1A02, 3, (0x60000108).to_bytes(4, "little"))
    expect_abort("more than 8 bytes", 0x06040042, lambda: node.sdo.download(0x1A02, 0, b"\3"))
    node.tpdo[3].save()
    say("pdo: configuration read, TPDO 3 mapped by python-canopen, and the mapping rules")


def heartbeat_and_nmt(node):
    node.sdo[0x1017].raw = 100
    expect("heartbeat", node.nmt.wait_for_heartbeat(5), "PRE-OPERATIONAL")
    node.nmt.state = "OPERATIONAL"
    time.sleep(0.3)
    expect("state", node.nmt.wait_for_heartbeat(5), "OPERATIONAL")
    node.nmt.state = "STOPPED"
    time.sleep(0.3)
    expect("state", node.nmt.wait_for_heartbeat(5), "STOPPED")
    try:
        node.sdo.upload(0x1000, 0)
        fail("a stopped node answered SDO")
    except canopen.SdoCommunicationError:
        pass
    node.nmt.state = "OPERATIONAL"
    time.sleep(0.3)
    expect("state", node.nmt.wait_for_heartbeat(5), "OPERATIONAL")
    say("nmt: pre-operational, operational, stopped and back, by its heartbeat")


def process_data(network, node):
    network.sync.start(0.02)
    try:
        counts = []
        for _ in range(5):
            node.tpdo[2].wait_for_reception(5)
            counts.append(node.tpdo[2][0].raw)
        # Python may miss one in between, but never sees it go back.
        if any(b <= a for a, b in zip(counts, counts[1:])):
            fail(f"TPDO 2's cycle counter went {counts}, not up with each SYNC")

        node.rpdo[2][0].raw = 1000
        node.rpdo[2][1].raw = -1
        node.rpdo[2].transmit()
        deadline = time.monotonic() + 5
        while node.tpdo[2][1].raw != 999:
            node.tpdo[2].wait_for_reception(1)
            if time.monotonic() > deadline:
                fail(f"the node's sum is {node.tpdo[2][1].raw}, not 999")
        node.tpdo[3].wait_for_reception(5)
        node.tpdo[3].wait_for_reception(5)
        expect("TPDO 3, every 50 ms", (node.tpdo[3][0].raw, node.tpdo[3][1].raw), (1000, -1))

        node.rpdo[1][0].raw = 0xA5
        node.rpdo[1].transmit()
        deadline = time.monotonic() + 5
        while node.tpdo[1][0].raw != 0xA5:
            node.tpdo[1].wait_for_reception(1)
            if time.monotonic() > deadline:
                fail("the inputs never followed the outputs")
    finally:
        network.sync.stop()
    say("pdo: TPDOs on SYNC and by event timer, and RPDOs the node acts on")


def emergencies(network, node):
    # RPDO 2 is 6 bytes: 2 is too short, and refused with an EMCY.
    since = len(node.emcy.log)
    network.send_message(0x300 + NODE_ID, b"\1\2")
    error = wait_emcy(node, 0x8210, since)
    if error is None:
        fail("no EMCY for an RPDO that's too short")
    expect("its error register", error.register & 0x11, 0x11)
    expect("0x1001", node.sdo[0x1001].raw & 0x11, 0x11)
    expect("0x1003's newest", node.sdo[0x1003][1].raw, 0x8210)
    node.sdo[0x1003][0].raw = 0
    expect("0x1003 emptied", node.sdo[0x1003][1].raw, 0)
    since = len(node.emcy.log)
    network.send_message(0x300 + NODE_ID, (1000).to_bytes(2, "little") + (-1).to_bytes(4, "little", signed=True))
    if wait_emcy(node, 0x0000, since) is None:
        fail("no EMCY saying the error's gone, when a whole RPDO came")

    # Watching node 0x10's heartbeat, which this sends for a while and then doesn't.
    node.sdo[0x1016][1].raw = 0x10 << 16 | 300
    expect_abort("the same node twice", 0x06040043, lambda: node.sdo.download(0x1016, 2, (0x10 << 16 | 500).to_bytes(4, "little")))
    since = len(node.emcy.log)
    for _ in range(5):
        network.send_message(0x710, b"\x05")
        time.sleep(0.1)
    if wait_emcy(node, 0x8130, since) is None:
        fail("no EMCY when a heartbeat it watches stopped")
    since = len(node.emcy.log)
    network.send_message(0x710, b"\x05")
    if wait_emcy(node, 0x0000, since) is None:
        fail("no EMCY saying the error's gone, when the heartbeat came back")
    node.sdo[0x1016][1].raw = 0
    say("emcy: an RPDO too short, and a heartbeat lost and back")


def storage(network, node):
    node.sdo["Parameter"].raw = 321
    node.sdo[0x1017].raw = 250
    node.store()
    node.sdo["Parameter"].raw = 5
    node.nmt.state = "RESET"
    node.nmt.wait_for_bootup(10)
    expect("a stored value, after a reset", node.sdo["Parameter"].raw, 321)
    expect("and a stored communication parameter", node.sdo[0x1017].raw, 250)
    node.restore()
    expect("restoring takes effect at the next reset", node.sdo["Parameter"].raw, 321)
    node.nmt.state = "RESET"
    node.nmt.wait_for_bootup(10)
    expect("the default, restored", node.sdo["Parameter"].raw, 100)
    expect("0x1017's", node.sdo[0x1017].raw, 0)
    say("storage: stored through a reset, and restored to defaults")


def main():
    network = canopen.Network()
    network.connect(interface="socketcan", channel=INTERFACE)
    network.listeners.append(sniff)
    node = canopen.RemoteNode(NODE_ID, EDS)
    network.add_node(node)
    # QEMU's slower than a bus, especially with others running beside it.
    node.sdo.RESPONSE_TIMEOUT = 3.0
    try:
        boot(network, node)
        say("boot-up seen")
        sdo(node)
        pdos(network, node)
        heartbeat_and_nmt(node)
        process_data(network, node)
        emergencies(network, node)
        storage(network, node)
        node.sdo["Label"].raw = "finished"
    except (canopen.SdoCommunicationError, NmtError, OSError) as error:
        fail(f"{type(error).__name__}: {error}")
    finally:
        network.disconnect()
    say("done")


threading.excepthook = lambda args: fail(f"in a thread: {args.exc_value!r}")
main()
