"""The host's clang, which compiles C for every board here that has a C toolchain: see docs/DESIGN.md §7.46.

Not hermetic, and said so: this finds `clang`, `llvm-ar` and `llvm-objcopy` on the host's PATH, as §11.4 lists,
and fails if any is missing or if clang is older than the version the toolchain's flags were checked against.
What the build takes from it is the compiler and the freestanding headers in its resource directory (`stddef.h`,
`stdint.h`, `stdarg.h`, `limits.h`, `float.h` and the like). No libc, no crt files, no compiler-rt and no
linker: the C library is Hermes' own, the runtime functions a compiler calls are Rust's `compiler_builtins`,
and the image is linked by rust-lld as every other image is.
"""

_MIN_MAJOR = 18

def _tool(rctx, name):
    path = rctx.which(name)
    if not path:
        fail("C on Hermes needs the host's {}, which isn't on PATH: see docs/DESIGN.md §11.4".format(name))
    return str(path)

def _impl(rctx):
    clang = _tool(rctx, "clang")
    ar = _tool(rctx, "llvm-ar")
    objcopy = _tool(rctx, "llvm-objcopy")
    result = rctx.execute([clang, "-dumpversion"])
    if result.return_code != 0:
        fail("{} -dumpversion failed: {}".format(clang, result.stderr))
    version = result.stdout.strip()
    if int(version.split(".")[0]) < _MIN_MAJOR:
        fail("clang {} is older than {}, whose flags the C toolchain was written for".format(version, _MIN_MAJOR))
    resource = rctx.execute([clang, "-print-resource-dir"]).stdout.strip()
    # The resource directory as clang reports it can have `..` in it, which Bazel's check of which
    # headers an action may include compares as text, so it's made canonical first.
    resource = str(rctx.path(resource).realpath)
    rctx.file("BUILD.bazel", 'exports_files(["defs.bzl"])\n')
    rctx.file("defs.bzl", """\"\"\"What the host's clang is, found by //build/toolchains/c:host_clang.bzl.\"\"\"

CLANG = "{clang}"
CLANG_VERSION = "{version}"
LLVM_AR = "{ar}"
LLVM_OBJCOPY = "{objcopy}"
RESOURCE_INCLUDE = "{resource}/include"
""".format(clang = clang, version = version, ar = ar, objcopy = objcopy, resource = resource))

hermes_host_clang = repository_rule(
    implementation = _impl,
    environ = ["PATH"],
    local = True,
)
