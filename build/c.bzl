"""C in an image: what it's compiled by, and how it gets into a Rust binary. See docs/DESIGN.md §7.46.

C is compiled by a toolchain of build/toolchains/c, which only resolves with `//build/toolchains/c:enabled`
set. `hermes_c` sets it, for the library it's given and everything that library depends on, and hands the
result on as `CcInfo`, which rules_rust links into the image as a static archive. The image itself is still
in the configuration without it, so it links with rust-lld alone, as every other image does.
"""

load("@rules_cc//cc:cc_library.bzl", "cc_library")
load("@rules_cc//cc/common:cc_info.bzl", "CcInfo")
load(":registry.bzl", "BOARDS", "TINY_RAM_BOARDS")

def _c_enabled_impl(_settings, _attr):
    return {"//build/toolchains/c:enabled": True}

_c_enabled = transition(
    implementation = _c_enabled_impl,
    inputs = [],
    outputs = ["//build/toolchains/c:enabled"],
)

def _hermes_c_impl(ctx):
    lib = ctx.attr.lib[0]
    return [lib[CcInfo], DefaultInfo(files = lib[DefaultInfo].files)]

hermes_c = rule(
    implementation = _hermes_c_impl,
    doc = "A cc_library compiled by the board's C toolchain, for a Rust image to depend on.",
    attrs = {
        "lib": attr.label(mandatory = True, providers = [CcInfo], cfg = _c_enabled),
    },
    provides = [CcInfo],
)

# Where C can be compiled and run: every board whose CPU has a toolchain in build/toolchains/c. Not
# `native_sim`, whose image is a Linux process linked with glibc, which has its own malloc, printf and
# pthread_create under the same names as the C library here. Not `qemu_leon3`, whose image GNU ld links
# in one pass, so C calling the Rust it's linked with would need the archives grouped, which rustc doesn't
# do. Not `qemu_xtensa`, as clang has no Xtensa target. Not the boards with 8 KiB of RAM, where C's tests don't fit.
C_UNSUPPORTED_BOARDS = ["native_sim", "qemu_leon3", "qemu_xtensa"] + TINY_RAM_BOARDS
C_BOARDS = sorted([b for b in BOARDS if b not in C_UNSUPPORTED_BOARDS])

# Only in a configuration with a C toolchain: anywhere else, such as `bazel build //...` on the host, these
# are skipped rather than compiled by the host's own toolchain against the host's headers.
C_ONLY = select({
    "//build/toolchains/c:is_enabled": [],
    "//conditions:default": ["@platforms//:incompatible"],
})

_CPP_SOURCES = (".cpp", ".cc", ".cxx")
_CPP_HEADERS = (".hpp", ".hh", ".hxx")

def is_cpp(src):
    """C++, which an image has with `CONFIG_CPP`: see docs/DESIGN.md §7.80."""
    return src.endswith(_CPP_SOURCES) or src.endswith(_CPP_HEADERS)

def is_c(src):
    """What the board's C toolchain compiles, C++ included, rather than rustc."""
    return src.endswith(".c") or src.endswith(".h") or src.endswith(".S") or is_cpp(src)

def hermes_c_library(name, srcs, hdrs = [], copts = [], defines = [], includes = [], deps = [], alwayslink = False, visibility = None):
    """C and C++ sources for an image, against Hermes' C library and headers, as `<name>`, which goes in a
    Rust binary's `deps`. `<name>_lib` is the cc_library, for other C libraries' `deps`. With C++ among
    them, its runtime and the minimal C++ library's headers come too, and the standard Kconfig chose."""
    cpp = [s for s in srcs + hdrs if is_cpp(s)]
    cc_library(
        name = name + "_lib",
        srcs = srcs,
        hdrs = hdrs,
        additional_compiler_inputs = ["//lib/cpp:std_flag"] if cpp else [],
        copts = copts,
        cxxopts = ["@$(execpath //lib/cpp:std_flag)"] if cpp else [],
        defines = defines,
        includes = includes,
        alwayslink = alwayslink,
        target_compatible_with = C_ONLY,
        tags = ["manual"],
        visibility = visibility,
        deps = deps + ["//lib/c:libc"] + (["//lib/cpp:cpp"] if cpp else []),
    )
    hermes_c(
        name = name,
        lib = ":" + name + "_lib",
        tags = ["manual"],
        visibility = visibility,
    )

def check_c_boards(name, boards):
    for board in boards:
        if board in C_UNSUPPORTED_BOARDS:
            fail("{}: {} has no C toolchain: see C_UNSUPPORTED_BOARDS in build/c.bzl".format(name, board))
