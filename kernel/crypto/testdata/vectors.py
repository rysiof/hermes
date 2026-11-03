#!/usr/bin/env python3
"""Writes src/kat/vectors.rs: the published answers that `kat` checks, taken from the documents themselves.

    vectors.py <directory with rfc4231.txt, rfc5869.txt, rfc6979.txt, rfc7748.txt, rfc8032.txt, rfc8439.txt>

The RFCs are as https://www.rfc-editor.org/rfc/rfcNNNN.txt serves them. NIST's cases come from the files
trim.py left here. Nothing is typed in by hand, so a wrong answer can only be the document's. Lint wants
rustfmt run on what comes out.
"""

import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "src", "kat", "vectors.rs")


def rfc(directory, number):
    with open(os.path.join(directory, f"rfc{number}.txt")) as file:
        # Page breaks are a footer, a form feed and a header, which can land in the middle of anything.
        text = file.read()
    text = re.sub(r"\n[^\n]*\[Page \d+\]\n\f\nRFC \d+[^\n]*\n", "\n", text)
    return text.splitlines()


def section(lines, start, end):
    begin = next(i for i, line in enumerate(lines) if line.startswith(start))
    finish = next(i for i in range(begin + 1, len(lines)) if lines[i].startswith(end))
    return lines[begin:finish]


def rust_bytes(data):
    return 'b"' + "".join(f"\\x{byte:02x}" for byte in data) + '"'


# RFC 4231: "   Key =          0b0b..." and continuation lines of hex in the same column.
def rfc4231(directory):
    lines = rfc(directory, 4231)
    cases = []
    for number in range(1, 8):
        body = section(lines, f"4.{number + 1}.  Test Case {number}", f"4.{number + 2}." if number < 7 else "5.")
        fields = {}
        current = None
        for line in body:
            m = re.match(r"^   (Key|Data|HMAC-SHA-\d+)\s*=?\s+([0-9a-f]+)", line)
            if m:
                current = m[1]
                fields[current] = m[2]
                continue
            m = re.match(r"^ {18}([0-9a-f]+)", line)
            if m and current:
                fields[current] += m[1]
            else:
                current = None
        cases.append(fields)
    out = ["/// RFC 4231 §4.2 to §4.8. Case 5's answers are only the first 128 bits."]
    out.append("pub const RFC4231: [HmacCase; 7] = [")
    for case in cases:
        out.append("    HmacCase {")
        out.append(f"        key: {rust_bytes(bytes.fromhex(case['Key']))},")
        out.append(f"        data: {rust_bytes(bytes.fromhex(case['Data']))},")
        for name in ["256", "384", "512"]:
            out.append(f"        sha{name}: {rust_bytes(bytes.fromhex(case['HMAC-SHA-' + name]))},")
        out.append("    },")
    out.append("];")
    return out


# RFC 5869: "   IKM  = 0x0b0b... (22 octets)", with continuation lines.
def rfc5869(directory):
    lines = rfc(directory, 5869)
    out = ["/// RFC 5869 A.1 to A.3, which are SHA-256's.", "pub const RFC5869: [HkdfCase; 3] = ["]
    for number in range(1, 4):
        body = section(lines, f"A.{number}.  Test Case {number}", f"A.{number + 1}.")
        fields = {}
        current = None
        for line in body:
            m = re.match(r"^   (IKM|salt|info|PRK|OKM)\s*=\s*(?:0x)?([0-9a-f]*)", line)
            if m:
                current = m[1]
                fields[current] = m[2]
                continue
            m = re.match(r"^ {10}([0-9a-f]+)", line)
            if m and current:
                fields[current] += m[1]
            else:
                current = None
        out.append("    HkdfCase {")
        for name in ["IKM", "salt", "info", "PRK", "OKM"]:
            out.append(f"        {name.lower()}: {rust_bytes(bytes.fromhex(fields[name]))},")
        out.append("    },")
    out.append("];")
    return out


def hexdump(lines, label):
    """The bytes of a dump like "  016  65 6d 65 ...  emen", under the first line that is `label`."""
    start = next(i for i, line in enumerate(lines) if line.strip() == label)
    data = bytearray()
    for line in lines[start + 1 :]:
        m = re.match(r"^\s*\d{3}  ((?:[0-9a-f]{2} ){1,16})", line + " ")
        if not m:
            if data:
                break
            continue
        data += bytes.fromhex(m[1].replace(" ", ""))
    return bytes(data)


