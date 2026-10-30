"""Rust rules that see the current Kconfig and devicetree."""

load("@rules_rust//rust:defs.bzl", "rust_binary", "rust_library")

CFG_ARGS = "//build:cfg_args"
RUSTC_CFG = ["@$(execpath {})".format(CFG_ARGS)]
CONFIG_DEPS = [
    "//build:hermes_config",
    "//build:hermes_dt",
]

def hermes_rust_library(name, srcs, deps = [], compile_data = [], rustc_flags = [], **kwargs):
    """A library compiled with this configuration's Kconfig cfgs and generated crates."""
    rust_library(
        name = name,
        srcs = srcs,
        edition = "2024",
        compile_data = compile_data + [CFG_ARGS],
        rustc_flags = rustc_flags + RUSTC_CFG,
        deps = deps + CONFIG_DEPS,
        **kwargs
    )

def hermes_rust_binary(name, srcs, deps = [], compile_data = [], rustc_flags = [], **kwargs):
    """A binary compiled with this configuration's Kconfig cfgs and generated crates."""
    rust_binary(
        name = name,
        srcs = srcs,
        edition = "2024",
        compile_data = compile_data + [CFG_ARGS],
        rustc_flags = rustc_flags + RUSTC_CFG,
        deps = deps + CONFIG_DEPS,
        **kwargs
    )
