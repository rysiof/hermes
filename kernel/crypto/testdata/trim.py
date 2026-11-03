#!/usr/bin/env python3
"""Cuts NIST's CAVP response files down to what this crate can be asked to do, and what's worth keeping.

    trim.py <directory the zips were unpacked into> <this directory>

From https://csrc.nist.gov/projects/cryptographic-algorithm-validation-program: shabytetestvectors.zip,
gcmtestvectors.zip and drbgtestvectors.zip, the last with drbgvectors_pr_false.zip and
drbgvectors_no_reseed.zip unpacked inside it, the second into `no_reseed/`. Nothing in a kept case is
changed, so each is still NIST's own.
"""

import os
import sys


def sections(text):
    """Each run of `[...]` lines and the cases under it, as (header lines, [case lines])."""
    header, cases, case = [], [], []
    out = []
    for line in text.splitlines():
        line = line.rstrip()
        if line.startswith("["):
            if case:
                cases.append(case)
                case = []
            if cases:
                out.append((header, cases))
                header, cases = [], []
            header.append(line)
        elif not line:
            if case:
                cases.append(case)
                case = []
        elif not line.startswith("#"):
            case.append(line)
    if case:
        cases.append(case)
    if header or cases:
        out.append((header, cases))
    return out


def write(path, kept, source):
    with open(path, "w") as file:
        file.write(f"# Cases from NIST CAVP's {source}, unchanged, cut down by trim.py.\n\n")
        for header, cases in kept:
            file.write("\n".join(header) + "\n\n")
            for case in cases:
                file.write("\n".join(case) + "\n\n")


def keep(source, path, test, count):
    with open(source) as file:
        text = file.read()
    kept = [(header, cases[:count]) for header, cases in sections(text) if test(header)]
    write(path, kept, os.path.basename(source))


def main(nist, here):
    sha = os.path.join(nist, "shabytetestvectors")
    for name in ["SHA256", "SHA384", "SHA512"]:
        keep(os.path.join(sha, f"{name}ShortMsg.rsp"), os.path.join(here, f"{name}ShortMsg.rsp"), lambda _: True, 1000)
        keep(os.path.join(sha, f"{name}LongMsg.rsp"), os.path.join(here, f"{name}LongMsg.rsp"), lambda _: True, 6)
        keep(os.path.join(sha, f"{name}Monte.rsp"), os.path.join(here, f"{name}Monte.rsp"), lambda _: True, 1000)

    # Only 96-bit nonces and 128-bit tags are offered, which is all TLS uses.
    def gcm(header):
        return "[IVlen = 96]" in header and "[Taglen = 128]" in header

    for kind in ["EncryptExtIV", "Decrypt"]:
        for bits in ["128", "256"]:
            name = f"gcm{kind}{bits}.rsp"
            keep(os.path.join(nist, name), os.path.join(here, name), gcm, 4)

    def sha256(header):
        return "[SHA-256]" in header

    keep(os.path.join(nist, "HMAC_DRBG.rsp"), os.path.join(here, "HMAC_DRBG_reseed.rsp"), sha256, 4)
    keep(
        os.path.join(nist, "no_reseed", "HMAC_DRBG.rsp"),
        os.path.join(here, "HMAC_DRBG_no_reseed.rsp"),
        sha256,
        4,
    )


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
