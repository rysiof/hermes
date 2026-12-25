"""An update over the console by smpclient, on a pseudo-terminal that's the image's UART, in between what else the image
says there. See tools/smpclient/smpclient_update.py."""


def run(m):
    for name in ("image-0", "image-1", "image-scratch"):
        m.erase(name)
    m.place("image-0", m.read_file("v1"))
    terminal = m.terminal()

    def smpclient(*command):
        print(m.run_tool("smpclient_update", "--serial", terminal, *command), flush=True)

    m.boot()
    m.expect(r"dfu: running 1\.0\.0, .*")
    m.expect(r"dfu: MCUmgr on the console")
    smpclient("refusals")
    smpclient("update", m.file("v2"))
    m.expect(r"mcuboot: swap type: test")
    m.expect(r"dfu: running 1\.1\.0, on trial")
    m.expect(r"dfu: MCUmgr on the console")
    smpclient("confirm", m.file("v2"))
    m.expect(r"mcuboot: swap type: none")
    m.expect(r"dfu: running 1\.1\.0, confirmed")
    m.expect(r"dfu: MCUmgr on the console")
    m.send(b"exit\n")
    m.wait_end()
