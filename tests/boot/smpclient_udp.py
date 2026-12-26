"""An update over UDP by smpclient, through QEMU's user network: what it's refused, an upload, a test, a reset over SMP
and a confirm. smpclient takes no answer with a field that isn't Zephyr's. See tools/smpclient/smpclient_update.py."""


def run(m):
    for name in ("image-0", "image-1", "image-scratch"):
        m.erase(name)
    m.place("image-0", m.read_file("v1"))

    def smpclient(*command):
        print(m.run_tool("smpclient_update", "--udp", str(m.udp_port), *command), flush=True)

    m.boot()
    m.expect(r"udp: running 1\.0\.0, .*")
    m.expect(r"udp: SMP on .*")
    smpclient("refusals")
    smpclient("update", m.file("v2"))
    m.expect(r"mcuboot: swap type: test")
    m.expect(r"udp: running 1\.1\.0, on trial")
    m.expect(r"udp: SMP on .*")
    smpclient("confirm", m.file("v2"))
    m.expect(r"mcuboot: swap type: none")
    m.expect(r"udp: running 1\.1\.0, confirmed")
    m.expect(r"udp: SMP on .*")
    m.send(b"exit\n")
    m.wait_end()
