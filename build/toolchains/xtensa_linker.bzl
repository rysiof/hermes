"""Espressif's GNU ld, whose configuration for what a core is like comes from a library it's told of."""

def _impl(rctx):
    rctx.download_and_extract(url = rctx.attr.url, sha256 = rctx.attr.sha256, stripPrefix = "xtensa-esp-elf")
    # By this name, since rustc goes by a linker's name for what its command line is like. The paths are
    # absolute as a sandbox has this repository's files in their usual place.
    root = rctx.path(".")
    rctx.file(
        "ld",
        '#!/bin/sh\nXTENSA_GNU_CONFIG="{0}/lib/xtensa_esp32.so" exec "{0}/bin/xtensa-esp-elf-ld" "$@"\n'.format(root),
        executable = True,
    )
    rctx.file("BUILD.bazel", 'exports_files(["ld"], visibility = ["//visibility:public"])\n')

hermes_xtensa_linker = repository_rule(
    implementation = _impl,
    attrs = {
        "url": attr.string(mandatory = True),
        "sha256": attr.string(mandatory = True),
    },
)
