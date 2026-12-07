"""TLS for an image to talk to, by Python's ssl module, which is OpenSSL: someone else's TLS 1.3, both ends.

Each service has its own certificate, from certs/, so that a test of what the image refuses only has to pick a
port: `tls` is an Ed25519 chain it trusts, `tls-p256` a P-256 one with an intermediate, `tls-rsa` an RSA leaf
it can't use, `tls-other` one from a CA it doesn't trust, `tls-expired` one valid only in 2020, `tls-ask` asks
for a client certificate it hasn't got, and `tls12` only speaks TLS 1.2. Each of those echoes what it's sent.
`https` is the peer's own HTTP server, and `mqtts` its broker, both on TLS.

TLS 1.2 (DESIGN.md §7.69): `tls12-p256` speaks only 1.2, with the P-256 chain and every ECDHE_ECDSA suite the
image has, CCM-8's included; `tls12-psk` only 1.2's PSK suites, knowing `hermes` by `PSK_KEY`; `tls-any` both
versions, as OpenSSL does by default.

The other way, `tls-connect` has OpenSSL connect in to a TLS server in the image, through `hostfwd`, and
`tls12-connect` the same with a mode: an OpenSSL suite of 1.2's to insist on, `psk`, or `any`. Their
ports are in the answer to `tls-ports`, as `ports` is long enough already.
"""

import os
import socket
import ssl
import threading
import zlib

CERTS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "certs")
BIND = "127.0.0.1"
# The PSK the image's tests know as "hermes".
PSK_IDENTITY = "hermes"
PSK_KEY = bytes([0x11] * 16)
# Every ECDHE_ECDSA suite of 1.2's the image has, and its PSK ones. CCM-8's 64-bit tag is below OpenSSL's
# default security level.
ECDSA_CIPHERS = "ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-ECDSA-AES256-GCM-SHA384:ECDHE-ECDSA-CHACHA20-POLY1305:ECDHE-ECDSA-AES128-CCM8:@SECLEVEL=0"
PSK_CIPHERS = "PSK-AES128-CCM8:PSK-AES128-GCM-SHA256:@SECLEVEL=0"


def cert(name):
    return os.path.join(CERTS, name)


def psk_server_context():
    """TLS 1.2's PSK suites alone, with no certificate."""
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.maximum_version = ssl.TLSVersion.TLSv1_2
    context.set_ciphers(PSK_CIPHERS)
    # An identity it doesn't know gets an empty key, which OpenSSL takes as unknown.
    context.set_psk_server_callback(lambda identity: PSK_KEY if identity == PSK_IDENTITY else b"")
    return context


def server_context(name, chain=None, tls12=False, ask=False, any_version=False, ciphers=None):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    if tls12:
        context.minimum_version = ssl.TLSVersion.TLSv1_2
        context.maximum_version = ssl.TLSVersion.TLSv1_2
    elif any_version:
        context.minimum_version = ssl.TLSVersion.TLSv1_2
    else:
        context.minimum_version = ssl.TLSVersion.TLSv1_3
    if ciphers:
        context.set_ciphers(ciphers)
    context.load_cert_chain(cert(chain or f"{name}.pem"), cert(f"{name}.key"))
    if ask:
        # Asks, and takes no answer as an answer.
        context.verify_mode = ssl.CERT_OPTIONAL
        context.load_verify_locations(cert("ca-ed25519.pem"))
    return context


