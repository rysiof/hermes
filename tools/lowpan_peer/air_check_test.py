"""The air check, held to captures made here by scapy, good and bad: it has to say PROBLEM for each fault."""

import contextlib
import hashlib
import hmac
import io
import ipaddress
import os
import struct
import sys
import tempfile
import unittest
import warnings

warnings.filterwarnings("ignore")

import air_check  # noqa: E402
from cryptography.hazmat.primitives.ciphers.aead import AESCCM  # noqa: E402
from scapy.layers.dot15d4 import Dot15d4Data, Dot15d4FCS  # noqa: E402
from scapy.layers.inet import UDP  # noqa: E402
from scapy.layers.inet6 import IPv6  # noqa: E402
from scapy.layers.sixlowpan import LoWPAN_IPHC, LoWPAN_NHC, LoWPAN_NHC_UDP, SixLoWPAN  # noqa: E402
from scapy.packet import Raw  # noqa: E402

A = 0xF4CE360000000001
B = 0xF4CE360000000002
LL_A = "fe80::f6ce:3600:0:1"
LL_B = "fe80::f6ce:3600:0:2"
KEY = bytes.fromhex("00112233445566778899aabbccddeeff")


def data(seq, src, dst, ip, ack=True, hlim=2):
    return bytes(
        Dot15d4FCS(fcf_frametype=1, fcf_ackreq=int(ack), fcf_panidcompress=1, fcf_destaddrmode=3, fcf_srcaddrmode=3, seqnum=seq)
        / Dot15d4Data(dest_panid=0xABCD, dest_addr=dst, src_addr=src)
        / SixLoWPAN()
        / LoWPAN_IPHC(tf=3, nh=1, hlim=hlim, sam=3, dam=3)
        / LoWPAN_NHC(exts=[LoWPAN_NHC_UDP(P=0)])
        / ip
    )


def ack(seq):
    return bytes(Dot15d4FCS(fcf_frametype=2, seqnum=seq))


def udp(payload, sport=5000, dport=4242, src=LL_A, dst=LL_B, hlim=64):
    return IPv6(src=src, dst=dst, hlim=hlim) / UDP(sport=sport, dport=dport) / Raw(payload)


def mle(command, counter, corrupt=False):
    """A Parent Request-shaped MLE message from A, secured as Thread has it, by pyca."""
    mle_key = hmac.new(KEY, struct.pack(">I", 0) + b"Thread", hashlib.sha256).digest()[:16]
    src, dst = ipaddress.IPv6Address(LL_A).packed, ipaddress.IPv6Address(LL_B).packed
    ext = bytearray(src[8:])
    ext[0] ^= 2
    aux = bytes([0x15]) + struct.pack("<I", counter) + struct.pack(">I", 0) + bytes([1])
    nonce = bytes(ext) + struct.pack(">I", counter) + bytes([5])
    body = AESCCM(mle_key, tag_length=4).encrypt(nonce, bytes([command, 18, 2, 0, 2]), src + dst + aux)
    if corrupt:
        body = body[:-1] + bytes([body[-1] ^ 1])
    return bytes([0]) + aux + body


def pcap(frames):
    f = tempfile.NamedTemporaryFile(suffix=".pcap", delete=False, dir=os.environ.get("TEST_TMPDIR"))
    f.write(struct.pack("<IHHiIII", 0xA1B2C3D4, 2, 4, 0, 0, 65535, 195))
    for frame in frames:
        f.write(struct.pack("<IIII", 0, 0, len(frame), len(frame)) + frame)
    f.close()
    return f.name


def check(frames, *args):
    out = io.StringIO()
    sys.argv = ["air_check", "--pcap", pcap(frames), *args]
    with contextlib.redirect_stdout(out):
        status = air_check.main()
    return status, out.getvalue()


GOOD = [data(1, A, B, udp(b"x" * 19)), ack(1), data(2, B, A, udp(b"x" * 19, 4242, 5000, LL_B, LL_A)), ack(2)]


