"""Holds what went over an 802.15.4 medium to what the protocols say, by decoders that aren't Hermes': scapy's
Dot15d4FCS for the frames and their FCS, its 6LoWPAN layers for RFC 6282's IPHC and NHC, and pyca's AES-CCM
for MLE. It reads the pcap that tools/qemu_runner/renode_radio.py writes, and says PROBLEM for each thing
that's wrong. See docs/DESIGN.md §7.50.

What's checked is what every capture must have, and then what's asked:

- every frame parses, and its FCS is the CRC of the rest, as scapy works it out;
- every data frame that asked for an acknowledgement got one, with its sequence number, before the next
  frame from its sender, unless it's to an address in `--unanswered`, which must have four transmissions of
  the same frame, macMaxFrameRetries after the first, none acknowledged;
- RFC 4944's fragments go back together, each FRAGN at the offset where the last left off;
- every datagram decompresses, by scapy's IPHC, and its UDP checksum is right;
- `--udp PORT:LENGTH` a UDP datagram to that port of that length, `--coap` a CoAP GET answered 2.05, `--mle`
  MLE's attach, Parent Request, Parent Response, Child ID Request and Child ID Response in that order, each
  decrypted under the MLE key that comes from `--network-key`, and `--context` the prefix of context 0, which
  scapy's IPHC doesn't do: what it reads inline is put on it here, and some
  datagram has to have been compressed by it.
"""

import argparse
import hashlib
import hmac
import ipaddress
import struct
import sys
import warnings

warnings.filterwarnings("ignore")

from cryptography.hazmat.primitives.ciphers.aead import AESCCM  # noqa: E402
from scapy.config import conf  # noqa: E402

conf.dot15d4_protocol = "sixlowpan"

from scapy.layers.dot15d4 import Dot15d4Ack, Dot15d4Data, Dot15d4FCS  # noqa: E402
from scapy.layers.inet import UDP  # noqa: E402
from scapy.layers.inet6 import IPv6, in6_chksum  # noqa: E402
from scapy.layers.sixlowpan import LoWPAN_IPHC, LoWPANFragmentationFirst, LoWPANFragmentationSubsequent, SixLoWPAN  # noqa: E402
from scapy.utils import rdpcap  # noqa: E402

_dispatch = SixLoWPAN.dispatch_hook.__func__


def _iphc_dispatch(cls, _pkt=b"", *args, **kargs):
    """RFC 6282 gives all of 011xxxxx to IPHC, so 0x7f is IPHC with its traffic class and flow label left out,
    UDP's NHC and a hop limit of 255, as every MLE message has. scapy 2.8.0 still takes it for RFC 4944's ESC."""
    if _pkt and _pkt[0] == 0x7F:
        return LoWPAN_IPHC
    return _dispatch(cls, _pkt, *args, **kargs)


SixLoWPAN.dispatch_hook = classmethod(_iphc_dispatch)

MLE_PORT = 19788
MLE_COMMANDS = {9: "Parent Request", 10: "Parent Response", 11: "Child ID Request", 12: "Child ID Response"}


def interface_id(pkt, which):
    """The interface identifier a frame's link-layer source or destination stands for, by RFC 6282 §3.2.2."""
    mode = pkt.fcf_srcaddrmode if which == "src" else pkt.fcf_destaddrmode
    value = address(pkt, which)
    if mode == 3:
        iid = bytearray(struct.pack(">Q", value))
        iid[0] ^= 2
        return bytes(iid)
    return b"\x00\x00\x00\xff\xfe\x00" + struct.pack(">H", value)


def address(pkt, which):
    """A frame's source or destination, as an integer, or None."""
    data = pkt[Dot15d4Data]
    mode = pkt.fcf_srcaddrmode if which == "src" else pkt.fcf_destaddrmode
    if mode == 0:
        return None
    return data.src_addr if which == "src" else data.dest_addr


