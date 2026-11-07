"""The host's GDB on the far end of the stub's UART, as serial_peer.py runs a peer: QEMU's second -serial
connects to the socket this listens on, and GDB, given the image, connects to this through a TCP port,
each byte passed between them as it comes. GDB is driven by commands that print what it found, which
this then holds to what `gdb.rs` did: a breakpoint on `gdbstub_target` reached, the PC there, the
argument as the arch passes it, `GDBSTUB_VALUE` read and then written, a step of one instruction, and
a step of the function's return, which on Arm GDB does by a breakpoint of its own where a load into the
PC goes. What went
over the line is kept in gdbstub_rsp.log, among the test's outputs.
"""

import argparse
import os
import re
import select
import shutil
import signal
import socket
import subprocess
import sys
import threading

ARGUMENT = 0xC0DE0042
BEFORE = 0x12345678
WRITTEN = 0xFEEDF00D
EM_386 = 3
EM_ARM = 40
# Where the first argument is at a function's first instruction.
ARGUMENT_EXPRESSIONS = {EM_386: "*(unsigned int *)($esp + 4)", EM_ARM: "$r0"}
# Where a return goes, at the return: gdbstub_target calls nothing, so LR is still the caller's on Arm.
RETURN_EXPRESSIONS = {EM_386: "*(unsigned int *)$esp", EM_ARM: "$lr"}
RETURN = re.compile(r"^\s+(0x[0-9a-f]+) <gdbstub_target\+\d+>:\s+(ret|pop\s+\{[^}]*pc\}|bx\s+lr|ldm\S*\s.*pc\})")
GDB_TIMEOUT = 75


def machine(image):
    with open(image, "rb") as f:
        header = f.read(20)
    return int.from_bytes(header[18:20], "little")


