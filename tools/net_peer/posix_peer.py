"""Linux's side of tests/c:net, on a tap device, run by tools/qemu_runner/tap_peer.py.

    posix_peer.py

Python's servers on 192.0.2.1 and 2001:db8::1: a TCP echo on 7100, a UDP echo on 7101, and on 7102 one that
answers `late` a second and a half after a connection and closes it; 7103 is closed. dnsmasq, unprivileged in
the run's namespace, is the DNS server for `.test`: `peer.test` has both addresses, `v4only.test` only the
IPv4 one, and anything else in `.test` isn't there. A client connects in to the image's port 7200 by IPv6 until
it's listening, and says `in`. The image says `bye` to UDP port 7199 when it's done, and then this checks that
dnsmasq was asked for `peer.test`, both A and AAAA, by the image. Exits non-zero, saying why, if not so.
"""

import os
import socket
import subprocess
import sys
import threading
import time

TAP = os.environ.get("HERMES_TAP", "tap0")
HOST4 = os.environ.get("HERMES_TAP_HOST", "192.0.2.1")
HOST6 = "2001:db8::1"
GUEST4 = os.environ.get("HERMES_TAP_GUEST", "192.0.2.2")
GUEST6 = "2001:db8::2"


def serve_tcp(family, address, port, handler):
    listener = socket.socket(family, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind((address, port))
    listener.listen(8)

    def accepts():
        while True:
            connection, _ = listener.accept()
            threading.Thread(target=handler, args=(connection,), daemon=True).start()

    threading.Thread(target=accepts, daemon=True).start()


def echo(connection):
    with connection:
        while data := connection.recv(1024):
            connection.sendall(data)


def late(connection):
    with connection:
        time.sleep(1.5)
        connection.sendall(b"late")


def serve_udp(family, address, port):
    udp = socket.socket(family, socket.SOCK_DGRAM)
    udp.bind((address, port))

    def echoes():
        while True:
            data, sender = udp.recvfrom(2048)
            udp.sendto(data, sender)

    threading.Thread(target=echoes, daemon=True).start()


def connect_in():
    """Into the image, by IPv6, until it's listening."""
    deadline = time.monotonic() + 150
    while time.monotonic() < deadline:
        try:
            with socket.create_connection((GUEST6, 7200), timeout=2) as connection:
                connection.sendall(b"in")
                return True
        except OSError:
            time.sleep(0.2)
    return False


def main():
    subprocess.run(["ip", "-6", "addr", "add", f"{HOST6}/64", "dev", TAP, "nodad"], check=True)
    dnsmasq = subprocess.Popen(
        [
            "dnsmasq",
            "--no-daemon",
            "--conf-file=/dev/null",
            "--pid-file=",
            # As the namespace's root, which it otherwise leaves for "nobody", who isn't mapped there.
            "--user=root",
            "--group=root",
            f"--interface={TAP}",
            "--bind-interfaces",
            "--no-resolv",
            "--no-hosts",
            "--local=/test/",
            f"--host-record=peer.test,{HOST4},{HOST6}",
            f"--host-record=v4only.test,{HOST4}",
            "--log-queries",
            "--log-facility=-",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    lines = []

    def read():
        for line in dnsmasq.stdout:
            lines.append(line.rstrip())
            print(f"dnsmasq: {line.rstrip()}", flush=True)

    threading.Thread(target=read, daemon=True).start()
    for family, address in [(socket.AF_INET, HOST4), (socket.AF_INET6, HOST6)]:
        serve_tcp(family, address, 7100, echo)
        serve_tcp(family, address, 7102, late)
        serve_udp(family, address, 7101)
    bye = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    bye.bind((HOST4, 7199))
    bye.settimeout(60)
    problems = []
    if not connect_in():
        problems.append("never got in to the image's port 7200")
    try:
        message, sender = bye.recvfrom(64)
        if message != b"bye" or sender[0] != GUEST4:
            problems.append(f"not the image's bye: {message!r} from {sender}")
    except TimeoutError:
        problems.append("the image never said bye")
    time.sleep(0.2)
    for kind in ("A", "AAAA"):
        if not [line for line in lines if f"query[{kind}] peer.test from {GUEST4}" in line]:
            problems.append(f"dnsmasq wasn't asked for peer.test's {kind} by the image")
    dnsmasq.terminate()
    dnsmasq.wait(5)
    if problems:
        print(f"FAIL: {'; '.join(problems)}", flush=True)
        return 1
    print("ok: dnsmasq answered the image's getaddrinfo", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