def rfc8439(directory):
    lines = rfc(directory, 8439)
    encrypt = section(lines, "2.8.2.  Example and Test Vector for AEAD_CHACHA20_POLY1305", "3.  ")
    tag_line = next(line for line in encrypt[encrypt.index("   Tag:") :] if ":" in line and line.strip() != "Tag:")
    first = (
        hexdump(encrypt, "Key:"),
        hexdump(encrypt, "32-bit fixed-common part:") + hexdump(encrypt, "IV:"),
        hexdump(encrypt, "AAD:"),
        hexdump(encrypt, "Plaintext:"),
        hexdump(encrypt, "Ciphertext:"),
        bytes.fromhex(tag_line.strip().replace(":", "")),
    )
    decrypt = section(lines, "A.5.  ChaCha20-Poly1305 AEAD Decryption", "Appendix B.")
    second = (
        hexdump(decrypt, "The ChaCha20 Key"),
        hexdump(decrypt, "The nonce:"),
        hexdump(decrypt, "The AAD:"),
        hexdump(decrypt, "Plaintext::"),
        hexdump(decrypt, "Ciphertext:"),
        hexdump(decrypt, "Received Tag:"),
    )
    out = ["/// RFC 8439 §2.8.2 and A.5.", "pub const RFC8439: [AeadCase; 2] = ["]
    for case in (first, second):
        out.append("    AeadCase {")
        for name, value in zip(["key", "nonce", "aad", "plaintext", "ciphertext", "tag"], case):
            out.append(f"        {name}: {rust_bytes(value)},")
        out.append("    },")
    out.append("];")
    return out


def rfc7748(directory):
    lines = rfc(directory, 7748)
    vectors = section(lines, "5.2.  Test Vectors", "6.  ")

    def after(body, label, index=0):
        found = [i for i, line in enumerate(body) if line.strip() == label][index]
        return bytes.fromhex(body[found + 1].strip())

    out = ["/// RFC 7748 §5.2: X25519 of a scalar and a u-coordinate.", "pub const RFC7748: [X25519Case; 2] = ["]
    for index in range(2):
        out.append("    X25519Case {")
        out.append(f"        scalar: {rust_bytes(after(vectors, 'Input scalar:', index))},")
        out.append(f"        u: {rust_bytes(after(vectors, 'Input u-coordinate:', index))},")
        out.append(f"        out: {rust_bytes(after(vectors, 'Output u-coordinate:', index))},")
        out.append("    },")
    out.append("];")
    out.append("/// RFC 7748 §5.2: after one iteration, and after a thousand.")
    out.append(f"pub const RFC7748_ITERATED: [&[u8]; 2] = [{rust_bytes(after(vectors, 'After one iteration:'))}, "
               f"{rust_bytes(after(vectors, 'After 1,000 iterations:'))}];")
    dh = section(lines, "6.1.  Curve25519", "6.2.  ")
    out.append("/// RFC 7748 §6.1: Alice's secret and public keys, Bob's, and what they agree on.")
    out.append("pub const RFC7748_DH: [&[u8]; 5] = [")
    for label in [
        "Alice's private key, a:",
        "Alice's public key, X25519(a, 9):",
        "Bob's private key, b:",
        "Bob's public key, X25519(b, 9):",
        "Their shared secret, K:",
    ]:
        out.append(f"    {rust_bytes(after(dh, label))},")
    out.append("];")
    return out


def rfc8032(directory):
    lines = rfc(directory, 8032)
    out = ["/// RFC 8032 §7.1: TEST 1, 2, 3, 1024 and SHA(abc).", "pub const RFC8032: [Ed25519Case; 5] = ["]
    for name in ["1", "2", "3", "1024", "SHA(abc)"]:
        start = lines.index(f"   -----TEST {name}")
        fields = {}
        current = None
        for line in lines[start + 1 :]:
            if line.startswith("   -----TEST") or line.startswith("7.2."):
                break
            heading = re.match(r"^   (SECRET KEY|PUBLIC KEY|MESSAGE|SIGNATURE)", line)
            if heading:
                current = heading[1]
                fields[current] = ""
            elif current and re.match(r"^   [0-9a-f]+$", line):
                fields[current] += line.strip()
            elif re.match(r"^   [A-Z]", line):
                current = None
        out.append("    Ed25519Case {")
        out.append(f"        secret: {rust_bytes(bytes.fromhex(fields['SECRET KEY']))},")
        out.append(f"        public: {rust_bytes(bytes.fromhex(fields['PUBLIC KEY']))},")
        out.append(f"        message: {rust_bytes(bytes.fromhex(fields['MESSAGE']))},")
        out.append(f"        signature: {rust_bytes(bytes.fromhex(fields['SIGNATURE']))},")
        out.append("    },")
    out.append("];")
    return out


