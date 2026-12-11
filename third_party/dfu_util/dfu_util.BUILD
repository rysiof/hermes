# dfu-util from its own source, as its makefile builds it, by the host's C compiler, linked against the host's
# own libusb-1.0, so that it runs in the Linux machine tools/linux_host makes from what's installed here.
#
# configure's config.h is written here as it gives it for Linux.
load("@rules_cc//cc:defs.bzl", "cc_binary", "cc_library")

genrule(
    name = "config_h",
    outs = ["config.h"],
    cmd = "\n".join([
        "cat > $@ <<'EOF'",
        "#define HAVE_UNISTD_H 1",
        "#define HAVE_SYSEXITS_H 1",
        "#define HAVE_NANOSLEEP 1",
        "#define HAVE_ERR 1",
        "#define PACKAGE_VERSION \"0.11\"",
        "#define PACKAGE_STRING \"dfu-util 0.11\"",
        "#define PACKAGE_BUGREPORT \"http://sourceforge.net/p/dfu-util/tickets/\"",
        "EOF",
    ]),
)

cc_library(
    name = "config",
    hdrs = [":config_h"],
    includes = ["."],
)

cc_binary(
    name = "dfu-util",
    srcs = [
        "src/dfu.c",
        "src/dfu_file.c",
        "src/dfu_load.c",
        "src/dfu_util.c",
        "src/dfuse.c",
        "src/dfuse_mem.c",
        "src/main.c",
        "src/quirks.c",
    ] + glob(["src/*.h"]),
    copts = [
        "-w",
        "-DHAVE_CONFIG_H",
    ],
    # The host's libusb by its soname: there's no libusb-1.0.so to link by -lusb-1.0 without libusb-devel.
    linkopts = ["-l:libusb-1.0.so.0"],
    visibility = ["//visibility:public"],
    deps = [
        ":config",
        "@libusb_headers",
    ],
)
