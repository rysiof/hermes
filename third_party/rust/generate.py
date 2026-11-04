#!/usr/bin/env python3
"""Writes crates.lock.bzl and BUILD.crates.bazel from Cargo.toml and Cargo.lock here.

Cargo only decides versions and features; Bazel builds them, from the archives crates.io serves, checked
against Cargo.lock's checksums. To change a version or a feature, edit Cargo.toml, then with a cargo new
enough for edition 2024 (rules_rust's has one, under the output base):

    cargo generate-lockfile
    cargo metadata --format-version 1 --filter-platform riscv32imac-unknown-none-elf > /tmp/metadata.json
    python3 generate.py /tmp/metadata.json

Any bare-metal triple will do for the filter: what's only for x86 or Arm is SIMD and CPU detection, which
the flags below turn off everywhere, as kernel threads don't keep vector registers.
"""

import json
import sys
import tomllib
from pathlib import Path

HERE = Path(__file__).parent

# What each build script would have said, and the portable, constant-time backends. A crate not here has
# no build script and nothing to choose.
RUSTC_FLAGS = {
    "aes": ['--cfg=aes_backend="soft"'],
    "chacha20": ['--cfg=chacha20_backend="soft"'],
    "curve25519-dalek": ['--cfg=curve25519_dalek_backend="serial"'],
    "num-traits": ["--cfg=has_total_cmp"],
    "poly1305": ['--cfg=poly1305_backend="soft"'],
    "polyval": ['--cfg=polyval_backend="soft"'],
    "sha2": ['--cfg=sha2_backend="soft"'],
}

# Flags that depend on the target, as Starlark. LLVM's Xtensa backend runs out of registers in dalek's field
# arithmetic at -O1, -O2 and -O3 ("Cannot scavenge register without an emergency spill slot"), and not at -Os.
RUSTC_FLAGS_SELECT = {
    # cmov's x86 backend is CMOV, which a Pentium hasn't got, and its only way to the portable backend is
    # `miri`, which changes nothing else in it. qemu_x86's Pentium Pro had hidden this: §7.48.
    "cmov": """select({
        "@platforms//cpu:i386": ["--cfg=miri"],
        "//conditions:default": [],
    })""",
    "curve25519-dalek": """select({
        "@platforms//cpu:aarch64": ['--cfg=curve25519_dalek_bits="64"'],
        "@platforms//cpu:riscv64": ['--cfg=curve25519_dalek_bits="64"'],
        "@platforms//cpu:x86_64": ['--cfg=curve25519_dalek_bits="64"'],
        "@platforms//cpu:xtensa": ['--cfg=curve25519_dalek_bits="32"', "-Copt-level=s"],
        "//conditions:default": ['--cfg=curve25519_dalek_bits="32"'],
    })""",
}

# Only ever a build script's, which the flags above stand in for.
BUILD_ONLY = {"autocfg", "rustc_version", "semver"}


def main(metadata_path):
    metadata = json.loads(Path(metadata_path).read_text())
    lock = tomllib.loads((HERE / "Cargo.lock").read_text())
    checksums = {(p["name"], p["version"]): p.get("checksum") for p in lock["package"]}
    packages = {p["id"]: p for p in metadata["packages"]}
    root = metadata["resolve"]["root"]

    crates = []
    rules = []
    for node in sorted(metadata["resolve"]["nodes"], key=lambda n: packages[n["id"]]["name"]):
        if node["id"] == root:
            continue
        package = packages[node["id"]]
        name = package["name"]
        if name in BUILD_ONLY:
            continue
        version = package["version"]
        checksum = checksums[(name, version)]
        crates.append(f'    "{name}": ("{version}", "{checksum}"),')

        lib = next(t for t in package["targets"] if "lib" in t["kind"])
        crate_root = str(Path(lib["src_path"]).relative_to(Path(package["manifest_path"]).parent))
        deps = []
        aliases = []
        for dep in node["deps"]:
            if all(kind["kind"] == "build" for kind in dep["dep_kinds"]):
                continue
            dep_name = packages[dep["pkg"]]["name"]
            if dep_name == "cpufeatures":
                continue
            deps.append(f'":{dep_name}"')
            if dep["name"] != dep_name.replace("-", "_"):
                aliases.append(f'":{dep_name}": "{dep["name"]}"')
        flags = " + ".join(
            part
            for part in [
                "[" + ", ".join(json.dumps(f) for f in ["--cap-lints=allow"] + RUSTC_FLAGS.get(name, [])) + "]",
                RUSTC_FLAGS_SELECT.get(name, ""),
            ]
            if part
        )
        rule = [
            "rust_library(",
            f'    name = "{name}",',
            f'    srcs = glob(["{name}/**/*.rs"]),',
            f'    compile_data = glob(["{name}/**"], exclude = ["{name}/**/*.rs"]),',
            f'    crate_features = {json.dumps(sorted(node["features"]))},',
            f'    crate_name = "{lib["name"]}",',
            f'    crate_root = "{name}/{crate_root}",',
            f'    edition = "{package["edition"]}",',
            f"    rustc_flags = {flags},",
        ]
        if aliases:
            rule.append("    aliases = {" + ", ".join(sorted(aliases)) + "},")
        if deps:
            rule.append("    deps = [" + ", ".join(sorted(deps)) + "],")
        rule.append(")")
        rules.append("\n".join(rule))

    (HERE / "crates.lock.bzl").write_text(
        '"""Generated by generate.py from Cargo.lock: the version and SHA-256 of each crate."""\n\n'
        "CRATES = {\n" + "\n".join(crates) + "\n}\n"
    )
    (HERE / "BUILD.crates.bazel").write_text(
        "# Generated by generate.py: the crates in Cargo.lock, built by Bazel. See DESIGN.md §7.37.\n\n"
        'load("@rules_rust//rust:defs.bzl", "rust_library")\n\n'
        'package(default_visibility = ["//visibility:public"])\n\n' + "\n\n".join(rules) + "\n"
    )


if __name__ == "__main__":
    main(sys.argv[1])