class TlsServices:
    """All of it, for one peer. `service`, `http_server`, `http_handler` and `stream_bytes` are net_peer's."""

    def __init__(self, peer, service, http_server, http_handler, stream_bytes):
        self.peer = peer
        self.stream_bytes = stream_bytes
        self.lock = threading.Lock()
        # What OpenSSL agreed on, for each service's last handshake that finished.
        self.last = {}
        self.services = {}
        for name, context, handler in (
            ("tls", server_context("server-ed25519"), self.echo),
            ("tls-p256", server_context("server-p256", chain="server-p256-chain.pem"), self.echo),
            ("tls-rsa", server_context("rsa"), self.echo),
            ("tls-other", server_context("other"), self.echo),
            ("tls-expired", server_context("expired"), self.echo),
            ("tls-ask", server_context("server-ed25519", ask=True), self.echo),
            ("tls12", server_context("server-ed25519", tls12=True), self.echo),
            (
                "tls12-p256",
                server_context("server-p256", chain="server-p256-chain.pem", tls12=True, ciphers=ECDSA_CIPHERS),
                self.echo,
            ),
            ("tls12-psk", psk_server_context(), self.echo),
            ("tls-any", server_context("server-ed25519", any_version=True), self.echo),
            ("mqtts", server_context("server-ed25519"), peer.handle_mqtt),
        ):
            self.services[name] = service(peer, self.wrapping(name, context, handler))
        self.https = http_server((BIND, 0), http_handler)
        self.https.socket = server_context("server-ed25519").wrap_socket(self.https.socket, server_side=True)
        threading.Thread(target=self.https.serve_forever, daemon=True).start()

    def wrapping(self, name, context, handler):
        def handle(connection):
            with context.wrap_socket(connection, server_side=True) as tls:
                with self.lock:
                    self.last[name] = f"{tls.version()} {tls.cipher()[0]}"
                handler(tls)

        handle.__name__ = f"tls service {name}"
        return handle

    @staticmethod
    def echo(tls):
        while True:
            data = tls.recv(65536)
            if not data:
                break
            tls.sendall(data)
        # The image's close_notify has come: this is OpenSSL's.
        tls.unwrap()

    def ports(self):
        return [(name, service.port) for name, service in self.services.items()] + [
            ("https", self.https.server_address[1])
        ]

    def command(self, words):
        name = words[0]
        if name == "tls-ports":
            return " ".join(f"{service}={port}" for service, port in self.ports())
        if name == "tls-last":
            with self.lock:
                return self.last.get(words[1], "none")
        if name == "tls-openssl":
            return ssl.OPENSSL_VERSION.replace(" ", "_")
        if name == "tls-connect":
            return self.connect_in(int(words[1]), int(words[2]), int(words[3]))
        if name == "tls12-connect":
            return self.connect_in(int(words[1]), int(words[2]), int(words[3]), mode=words[4])
        return f"unknown {name}"

    def connect_in(self, guest_port, length, seed, mode=None):
        """OpenSSL as a client of the image's server: trusting only ca-ed25519, for peer.test. It sends a stream,
        has to get the same back, and then closes. With a `mode`, of TLS 1.2: an OpenSSL suite name to insist
        on, with ca-p256 trusted, `psk` for its PSK suites, or `any` for whatever both do, with ca-p256."""
        port = self.peer.host_port("tcp", guest_port)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        if mode is None:
            context.minimum_version = ssl.TLSVersion.TLSv1_3
            context.load_verify_locations(cert("ca-ed25519.pem"))
        elif mode == "psk":
            context.check_hostname = False
            context.verify_mode = ssl.CERT_NONE
            context.maximum_version = ssl.TLSVersion.TLSv1_2
            context.set_ciphers(PSK_CIPHERS)
            context.set_psk_client_callback(lambda hint: (PSK_IDENTITY, PSK_KEY))
        elif mode == "any":
            context.minimum_version = ssl.TLSVersion.TLSv1_2
            context.load_verify_locations(cert("ca-p256.pem"))
        else:
            context.maximum_version = ssl.TLSVersion.TLSv1_2
            context.set_ciphers(f"{mode}:@SECLEVEL=0")
            context.load_verify_locations(cert("ca-p256.pem"))
        sent = self.stream_bytes(length, seed)
        try:
            with socket.create_connection((BIND, port), timeout=60) as raw:
                with context.wrap_socket(raw, server_hostname="peer.test") as tls:
                    agreed = f"{tls.version()} {tls.cipher()[0]}"
                    tls.sendall(sent)
                    got = bytearray()
                    while len(got) < length:
                        chunk = tls.recv(65536)
                        if not chunk:
                            break
                        got += chunk
                    tls.unwrap()
        except (OSError, ssl.SSLError) as error:
            self.peer.problem(f"tls-connect: {error!r}")
            return "bad"
        if bytes(got) != sent:
            self.peer.problem(f"tls-connect: {length} bytes sent and {len(got)} came back different")
            return "bad"
        return f"ok {agreed.replace(' ', '_')} crc={zlib.crc32(sent):08x}"
