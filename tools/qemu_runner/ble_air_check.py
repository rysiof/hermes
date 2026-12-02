"""Checks what went over Renode's BLE medium, from the frames renode_air captured, against the Core Specification,
version 5.3, Vol 6 Part B, by its own reading of it: nothing here is Hermes's or Zephyr's code. For each connection
it finds its CONNECT_IND, and then that each connection event is on the channel its channel selection algorithm
gives for the event's counter, #1 or #2 as the advertiser's and initiator's ChSel bits say, through every update of
the parameters and the channel map at its instant; and that both ends' sequence numbers follow 4.5.9's rules.

A captured line is the time in microseconds, the sending radio, its frequency in MHz, and the frame as the radio
gave it to the medium: the access address, least significant byte first, the PDU's two bytes of header, its
payload, and whatever was in the buffer after it.

Given the LTKs the run's nodes agreed, it reads the encryption of each connection as well, Vol 6 Part B 5.1.3 and
Part E: the session key from LL_ENC_REQ's and LL_ENC_RSP's halves of it, and from when each end starts encrypting,
every new PDU with a payload decrypted by pyca/cryptography's AES-CCM under its own packet counter, a MIC that's wrong
or a PDU in the clear a problem. See docs/DESIGN.md §7.67.
"""

import dataclasses

from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.ciphers.aead import AESCCM

ADV_ACCESS_ADDRESS = 0x8E89BED6
CONNECT_IND = 5
ADV_IND = 0


def channel_of(mhz):
    """The channel index of a frequency, Vol 6 Part B 1.4.1."""
    if mhz == 2402:
        return 37
    if mhz == 2426:
        return 38
    if mhz == 2480:
        return 39
    if 2404 <= mhz <= 2424:
        return (mhz - 2404) // 2
    if 2428 <= mhz <= 2478:
        return (mhz - 2428) // 2 + 11
    return None


def used_channels(chm):
    return [c for c in range(37) if chm >> c & 1]


def csa1(last, hop, chm):
    """Algorithm #1, 4.5.8.2: the channel and the new last unmapped channel."""
    unmapped = (last + hop) % 37
    used = used_channels(chm)
    if unmapped in used:
        return unmapped, unmapped
    return used[unmapped % len(used)], unmapped


def csa2(counter, aa, chm):
    """Algorithm #2, 4.5.8.3."""
    ident = (aa >> 16) ^ (aa & 0xFFFF)

    def perm(v):
        out = 0
        for byte in range(2):
            b = v >> (8 * byte) & 0xFF
            out |= int(f"{b:08b}"[::-1], 2) << (8 * byte)
        return out

    x = counter ^ ident
    for _ in range(3):
        x = (17 * perm(x) + ident) & 0xFFFF
    prn_e = x ^ ident
    used = used_channels(chm)
    unmapped = prn_e % 37
    if unmapped in used:
        return unmapped
    return used[(len(used) * prn_e) >> 16]


@dataclasses.dataclass
class Frame:
    time: int
    sender: str
    channel: int
    aa: int
    pdu: bytes


def parse(text):
    frames = []
    for line in text.splitlines():
        parts = line.split()
        if len(parts) != 4:
            continue
        raw = bytes.fromhex(parts[3])
        if len(raw) < 6:
            continue
        length = raw[5]
        frames.append(
            Frame(int(parts[0]), parts[1].split(":")[0], channel_of(int(parts[2])), int.from_bytes(raw[:4], "little"), raw[4 : 6 + length])
        )
    return frames


@dataclasses.dataclass
class Connection:
    aa: int
    master: str
    slave: str
    csa2: bool
    interval: int
    chm: int
    hop: int
    connect_time: int
    win_offset: int
    win_size: int
    events: int = 0
    packets: int = 0
    encrypted: int = 0