def rfc6979(directory):
    lines = rfc(directory, 6979)
    body = section(lines, "A.2.5.  ECDSA, 256 Bits (Prime Field)", "A.2.6.")

    def value(name, after=0):
        found = [line for line in body[after:] if line.strip().startswith(name + " = ")][0]
        return bytes.fromhex(found.split("=")[1].strip())

    out = ["/// RFC 6979 A.2.5: P-256's key, and its signatures with SHA-256 of \"sample\" and \"test\"."]
    public = b"\x04" + value("Ux") + value("Uy")
    out.append(f"pub const RFC6979_P256_PUBLIC: &[u8] = {rust_bytes(public)};")
    out.append(f"pub const RFC6979_P256_SECRET: &[u8] = {rust_bytes(value('x'))};")
    out.append("pub const RFC6979_P256: [(&[u8], &[u8]); 2] = [")
    for message in ["sample", "test"]:
        at = body.index(f'   With SHA-256, message = "{message}":')
        signature = value("r", at) + value("s", at)
        out.append(f"    ({rust_bytes(message.encode())}, {rust_bytes(signature)}),")
    out.append("];")
    return out


def rsp_cases(name):
    """(header lines, {field: value}) for each case of one of trim.py's files."""
    with open(os.path.join(HERE, name)) as file:
        text = file.read()
    header = []
    for block in text.split("\n\n"):
        lines = [line for line in block.splitlines() if line and not line.startswith("#")]
        if not lines:
            continue
        if lines[0].startswith("["):
            header = lines
            continue
        fields = {}
        for line in lines:
            if "=" in line:
                key, _, value = line.partition("=")
                fields.setdefault(key.strip(), []).append(value.strip())
            else:
                fields[line.strip()] = [""]
        yield header, fields


