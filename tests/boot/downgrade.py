"""The bootloader built without MCUBOOT_DOWNGRADE_PREVENTION takes an older image that the one with it refuses
(see refusals.py): the symbol changes what's built."""


def run(m):
    for name in ("image-0", "image-1", "image-scratch"):
        m.erase(name)
    m.place("image-0", m.read_file("a_v1"))
    m.place("image-1", m.read_file("a_v0_9"))
    m.request("image-1", permanent=True)
    m.boot()
    m.expect(r"mcuboot: swap type: perm")
    m.expect(r"mcuboot: booting 0\.9\.0 .*")
    m.expect(r"app a: running 0\.9\.0, confirmed Ok\(true\), .*")
    m.expect(r"app a: ready")
    m.send(b"exit\n")
    m.wait_end()