def connections(frames):
    """Each CONNECT_IND, with whether algorithm #2's used: both ChSel bits set, ADV_IND's and CONNECT_IND's."""
    chsel = {}
    out = []
    for f in frames:
        if f.aa != ADV_ACCESS_ADDRESS or len(f.pdu) < 8:
            continue
        kind = f.pdu[0] & 0x0F
        if kind == ADV_IND:
            chsel[f.pdu[2:8]] = bool(f.pdu[0] & 0x20)
        elif kind == CONNECT_IND and len(f.pdu) == 36:
            p = f.pdu[2:]
            adv = p[6:12]
            ll = p[12:]
            slave = next((g.sender for g in frames if g.aa == ADV_ACCESS_ADDRESS and g.pdu[2:8] == adv and g.pdu[0] & 0x0F == ADV_IND), "?")
            out.append(
                Connection(
                    aa=int.from_bytes(ll[0:4], "little"),
                    master=f.sender,
                    slave=slave,
                    csa2=bool(f.pdu[0] & 0x20) and chsel.get(adv, False),
                    interval=int.from_bytes(ll[10:12], "little") * 1250,
                    chm=int.from_bytes(ll[16:21], "little"),
                    hop=ll[21] & 0x1F,
                    connect_time=f.time,
                    win_offset=int.from_bytes(ll[8:10], "little") * 1250,
                    win_size=ll[7] * 1250,
                )
            )
    return out


def check_connection(c, frames):
    """The problems with one connection's events and sequence numbers."""
    problems = []
    packets = [f for f in frames if f.aa == c.aa and f.time > c.connect_time]
    c.packets = len(packets)
    # Events: a packet from the master after a gap of more than 1 ms, as no interval is shorter than 7.5 ms.
    starts = []
    last = None
    for f in packets:
        if f.sender == c.master and (last is None or f.time - last > 1000):
            starts.append(f)
        last = f.time
    counter, anchor, interval, chm, last_unmapped = 0, None, c.interval, c.chm, 0
    update = None
    map_update = None
    # CONNECT_IND, then 1.25 ms, the window's offset, and somewhere in the window.
    window = (c.connect_time + 352 + 1250 + c.win_offset - 100, c.connect_time + 352 + 1250 + c.win_offset + c.win_size + 100)
    for i, f in enumerate(starts):
        if anchor is None:
            if not window[0] <= f.time <= window[1]:
                problems.append(f"{c.aa:#010x}: the first packet at {f.time} us isn't in the transmit window {window}")
        else:
            step = None
            if update and counter + 1 == update["instant"]:
                start = anchor + interval + update["offset"]
                if start - 100 <= f.time <= start + update["size"] + 100:
                    step = 1
            if step is None:
                step = round((f.time - anchor) / interval)
                if step < 1 or abs(f.time - anchor - step * interval) > 100:
                    problems.append(f"{c.aa:#010x}: an event at {f.time} us is {f.time - anchor} us after the last, not a whole interval of {interval}")
                    break
            for _ in range(step - 1):
                counter += 1
                if not c.csa2:
                    _, last_unmapped = csa1(last_unmapped, c.hop, chm)
            counter += 1
            if update and counter == update["instant"]:
                interval = update["interval"]
                update = None
            if map_update and counter == map_update[0]:
                chm = map_update[1]
                map_update = None
        anchor = f.time
        if c.csa2:
            expected = csa2(counter, c.aa, chm)
        else:
            expected, last_unmapped = csa1(last_unmapped, c.hop, chm)
        if f.channel != expected:
            problems.append(f"{c.aa:#010x}: event {counter} at {f.time} us on channel {f.channel}, not {expected}")
            break
        c.events += 1
        # The master's control PDUs that change what's next, at their instants.
        end = starts[i + 1].time if i + 1 < len(starts) else None
        for g in packets:
            if g.time < f.time or (end is not None and g.time >= end) or g.sender != c.master or len(g.pdu) < 3:
                continue
            if g.pdu[0] & 3 == 3 and g.pdu[2] == 0x00 and len(g.pdu) == 14:
                p = g.pdu[3:]
                update = {
                    "size": p[0] * 1250,
                    "offset": int.from_bytes(p[1:3], "little") * 1250,
                    "interval": int.from_bytes(p[3:5], "little") * 1250,
                    "instant": int.from_bytes(p[9:11], "little"),
                }
            elif g.pdu[0] & 3 == 3 and g.pdu[2] == 0x01 and len(g.pdu) == 10:
                map_update = (int.from_bytes(g.pdu[8:10], "little"), int.from_bytes(g.pdu[3:8], "little"))
    problems += check_sequence(c, packets)
    return problems


