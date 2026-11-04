"""What the bootloader won't run: nothing at all, an image signed by a key it doesn't know, one changed by a bit
after signing, and as a secondary, a damaged one, a stranger's, or an older one with downgrades refused. A
refused secondary is erased, so that it isn't asked for again, and the primary runs instead."""


def fresh(m):
    for name in ("image-0", "image-1", "image-scratch"):
        m.erase(name)


def nothing_runs(m, why):
    m.boot()
    m.expect(rf"mcuboot: nothing to boot: {why}")
    m.expect_not(r"app .*")
    m.cut_power()


def flipped(image, at):
    changed = bytearray(image)
    changed[at] ^= 0x10
    return bytes(changed)


def run(m):
    a, b, stranger = m.read_file("a_v1"), m.read_file("b_v2"), m.read_file("stranger_v2")

    fresh(m)
    nothing_runs(m, r"Boot\(NoImage\(NoImage\)\)")

    m.place("image-0", stranger)
    nothing_runs(m, r"Image\(UnknownKey\)")

    for at, why in ((0x1000, "BadHash"), (len(a) - 3, "BadSignature"), (21, "BadHash")):
        fresh(m)
        m.place("image-0", flipped(a, at))
        nothing_runs(m, rf"Image\({why}\)")

    # To be loaded over the bootloader itself, which is where its RAM starts, just past where images may go.
    # That's seen before anything's copied, so before the changed header's hash could be.
    fresh(m)
    load = int.from_bytes(a[4:8], "little") + 0x3000000
    m.place("image-0", a[:4] + load.to_bytes(4, "little") + a[8:])
    nothing_runs(m, rf"LoadAddress\({load}, \d+\)")

    # As secondaries, with a good primary: each refused, erased, and the primary run.
    for secondary, why in (
        (flipped(b, 0x2000), "BadHash"),
        (stranger, "UnknownKey"),
        (flipped(b, len(b) - 1), "BadSignature"),
        (m.read_file("a_v0_9"), "Downgrade"),
    ):
        fresh(m)
        m.place("image-0", a)
        m.place("image-1", secondary)
        m.request("image-1", permanent=True)
        m.boot()
        m.expect(r"mcuboot: swap type: perm")
        m.expect(rf"mcuboot: secondary image refused: {why}; erased")
        m.expect(r"mcuboot: booting 1\.0\.0 .*")
        m.expect(r"app a: running 1\.0\.0, confirmed Ok\(true\), .*")
        m.expect(r"app a: ready")
        m.send(b"reboot\n")
        m.expect(r"mcuboot: swap type: none")
        m.expect(r"app a: ready")
        m.send(b"exit\n")
        m.wait_end()
        m.check(m.holds("image-0", a), f"the primary changed after refusing {why}")
        m.check(m.trailer("image-1")[0] is False, f"the request is still there after refusing {why}")
        m.check(m.read("image-1", 0, 32) == b"\xff" * 32, f"the refused image's header is still there ({why})")

    # The application won't ask for a damaged one either.
    fresh(m)
    m.place("image-0", a)
    m.place("image-1", flipped(b, 0x3000))
    m.boot()
    m.expect(r"app a: ready")
    m.send(b"test\n")
    m.expect(r"app a: test Err\(Corrupt\)")
    m.send(b"exit\n")
    m.wait_end()
    m.check(m.trailer("image-1")[0] is False, "a damaged image was asked for")
