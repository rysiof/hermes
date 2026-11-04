# eyalroz/printf 6.2.0, MIT: the formatting under lib/c's printf family. Its own names, printf_ and the rest,
# not the standard ones, which lib/c/libc/stdio.c defines on top, through vfctprintf, so that a whole line
# goes to the console at once.
load("@rules_cc//cc:cc_library.bzl", "cc_library")

cc_library(
    name = "printf",
    srcs = ["src/printf/printf.c"],
    hdrs = ["src/printf/printf.h"],
    # Its defaults, of which one differs from a hosted libc's: %f of 1e9 or more is printed as %e would.
    copts = ["-ffreestanding"],
    includes = ["src"],
    # For lib/c's <stdarg.h>, which x86_64's doubles through `...` need.
    deps = ["@@//lib/c:headers"],
    target_compatible_with = select({
        "@@//build/toolchains/c:is_enabled": [],
        "//conditions:default": ["@platforms//:incompatible"],
    }),
    visibility = ["//visibility:public"],
)