def check_sequence(c, packets):
    """4.5.9: each end's SN changes only once the other's NESN has acknowledged it, and then it does; what's sent
    again is what was sent before; and NESN moves only past a packet that was new."""
    problems = []
    sent = {c.master: None, c.slave: None}
    heard_nesn = {c.master: None, c.slave: None}
    for f in packets:
        if f.sender not in sent:
            continue
        other = c.slave if f.sender == c.master else c.master
        sn, nesn = bool(f.pdu[0] & 8), bool(f.pdu[0] & 4)
        previous = sent[f.sender]
        acked = heard_nesn[f.sender]
        if previous is not None and acked is not None:
            psn, ppdu = previous
            if acked != psn and sn == psn:
                problems.append(f"{f.sender} at {f.time} us: SN {int(sn)} again though its last was acknowledged")
            if acked == psn and sn != psn:
                problems.append(f"{f.sender} at {f.time} us: SN moved to {int(sn)} with its last unacknowledged")
            if acked == psn and sn == psn and f.pdu[1:] != ppdu[1:]:
                problems.append(f"{f.sender} at {f.time} us: sent again, but not what it sent before")
        their = sent[other]
        my_last_nesn = sent.get(f.sender + ".nesn")
        if their is not None and my_last_nesn is not None and nesn != my_last_nesn and their[0] != my_last_nesn:
            problems.append(f"{f.sender} at {f.time} us: NESN moved past a packet it had had")
        sent[f.sender] = (sn, f.pdu)
        sent[f.sender + ".nesn"] = nesn
        heard_nesn[other] = nesn
        if len(problems) > 5:
            break
    return problems


ENC_REQ, ENC_RSP, START_ENC_REQ, START_ENC_RSP, PAUSE_ENC_REQ, PAUSE_ENC_RSP = 0x03, 0x04, 0x05, 0x06, 0x0A, 0x0B


def session_key(ltk, skd_m, skd_s):
    """SK = e(LTK, SKD), SKD being SKDm in its least significant 64 bits and SKDs in its most, 5.1.3.1."""
    skd = (int.from_bytes(skd_s, "little") << 64 | int.from_bytes(skd_m, "little")).to_bytes(16, "big")
    encryptor = Cipher(algorithms.AES(ltk), modes.ECB()).encryptor()
    return encryptor.update(skd) + encryptor.finalize()


def nonce(counter, from_master, iv):
    """Vol 6 Part E 2.1: the 39-bit packet counter, the direction bit above it, then the IV, least significant first."""
    return (counter | int(from_master) << 39).to_bytes(5, "little") + iv


def decrypt(sk, iv, counter, from_master, pdu):
    """The plaintext of a PDU, or None if its MIC is wrong: AES-CCM with a 4-byte MIC, and the header's first byte,
    NESN, SN and MD masked out, as the additional data."""
    if len(pdu) < 2 + 5:
        return None
    try:
        return AESCCM(sk, tag_length=4).decrypt(nonce(counter, from_master, iv), bytes(pdu[2:]), bytes([pdu[0] & 0xE3]))
    except Exception:
        return None


