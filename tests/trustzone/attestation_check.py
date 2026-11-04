#!/usr/bin/env python3
"""Runs the attestation image, gives it a challenge, and checks the token it answers, with nothing
of the image's own code: CBOR from RFC 8949, COSE_Sign1 from RFC 9052, and ECDSA on P-256 from
FIPS 186-5 and SEC 1, all written here in plain Python, as the tests' Python has no cbor2 and no
cryptography. See docs/DESIGN.md §7.40.

    attestation_check.py IMAGE.sh

The image's script, beside its ELF, runs QEMU with the Secure image beside it. The token has to verify with the
initial attestation key's public key, which is known here and not taken from the device; echo the
challenge; name this device and the image that was loaded, by a hash computed here from its ELF;
and fail to verify with any one byte of it changed.
"""

import hashlib
import os
import re
import secrets
import struct
import subprocess
import sys
import threading

# --- P-256, from FIPS 186-5 and SEC 1 ------------------------------------------------------------

P = 0xFFFFFFFF00000001000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFF
A = P - 3
B = 0x5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B
N = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551
G = (
    0x6B17D1F2E12C4247F8BCE6E563A440F277037D812DEB33A0F4A13945D898C296,
    0x4FE342E2FE1A7F9B8EE7EB4A7C0F9E162BCE33576B315ECECBB6406837BF51F5,
)


def on_curve(point):
    if point is None:
        return False
    x, y = point
    return 0 <= x < P and 0 <= y < P and (y * y - (x * x * x + A * x + B)) % P == 0


def add(p1, p2):
    """Affine addition, with None as the point at infinity."""
    if p1 is None:
        return p2
    if p2 is None:
        return p1
    (x1, y1), (x2, y2) = p1, p2
    if x1 == x2 and (y1 + y2) % P == 0:
        return None
    if p1 == p2:
        slope = (3 * x1 * x1 + A) * pow(2 * y1, -1, P) % P
    else:
        slope = (y2 - y1) * pow(x2 - x1, -1, P) % P
    x3 = (slope * slope - x1 - x2) % P
    return x3, (slope * (x1 - x3) - y1) % P


def multiply(k, point):
    result = None
    for bit in bin(k)[2:]:
        result = add(result, result)
        if bit == "1":
            result = add(result, point)
    return result


def public_key(secret):
    """SEC 1's uncompressed encoding of the key for a secret scalar."""
    x, y = multiply(secret, G)
    return b"\x04" + x.to_bytes(32, "big") + y.to_bytes(32, "big")


def verify(public, message, signature):
    """FIPS 186-5 §6.4.2, with SHA-256, for `r` then `s` of 32 bytes each."""
    if len(public) != 65 or public[0] != 4 or len(signature) != 64:
        return False
    point = (int.from_bytes(public[1:33], "big"), int.from_bytes(public[33:], "big"))
    if not on_curve(point):
        return False
    r, s = int.from_bytes(signature[:32], "big"), int.from_bytes(signature[32:], "big")
    if not (1 <= r < N and 1 <= s < N):
        return False
    e = int.from_bytes(hashlib.sha256(message).digest(), "big")
    w = pow(s, -1, N)
    total = add(multiply(e * w % N, G), multiply(r * w % N, point))
    return total is not None and total[0] % N == r


# --- CBOR, from RFC 8949 -------------------------------------------------------------------------


class Tag:
    def __init__(self, number, value):
        self.number, self.value = number, value


class CborError(Exception):
    pass


def decode(data):
    """The one item in `data`, which has to be all of it. Definite lengths only, as COSE's are."""
    value, at = _item(data, 0)
    if at != len(data):
        raise CborError(f"{len(data) - at} bytes after the item")
    return value


def _argument(data, at, info):
    if info < 24:
        return info, at
    sizes = {24: 1, 25: 2, 26: 4, 27: 8}
    if info not in sizes:
        raise CborError(f"additional information {info} isn't a definite length")
    size = sizes[info]
    if at + size > len(data):
        raise CborError("truncated")
    return int.from_bytes(data[at : at + size], "big"), at + size


def _item(data, at):
    if at >= len(data):
        raise CborError("truncated")
    major, info = data[at] >> 5, data[at] & 0x1F
    value, at = _argument(data, at + 1, info)
    if major == 0:
        return value, at
    if major == 1:
        return -1 - value, at
    if major in (2, 3):
        if at + value > len(data):
            raise CborError("truncated string")
        raw = bytes(data[at : at + value])
        return (raw if major == 2 else raw.decode("utf-8")), at + value
    if major == 4:
        items = []
        for _ in range(value):
            item, at = _item(data, at)
            items.append(item)
        return items, at
    if major == 5:
        pairs = {}
        for _ in range(value):
            key, at = _item(data, at)
            if not isinstance(key, (int, str, bytes)):
                raise CborError(f"a map key of {type(key).__name__}, which nothing here has")
            if key in pairs:
                raise CborError(f"key {key!r} twice")
            pairs[key], at = _item(data, at)
        return pairs, at
    if major == 6:
        inner, at = _item(data, at)
        return Tag(value, inner), at
    raise CborError(f"major type 7 ({info}) isn't used in a token")


