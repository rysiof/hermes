# Renode 1.17.0's portable package for x86_64 Linux: a launcher, its own .NET 8 runtime beside it, and the
# platform descriptions and scripts it reads from its own directory. Its tests aren't wanted.
package(default_visibility = ["//visibility:public"])

# The launcher, with everything it needs as its data, so that a test's runfiles have the whole package.
filegroup(
    name = "bin",
    srcs = ["renode"],
    data = glob(
        ["**"],
        exclude = [
            "renode",
            "tests/**",
            "BUILD.bazel",
            "WORKSPACE",
        ],
    ),
)