class Check:
    def __init__(self, args):
        self.args = args
        self.problems = []
        self.datagrams = []
        self.notes = []
        self.by_context = 0

    def problem(self, text):
        self.problems.append(text)

    def frames(self, path):
        frames = []
        for index, packet in enumerate(rdpcap(path)):
            raw = bytes(packet)
            pkt = Dot15d4FCS(raw)
            want = pkt.compute_fcs(raw[:-2])
            if raw[-2:] != want:
                self.problem(f"frame {index}: FCS {raw[-2:].hex()}, not {want.hex()}")
                continue
            frames.append((index, raw, pkt))
        return frames

    def acknowledgements(self, frames):
        unanswered = {int(a, 16) for a in self.args.unanswered}
        tries = {}
        for position, (index, raw, pkt) in enumerate(frames):
            if pkt.fcf_frametype != 1 or not pkt.fcf_ackreq:
                continue
            dst = address(pkt, "dst")
            if dst in unanswered:
                tries.setdefault((dst, pkt.seqnum), []).append(index)
                continue
            # The next frame on the air should be its acknowledgement.
            after = frames[position + 1] if position + 1 < len(frames) else None
            if after is None or after[2].fcf_frametype != 2 or after[2].seqnum != pkt.seqnum:
                self.problem(f"frame {index}, sequence number {pkt.seqnum}, to {dst:#x}: not acknowledged")
        for dst in unanswered:
            sent = {seq: found for (to, seq), found in tries.items() if to == dst}
            if not any(len(found) == 4 for found in sent.values()):
                self.problem(f"to {dst:#x}, which isn't there: {sent}, not one frame sent four times")
            for seq, found in sent.items():
                acks = [i for i, _, p in frames if p.fcf_frametype == 2 and p.seqnum == seq and i > found[0]]
                if acks and acks[0] < found[-1]:
                    self.problem(f"to {dst:#x}: sequence number {seq} acknowledged, by nobody")
            self.notes.append(f"{dst:#x}: {max((len(v) for v in sent.values()), default=0)} transmissions, none acknowledged")

    def lowpan(self, frames):
        pieces = {}
        for index, raw, pkt in frames:
            if pkt.fcf_frametype != 1:
                continue
            mac_header = raw[: len(raw) - len(bytes(pkt[Dot15d4Data].payload)) - 2]
            payload = bytes(pkt[Dot15d4Data].payload)
            key = (address(pkt, "src"), address(pkt, "dst"))
            if pkt.haslayer(LoWPANFragmentationFirst):
                first = pkt[LoWPANFragmentationFirst]
                pieces[key + (first.datagramTag,)] = {"size": first.datagramSize, "head": payload[4:], "rest": [], "mac": mac_header, "frame": index}
            elif pkt.haslayer(LoWPANFragmentationSubsequent):
                frag = pkt[LoWPANFragmentationSubsequent]
                entry = pieces.get(key + (frag.datagramTag,))
                if entry is None:
                    self.problem(f"frame {index}: a FRAGN with no FRAG1 before it")
                    continue
                entry["rest"].append((frag.datagramOffset * 8, payload[5:]))
                covered = self.whole(entry)
                if covered is not None:
                    self.datagram(entry["mac"], entry["head"] + b"".join(data for _, data in entry["rest"]), entry["frame"], entry["size"])
                    del pieces[key + (frag.datagramTag,)]
            elif pkt.haslayer(LoWPAN_IPHC):
                self.datagram(mac_header, payload, index, None)
        for key, entry in pieces.items():
            self.problem(f"frame {entry['frame']}: a datagram of {entry['size']} bytes never finished")

    def whole(self, entry):
        """Whether a datagram's fragments are all there, each FRAGN where the one before left off."""
        rest = sorted(entry["rest"])
        if not rest:
            return None
        end = rest[0][0]
        for offset, data in rest:
            if offset != end:
                return None
            end += len(data)
        return end if end == entry["size"] else None

    def datagram(self, mac_header, payload, index, size):
        """Decompresses one datagram, by scapy, from the frame it would have been had it fitted in one."""
        frame = mac_header + payload
        pkt = Dot15d4FCS(frame + Dot15d4FCS().compute_fcs(frame))
        if not pkt.haslayer(IPv6):
            self.problem(f"frame {index}: IPHC that scapy doesn't decompress: {payload.hex()}")
            return
        iphc = pkt[LoWPAN_IPHC]
        ip = pkt[IPv6]
        src, dst = ip.src, ip.dst
        if self.args.context:
            # scapy reads what's inline of an address compressed by a context, but not the context: the
            # prefix is put on here, and an interface identifier from the link layer, or from 16 bits inline.
            prefix = ipaddress.IPv6Network(self.args.context).network_address.packed[:8]

            def by_context(text, mode, which):
                iid = ipaddress.IPv6Address(text).packed[8:]
                if mode == 3:
                    iid = interface_id(pkt, which)
                elif mode == 2:
                    iid = b"\x00\x00\x00\xff\xfe\x00" + iid[-2:]
                return str(ipaddress.IPv6Address(prefix + iid))

            if (iphc.sac and iphc.sam) or (iphc.dac and not iphc.m):
                self.by_context += 1
            if iphc.sac and iphc.sam:
                src = by_context(src, iphc.sam, "src")
            if iphc.dac and not iphc.m:
                dst = by_context(dst, iphc.dam, "dst")
        elif iphc.sac and iphc.sam or iphc.dac:
            self.problem(f"frame {index}: compressed by a context, with none given")
        if not pkt.haslayer(UDP):
            self.datagrams.append((index, src, dst, None, None, b""))
            return
        udp = pkt[UDP]
        data = bytes(udp.payload)
        length = 8 + len(data)
        if size is not None and size != 40 + length:
            self.problem(f"frame {index}: a datagram of {40 + length} bytes, where its fragments said {size}")
        header = struct.pack("!HHHH", udp.sport, udp.dport, length, 0)
        fixed = IPv6(src=src, dst=dst, nh=17)
        expect = in6_chksum(17, fixed, header + data) or 0xFFFF
        if udp.chksum != expect:
            self.problem(f"frame {index}: UDP checksum {udp.chksum:#06x}, not {expect:#06x}")
        self.datagrams.append((index, src, dst, udp.sport, udp.dport, data))

    def udp(self):
        for want in self.args.udp:
            port, length = (int(x) for x in want.split(":"))
            found = [d for d in self.datagrams if d[4] == port and len(d[5]) == length]
            if not found:
                self.problem(f"no UDP datagram of {length} bytes to port {port}")
            else:
                index, src, dst, *_ = found[0]
                self.notes.append(f"UDP: {length} bytes, {src} -> [{dst}]:{port}, frame {index}")

    def coap(self):
        requests = [d for d in self.datagrams if d[4] == 5683]
        answers = [d for d in self.datagrams if d[3] == 5683]
        # CoAP's header: version 1, then the code, 0.01 for GET and 2.05 for Content.
        if not any(len(d[5]) >= 4 and d[5][0] >> 6 == 1 and d[5][1] == 0x01 for d in requests):
            self.problem("no CoAP GET")
        if not any(len(d[5]) >= 4 and d[5][0] >> 6 == 1 and d[5][1] == 0x45 for d in answers):
            self.problem("no CoAP 2.05 Content")
        else:
            self.notes.append("CoAP: GET, and 2.05 Content")

    def mle(self):
        key = bytes.fromhex(self.args.network_key)
        mle_key = hmac.new(key, struct.pack(">I", 0) + b"Thread", hashlib.sha256).digest()[:16]
        seen = []
        for index, src, dst, sport, dport, data in self.datagrams:
            if dport != MLE_PORT:
                continue
            if len(data) < 16 or data[0] != 0 or data[1] != 0x15:
                self.problem(f"frame {index}: MLE that isn't secured as Thread has it")
                continue
            counter = struct.unpack("<I", data[2:6])[0]
            ext = bytearray(ipaddress.IPv6Address(src).packed[8:])
            ext[0] ^= 2
            nonce = bytes(ext) + struct.pack(">I", counter) + bytes([5])
            aad = ipaddress.IPv6Address(src).packed + ipaddress.IPv6Address(dst).packed + data[1:11]
            try:
                plain = AESCCM(mle_key, tag_length=4).decrypt(nonce, data[11:], aad)
            except Exception:
                self.problem(f"frame {index}: MLE whose MIC isn't right under the network's MLE key")
                continue
            seen.append(plain[0])
            self.notes.append(f"MLE: {MLE_COMMANDS.get(plain[0], plain[0])}, {src} -> {dst}, frame counter {counter}")
        want = [9, 10, 11, 12]
        it = iter(seen)
        if not all(any(c == w for c in it) for w in want):
            self.problem(f"MLE's attach isn't all there, in order: {[MLE_COMMANDS.get(c, c) for c in seen]}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pcap", required=True)
    parser.add_argument("--unanswered", action="append", default=[], help="An extended address nobody has, in hex.")
    parser.add_argument("--udp", action="append", default=[], help="PORT:LENGTH of a UDP datagram there has to be.")
    parser.add_argument("--coap", action="store_true")
    parser.add_argument("--mle", action="store_true")
    parser.add_argument("--network-key", default="00112233445566778899aabbccddeeff")
    parser.add_argument("--context", help="Context 0's prefix, as fdde:ad00:beef::/64.")
    args = parser.parse_args()
    check = Check(args)
    frames = check.frames(args.pcap)
    check.acknowledgements(frames)
    check.lowpan(frames)
    check.udp()
    if args.coap:
        check.coap()
    if args.mle:
        check.mle()
    if args.context and not check.by_context:
        check.problem("no datagram compressed by context 0, though there's a context")
    acks = sum(1 for _, _, p in frames if p.fcf_frametype == 2)
    print(f"air: {len(frames)} frames, {acks} of them acknowledgements, {len(check.datagrams)} datagrams, as scapy reads them")
    for note in check.notes:
        print("air: " + note)
    for problem in check.problems:
        print("PROBLEM: " + problem)
    return 1 if check.problems else 0


if __name__ == "__main__":
    sys.exit(main())
