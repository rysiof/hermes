# The Open POSIX Test Suite, as the Linux Test Project releases it: GPL-2.0-or-later, fetched for testing
# and never part of an image but its tests'. tests/c/opts.bzl builds each test chosen from it on its own.
load("@rules_cc//cc:cc_library.bzl", "cc_library")

exports_files(glob(["conformance/interfaces/**/*.c"]))

cc_library(
    name = "include",
    hdrs = glob(["include/*.h"]),
    includes = ["include"],
    # What tests include by relative paths: helpers beside them, and the framework some include whole.
    textual_hdrs = glob([
        "conformance/interfaces/**/*.h",
        "conformance/interfaces/testfrmw/*.c",
    ]),
    target_compatible_with = select({
        "@@//build/toolchains/c:is_enabled": [],
        "//conditions:default": ["@platforms//:incompatible"],
    }),
    visibility = ["//visibility:public"],
)
