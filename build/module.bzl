"""Flags that make a program loadable by the kernel at any address."""

_COMMON = [
    "-Clink-arg=--entry=_start",
    "-Clink-arg=-zmax-page-size=4096",
]

_SHARED = _COMMON + [
    "-Crelocation-model=pic",
    "-Clink-arg=-shared",
    "-Clink-arg=-Bsymbolic",
    "-Clink-arg=--exclude-libs=ALL",
    "-Clink-arg=--no-dynamic-linker",
    # Precompiled alloc has addresses in its read-only data. The kernel fixes them up before
    # the module's memory becomes read-only, so that's not the problem it'd be on a host.
    "-Clink-arg=-znotext",
]

# Precompiled core on these targets uses absolute addressing, which no position-independent
# link can accept. So they're linked at zero, keeping the relocations for the loader.
_LINKED_AT_ZERO = _COMMON + [
    "-Clink-arg=--image-base=0",
    "-Clink-arg=--emit-relocs",
    "-Clink-arg=--no-relax",
]

MODULE_RUSTC_FLAGS = select({
    "//build/platforms:is_sim": [
        "-Cpanic=abort",
        "-Crelocation-model=pic",
        "-Clink-arg=-shared",
        "-Clink-arg=-nostartfiles",
        "-Clink-arg=-nostdlib",
        "-Clink-arg=-Wl,-Bsymbolic",
        "-Clink-arg=-Wl,--exclude-libs,ALL",
        "-Clink-arg=-Wl,--entry=_start",
        "-Clink-arg=-Wl,-z,max-page-size=4096",
    ],
    "//build/platforms:is_x86_64": _SHARED + ["-Clink-arg=--no-pie"],
    "//build/platforms:is_x86_32": _SHARED + ["-Clink-arg=--no-pie"],
    "//build/platforms:is_cortex_m": _LINKED_AT_ZERO,
    "//build/platforms:is_cortex_ar": _LINKED_AT_ZERO,
    "//build/platforms:is_riscv32": _LINKED_AT_ZERO,
    "//build/platforms:is_riscv32e": _LINKED_AT_ZERO,
    "//conditions:default": _SHARED,
})
