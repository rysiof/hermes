"""A linker for targets that LLD has no support for, out of Fedora's cross binutils, so that nothing has to be installed.

Rust brings LLD, but LLD has no 32-bit SPARC and no Xtensa. Fedora builds GNU ld for both.
"""

_MIRRORS = [
    "https://dl.fedoraproject.org/pub/fedora/linux/releases/43/Everything/x86_64/os/Packages/b/",
    "https://archives.fedoraproject.org/pub/archive/fedora/linux/releases/43/Everything/x86_64/os/Packages/b/",
]

def _impl(rctx):
    rctx.download(
        url = [mirror + rctx.attr.rpm for mirror in _MIRRORS],
        output = "package.rpm",
        sha256 = rctx.attr.sha256,
    )
    result = rctx.execute(["sh", "-c", "rpm2cpio package.rpm | cpio -idm --quiet"])
    if result.return_code != 0:
        fail("extracting {}: {}".format(rctx.attr.rpm, result.stderr))
    rctx.delete("package.rpm")
    # By this name, since rustc goes by a linker's name for what its command line is like.
    rctx.symlink("usr/bin/{}-ld".format(rctx.attr.prefix), "ld")
    rctx.file("BUILD.bazel", 'exports_files(["ld"], visibility = ["//visibility:public"])\n')

rpm_binutils = repository_rule(
    implementation = _impl,
    attrs = {
        "rpm": attr.string(mandatory = True),
        "prefix": attr.string(mandatory = True),
        "sha256": attr.string(mandatory = True),
    },
)
