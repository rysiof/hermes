"""Power cut in the middle of a swap, by killing QEMU, with its flash file kept as it was at that moment: after
each step's line in turn, again during the recovery, at random moments, and during a revert. Each time the next
boot has to finish the swap, saying where it was, and run the right image, with both slots holding the two
images byte for byte. A cut can land a little after the line it follows, as QEMU runs on while the host reads;
a resumed swap says where it really was, which can't be before the line."""

import random
import re

RESUMED = r"mcuboot: swap \d+ \((\w+)\) of \d+ sectors resumed at step (\d+) of (\d+)"


def start(m, a, b):
    for name in ("image-0", "image-1", "image-scratch"):
        m.erase(name)
    m.place("image-0", a)
    m.place("image-1", b)
    m.request("image-1")


def finished_with(m, version, app, primary, secondary):
    m.expect(rf"mcuboot: booting {re.escape(version)} .*")
    m.expect(rf"app {app}: running {re.escape(version)}, .*")
    m.expect(rf"app {app}: ready")
    m.cut_power()
    m.check(m.holds("image-0", primary), f"after a cut, the primary doesn't hold {version}")
    m.check(m.holds("image-1", secondary), "after a cut, the secondary doesn't hold the other image")


def recover(m, a, b, least_step):
    """Boots after a cut, and says whether the cut was in the middle of the swap."""
    m.boot()
    found = m.expect(rf"{RESUMED}|mcuboot: swap type: (\w+)")
    if found[1]:
        m.check(int(found[2]) >= least_step, f"resumed at step {found[2]}, before step {least_step} had begun")
        finished_with(m, "2.0.0", "b", b, a)
        return True
    # The cut came after the swap was done, before the image confirmed itself, which is a revert.
    m.check(found[4] == "revert", f"after a cut, swap type {found[4]}")
    finished_with(m, "1.0.0", "a", a, b)
    return False


def run(m):
    a, b = m.read_file("a_v1"), m.read_file("b_v2")
    rng = random.Random(1)

    # Once uncut, to see how many steps there are.
    start(m, a, b)
    m.boot()
    sectors = int(m.expect(r"mcuboot: swap 1 \(test\) of (\d+) sectors starting")[1])
    steps = 3 * sectors + 2
    finished_with(m, "2.0.0", "b", b, a)

    middle = 0
    for step in range(steps):
        start(m, a, b)
        m.boot()
        m.cut_power_after(rf"mcuboot: step {step} of {steps}")
        middle += recover(m, a, b, step)
    print(f"power_cut: {middle} of {steps} cuts after a step's line were in the middle of the swap")
    m.check(middle >= steps // 2, f"only {middle} of {steps} cuts were in the middle of the swap")

    # Twice: once in the swap, and again in its recovery.
    for first, second in ((0, 2), (1, 4), (3, 5), (4, steps - 1)):
        start(m, a, b)
        m.boot()
        m.cut_power_after(rf"mcuboot: step {first} of {steps}")
        m.boot()
        resumed = m.expect(rf"{RESUMED}|mcuboot: swap type: \w+")
        if resumed[1] and int(resumed[2]) <= second:
            m.cut_power_after(rf"mcuboot: step {second} of {steps}")
            recover(m, a, b, second)
        else:
            m.cut_power()
            recover(m, a, b, first)

    # At random moments from the start of the swap.
    for _ in range(6):
        start(m, a, b)
        m.boot()
        m.cut_power_after(r"mcuboot: swap 1 \(test\) of \d+ sectors starting", delay=rng.uniform(0, 0.4))
        recover(m, a, b, 0)

    # During the revert of a test nobody confirmed.
    for step in (0, 3, steps - 2):
        start(m, a, b)
        m.boot()
        m.expect(r"app b: ready")
        m.send(b"reboot\n")
        m.expect(r"mcuboot: swap type: revert")
        m.cut_power_after(rf"mcuboot: step {step} of {steps}")
        m.boot()
        found = m.expect(rf"{RESUMED}|mcuboot: swap type: \w+")
        if found[1]:
            m.check(found[1] == "revert" and int(found[2]) >= step, f"resumed {found[1]} at {found[2]}")
        finished_with(m, "1.0.0", "a", a, b)
        m.check(m.trailer("image-0") == (True, 1, 1), "the old image isn't confirmed after going back")