def return_address(gdb_path, image):
    """Where gdbstub_target returns from, by GDB's disassembly of the image alone."""
    ran = subprocess.run(
        [gdb_path, "-batch", "-nx", image, "-ex", "x/40i gdbstub_target"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        timeout=60,
    )
    for line in ran.stdout.splitlines():
        if m := RETURN.match(line):
            return int(m[1], 16)
    return None


def commands(port, arch, ret):
    report = 'printf "HERMES-GDB '
    return [
        "set pagination off",
        "set confirm off",
        "set language c",
        "set remotetimeout 20",
        f"target remote 127.0.0.1:{port}",
        report + 'stopped pc=%#x\\n", $pc',
        # Not RAM, so the stub says it can't, rather than the image faulting.
        "x/4xb 0",
        "break *gdbstub_target",
        "continue",
        report + 'at pc=%#x target=%#x\\n", $pc, &gdbstub_target',
        report + 'argument value=%#x\\n", ' + ARGUMENT_EXPRESSIONS[arch],
        report + 'read value=%#x\\n", *(unsigned int *)&GDBSTUB_VALUE',
        f"set var *(unsigned int *)&GDBSTUB_VALUE = {WRITTEN:#x}",
        report + 'written value=%#x\\n", *(unsigned int *)&GDBSTUB_VALUE',
        "x/2i $pc",
        "stepi",
        report + 'stepped pc=%#x\\n", $pc',
        "info registers",
        "delete",
        f"break *{ret:#x}",
        "continue",
        report + 'returning pc=%#x to=%#x\\n", $pc, ' + RETURN_EXPRESSIONS[arch],
        "stepi",
        report + 'returned pc=%#x\\n", $pc',
        "delete",
        "continue",
    ]


class Bridge:
    """Bytes between QEMU's end and GDB's, with a log of each direction."""

    def __init__(self, qemu, gdb, log):
        self.qemu = qemu
        self.gdb = gdb
        self.log = log

    def run(self):
        ends = {self.qemu: (self.gdb, "<"), self.gdb: (self.qemu, ">")}
        while True:
            readable, _, _ = select.select(list(ends), [], [])
            for end in readable:
                data = end.recv(4096)
                if not data:
                    return
                other, mark = ends[end]
                self.log.write(f"{mark} {data.decode('latin-1')!r}\n")
                self.log.flush()
                try:
                    other.sendall(data)
                except OSError:
                    return


def judge(output, ret):
    problems = []
    found = {}
    for line in output.splitlines():
        if m := re.search(r"HERMES-GDB (\w+) (.*)", line):
            found[m[1]] = dict(re.findall(r"(\w+)=(0x[0-9a-f]+|0)", m[2]))

    def value(step, key):
        try:
            return int(found[step][key], 16)
        except (KeyError, ValueError):
            problems.append(f"GDB said nothing of {key} at '{step}'")
            return None

    value("stopped", "pc")
    if "Cannot access memory at address 0x0" not in output:
        problems.append("GDB was let read address 0, which isn't RAM")
    pc, target = value("at", "pc"), value("at", "target")
    if pc is not None and target is not None and pc != target:
        problems.append(f"stopped at {pc:#x}, not at the breakpoint on gdbstub_target, {target:#x}")
    argument = value("argument", "value")
    if argument is not None and argument != ARGUMENT:
        problems.append(f"the argument reads as {argument:#x}, expected {ARGUMENT:#x}")
    before = value("read", "value")
    if before is not None and before != BEFORE:
        problems.append(f"GDBSTUB_VALUE reads as {before:#x}, expected {BEFORE:#x}")
    written = value("written", "value")
    if written is not None and written != WRITTEN:
        problems.append(f"GDBSTUB_VALUE reads as {written:#x} after writing {WRITTEN:#x}")
    stepped = value("stepped", "pc")
    # GDB's own disassembly says where the next instruction is: the line after the PC's.
    following = re.findall(r"^\s+(0x[0-9a-f]+) <gdbstub_target\+\d+>:", output, re.MULTILINE)
    if not following:
        problems.append("GDB didn't disassemble gdbstub_target")
    elif stepped is not None and stepped != int(following[0], 16):
        problems.append(f"a step from {target:#x} went to {stepped:#x}, not the next instruction, {following[0]}")
    returning, to = value("returning", "pc"), value("returning", "to")
    if returning is not None and returning != ret:
        problems.append(f"stopped at {returning:#x}, not at the breakpoint on the return, {ret:#x}")
    returned = value("returned", "pc")
    if returned is not None and to is not None and returned != to & ~1:
        problems.append(f"a step of the return went to {returned:#x}, not to the caller at {to:#x}")
    return problems


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--socket", required=True)
    parser.add_argument("--image", required=True)
    parser.add_argument("--data", action="append", default=[])
    args = parser.parse_args()
    # Judged once GDB's done, which is once QEMU has gone.
    signal.signal(signal.SIGTERM, lambda *_: None)

    gdb_path = shutil.which("gdb")
    if gdb_path is None:
        print("PROBLEM GDB isn't on this host")
        print("READY")
        return
    arch = machine(args.image)
    if arch not in ARGUMENT_EXPRESSIONS:
        print(f"PROBLEM no GDB commands for machine {arch}")
        print("READY")
        return
    ret = return_address(gdb_path, args.image)
    if ret is None:
        print("PROBLEM no return instruction found in gdbstub_target")
        print("READY")
        return

    line = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    line.bind(args.socket)
    line.listen(1)
    print("READY", flush=True)
    qemu, _ = line.accept()

    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.bind(("127.0.0.1", 0))
    listener.listen(1)
    port = listener.getsockname()[1]
    gdb_args = [gdb_path, "-batch", "-nx", args.image]
    for command in commands(port, arch, ret):
        gdb_args += ["-ex", command]
    gdb = subprocess.Popen(gdb_args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    lines = []

    def read_gdb():
        for out in gdb.stdout:
            lines.append(out)
            print("gdb: " + out.rstrip("\n"), flush=True)

    reader = threading.Thread(target=read_gdb, daemon=True)
    reader.start()
    listener.settimeout(30)
    try:
        to_gdb, _ = listener.accept()
    except socket.timeout:
        print("PROBLEM GDB never connected")
        gdb.kill()
        return
    log_dir = os.environ.get("TEST_UNDECLARED_OUTPUTS_DIR", os.getcwd())
    with open(os.path.join(log_dir, "gdbstub_rsp.log"), "w") as log:
        Bridge(qemu, to_gdb, log).run()
    to_gdb.close()
    qemu.close()
    try:
        gdb.wait(GDB_TIMEOUT)
    except subprocess.TimeoutExpired:
        gdb.kill()
        print("PROBLEM GDB didn't finish")
    reader.join(5)
    for problem in judge("".join(lines), ret):
        print("PROBLEM " + problem, flush=True)
    sys.stdout.flush()


if __name__ == "__main__":
    main()
