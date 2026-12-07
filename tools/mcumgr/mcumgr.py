"""MCUmgr from the command line, on smp.py: for a device on a serial line, or on UDP.

    mcumgr.py --serial /dev/pts/3 echo hello
    mcumgr.py --serial /dev/pts/3 image list
    mcumgr.py --serial /dev/pts/3 image upload signed.bin
    mcumgr.py --serial /dev/pts/3 image test <hash in hex>
    mcumgr.py --serial /dev/pts/3 image confirm [<hash in hex>]
    mcumgr.py --udp 127.0.0.1:1337 reset
    mcumgr.py --dtls 127.0.0.1:1337 --psk device-7:00112233445566778899aabbccddeeff echo hello

A QEMU console as `-serial pty` gives a /dev/pts to point this at.
"""

import argparse
import os
import select
import socket
import sys
import termios
import time

import smp


class Serial:
    """A tty, raw, with SMP's lines picked out of whatever else comes."""

    def __init__(self, path):
        self.fd = os.open(path, os.O_RDWR | os.O_NOCTTY)
        attributes = termios.tcgetattr(self.fd)
        attributes[0] = attributes[1] = attributes[3] = 0
        attributes[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
        termios.tcsetattr(self.fd, termios.TCSANOW, attributes)
        self.pending = b""
        self.reassembler = smp.Reassembler()

    def send(self, data):
        for line in smp.frames(data):
            os.write(self.fd, line)

    def receive(self, timeout):
        deadline = time.monotonic() + timeout
        while True:
            while b"\n" in self.pending:
                line, self.pending = self.pending.split(b"\n", 1)
                if (whole := self.reassembler.feed(line)) is not None:
                    return whole
            if time.monotonic() > deadline:
                raise TimeoutError("no answer")
            ready, _, _ = select.select([self.fd], [], [], 0.1)
            if ready:
                self.pending += os.read(self.fd, 4096)


class Udp:
    def __init__(self, address):
        host, port = address.rsplit(":", 1)
        self.peer = (host, int(port))
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)

    def send(self, data):
        self.socket.sendto(data, self.peer)

    def receive(self, timeout):
        self.socket.settimeout(timeout)
        return self.socket.recvfrom(65536)[0]


def main():
    parser = argparse.ArgumentParser()
    where = parser.add_mutually_exclusive_group(required=True)
    where.add_argument("--serial")
    where.add_argument("--udp")
    where.add_argument("--dtls", help="host:port, through openssl s_client -dtls1_2")
    parser.add_argument("--psk", help="identity:hexkey, for --dtls")
    parser.add_argument("command", nargs="+")
    args = parser.parse_args()
    if args.dtls:
        transport = smp.OpensslDtls(args.dtls, psk=tuple(args.psk.split(":", 1)) if args.psk else None)
    else:
        transport = Serial(args.serial) if args.serial else Udp(args.udp)
    client = smp.Client(transport)
    command = args.command
    if command[0] == "echo":
        print(client.echo(" ".join(command[1:])))
    elif command[0] == "reset":
        client.reset()
    elif command[:2] == ["image", "list"]:
        for image in client.image_list():
            flags = [name for name in ("bootable", "pending", "confirmed", "active", "permanent") if image.get(name)]
            print(f"slot {image['slot']} {image['version']} {image['hash'].hex()} {' '.join(flags)}")
    elif command[:2] == ["image", "upload"]:
        with open(command[2], "rb") as f:
            image = f.read()
        client.image_upload(image, progress=lambda done, total: print(f"\r{done}/{total}", end="", file=sys.stderr))
        print(file=sys.stderr)
    elif command[:2] == ["image", "test"]:
        client.image_test(bytes.fromhex(command[2]))
    elif command[:2] == ["image", "confirm"]:
        client.image_confirm(bytes.fromhex(command[2]) if len(command) > 2 else None)
    elif command[:2] == ["image", "erase"]:
        client.image_erase()
    else:
        parser.error(f"don't know {' '.join(command)!r}")


if __name__ == "__main__":
    main()
