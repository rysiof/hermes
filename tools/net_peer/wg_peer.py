"""Linux's own WireGuard, the kernel's, as the image's peer. See docs/DESIGN.md §7.79.

A WireGuard interface needs CAP_NET_ADMIN, which a user namespace gives without root: a child process makes one
with a network namespace, wg0 in it at 10.9.0.1/24, configured over netlink by pyroute2, and a UDP echo service on
10.9.0.1:7. wg0's socket is in that namespace and QEMU's slirp is outside it, so the child keeps a socket from
before it left (`outer`, which the image sends to) and one inside (`inner`, wg0's endpoint for the image), and
relays between them.

Commands, from the image: `wg-setup <image's public key> <guest port>` answers the peer's key and the outer port;
`wg-stats` what Linux says of the peer (`wg show`'s handshake and transfer); `wg-reinit` has Linux forget the
image and send it a packet, so that Linux makes the handshake with the image as responder, and answers whether
the image's echo of it came back; `wg-roam` moves Linux's side to a second outer socket, a new address to the
image, with nothing from the old one taken any more, and sends it a packet: its echo only comes back if the image
followed (the whitepaper's §2.1, roaming).
"""

import base64
import ctypes
import os
import socket
import threading
import time

CLONE_NEWUSER = 0x10000000
CLONE_NEWNET = 0x40000000


def unshare_net():
    """Into a user namespace of our own, root in it, and a network namespace of its own."""
    uid, gid = os.getuid(), os.getgid()
    os.unshare(CLONE_NEWUSER | CLONE_NEWNET)
    with open("/proc/self/setgroups", "w") as file:
        file.write("deny")
    with open("/proc/self/uid_map", "w") as file:
        file.write(f"0 {uid} 1")
    with open("/proc/self/gid_map", "w") as file:
        file.write(f"0 {gid} 1")


def child(control, outers, guest_port, image_key):
    """In the namespace: wg0, the echo service and the relay; then commands from `control`, a socketpair."""
    unshare_net()
    from pyroute2 import IPRoute, WireGuard  # pylint: disable=import-outside-toplevel

    private = os.urandom(32)
    ip = IPRoute()
    lo = ip.link_lookup(ifname="lo")[0]
    ip.link("set", index=lo, state="up")
    inner = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    inner.bind(("127.0.0.1", 0))
    inner_port = inner.getsockname()[1]
    wg = WireGuard()

    def configure():
        ip.link("add", ifname="wg0", kind="wireguard")
        index = ip.link_lookup(ifname="wg0")[0]
        ip.addr("add", index=index, address="10.9.0.1", prefixlen=24)
        wg.set(
            "wg0",
            private_key=base64.b64encode(private).decode(),
            listen_port=51820,
            peer={
                "public_key": base64.b64encode(image_key).decode(),
                "endpoint_addr": "127.0.0.1",
                "endpoint_port": inner_port,
                "allowed_ips": ["10.9.0.2/32"],
            },
        )
        ip.link("set", index=index, state="up")

    configure()
    echo = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    echo.bind(("10.9.0.1", 7))

    def echoes():
        while True:
            data, source = echo.recvfrom(65536)
            echo.sendto(data, source)

    # The outer socket in use: the first, until `roam`.
    current = [outers[0]]

    def outward():
        # From wg0 to the image, through slirp's forward of its port.
        while True:
            data, _ = inner.recvfrom(65536)
            current[0].sendto(data, ("127.0.0.1", guest_port))

    def inward(outer):
        # From the image to wg0, only through the outer socket in use.
        while True:
            data, _ = outer.recvfrom(65536)
            if outer is current[0]:
                inner.sendto(data, ("127.0.0.1", 51820))

    for target in (echoes, outward):
        threading.Thread(target=target, daemon=True).start()
    for outer in outers:
        threading.Thread(target=inward, args=(outer,), daemon=True).start()

    def probe(port):
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.bind(("10.9.0.1", 0))
        sock.settimeout(1)
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            sock.sendto(b"from linux", ("10.9.0.2", port))
            try:
                data, source = sock.recvfrom(65536)
            except socket.timeout:
                continue
            return "ok" if data == b"from linux" and source == ("10.9.0.2", port) else f"bad {data!r} {source}"
        return "no-echo"

    public = wg_public(private)
    control.sendall(f"{public.hex()} {outers[0].getsockname()[1]}\n".encode())
    reader = control.makefile("r")
    for line in reader:
        words = line.split()
        if words[0] == "stats":
            info = wg.info("wg0")[0]
            peers = info.get_attr("WGDEVICE_A_PEERS") or []
            if not peers:
                answer = "no-peer"
            else:
                peer = peers[0]
                handshake = peer.get_attr("WGPEER_A_LAST_HANDSHAKE_TIME") or {}
                seconds = handshake.get("tv_sec", 0) if isinstance(handshake, dict) else 0
                rx = peer.get_attr("WGPEER_A_RX_BYTES")
                tx = peer.get_attr("WGPEER_A_TX_BYTES")
                answer = f"handshake={int(seconds > 0)} rx={rx} tx={tx}"
        elif words[0] == "reinit":
            # Forget the image, then send to it: Linux has to make a new handshake, as initiator.
            index = ip.link_lookup(ifname="wg0")[0]
            ip.link("del", index=index)
            configure()
            answer = probe(5000)
        elif words[0] == "roam":
            current[0] = outers[1]
            answer = probe(5001)
        else:
            answer = f"unknown {words[0]}"
        control.sendall((answer + "\n").encode())