def _head(major, value):
    if value < 24:
        return bytes([major << 5 | value])
    for info, size in ((24, 1), (25, 2), (26, 4), (27, 8)):
        if value < 1 << (8 * size):
            return bytes([major << 5 | info]) + value.to_bytes(size, "big")
    raise ValueError(value)


def encode(value):
    """Deterministic encoding, of the kinds the Sig_structure has."""
    if isinstance(value, bytes):
        return _head(2, len(value)) + value
    if isinstance(value, str):
        raw = value.encode("utf-8")
        return _head(3, len(raw)) + raw
    if isinstance(value, list):
        return _head(4, len(value)) + b"".join(encode(v) for v in value)
    if isinstance(value, int):
        return _head(0, value) if value >= 0 else _head(1, -1 - value)
    raise TypeError(type(value))


# --- COSE_Sign1, from RFC 9052, and the PSA token's claims -----------------------------------------

COSE_SIGN1 = 18
ES256 = -7
NONCE, INSTANCE_ID, PROFILE, CLIENT_ID, LIFECYCLE = 10, 256, 265, 2394, 2395
IMPLEMENTATION_ID, BOOT_SEED, SW_COMPONENTS = 2396, 2397, 2399
MEASUREMENT_TYPE, MEASUREMENT_VALUE, SIGNER_ID, MEASUREMENT_DESCRIPTION = 1, 2, 5, 6


class Refused(Exception):
    pass


def check_token(token, public):
    """The claims of `token` if it's a COSE_Sign1 that `public` signed with ES256, or Refused."""
    try:
        item = decode(token)
    except (CborError, UnicodeDecodeError) as error:
        raise Refused(f"not CBOR: {error}")
    if not isinstance(item, Tag) or item.number != COSE_SIGN1:
        raise Refused("not tagged COSE_Sign1")
    if not isinstance(item.value, list) or len(item.value) != 4:
        raise Refused("not an array of four")
    protected, unprotected, payload, signature = item.value
    if not all(isinstance(x, bytes) for x in (protected, payload, signature)) or not isinstance(unprotected, dict):
        raise Refused("COSE_Sign1's members aren't what they should be")
    try:
        header = decode(protected)
    except (CborError, UnicodeDecodeError) as error:
        raise Refused(f"protected header: {error}")
    if header != {1: ES256}:
        raise Refused(f"protected header {header!r} isn't ES256 alone")
    to_sign = encode(["Signature1", protected, b"", payload])
    if not verify(public, to_sign, signature):
        raise Refused("the signature doesn't verify")
    try:
        claims = decode(payload)
    except (CborError, UnicodeDecodeError) as error:
        raise Refused(f"payload: {error}")
    if not isinstance(claims, dict):
        raise Refused("the payload isn't a map")
    return claims


# --- The development initial attestation key ------------------------------------------------------

# The Secure image's, built into it as a development device's would be: SHA-256 of this text, as a
# scalar. Only its public key is used to verify, and it's written out here rather than derived,
# so that the verifier holds what a real one would.
IAK_LABEL = b"hermes qemu_cortex_m33_ns development initial attestation key"
IAK_PUBLIC = bytes.fromhex(
    "04"
    "a42b88192b6ffa2c8e9a30c67072ffa7a6408712fcd84a384b8dcd22ffed6cdb"
    "65c73a1388feb6e686969530774e82590a48655b38a744cb93537506ed6f9f44"
)


def self_test():
    """The verifier itself, against RFC 6979's P-256 key and signature of "sample", so that a
    verifier refusing everything can't pass for one that checks."""
    secret = 0xC9AFA9D845BA75166B5C215767B1D6934E50C3DB36E89B127B8A622B120F6721
    public = public_key(secret)
    assert public.hex().startswith("0460fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6"), public.hex()
    signature = bytes.fromhex(
        "efd48b2aacb6a8fd1140dd9cd45e81d69d2c877b56aaf991c34d0ea84eaf3716"
        "f7cb1c942d657c41d436c7a1b6e29f65f3e900dbb9aff4064dc4ab2f843acda8"
    )
    assert verify(public, b"sample", signature)
    assert not verify(public, b"samplf", signature)
    assert not verify(public, b"sample", signature[:63] + bytes([signature[63] ^ 1]))
    assert decode(bytes.fromhex("a201020304")) == {1: 2, 3: 4}
    assert decode(bytes.fromhex("3903e7")) == -1000
    assert decode(bytes.fromhex("1b000000e8d4a51000")) == 1000000000000
    secret = int.from_bytes(hashlib.sha256(IAK_LABEL).digest(), "big")
    assert 0 < secret < N and public_key(secret) == IAK_PUBLIC, "IAK_PUBLIC isn't the development key's"


# --- The image, and what it was loaded from ------------------------------------------------------

