"""Images that MCUboot's own imgtool signed, from the raw binaries image_sign takes out of the ELF files, booted:
padded to a whole slot with the trailer asking for a test, as imgtool's --pad leaves it, then with --confirm
for good. After the swaps, imgtool verifies what's in the primary slot, as read from the flash."""

import os


def raw(m, name):
    elf = m.file(name)
    elf = elf[: -len(".sh")] + ".elf" if elf.endswith(".sh") else elf
    out = m.path(name + ".raw")
    load = m.run_tool("image_sign", "raw", elf, out).strip()
    return out, load


def run(m):
    private, public = m.path("key.pem"), m.path("key.pub.pem")
    m.run_tool("image_sign", "pem", m.file("key"), private, public)
    slot = m.partition("image-1")[1]

    def sign(name, version, *extra):
        body, load = raw(m, name)
        out = m.path(f"{name}-{version}.bin")
        m.imgtool(
            "sign", "--key", private, "--version", version, "--header-size", "32", "--pad-header",
            "--load-addr", load, "--slot-size", hex(slot), *extra, body, out,
        )
        with open(out, "rb") as f:
            return f.read()

    first = sign("app_a", "1.0.0")
    second = sign("app_b", "2.0.0", "--pad")
    third = sign("app_a", "3.0.0", "--pad", "--confirm")
    m.check(len(second) == slot and len(third) == slot, "imgtool's --pad didn't make a whole slot")

    for name in ("image-0", "image-1", "image-scratch"):
        m.erase(name)
    m.place("image-0", first)
    m.place("image-1", second)
    m.boot()
    m.expect(r"mcuboot: swap type: test")
    m.expect(r"mcuboot: booting 2\.0\.0 .*")
    m.expect(r"app b: running 2\.0\.0, confirmed Ok\(false\), .*")
    m.expect(r"app b: ready")
    m.send(b"confirm\n")
    m.expect(r"app b: confirm Ok\(\(\)\)")
    m.send(b"exit\n")
    m.wait_end()

    m.place("image-1", third)
    m.boot()
    m.expect(r"mcuboot: swap type: perm")
    m.expect(r"mcuboot: booting 3\.0\.0 .*")
    m.expect(r"app a: running 3\.0\.0, confirmed Ok\(true\), .*")
    m.expect(r"app a: ready")
    m.send(b"exit\n")
    m.wait_end()

    primary = m.path("primary.bin")
    with open(primary, "wb") as f:
        f.write(m.read("image-0"))
    said = m.imgtool("verify", "-k", public, primary)
    m.check("Image was correctly validated" in said and "3.0.0" in said, f"imgtool says of the primary: {said}")
    os.remove(primary)
