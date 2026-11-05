#!/usr/bin/env python3
"""Says what to lint of the samples, and with what, for ci/lint.sh: a line per board and configuration,
of the board, the image's conf and overlay labels or "-", and the binaries to build with them.

A sample's binaries are built only through its images, which say the board and the configuration, so
`//samples/...` alone reaches none of them. Each is linted as three of its images build it, where it has
them: on the simulator, on the first QEMU board, and on Cortex-M0, which has no atomic read-modify-write,
so that code for it takes another path. A sample with none of those, only for boards Renode runs, is linted as
its first image builds it.
"""

import collections
import re
import subprocess

FIELD = re.compile(r'^\s+(name|board|binary|conf|overlay) = "([^"]*)",$')


def images():
    output = subprocess.run(
        ["bazel", "query", 'kind("_hermes_image", //samples/...)', "--output=build"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    image = {}
    for line in output.splitlines():
        if m := FIELD.match(line):
            image[m[1]] = m[2]
        elif line == ")" and image:
            yield image
            image = {}


def main():
    modules = subprocess.run(
        ["bazel", "query", 'kind("rust_binary", //samples/...) except attr(name, "_bin$", //samples/...)'],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.split()
    chosen = collections.OrderedDict()
    seen_on_qemu = set()
    linted = set()
    all_images = list(images())

    def choose(image):
        key = (image["board"], image["conf"] or "-", image["overlay"] or "-")
        chosen.setdefault(key, set()).add(image["binary"])
        linted.add(image["binary"])
        # A package's modules are built for the boards its images are.
        package = image["binary"].split(":")[0]
        chosen[key].update(m for m in modules if m.split(":")[0] == package)

    for image in all_images:
        binary, board = image["binary"], image["board"]
        first_qemu = board.startswith("qemu_") and binary not in seen_on_qemu
        if first_qemu:
            seen_on_qemu.add(binary)
        if first_qemu or board in ("native_sim", "qemu_cortex_m0"):
            choose(image)
    # A sample only for real boards, as Bluetooth's are for the nRF52840 DK on Renode, on its first.
    for image in all_images:
        if image["binary"] not in linted:
            choose(image)
    for (board, conf, overlay), targets in chosen.items():
        print(board, conf, overlay, *sorted(targets))


if __name__ == "__main__":
    main()
