"""A Rust toolchain for one target, around the one compiler this repository uses."""

load("@rules_rust//rust:toolchain.bzl", "rust_stdlib_filegroup", "rust_toolchain")
load(":core.bzl", "rustc_core")

_TOOLS = "@hermes_bare_metal__riscv32imac-unknown-none-elf__stable_tools//:"

def hermes_toolchain(name, triple, constraints, flags = [], linker = _TOOLS + "rust-lld", link_flags = [], rust_std = None):
    """`rust_std` is a prebuilt `core`, for a target that has one. Otherwise, it's made from source."""
    if not rust_std:
        rustc_core(
            name = "core_" + name,
            flags = flags,
            rustc = _TOOLS + "rustc",
            rustc_lib = _TOOLS + "rustc_lib",
            target = triple,
        )
        rust_stdlib_filegroup(
            name = "std_" + name,
            srcs = [":core_" + name],
        )
        rust_std = ":std_" + name
    rust_toolchain(
        name = name + "_impl",
        binary_ext = "",
        cargo = _TOOLS + "cargo",
        cargo_clippy = _TOOLS + "cargo_clippy_bin",
        channel = "stable",
        clippy_driver = _TOOLS + "clippy_driver_bin",
        default_edition = "2024",
        dylib_ext = ".so",
        exec_triple = "x86_64-unknown-linux-gnu",
        extra_rustc_flags = flags + link_flags,
        linker = linker,
        linker_type = "direct",
        llvm_cov = _TOOLS + "llvm_cov_bin",
        llvm_lib = _TOOLS + "llvm_lib",
        llvm_profdata = _TOOLS + "llvm_profdata_bin",
        rust_doc = _TOOLS + "rustdoc",
        rust_objcopy = _TOOLS + "rust-objcopy",
        rust_std = rust_std,
        rustc = _TOOLS + "rustc",
        rustc_lib = _TOOLS + "rustc_lib",
        rustfmt = _TOOLS + "rustfmt_bin",
        staticlib_ext = ".a",
        stdlib_linkflags = [],
        target_triple = triple,
        version = "1.99.1",
    )
    native.toolchain(
        name = name,
        exec_compatible_with = [
            "@platforms//cpu:x86_64",
            "@platforms//os:linux",
        ],
        target_compatible_with = constraints + ["@platforms//os:none"],
        target_settings = ["@rules_rust//rust/toolchain/channel:stable"],
        toolchain = ":" + name + "_impl",
        toolchain_type = "@rules_rust//rust:toolchain",
    )