def check_encryption(c, packets, ltks):
    """The problems with a connection's encryption, read off the air: each encryption start procedure's session, by
    whichever of `ltks` decrypts its first encrypted PDU; then every new PDU with a payload, from each end once it
    encrypts, decrypted under that end's counter. The master encrypts from the slave's LL_START_ENC_REQ, the slave
    from the master's LL_START_ENC_RSP; both stop at the slave's LL_PAUSE_ENC_RSP, until they start again."""
    problems = []
    on = {c.master: False, c.slave: False}
    counters = {c.master: 0, c.slave: 0}
    last_sn = {c.master: None, c.slave: None}
    skd_m = iv_m = None
    candidates = []
    session = None
    for f in packets:
        if f.sender not in on:
            continue
        sn = f.pdu[0] >> 3 & 1
        new = last_sn[f.sender] != sn
        last_sn[f.sender] = sn
        if not new or f.pdu[1] == 0:
            continue
        from_master = f.sender == c.master
        if on[f.sender]:
            if session is None:
                # The first encrypted PDU: whichever key opens it is the session's.
                for sk, iv in candidates:
                    if decrypt(sk, iv, 0, from_master, f.pdu) is not None:
                        session = (sk, iv)
                        break
                if session is None:
                    problems.append(f"{c.aa:#010x}: no LTK given decrypts {f.sender}'s first encrypted PDU at {f.time} us")
                    break
            plain = decrypt(*session, counters[f.sender], from_master, f.pdu)
            if plain is None:
                problems.append(
                    f"{c.aa:#010x}: {f.sender}'s PDU at {f.time} us doesn't decrypt under counter {counters[f.sender]}: a MIC "
                    "that's wrong, a replay or a PDU in the clear"
                )
                break
            counters[f.sender] += 1
            c.encrypted += 1
            if from_master:
                on[c.slave] = True
            if f.pdu[0] & 3 == 3 and plain[:1] == bytes([PAUSE_ENC_RSP]) and not from_master:
                on = {c.master: False, c.slave: False}
            continue
        if f.pdu[0] & 3 != 3:
            continue
        op = f.pdu[2]
        if op == ENC_REQ and from_master and f.pdu[1] == 23:
            skd_m, iv_m = f.pdu[13:21], f.pdu[21:25]
        elif op == ENC_RSP and not from_master and f.pdu[1] == 13 and skd_m is not None:
            skd_s, iv_s = f.pdu[3:11], f.pdu[11:15]
            iv = bytes(iv_m) + bytes(iv_s)
            candidates = [(session_key(ltk, skd_m, skd_s), iv) for ltk in ltks]
            session = None
            counters = {c.master: 0, c.slave: 0}
        elif op == START_ENC_REQ and not from_master:
            on[c.master] = True
    return problems


def check(text, expect=None, ltks=()):
    """The problems with a capture, and a line saying what was checked. `expect` is "csa1" or "csa2" for a
    connection by that algorithm that has to be among them, of at least twenty events. With `ltks`, the keys the
    nodes agreed, each most significant byte first, encryption's checked too, and some PDU has to have been
    encrypted."""
    frames = parse(text)
    conns = connections(frames)
    problems = []
    for c in conns:
        problems += check_connection(c, frames)
        if ltks:
            packets = [f for f in frames if f.aa == c.aa and f.time > c.connect_time]
            problems += check_encryption(c, packets, ltks)
    summary = "; ".join(
        f"{c.aa:#010x} from {c.master} to {c.slave}, CSA #{2 if c.csa2 else 1}, {c.events} events and {c.packets} packets"
        + (f", {c.encrypted} decrypted" if ltks else "")
        for c in conns
    )
    if ltks and not any(c.encrypted for c in conns):
        problems.append(f"no PDU was encrypted, though the nodes agreed an LTK: {summary or 'none'}")
    if expect:
        want = expect == "csa2"
        if not any(c.csa2 == want and c.events >= 20 for c in conns):
            problems.append(f"no connection by CSA #{2 if want else 1} of twenty events or more: {summary or 'none'}")
    return problems, f"{len(frames)} frames, {len(conns)} connections: {summary}"
