# libusb-1.0's public header alone, from its own source: the library is the host's own.
load("@rules_cc//cc:defs.bzl", "cc_library")

cc_library(
    name = "libusb_headers",
    hdrs = ["libusb/libusb.h"],
    includes = ["libusb"],
    visibility = ["//visibility:public"],
)
