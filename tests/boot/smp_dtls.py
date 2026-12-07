"""MCUmgr over DTLS (MCUMGR_TRANSPORT_UDP_DTLS), through QEMU's user network, by tools/mcumgr's client with
`openssl s_client -dtls1_2` as its pipe, as Python has no DTLS: a stranger at the other end of the records.
SMP in the clear gets no answer; then an upload, a test, a reset over SMP and a confirm, each session a new
handshake; and the wrong PSK gets nothing. DESIGN.md §7.69."""

import time

import smp

PSK = ("mcumgr-host", "4d43556d677227732050534b206b6579")
WRONG = ("mcumgr-host", "00" * 16)


def refused(call):
    try:
        call()
    except (smp.SmpError, TimeoutError, Exception):  # noqa: BLE001 - any failure is the point
        return True
    return False


def run(m):
    first, second = m.read_file("v1"), m.read_file("v2")
    for name in ("image-0", "image-1", "image-scratch"):
        m.erase(name)
    m.place("image-0", first)

    m.boot()
    m.expect(r"dtls: SMP on \d+\.\d+\.\d+\.\d+:1337")

    # A client with no PSK, insisting on a certificate's suite, which the tag's certificate could have given
    # it: refused, as anyone could be that client.
    anonymous = m.smp_dtls(None, cipher="ECDHE-ECDSA-AES128-GCM-SHA256")
    m.check(refused(lambda: anonymous.echo("anyone")), "a client with no PSK taken")
    anonymous.transport.close()
    # In the clear, nothing: a DTLS server takes no SMP that isn't in a record.
    plain = m.smp_udp()
    plain.transport.socket.settimeout(3)
    try:
        plain.transport.socket.sendto(smp.packet(smp.OP_WRITE, smp.GROUP_OS, smp.OS_ECHO, {"d": "x"}, 1), plain.transport.peer)
        plain.transport.socket.recvfrom(65536)
        m.check(False, "SMP answered in the clear")
    except TimeoutError:
        pass

    client = m.smp_dtls(PSK)
    m.check(client.echo("over DTLS") == "over DTLS", "no echo")
    m.check(client.params()["buf_size"] >= 512, "a buffer too small to upload with")
    started = time.monotonic()
    client.image_upload(second)
    print(f"smp_dtls: uploaded {len(second)} bytes over DTLS in {time.monotonic() - started:.1f} s", flush=True)
    listed = client.image_list()
    m.check(listed[1]["version"] == "1.1.0" and listed[1]["hash"] == smp.image_hash(second), f"after the upload: {listed}")
    client.image_test(smp.image_hash(second))
    client.reset()
    client.transport.close()
    m.expect(r"mcuboot: swap type: test")
    m.expect(r"dtls: running 1\.1\.0, on trial")
    m.expect(r"dtls: SMP on .*")
    client = m.smp_dtls(PSK)
    client.image_confirm(smp.image_hash(second))
    client.reset()
    client.transport.close()
    m.expect(r"mcuboot: swap type: none")
    m.expect(r"dtls: running 1\.1\.0, confirmed")
    m.expect(r"dtls: SMP on .*")
    # The wrong key, last: its Finished doesn't open, which in DTLS is dropped without a word, so the server
    # waits out its handshake's timeouts for the right one, and the client gets nothing.
    wrong = m.smp_dtls(WRONG)
    m.check(refused(lambda: wrong.request(smp.OP_WRITE, smp.GROUP_OS, smp.OS_ECHO, {"d": "x"}, timeout=8)), "a wrong PSK taken")
    wrong.transport.close()
    m.send(b"exit\n")
    m.wait_end()
