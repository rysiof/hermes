#!/usr/bin/env python3
"""Says what to lint of the samples, and with what, for ci/lint.sh: a line per board and configuration,
of the board, the image's conf and overlay labels or "-", and the binaries to build with them.

A sample's binaries are built only through its images, which say the board and the configuration, so
`//samples/...` alone reaches none of them. Each is linted as three of its images build it, where it has
them: on the simulator, on the first QEMU board, and on Cortex-M0, which has no atomic read-modify-write,
so that code for it takes another path.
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
    all_images = list(images())
    # An image only for boards Renode runs, as samples/lowpan's are, is linted on the first of them.
    linted = {i["binary"] for i in all_images if i["board"].startswith("qemu_") or i["board"] in ("native_sim", "qemu_cortex_m0")}
    for image in all_images:
        binary, board = image["binary"], image["board"]
        if binary not in linted:
            linted.add(binary)
            key = (board, image["conf"] or "-", image["overlay"] or "-")
            chosen.setdefault(key, set()).add(binary)
            continue
        first_qemu = board.startswith("qemu_") and binary not in seen_on_qemu
        if first_qemu:
            seen_on_qemu.add(binary)
        if first_qemu or board in ("native_sim", "qemu_cortex_m0"):
            key = (image["board"], image["conf"] or "-", image["overlay"] or "-")
            chosen.setdefault(key, set()).add(binary)
            # A package's modules are built for the boards its images are.
            package = binary.split(":")[0]
            chosen[key].update(m for m in modules if m.split(":")[0] == package)
    for (board, conf, overlay), targets in chosen.items():
        print(board, conf, overlay, *sorted(targets))


if __name__ == "__main__":
    main()