class AirCheckTest(unittest.TestCase):
    def test_a_good_capture_passes(self):
        status, out = check(GOOD, "--udp=4242:19")
        self.assertEqual(status, 0, out)
        self.assertIn("4 frames, 2 of them acknowledgements", out)

    def test_a_context_nobody_compressed_by_is_a_problem(self):
        status, out = check(GOOD, "--context=fdde:ad00:beef::/64")
        self.assertEqual(status, 1)
        self.assertIn("no datagram compressed by context 0", out)

    def test_a_bad_fcs_is_a_problem(self):
        bad = GOOD[0][:-1] + bytes([GOOD[0][-1] ^ 0x80])
        status, out = check([bad] + GOOD[1:])
        self.assertEqual(status, 1)
        self.assertIn("frame 0: FCS", out)

    def test_a_frame_with_no_acknowledgement_is_a_problem(self):
        status, out = check([GOOD[0], GOOD[2], GOOD[3]])
        self.assertEqual(status, 1)
        self.assertIn("not acknowledged", out)

    def test_a_wrong_udp_checksum_is_a_problem(self):
        ip = udp(b"x" * 19)
        ip[UDP].chksum = 0x1234
        status, out = check([data(1, A, B, ip), ack(1)])
        self.assertEqual(status, 1)
        self.assertIn("UDP checksum 0x1234", out)

    def test_an_unanswered_address_needs_four_unacknowledged_transmissions(self):
        nobody = 0xF4CE360000000063
        frame = data(9, A, nobody, udp(b"?", dst="fe80::f6ce:3600:0:63"))
        status, out = check([frame] * 4, "--unanswered=f4ce360000000063")
        self.assertEqual(status, 0, out)
        status, out = check([frame] * 3, "--unanswered=f4ce360000000063")
        self.assertEqual(status, 1)
        self.assertIn("not one frame sent four times", out)

    def test_fragments_go_back_together_and_one_missing_is_a_problem(self):
        # scapy's own sixlowpan_fragment leaves out the dispatch after FRAG1, so these are made by hand: the
        # compressed header, 9 bytes, and the first 48 of the data, then the rest at its offset.
        whole = data(5, A, B, udp(bytes(range(200))), ack=False)
        mac, payload = whole[:21], whole[21:-2]
        header, rest = payload[:9], payload[9:]
        size = 40 + 8 + 200
        first = mac + struct.pack("!HH", 0xC000 | size, 7) + header + rest[:48]
        later = mac + struct.pack("!HHB", 0xE000 | size, 7, (48 + 48) // 8) + rest[48:]
        fcs = Dot15d4FCS().compute_fcs
        frames = [first + fcs(first), later + fcs(later)]
        status, out = check(frames, "--udp=4242:200")
        self.assertEqual(status, 0, out)
        gap = mac + struct.pack("!HHB", 0xE000 | size, 7, (48 + 56) // 8) + rest[56:]
        status, out = check([frames[0], gap + fcs(gap)])
        self.assertEqual(status, 1)
        # The FRAGNs are all there and end at the size, but the datagram they make is 8 bytes short.
        self.assertIn("where its fragments said 248", out)

    def test_mle_has_to_decrypt_under_the_network_key(self):
        frames = []
        for counter, command in enumerate([9, 10, 11, 12]):
            frames += [data(counter, A, B, udp(mle(command, counter), 19788, 19788, hlim=255), hlim=3), ack(counter)]
        status, out = check(frames, "--mle")
        self.assertEqual(status, 0, out)
        self.assertIn("MLE: Child ID Response", out)
        status, out = check(frames, "--mle", "--network-key=" + "55" * 16)
        self.assertEqual(status, 1)
        self.assertIn("MIC isn't right", out)
        frames[4] = data(2, A, B, udp(mle(11, 2, corrupt=True), 19788, 19788, hlim=255), hlim=3)
        status, out = check(frames, "--mle")
        self.assertEqual(status, 1)
        self.assertIn("frame 4: MLE whose MIC", out)
        self.assertIn("isn't all there", out)


if __name__ == "__main__":
    unittest.main()