def cavp(_directory):
    out = ["/// SHA-256, SHA-384 and SHA-512 of NIST's short messages of 0, 1, 3 and 64 bytes, from the SHAVS."]
    for name, size in [("SHA256", 32), ("SHA384", 48), ("SHA512", 64)]:
        out.append(f"pub const {name}: [(&[u8], [u8; {size}]); 4] = [")
        for _, fields in rsp_cases(f"{name}ShortMsg.rsp"):
            bits = int(fields["Len"][0])
            if bits in (0, 8, 24, 512):
                message = bytes.fromhex(fields["Msg"][0])[: bits // 8]
                out.append(f"    ({rust_bytes(message)}, *{rust_bytes(bytes.fromhex(fields['MD'][0]))}),")
        out.append("];")

    out.append("/// AES-GCM from NIST's GCMVS, with a plaintext and additional data each: the first of each size of key.")
    out.append("/// Then one that NIST says has to fail.")
    out.append("pub const GCM: [GcmCase; 4] = [")
    for bits in ["128", "256"]:
        chosen = None
        for header, fields in rsp_cases(f"gcmEncryptExtIV{bits}.rsp"):
            if "[PTlen = 128]" in header and "[AADlen = 128]" in header:
                chosen = fields
                break
        failing = None
        for header, fields in rsp_cases(f"gcmDecrypt{bits}.rsp"):
            if "FAIL" in fields and "[PTlen = 128]" in header and "[AADlen = 128]" in header:
                failing = fields
                break
        for fields, valid in ((chosen, True), (failing, False)):
            out.append("    GcmCase {")
            out.append(f"        key: {rust_bytes(bytes.fromhex(fields['Key'][0]))},")
            out.append(f"        nonce: {rust_bytes(bytes.fromhex(fields['IV'][0]))},")
            out.append(f"        aad: {rust_bytes(bytes.fromhex(fields['AAD'][0]))},")
            plaintext = bytes.fromhex(fields["PT"][0]) if valid else b""
            out.append(f"        plaintext: {rust_bytes(plaintext)},")
            out.append(f"        ciphertext: {rust_bytes(bytes.fromhex(fields['CT'][0]))},")
            out.append(f"        tag: {rust_bytes(bytes.fromhex(fields['Tag'][0]))},")
            out.append(f"        valid: {'true' if valid else 'false'},")
            out.append("    },")
    out.append("];")

    out.append("/// HMAC-DRBG with SHA-256, from NIST's DRBGVS: one case with a reseed, with personalization and")
    out.append("/// additional input, and one without a reseed or either.")
    out.append("pub const HMAC_DRBG: [DrbgCase; 2] = [")
    for name, header_wanted in [
        ("HMAC_DRBG_reseed.rsp", ["[PersonalizationStringLen = 256]", "[AdditionalInputLen = 256]"]),
        ("HMAC_DRBG_no_reseed.rsp", ["[PersonalizationStringLen = 0]", "[AdditionalInputLen = 0]"]),
    ]:
        fields = next(
            fields
            for header, fields in rsp_cases(name)
            if all(wanted in header for wanted in header_wanted) and "[ReturnedBitsLen = 1024]" in header
        )
        reseed = "EntropyInputReseed" in fields
        out.append("    DrbgCase {")
        out.append(f"        entropy: {rust_bytes(bytes.fromhex(fields['EntropyInput'][0]))},")
        out.append(f"        nonce: {rust_bytes(bytes.fromhex(fields['Nonce'][0]))},")
        out.append(f"        personalization: {rust_bytes(bytes.fromhex(fields['PersonalizationString'][0]))},")
        if reseed:
            out.append(f"        reseed: Some(({rust_bytes(bytes.fromhex(fields['EntropyInputReseed'][0]))}, "
                       f"{rust_bytes(bytes.fromhex(fields['AdditionalInputReseed'][0]))})),")
        else:
            out.append("        reseed: None,")
        additional = [bytes.fromhex(value) for value in fields["AdditionalInput"]]
        out.append(f"        additional: [{rust_bytes(additional[0])}, {rust_bytes(additional[1])}],")
        out.append(f"        returned: {rust_bytes(bytes.fromhex(fields['ReturnedBits'][0]))},")
        out.append("    },")
    out.append("];")
    return out


def rfc8448(directory):
    """§3's simple 1-RTT handshake, as (step, label, bytes): each step is a line like "{server}  derive
    secret ...", and each label one of its values, in the order they come."""
    lines = section(rfc(directory, 8448), "3.  Simple 1-RTT Handshake", "4.  Resumed 0-RTT Handshake")
    items = []
    step = None
    current = None
    for line in lines:
        heading = re.match(r"^   (\{client\}|\{server\})  (.*?):?$", line)
        if heading:
            step = f"{heading[1]} {heading[2]}"
            current = None
            continue
        value = re.match(r"^      ([^ ].*?) \((\d+) octets?\):\s+((?:[0-9a-f]{2} ?)+)$", line)
        if value and step:
            current = [step, value[1], bytearray(bytes.fromhex(value[3])), int(value[2])]
            items.append(current)
            continue
        more = re.match(r"^         ((?:[0-9a-f]{2} ?)+)$", line)
        if more and current:
            current[2] += bytes.fromhex(more[1])
        elif line.strip():
            # A page break leaves blank lines in the middle of a value, which end nothing.
            current = None
    for step, label, data, length in items:
        assert len(data) == length, f"{step} {label}: {len(data)} of {length}"
    return [(step, label, bytes(data)) for step, label, data, _ in items]


def tls_trace(directory):
    items = rfc8448(directory)

    def find(step, label, index=0):
        found = [data for s, l, data in items if s.startswith(step) and l == label]
        return found[index]

    wanted = [
        ("CLIENT_PRIVATE", "{client} create an ephemeral x25519 key pair", "private key", 0),
        ("CLIENT_PUBLIC", "{client} create an ephemeral x25519 key pair", "public key", 0),
        ("SERVER_PRIVATE", "{server} create an ephemeral x25519 key pair", "private key", 0),
        ("SERVER_PUBLIC", "{server} create an ephemeral x25519 key pair", "public key", 0),
        ("CLIENT_HELLO", "{client} construct a ClientHello", "ClientHello", 0),
        ("SERVER_HELLO", "{server} construct a ServerHello", "ServerHello", 0),
        ("EARLY_SECRET", '{server} extract secret "early"', "secret", 0),
        ("SHARED_SECRET", '{server} extract secret "handshake"', "IKM", 0),
        ("HANDSHAKE_SECRET", '{server} extract secret "handshake"', "secret", 0),
        ("CLIENT_HANDSHAKE_TRAFFIC", '{server} derive secret "tls13 c hs traffic"', "expanded", 0),
        ("SERVER_HANDSHAKE_TRAFFIC", '{server} derive secret "tls13 s hs traffic"', "expanded", 0),
        ("MASTER_SECRET", '{server} extract secret "master"', "secret", 0),
        ("SERVER_HANDSHAKE_KEY", "{server} derive write traffic keys for handshake data", "key expanded", 0),
        ("SERVER_HANDSHAKE_IV", "{server} derive write traffic keys for handshake data", "iv expanded", 0),
        ("SERVER_FLIGHT", "{server} send handshake record", "payload", 1),
        ("SERVER_FLIGHT_RECORD", "{server} send handshake record", "complete record", 1),
        ("SERVER_FINISHED_KEY", '{server} calculate finished "tls13 finished"', "expanded", 0),
        ("CLIENT_APPLICATION_TRAFFIC", '{server} derive secret "tls13 c ap traffic"', "expanded", 0),
        ("SERVER_APPLICATION_TRAFFIC", '{server} derive secret "tls13 s ap traffic"', "expanded", 0),
        ("SERVER_APPLICATION_KEY", "{server} derive write traffic keys for application data", "key expanded", 0),
        ("SERVER_APPLICATION_IV", "{server} derive write traffic keys for application data", "iv expanded", 0),
        ("CLIENT_HANDSHAKE_KEY", "{server} derive read traffic keys for handshake data", "key expanded", 0),
        ("CLIENT_HANDSHAKE_IV", "{server} derive read traffic keys for handshake data", "iv expanded", 0),
        ("CLIENT_FINISHED_KEY", '{client} calculate finished "tls13 finished"', "expanded", 0),
        ("CLIENT_FINISHED", "{client} construct a Finished", "Finished", 0),
        ("CLIENT_FINISHED_RECORD", "{client} send handshake record", "complete record", 1),
        ("CLIENT_APPLICATION_KEY", "{client} derive write traffic keys for application data", "key expanded", 0),
        ("CLIENT_APPLICATION_IV", "{client} derive write traffic keys for application data", "iv expanded", 0),
        ("CLIENT_DATA", "{client} send application_data record", "payload", 0),
        ("CLIENT_DATA_RECORD", "{client} send application_data record", "complete record", 0),
        ("SERVER_TICKET_RECORD", "{server} send handshake record", "complete record", 2),
        ("SERVER_DATA", "{server} send application_data record", "payload", 0),
        ("SERVER_DATA_RECORD", "{server} send application_data record", "complete record", 0),
        ("CLIENT_ALERT_RECORD", "{client} send alert record", "complete record", 0),
    ]
    out = [
        "//! Generated by `kernel/crypto/testdata/vectors.py` from RFC 8448 §3, a simple 1-RTT handshake",
        "//! with TLS_AES_128_GCM_SHA256 and X25519: don't edit.",
        "",
    ]
    for name, step, label, index in wanted:
        out.append(f"pub const {name}: &[u8] = {rust_bytes(find(step, label, index))};")
    return out


def main(directory):
    with open(os.path.join(HERE, "..", "src", "tls", "rfc8448.rs"), "w") as file:
        file.write("\n".join(tls_trace(directory)) + "\n")
    parts = [
        "//! Generated by `kernel/crypto/testdata/vectors.py` from the RFCs and NIST's files: don't edit.",
        "",
        "use super::{AeadCase, DrbgCase, Ed25519Case, GcmCase, HkdfCase, HmacCase, X25519Case};",
        "",
    ]
    for make in (rfc4231, rfc5869, rfc8439, rfc7748, rfc8032, rfc6979, cavp):
        parts += make(directory) + [""]
    with open(OUT, "w") as file:
        file.write("\n".join(parts))


if __name__ == "__main__":
    main(sys.argv[1])
