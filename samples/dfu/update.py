"""The host's side of samples/dfu: tools/mcumgr's client, written from MCUmgr's documentation, uploads version
1.1.0 over SMP on the console, tests it, resets the device, and confirms it once it runs; then uploads 1.2.0,
tests it and resets twice without confirming it, so that it's reverted."""

import smp


def names(images):
    return [(image["slot"], image["version"], image["pending"], image["confirmed"], image["active"]) for image in images]


def run(m):
    first, second, third = m.read_file("v1"), m.read_file("v2"), m.read_file("v3")
    for name in ("image-0", "image-1", "image-scratch"):
        m.erase(name)
    m.place("image-0", first)

    m.boot()
    m.expect(r"dfu: MCUmgr on the console")
    client = m.smp()
    m.check(client.echo("hello") == "hello", "no echo")
    m.check(names(client.image_list()) == [(0, "1.0.0", False, True, True)], "not just the one image to start with")

    print("host: uploading 1.1.0")
    client.image_upload(second)
    listed = client.image_list()
    m.check(names(listed)[1] == (1, "1.1.0", False, False, False), f"after the upload: {listed}")
    m.check(listed[1]["hash"] == smp.image_hash(second), "the device names the upload by another hash")
    listed = client.image_test(smp.image_hash(second))
    m.check(listed[1]["pending"] and not listed[1]["permanent"], f"not pending a test: {listed}")
    print("host: resetting")
    client.reset()

    m.expect(r"dfu: running 1\.1\.0, on trial")
    m.expect(r"dfu: MCUmgr on the console")
    client = m.smp()
    listed = names(client.image_list())
    m.check(listed == [(0, "1.1.0", False, False, True), (1, "1.0.0", False, True, False)], f"on trial: {listed}")
    print("host: confirming 1.1.0")
    listed = names(client.image_confirm())
    m.check(listed[0] == (0, "1.1.0", False, True, True), f"after confirming: {listed}")
    client.reset()
    m.expect(r"dfu: running 1\.1\.0, confirmed")
    m.expect(r"dfu: MCUmgr on the console")

    # A version that's never confirmed.
    client = m.smp()
    print("host: uploading 1.2.0, and never confirming it")
    client.image_upload(third)
    client.image_test(smp.image_hash(third))
    client.reset()
    m.expect(r"dfu: running 1\.2\.0, on trial")
    m.expect(r"dfu: MCUmgr on the console")
    client = m.smp()
    try:
        client.image_upload(first)
        m.check(False, "an upload over the image to go back to was taken")
    except smp.SmpError as error:
        m.check(error.rc == 6, f"an upload over the image to go back to: rc {error.rc}")
    client.reset()
    m.expect(r"dfu: running 1\.1\.0, confirmed")
    m.expect(r"dfu: MCUmgr on the console")
    m.send(b"exit\n")
    m.wait_end()
