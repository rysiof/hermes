# libusb-1.0 from its own source, its Linux backend (usbfs, and netlink for hot-plug), as its configure builds it
# for Linux; config.h is written here as configure gives it there. Linked into dfu-util, so that nothing of the
# host's libusb is needed.
load("@rules_cc//cc:defs.bzl", "cc_library")

genrule(
    name = "config_h",
    outs = ["config/config.h"],
    cmd = "\n".join([
        "cat > $@ <<'EOF'",
        "#define _GNU_SOURCE 1",
        "#define DEFAULT_VISIBILITY __attribute__ ((visibility (\"default\")))",
        "#define PRINTF_FORMAT(a, b) __attribute__ ((__format__ (__printf__, a, b)))",
        "#define PLATFORM_POSIX 1",
        "#define HAVE_PIPE2 1",
        "#define HAVE_PTHREAD_SETNAME_NP 1",
        "#define HAVE_ASM_TYPES_H 1",
        "#define HAVE_SYS_TIME_H 1",
        "#define HAVE_CLOCK_GETTIME 1",
        "#define HAVE_PTHREAD_CONDATTR_SETCLOCK 1",
        "#define HAVE_EVENTFD 1",
        "#define HAVE_TIMERFD 1",
        "#define ENABLE_LOGGING 1",
        "EOF",
    ]),
)

cc_library(
    name = "config",
    hdrs = [":config_h"],
    includes = ["config"],
)

cc_library(
    name = "libusb",
    srcs = [
        "libusb/core.c",
        "libusb/descriptor.c",
        "libusb/hotplug.c",
        "libusb/io.c",
        "libusb/os/events_posix.c",
        "libusb/os/linux_netlink.c",
        "libusb/os/linux_usbfs.c",
        "libusb/os/threads_posix.c",
        "libusb/strerror.c",
        "libusb/sync.c",
    ] + glob([
        "libusb/*.h",
        "libusb/os/*.h",
    ]),
    hdrs = ["libusb/libusb.h"],
    copts = [
        "-w",
        "-DHAVE_CONFIG_H",
    ],
    includes = [
        "libusb",
        "libusb/os",
    ],
    linkopts = ["-pthread"],
    visibility = ["//visibility:public"],
    deps = [":config"],
)