def wg_public(private):
    """X25519's public key of `private`, by the cryptography package if it's there, or by libcrypto."""
    try:
        from cryptography.hazmat.primitives.asymmetric import x25519  # pylint: disable=import-outside-toplevel
        from cryptography.hazmat.primitives import serialization  # pylint: disable=import-outside-toplevel

        key = x25519.X25519PrivateKey.from_private_bytes(private)
        return key.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
    except ImportError:
        return openssl_x25519_public(private)


def openssl_x25519_public(private):
    crypto = ctypes.CDLL("libcrypto.so.3")
    crypto.EVP_PKEY_new_raw_private_key.restype = ctypes.c_void_p
    crypto.EVP_PKEY_new_raw_private_key.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t]
    crypto.EVP_PKEY_get_raw_public_key.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.POINTER(ctypes.c_size_t)]
    key = crypto.EVP_PKEY_new_raw_private_key(1034, None, private, 32)  # NID_X25519
    out = ctypes.create_string_buffer(32)
    length = ctypes.c_size_t(32)
    if crypto.EVP_PKEY_get_raw_public_key(key, out, ctypes.byref(length)) != 1:
        raise OSError("libcrypto's X25519")
    return out.raw


class WgServices:
    def __init__(self, peer):
        self.peer = peer
        self.control = None
        self.reader = None
        self.pid = None

    def ask_child(self, line):
        self.control.sendall((line + "\n").encode())
        return self.reader.readline().strip()

    def setup(self, image_key_hex, guest_port):
        # Both outer sockets made here, in the host's namespace, before the child leaves it.
        outers = []
        for _ in range(2):
            outer = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            outer.bind(("127.0.0.1", 0))
            outers.append(outer)
        ours, theirs = socket.socketpair()
        host_port = self.peer.host_port("udp", guest_port)
        pid = os.fork()
        if pid == 0:
            ours.close()
            try:
                child(theirs, outers, host_port, bytes.fromhex(image_key_hex))
            except Exception as error:  # pylint: disable=broad-except
                try:
                    theirs.sendall(f"bad {error!r}\n".encode())
                finally:
                    os._exit(1)
            os._exit(0)
        theirs.close()
        for outer in outers:
            outer.close()
        self.pid = pid
        self.control = ours
        self.reader = ours.makefile("r")
        return self.reader.readline().strip()

    def command(self, words):
        name = words[0]
        if name == "wg-setup":
            return self.setup(words[1], int(words[2]))
        if self.control is None:
            return "bad no wg-setup yet"
        if name == "wg-stats":
            return self.ask_child("stats")
        if name == "wg-reinit":
            return self.ask_child("reinit")
        if name == "wg-roam":
            return self.ask_child("roam")
        return f"unknown {name}"
