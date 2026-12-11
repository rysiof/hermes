"""MCUmgr's file, settings, statistics and shell groups, driven from the host by tools/mcumgr's client (written from
Zephyr's MCUmgr documentation) over UDP through hostfwd, with the answers held to what Python works out for itself:
hashlib's SHA-256 and zlib's CRC-32. The errors are Zephyr's MGMT_ERR numbers: 3 EINVAL, 5 ENOENT, 6 EBADSTATE.
See docs/DESIGN.md §7.76."""

import hashlib
import random
import socket
import zlib

import smp

EINVAL, ENOENT, EBADSTATE = 3, 5, 6


class Udp:
    def __init__(self, port):
        self.peer = ("127.0.0.1", port)
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)

    def send(self, data):
        self.socket.sendto(data, self.peer)

    def receive(self, timeout):
        self.socket.settimeout(timeout)
        return self.socket.recvfrom(65536)[0]


def rc_of(call):
    try:
        call()
    except smp.SmpError as error:
        return error.rc
    return 0


def scenario(port):
    """Returns (problems, the uploaded file's CRC-32), the CRC for the image to check against what it has."""
    client = smp.Client(Udp(port))
    problems = []

    def check(ok, what):
        if not ok:
            problems.append(what)

    content = random.Random(76).randbytes(3000)
    name = "/ram/UP.BIN"
    client.fs_upload(name, content, chunk=400)
    check(client.fs_status(name) == len(content), "status says another length")
    check(client.fs_download(name) == content, "what came back isn't what went")
    sha = client.fs_hash(name, "sha256")
    check(sha["output"] == hashlib.sha256(content).digest() and sha["len"] == 3000, f"sha256: {sha}")
    crc = client.fs_hash(name, "crc32", off=1000, length=500)
    check(crc["output"] == zlib.crc32(content[1000:1500]), f"crc32 of a part: {crc}")

    # A piece for anywhere but where the upload's got to gives it up, as Zephyr's fs_mgmt does: rc 1, EUNKNOWN, which
    # is SMP version 1's FS_MGMT_ERR_FILE_OFFSET_NOT_VALID, with where it had got to as `len`.
    other = "/ram/PART.BIN"
    piece = {"name": other, "off": 0, "data": b"a" * 10, "len": 20}
    first = client.request(smp.OP_WRITE, smp.GROUP_FS, smp.FS_FILE, piece)
    try:
        client.request(smp.OP_WRITE, smp.GROUP_FS, smp.FS_FILE, {"name": other, "off": 15, "data": b"b" * 5})
        stray = None
    except smp.SmpError as error:
        stray = (error.rc, error.body.get("len"))
    check(first["off"] == 10 and stray == (1, 10), f"a stray piece: {first} {stray}")
    resumed = rc_of(lambda: client.request(smp.OP_WRITE, smp.GROUP_FS, smp.FS_FILE, {"name": other, "off": 10, "data": b"c"}))
    check(resumed == EBADSTATE, f"an upload given up, carried on: rc {resumed}")
    client.request(smp.OP_WRITE, smp.GROUP_FS, smp.FS_FILE, piece)
    over = rc_of(lambda: client.request(smp.OP_WRITE, smp.GROUP_FS, smp.FS_FILE, {"name": other, "off": 10, "data": b"c" * 11}))
    check(over == EINVAL, f"past the length: rc {over}")
    after = rc_of(lambda: client.request(smp.OP_WRITE, smp.GROUP_FS, smp.FS_FILE, {"name": other, "off": 10, "data": b"c"}))
    check(after == EBADSTATE, f"after an upload was given up: rc {after}")
    past = rc_of(lambda: client.request(smp.OP_READ, smp.GROUP_FS, smp.FS_FILE, {"name": name, "off": 3001}))
    check(past == EINVAL, f"a download from past the end: rc {past}")
    missing = rc_of(lambda: client.fs_status("/ram/NONE.BIN"))
    check(missing == ENOENT, f"a file that isn't there: rc {missing}")
    # /ram/SUB is there, so its .. entry would lead back to the file, if the path were taken as it stands.
    for bad in ("/ram/SUB/../UP.BIN", "/ram/../UP.BIN", "ram/UP.BIN", "/ram/./UP.BIN", "/ram//UP.BIN"):
        rc = rc_of(lambda bad=bad: client.fs_status(bad))
        check(rc == EINVAL, f"{bad}: rc {rc}")
        rc = rc_of(lambda bad=bad: client.request(smp.OP_WRITE, smp.GROUP_FS, smp.FS_FILE, {"name": bad, "off": 0, "data": b"x", "len": 1}))
        check(rc == EINVAL, f"an upload to {bad}: rc {rc}")

    client.settings_write("mcu/greeting", b"hello")
    check(client.settings_read("mcu/greeting") == b"hello", "a setting read back")
    client.settings_commit()
    client.settings_delete("mcu/greeting")
    gone = rc_of(lambda: client.settings_read("mcu/greeting"))
    check(gone == ENOENT, f"a deleted setting: rc {gone}")

    groups = client.stat_list()
    check("kernel" in groups and "obs" in groups, f"stat groups: {groups}")
    fields = client.stat_show("obs")
    check(fields == {"hits": 3, "level": 42}, f"the test's group: {fields}")
    check("uptime_ms" in client.stat_show("kernel"), "the kernel's group")

    output, ret = client.shell_exec(["mcumgr_test", "over", "smp"])
    check("said over smp" in output and ret == 0, f"exec: {output!r} {ret}")
    output, ret = client.shell_exec(["mcumgr_test", "long"])
    check(output.count("é") == 300 and ret == 0, f"a long answer: {len(output.encode())} bytes, {ret}")
    output, ret = client.shell_exec(["mcumgr_test", "fail"])
    check(ret == -5, f"a command's failure: {output!r} {ret}")
    output, ret = client.shell_exec(["no_such_command"])
    check(ret == -8 and "no such command" in output, f"an unknown command: {output!r} {ret}")
    return problems, zlib.crc32(content)
