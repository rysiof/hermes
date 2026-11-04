# EEMBC's CoreMark 1.01, Apache-2.0 with EEMBC's terms, built as its Linux ports have it, unchanged: the
# 32-bit port on 32-bit boards and the 64-bit one on 64-bit boards, as the first's ee_ptr_int holds 32 bits.
# Two contexts on pthreads, data from malloc, time from clock_gettime(CLOCK_REALTIME): see samples/coremark.
load("@rules_cc//cc:cc_library.bzl", "cc_library")

cc_library(
    name = "coremark",
    srcs = [
        "core_list_join.c",
        "core_main.c",
        "core_matrix.c",
        "core_state.c",
        "core_util.c",
    ] + select({
        "@@//build/platforms:is_arm64": ["linux64/core_portme.c", "linux64/core_portme.h"],
        "@@//build/platforms:is_riscv64": ["linux64/core_portme.c", "linux64/core_portme.h"],
        "@@//build/platforms:is_x86_64": ["linux64/core_portme.c", "linux64/core_portme.h"],
        "//conditions:default": ["linux/core_portme.c", "linux/core_portme.h"],
    }),
    hdrs = ["coremark.h"],
    copts = [
        "-DFLAGS_STR=\\\"-O2\\\"",
        "-DMULTITHREAD=2",
        "-DUSE_PTHREAD=1",
        # Its own code, as it is: what it's careless about isn't for this build to fix.
        "-w",
    ],
    includes = ["."] + select({
        "@@//build/platforms:is_arm64": ["linux64"],
        "@@//build/platforms:is_riscv64": ["linux64"],
        "@@//build/platforms:is_x86_64": ["linux64"],
        "//conditions:default": ["linux"],
    }),
    target_compatible_with = select({
        "@@//build/toolchains/c:is_enabled": [],
        "//conditions:default": ["@platforms//:incompatible"],
    }),
    visibility = ["//visibility:public"],
    deps = ["@@//lib/c:libc"],
)
