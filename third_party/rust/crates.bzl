"""One repository holding every crate in Cargo.lock, each in a directory of its own name."""

load(":crates.lock.bzl", "CRATES")

def _hermes_crates_impl(ctx):
    for name, (version, sha256) in CRATES.items():
        ctx.download_and_extract(
            url = "https://static.crates.io/crates/{0}/{0}-{1}.crate".format(name, version),
            sha256 = sha256,
            type = "tar.gz",
            strip_prefix = "{}-{}".format(name, version),
            output = name,
        )

        # A crate's own BUILD files, if it ships any, would cut its sources off from the glob.
        for leftover in ["BUILD", "BUILD.bazel"]:
            ctx.delete("{}/{}".format(name, leftover))
    ctx.symlink(ctx.attr.build_file, "BUILD.bazel")

hermes_crates = repository_rule(
    implementation = _hermes_crates_impl,
    attrs = {
        "build_file": attr.label(default = "//third_party/rust:BUILD.crates.bazel"),
    },
    doc = "The crates in third_party/rust/Cargo.lock, from crates.io, checked against its checksums.",
)