def loaded_region(elf_path, base, size):
    """The Non-secure image's code region as QEMU's loader leaves it: each PT_LOAD segment's file
    bytes at its physical address, and zeros elsewhere."""
    with open(elf_path, "rb") as f:
        elf = f.read()
    if elf[:4] != b"\x7fELF" or elf[4] != 1 or elf[5] != 1:
        raise SystemExit("not a 32-bit little-endian ELF")
    phoff, = struct.unpack_from("<I", elf, 28)
    phentsize, phnum = struct.unpack_from("<HH", elf, 42)
    region = bytearray(size)
    for i in range(phnum):
        p_type, p_offset, _vaddr, p_paddr, p_filesz, _memsz, _flags, _align = struct.unpack_from("<8I", elf, phoff + i * phentsize)
        if p_type != 1 or p_filesz == 0:
            continue
        if not (base <= p_paddr and p_paddr + p_filesz <= base + size):
            continue
        region[p_paddr - base : p_paddr - base + p_filesz] = elf[p_offset : p_offset + p_filesz]
    return bytes(region)


NS_CODE = (0x0020_0000, 0x0020_0000)


def run(script, challenge, timeout=120):
    """Runs the image, answers its prompt with the challenge, and returns all it printed."""
    process = subprocess.Popen(
        [script],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    timer = threading.Timer(timeout, process.kill)
    timer.start()
    lines = []
    try:
        for raw in process.stdout:
            line = raw.decode("utf-8", "replace").rstrip("\r\n")
            lines.append(line)
            print(line, flush=True)
            if "HERMES-ATTEST challenge?" in line:
                process.stdin.write(challenge.hex().encode() + b"\n")
                process.stdin.flush()
        process.wait()
    finally:
        timer.cancel()
    return process.returncode, lines


def main():
    # The image's script, which is what Bazel names, and its ELF beside it.
    script = sys.argv[1]
    elf = script[: -len(".sh")] + ".elf"
    self_test()
    challenge = secrets.token_bytes(64)
    status, lines = run(os.path.abspath(script), challenge)
    if status != 0 or not any(l.startswith("HERMES-TEST-END") for l in lines):
        raise SystemExit(f"the image didn't pass its own cases: exit {status}")
    tokens = [m.group(1) for m in (re.search(r"HERMES-ATTEST token=([0-9a-f]+)", l) for l in lines) if m]
    if len(tokens) != 1:
        raise SystemExit(f"{len(tokens)} tokens printed")
    token = bytes.fromhex(tokens[0])

    claims = check_token(token, IAK_PUBLIC)
    problems = []

    def want(condition, what):
        if not condition:
            problems.append(what)

    want(claims.get(NONCE) == challenge, "the challenge isn't echoed")
    want(claims.get(INSTANCE_ID) == b"\x01" + hashlib.sha256(IAK_PUBLIC).digest(), "the instance ID isn't the key's")
    want(claims.get(PROFILE) == "http://arm.com/psa/2.0.0", "the profile isn't PSA_2_0_0")
    want(isinstance(claims.get(CLIENT_ID), int) and claims[CLIENT_ID] < 0, "the client isn't a Non-secure one")
    want(claims.get(LIFECYCLE) == 0, "the lifecycle isn't unknown")
    want(isinstance(claims.get(BOOT_SEED), bytes) and len(claims[BOOT_SEED]) == 32, "no boot seed")
    want(isinstance(claims.get(IMPLEMENTATION_ID), bytes) and len(claims[IMPLEMENTATION_ID]) == 32, "no implementation ID")
    components = {c.get(MEASUREMENT_TYPE): c for c in claims.get(SW_COMPONENTS, []) if isinstance(c, dict)}
    want(set(components) == {"SPE", "NSPE"}, f"software components {sorted(components)}")
    expected = hashlib.sha256(loaded_region(elf, *NS_CODE)).digest()
    want(components.get("NSPE", {}).get(MEASUREMENT_VALUE) == expected, "the Non-secure image's measurement isn't the hash of what was loaded")
    want(components.get("SPE", {}).get(MEASUREMENT_VALUE) == claims.get(IMPLEMENTATION_ID), "the Secure image's measurement isn't the implementation ID")
    for c in components.values():
        want(c.get(MEASUREMENT_DESCRIPTION) == "sha-256" and len(c.get(SIGNER_ID, b"")) == 32, f"component {c.get(MEASUREMENT_TYPE)}")

    # Any one byte changed, in any of the ways that matter, and it mustn't verify.
    for at in range(len(token)):
        for flip in (0x01, 0x80):
            changed = bytearray(token)
            changed[at] ^= flip
            try:
                check_token(bytes(changed), IAK_PUBLIC)
                problems.append(f"byte {at} changed by {flip:#x} still verifies")
            except Refused:
                pass
    other = public_key(int.from_bytes(hashlib.sha256(b"another key").digest(), "big"))
    try:
        check_token(token, other)
        problems.append("another key verifies it")
    except Refused:
        pass

    if problems:
        raise SystemExit("; ".join(problems))
    print(f"PASS: a {len(token)} byte token, verified, with the challenge, this device and this image")


if __name__ == "__main__":
    main()
