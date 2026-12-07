"""DTLS 1.2 for an image to talk to: `openssl s_server -dtls1_2` and `s_client -dtls1_2`, OpenSSL's own tools, as
Python's ssl module has no DTLS. Between each and the image is a relay of this module's, which can lose
datagrams by number, so that retransmission is shown through QEMU and not only in a model. DESIGN.md §7.69.

    dtls-server <mode> <lose>      starts s_server and its relay: answers the relay's port
    dtls-server-said               what s_server said it agreed on, and what the relay did
    dtls-client <port> <mode> <lose>  s_client through a relay to the image's server, on `hostfwd`: it types
                                   a line, and has to get the same back

A mode is an OpenSSL suite name of 1.2's, with the P-256 chain, or `psk` for PSK-AES128-CCM8 with `hermes`'s
key. `lose` is `-` or a comma-separated list of `i<n>` and `o<n>`: the image's nth datagram to OpenSSL, or
OpenSSL's nth to the image, counted from 0, lost. s_server echoes each line the image sends
that starts with `hermes`, which this module types back in for it.
"""

import os
import select
import socket
import subprocess
import threading
import time

CERTS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "certs")
PSK_IDENTITY = "hermes"
PSK_HEX = "11" * 16
BIND = "127.0.0.1"


def cert(name):
    return os.path.join(CERTS, name)


def openssl_args(mode):
    if mode == "psk":
        return ["-psk", PSK_HEX, "-psk_identity", PSK_IDENTITY, "-cipher", "PSK-AES128-CCM8:@SECLEVEL=0"]
    return ["-cipher", f"{mode}:@SECLEVEL=0"]


def free_udp_port():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
        probe.bind((BIND, 0))
        return probe.getsockname()[1]


class Relay:
    """Datagrams between whoever sends first to `socket` and `to`, each way counted and labelled, and those the
    test names lost: `near` labels what comes to `socket`, `far` what comes back from `to`."""

    def __init__(self, to, lose, near, far):
        self.to = to
        self.near, self.far = near, far
        self.source = None
        self.lose = set(lose)
        self.counts = {near: 0, far: 0}
        self.lost = []
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.socket.bind((BIND, 0))
        self.inner = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.inner.bind((BIND, 0))
        self.port = self.socket.getsockname()[1]
        self.stopped = False
        threading.Thread(target=self.run, daemon=True).start()

    def run(self):
        while not self.stopped:
            ready, _, _ = select.select([self.socket, self.inner], [], [], 0.2)
            for sock in ready:
                data, source = sock.recvfrom(65536)
                if sock is self.socket:
                    self.source = source
                    self.forward(self.near, data, self.inner, self.to)
                elif self.source is not None:
                    self.forward(self.far, data, self.socket, self.source)

    def forward(self, way, data, sock, to):
        number = self.counts[way]
        self.counts[way] += 1
        if f"{way}{number}" in self.lose:
            self.lost.append(f"{way}{number}")
            return
        sock.sendto(data, to)

    def report(self):
        return f"image={self.counts['i']} openssl={self.counts['o']} lost={','.join(self.lost) or '-'}"

    def stop(self):
        self.stopped = True


def parse_lose(text):
    return [] if text == "-" else text.split(",")


class DtlsServices:
    def __init__(self, peer):
        self.peer = peer
        self.server = None
        self.relay = None
        self.output = ""
        self.lock = threading.Lock()

    def command(self, words):
        name = words[0]
        if name == "dtls-server":
            return self.start_server(words[1], parse_lose(words[2]))
        if name == "dtls-server-said":
            return self.server_said()
        if name == "dtls-client":
            return self.run_client(int(words[1]), words[2], parse_lose(words[3]))
        return f"unknown {name}"

    def start_server(self, mode, lose):
        """s_server on a port of its own, and the relay in front of it, whose port is the answer."""
        if self.server is not None:
            self.server.kill()
            self.server.wait()
        if self.relay is not None:
            self.relay.stop()
        port = free_udp_port()
        args = ["openssl", "s_server", "-dtls1_2", "-accept", f"{BIND}:{port}", "-naccept", "1", "-timeout"]
        if mode == "psk":
            args.append("-nocert")
        else:
            args += ["-cert", cert("server-p256.pem"), "-cert_chain", cert("inter-p256.pem"), "-key", cert("server-p256.key")]
        args += openssl_args(mode)
        self.output = ""
        self.server = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        threading.Thread(target=self.echo, args=(self.server,), daemon=True).start()
        deadline = time.monotonic() + 20
        while "ACCEPT" not in self.said() and time.monotonic() < deadline:
            time.sleep(0.05)
        self.relay = Relay((BIND, port), lose, near="i", far="o")
        return str(self.relay.port)

    def said(self):
        with self.lock:
            return self.output

    def echo(self, server):
        """Gathers what s_server says, and types each line of the image's back in, for s_server to send."""
        for raw in iter(server.stdout.readline, b""):
            line = raw.decode("utf-8", "replace")
            with self.lock:
                self.output += line
            if line.startswith("hermes"):
                try:
                    server.stdin.write(raw)
                    server.stdin.flush()
                except OSError:
                    return

    def server_said(self):
        """The suite s_server says it agreed on, and what the relay did."""
        text = self.said()
        cipher = "none"
        for line in text.splitlines():
            if line.startswith("CIPHER is "):
                cipher = line.split()[2]
        return f"{cipher} {self.relay.report() if self.relay else '-'}"

    def run_client(self, guest_port, mode, lose):
        """s_client through a relay to the image's server, on hostfwd: it types a line, and has to get the
        same back."""
        target = (BIND, self.peer.host_port("udp", guest_port))
        relay = Relay(target, lose, near="o", far="i")
        args = [
            "openssl", "s_client", "-dtls1_2", "-connect", f"{BIND}:{relay.port}", "-timeout", "-ign_eof",
            "-servername", "peer.test",
        ]
        if mode == "psk":
            args += openssl_args(mode)
        else:
            args += openssl_args(mode) + ["-CAfile", cert("ca-p256.pem"), "-verify_hostname", "peer.test", "-verify_return_error"]
        client = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        output = []
        threading.Thread(target=lambda: output.extend(iter(client.stdout.readline, b"")), daemon=True).start()
        line = b"hermes from openssl\n"
        deadline = time.monotonic() + 60
        typed = False
        while time.monotonic() < deadline:
            text = b"".join(output).decode("utf-8", "replace")
            if not typed and "Extended master secret" in text:
                client.stdin.write(line)
                client.stdin.flush()
                typed = True
            if typed and text.count("hermes from openssl") >= 1:
                break
            if client.poll() is not None:
                break
            time.sleep(0.05)
        client.kill()
        client.wait()
        relay.stop()
        text = b"".join(output).decode("utf-8", "replace")
        cipher = "none"
        for each in text.splitlines():
            if "Cipher is" in each and each.startswith("New,"):
                cipher = each.split()[-1]
        if "hermes from openssl" not in text:
            self.peer.note(f"dtls-client: {text[-1500:]}")
            return f"bad {cipher} {relay.report()}"
        verified = "Verify return code: 0 (ok)" in text or mode == "psk"
        return f"{'ok' if verified else 'unverified'} {cipher} {relay.report()}"
