"""MCUmgr over UDP, through QEMU's user network, by tools/mcumgr's client: what the device answers to what it
shouldn't take, and then an upload, a test, a reset over SMP and a confirm, as on the console. The errors are
Zephyr's MGMT_ERR numbers: 3 EINVAL, 5 ENOENT, 6 EBADSTATE, 8 ENOTSUP, 9 ECORRUPT."""

import hashlib

import smp


def rc_of(m, call):
    try:
        call()
    except smp.SmpError as error:
        return error.rc
    m.check(False, "taken, when it should have been refused")


def run(m):
    first, second = m.read_file("v1"), m.read_file("v2")
    for name in ("image-0", "image-1", "image-scratch"):
        m.erase(name)
    m.place("image-0", first)

    m.boot()
    m.expect(r"udp: SMP on \d+\.\d+\.\d+\.\d+:1337")
    client = m.smp_udp()
    m.check(client.echo("over UDP") == "over UDP", "no echo")
    m.check(client.params()["buf_size"] >= 512, "a buffer too small to upload with")

    m.check(rc_of(m, lambda: client.request(smp.OP_READ, 99, 0, {})) == 8, "an unknown group")
    m.check(rc_of(m, lambda: client.image_test(bytes(32))) == 5, "testing an image that isn't there")
    m.check(rc_of(m, lambda: client.image_test(smp.image_hash(first))) == 6, "testing the running image")
    m.check(rc_of(m, lambda: client.request(smp.OP_WRITE, smp.GROUP_IMAGE, smp.IMAGE_UPLOAD, {"off": 0, "data": b"not an image", "len": 12})) == 3, "an upload that's no image")

    # An upload whose whole-file SHA-256 doesn't match is dropped.
    body = {"off": 0, "data": second, "len": len(second), "sha": hashlib.sha256(b"something else").digest()}
    small = dict(body, data=second[:600])
    client.request(smp.OP_WRITE, smp.GROUP_IMAGE, smp.IMAGE_UPLOAD, small)
    offset = 600
    rc = None
    while offset < len(second):
        try:
            answer = client.request(smp.OP_WRITE, smp.GROUP_IMAGE, smp.IMAGE_UPLOAD, {"off": offset, "data": second[offset : offset + 800]})
            offset = answer["off"]
        except smp.SmpError as error:
            rc = error.rc
            break
    m.check(rc == 9, f"an upload whose hash is wrong: rc {rc}")
    m.check(len(client.image_list()) == 1, "an upload whose hash is wrong is listed")

    client.image_upload(second)
    listed = client.image_list()
    m.check(listed[1]["version"] == "1.1.0" and listed[1]["hash"] == smp.image_hash(second), f"after the upload: {listed}")
    client.image_test(smp.image_hash(second))
    client.reset()
    m.expect(r"mcuboot: swap type: test")
    m.expect(r"udp: running 1\.1\.0, on trial")
    m.expect(r"udp: SMP on .*")
    client = m.smp_udp()
    m.check(rc_of(m, lambda: client.image_erase()) == 6, "erasing the image to go back to")
    client.image_confirm(smp.image_hash(second))
    client.reset()
    m.expect(r"mcuboot: swap type: none")
    m.expect(r"udp: running 1\.1\.0, confirmed")
    m.expect(r"udp: SMP on .*")
    m.send(b"exit\n")
    m.wait_end()
