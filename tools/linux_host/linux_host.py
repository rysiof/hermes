"""Linux as the USB host of a Hermes device: this host's own kernel, booted in a QEMU whose `qemu-xhci`, or
another host controller of QEMU's by `--controller`, has QEMU's `usb-redir` on it, the other end of which is a
Hermes image in a QEMU of its own, speaking usbredir's usb-host half on its second UART
(`tools/qemu_runner/usbredir_peer.py`, docs/DESIGN.md §7.64). Linux
enumerates the device and binds its own class driver, `cdc_ether`, `cdc_ncm` or whichever the init script
loads, and the script then uses it with Linux's own programs. See docs/DESIGN.md §7.77.

With `--line`, what's between them is a serial line instead, and no USB: the image's second UART is Linux's
second, `/dev/ttyS1`, as for pppd (docs/DESIGN.md §7.82).

A host without what the Linux machine is made of (`/lib/modules/<release>/vmlinuz` and its modules, kernel-devel's
headers for a module built here, a program the script runs) skips: `SKIP: <what's missing>`, and exit status 0, unless the
run refuses that (tools/qemu_runner/host_tools.py).

The init script prints `LINUX: PASS` when everything it tried worked, and `LINUX: FAIL ...` otherwise; the
Linux machine's console is shown as `linux: ...` lines and the device's as `device: ...`. The run passes when
the script said PASS, nothing said FAIL or panicked, and the device printed each `--device-expect`.

Usage: linux_host.py --device <hermes_image script> --init <script> [--module name ...] [--program name ...]
       [--program-file path=file ...] [--file path=file ...] [--kmod-source name=file.c ...]
       [--device-expect line ...] [--append key=value ...] [--controller name] [--line] [--timeout seconds]
"""

import argparse
import os
import subprocess
import sys
import tempfile
import threading
import time

import host_tools
import initramfs
import usbredir_peer

PROGRAMS = [
    "bash",
    "cat",
    "cmp",
    "head",
    "insmod",
    "ip",
    "ls",
    "mount",
    "ping",
    "readlink",
    "sleep",
    "timeout",
]


def accelerator():
    """KVM where it's to be had, as Linux takes a while to start under TCG; TCG otherwise."""
    if os.access("/dev/kvm", os.R_OK | os.W_OK):
        return ["-accel", "kvm"]
    return ["-accel", "tcg"]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--device", required=True)
    parser.add_argument("--init", required=True)
    parser.add_argument("--module", action="append", default=[])
    parser.add_argument("--program", action="append", default=[])
    parser.add_argument(
        "--program-file", action="append", default=[], help="A program built here, PATH_IN_IMAGE=FILE, with its libraries."
    )
    parser.add_argument("--file", action="append", default=[], help="A file for the init script, PATH_IN_IMAGE=FILE.")
    parser.add_argument(
        "--kmod-source",
        action="append",
        default=[],
        help="A module's one C file, NAME=FILE, built here against the kernel booted and loaded after the others.",
    )
    parser.add_argument("--device-expect", action="append", default=[])
    parser.add_argument("--append", action="append", default=[])
    parser.add_argument("--controller", default="qemu-xhci", help="QEMU's USB host controller the device is on.")
    parser.add_argument("--line", action="store_true", help="Linux's /dev/ttyS1 is the device's second UART, not USB.")
    parser.add_argument("--timeout", type=float, default=240)
    args = parser.parse_args()

    scratch = tempfile.mkdtemp(prefix="linux_host.", dir=os.environ.get("TEST_TMPDIR"))
    image = os.path.join(scratch, "initramfs.gz")
    try:
        kernel = initramfs.kernel()
        built = [initramfs.build_module(name, source, scratch) for name, source in
                 (pair.split("=", 1) for pair in args.kmod_source)]
        initramfs.build(
            args.init,
            PROGRAMS + args.program,
            args.module,
            image,
            extra_files=[pair.split("=", 1) for pair in args.file],
            extra_programs=[pair.split("=", 1) for pair in args.program_file],
            extra_modules=built,
        )
    except initramfs.Missing as missing:
        # The host hasn't what's needed: a kernel image beside its modules, a module, kernel-devel's headers for
        # one built here, or one that won't build against them. Not this test's to fail; said, and passed over, if
        # the run lets it be.
        return host_tools.without(missing)

    # What `{usbredir}` stands for is a socket whose bytes are the device's second UART's, whatever they are.
    device = usbredir_peer.DevicePeer(args.device, args.device_expect)
    if args.line:
        link = ["-serial", "mon:stdio", "-serial", "unix:{usbredir}"]
    else:
        link = [
            "-device",
            f"{args.controller},id=usb",
            "-chardev",
            "socket,id=redir,path={usbredir}",
            "-device",
            "usb-redir,chardev=redir,bus=usb.0",
        ]
    command = [
        "qemu-system-x86_64",
        *accelerator(),
        "-m",
        "512",
        "-nographic",
        "-no-reboot",
        "-nic",
        "none",
        "-kernel",
        kernel,
        "-initrd",
        image,
        "-append",
        " ".join(["console=ttyS0", "panic=-1", "quiet", "loglevel=4", *args.append]),
        *link,
    ]
    command = device.substitute(command)
    print("linux host:", " ".join(command), flush=True)
    linux = subprocess.Popen(
        command,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
        bufsize=1,
        start_new_session=True,
    )
    lines = []
    said = threading.Event()

    def read():
        for line in linux.stdout:
            line = line.rstrip("\r\n")
            lines.append(line)
            print(f"linux: {line}", flush=True)
            if line.startswith("LINUX: PASS") or line.startswith("LINUX: FAIL"):
                said.set()

    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    started = time.monotonic()
    while not said.is_set() and linux.poll() is None and time.monotonic() - started < args.timeout:
        said.wait(0.5)
    # A moment for the device's last words.
    time.sleep(1.5)
    if linux.poll() is None:
        linux.terminate()
        try:
            linux.wait(10)
        except subprocess.TimeoutExpired:
            linux.kill()
            linux.wait()
    reader.join(5)
    problems = device.finish()
    if not any(line.startswith("LINUX: PASS") for line in lines):
        problems.append("Linux never said LINUX: PASS")
    for line in lines:
        if "LINUX: FAIL" in line or "Kernel panic" in line and "Attempted to kill init" not in line:
            problems.append(f"Linux said: {line}")
    if problems:
        for problem in problems:
            print(f"FAIL: {problem}", flush=True)
        return 1
    print("PASS", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
