"""renode/NRF52840_CCM.cs, the model of the nRF52840's CCM that Renode hasn't got, on Renode itself: compiled as the
air tests compile it, put at the CCM's address of a machine, and driven by its registers as Zephyr's controller drives
them, with the Core Specification's sample data, Vol 6 Part C 1, and pyca/cryptography's AES-CCM for what that
hasn't got. See docs/DESIGN.md §7.67.

Its arguments are Renode's launcher, the model's source and the board's platform, which fetches nothing."""

import os
import re
import subprocess
import sys
import tempfile
import unittest

from cryptography.hazmat.primitives.ciphers.aead import AESCCM

RENODE, MODEL, PLATFORM = (os.path.abspath(a) for a in sys.argv[1:4])
del sys.argv[1:4]

# The sample data's session key, most significant byte first, and its IV, least significant first.
SK = bytes.fromhex("99ad1b5226a37e3e058e3b8e27c2c666")
IV = bytes.fromhex("24abdcbabebaafde")
CNF, IN, OUT, BACK = 0x20001000, 0x20002000, 0x20003000, 0x20004000
CCM = 0x4000F000


def words(address, data):
    data = data + bytes(-len(data) % 4)
    return [f"sysbus WriteDoubleWord {address + i:#x} {int.from_bytes(data[i:i + 4], 'little'):#x}" for i in range(0, len(data), 4)]


def run(packets):
    """Each of `packets`, (counter, from master, header, payload), encrypted by the model and decrypted back: the
    bytes it wrote, MICSTATUS, and how it decrypted a copy with its MIC's last bit flipped."""
    lines = [
        f"include @{MODEL}",
        'mach create "m"',
        f"machine LoadPlatformDescription @{PLATFORM}",
        'machine LoadPlatformDescriptionFromString "ccm: Miscellaneous.NRF52840_CCM @ sysbus 0x4000F000 { -> nvic@15 }"',
    ]
    for counter, master, header, payload in packets:
        # Zephyr's struct ccm: the key, the counter in 8 bytes, the direction bit, the IV.
        cnf = SK + counter.to_bytes(8, "little") + bytes([int(master)]) + IV
        lines += words(CNF, cnf)
        lines += words(IN, bytes([header, len(payload), 0]) + payload)
        lines += [
            f"sysbus WriteDoubleWord {CCM + 0x500:#x} 2",
            f"sysbus WriteDoubleWord {CCM + 0x504:#x} 0x01000000",
            f"sysbus WriteDoubleWord {CCM + 0x508:#x} {CNF:#x}",
            f"sysbus WriteDoubleWord {CCM + 0x50C:#x} {IN:#x}",
            f"sysbus WriteDoubleWord {CCM + 0x510:#x} {OUT:#x}",
            f"sysbus WriteDoubleWord {CCM + 0x200:#x} 1",
            f"sysbus WriteDoubleWord {CCM:#x} 1",
            f'echo "OUT"',
            f"sysbus ReadBytes {OUT:#x} {3 + len(payload) + 4}",
            # Back, as a receiver: KSGEN, then CRYPT as the PPI would at the address.
            f"sysbus WriteDoubleWord {CCM + 0x504:#x} 0x01000001",
            f"sysbus WriteDoubleWord {CCM + 0x50C:#x} {OUT:#x}",
            f"sysbus WriteDoubleWord {CCM + 0x510:#x} {BACK:#x}",
            f"sysbus WriteDoubleWord {CCM + 0x200:#x} 0",
            f"sysbus WriteDoubleWord {CCM:#x} 1",
            f"sysbus WriteDoubleWord {CCM + 4:#x} 1",
            f'echo "BACK"',
            f"sysbus ReadBytes {BACK:#x} {3 + len(payload)}",
            f"sysbus ReadDoubleWord {CCM + 0x400:#x}",
            # Its last byte changed, as a forger would: MICSTATUS says so.
            f"sysbus WriteByte {OUT + 3 + len(payload) + 3:#x} 0",
            f"sysbus WriteDoubleWord {CCM:#x} 1",
            f"sysbus WriteDoubleWord {CCM + 4:#x} 1",
            f"sysbus ReadDoubleWord {CCM + 0x400:#x}",
        ]
    lines.append("quit")
    with tempfile.TemporaryDirectory(dir=os.environ.get("TEST_TMPDIR")) as work:
        script = os.path.join(work, "ccm.resc")
        with open(script, "w", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")
        env = dict(os.environ, DOTNET_SYSTEM_GLOBALIZATION_INVARIANT="1", HOME=work)
        out = subprocess.run(
            [RENODE, "--disable-gui", "--plain", "--port", "-1", "--console", script],
            capture_output=True,
            text=True,
            env=env,
            cwd=work,
            timeout=120,
        ).stdout
    # ReadBytes prints an array of bytes; ReadDoubleWord a hexadecimal number.
    arrays = [bytes(int(b, 16) for b in re.findall(r"0x([0-9A-Fa-f]{2})\b", m)) for m in re.findall(r"\[\s*((?:0x[0-9A-Fa-f]{2},?\s*)+)\]", out)]
    numbers = [int(n, 16) for n in re.findall(r"^0x([0-9A-F]{8})\s*$", out, re.M)]
    results = []
    for i in range(len(packets)):
        results.append((arrays[2 * i], arrays[2 * i + 1], numbers[2 * i], numbers[2 * i + 1]))
    return results, out


class CcmModel(unittest.TestCase):
    def test_the_specifications_sample_and_pycas_ccm(self):
        packets = [
            # Vol 6 Part C 1: the master's LL_START_ENC_RSP, counter 0.
            (0, True, 0x0F, bytes([0x06])),
            # What pyca's AES-CCM says, at lengths around a block, either way, and a counter of 39 bits.
            (1, False, 0x0E, bytes(range(16))),
            (5, True, 0x02, bytes(range(17, 44))),
            ((1 << 39) - 1, False, 0x1E, b"x"),
        ]
        results, log = run(packets)
        self.assertEqual(len(results), len(packets), log)
        for (counter, master, header, payload), (out, back, mic_ok, mic_bad) in zip(packets, results):
            nonce = (counter | int(master) << 39).to_bytes(5, "little") + IV
            sealed = AESCCM(SK, tag_length=4).encrypt(nonce, payload, bytes([header & 0xE3]))
            self.assertEqual(out, bytes([header, len(payload) + 4, 0]) + sealed, counter)
            self.assertEqual(back, bytes([header, len(payload), 0]) + payload, counter)
            self.assertEqual((mic_ok, mic_bad), (1, 0), counter)
        self.assertEqual(results[0][0][3:], bytes.fromhex("9fcda7f448"), "the sample's ciphertext and MIC")


if __name__ == "__main__":
    unittest.main()
