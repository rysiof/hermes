"""HTTP/2 for an image to talk to: curl (libcurl's nghttp2) and Python's h2, someone else's HTTP/2 and HPACK, each
way. See docs/DESIGN.md §7.79.

The image's server, through `hostfwd`, by `h2-curl`: curl by prior knowledge (h2c) or over TLS with ALPN, fetching
several paths at once on one connection with --parallel, and posting a body; and by `h2-client`, h2 as a client
that holds the image to a small window of its own, asks for several streams at once, pings it, and sends it a
malformed request that the image has to reset.

The image's client, by `h2-ports`: h2 as a server, by prior knowledge (`h2c`) and over TLS with ALPN (`h2`), each
with a small window that the image has to keep to. `h2-last` says what its last connection saw.

Paths are `/bytes/<length>/<seed>`, answered with net_peer's stream of that length and seed, and anything POSTed
is answered with `<length> <crc32>` of what came.
"""

import os
import shutil
import socket
import ssl
import subprocess
import tempfile
import threading
import time
import zlib

import h2.config
import h2.connection
import h2.errors
import h2.events
import h2.exceptions
import h2.settings

CERTS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "certs")
BIND = "127.0.0.1"
# The window each of h2's ends gives the image: small, so that it has to wait for WINDOW_UPDATE.
SMALL_WINDOW = 4096


def parse_path(path):
    """(length, seed) of a /bytes path, or None."""
    parts = path.split("/")
    if len(parts) == 4 and parts[1] == "bytes":
        return int(parts[2]), int(parts[3])
    return None


class H2Server:
    """h2 as a server of one connection at a time, on its own thread, by prior knowledge or TLS."""

    def __init__(self, peer, stream_bytes, tls):
        self.peer = peer
        self.stream_bytes = stream_bytes
        self.tls = None
        if tls:
            self.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            self.tls.load_cert_chain(os.path.join(CERTS, "server-ed25519.pem"), os.path.join(CERTS, "server-ed25519.key"))
            self.tls.set_alpn_protocols(["h2"])
        self.socket = socket.create_server((BIND, 0))
        self.port = self.socket.getsockname()[1]
        self.lock = threading.Lock()
        self.last = "none"
        threading.Thread(target=self._accepts, daemon=True).start()

    def _accepts(self):
        while True:
            connection, _ = self.socket.accept()
            threading.Thread(target=self._serve, args=(connection,), daemon=True).start()

    def _serve(self, raw):
        try:
            if self.tls:
                raw = self.tls.wrap_socket(raw, server_side=True)
                if raw.selected_alpn_protocol() != "h2":
                    self.peer.problem(f"h2 server: ALPN said {raw.selected_alpn_protocol()!r}")
                    return
            summary = self._session(raw)
            with self.lock:
                self.last = summary
        except (OSError, ssl.SSLError, h2.exceptions.ProtocolError) as error:
            self.peer.problem(f"h2 server: {error!r}")
            with self.lock:
                self.last = f"bad {error!r}".replace(" ", "_")[:200]
        finally:
            raw.close()

    def _session(self, sock):
        conn = h2.connection.H2Connection(config=h2.config.H2Configuration(client_side=False, header_encoding="utf-8"))
        conn.local_settings = h2.settings.Settings(
            client=False,
            initial_values={
                h2.settings.SettingCodes.INITIAL_WINDOW_SIZE: SMALL_WINDOW,
                h2.settings.SettingCodes.MAX_CONCURRENT_STREAMS: 16,
            },
        )
        conn.initiate_connection()
        sock.sendall(conn.data_to_send())
        bodies = {}
        heads = {}
        pending = {}
        open_now = 0
        most = 0
        streams = 0
        settings_acked = False
        sock.settimeout(60)
        while True:
            data = sock.recv(65536)
            if not data:
                break
            for event in conn.receive_data(data):
                if isinstance(event, h2.events.RequestReceived):
                    heads[event.stream_id] = dict(event.headers)
                    bodies[event.stream_id] = bytearray()
                    streams += 1
                    open_now += 1
                    most = max(most, open_now)
                elif isinstance(event, h2.events.DataReceived):
                    bodies[event.stream_id] += event.data
                    # Given back only once it's had it: the image has to wait for this.
                    conn.acknowledge_received_data(event.flow_controlled_length, event.stream_id)
                elif isinstance(event, h2.events.StreamEnded):
                    pending[event.stream_id] = self._answer(heads[event.stream_id], bytes(bodies[event.stream_id]))
                    conn.send_headers(
                        event.stream_id,
                        [(":status", "200"), ("content-length", str(len(pending[event.stream_id])))],
                    )
                elif isinstance(event, h2.events.SettingsAcknowledged):
                    settings_acked = True
                elif isinstance(event, h2.events.ConnectionTerminated):
                    sock.sendall(conn.data_to_send())
                    return f"streams={streams} most={most} acked={int(settings_acked)}"
                elif isinstance(event, h2.events.StreamReset):
                    pending.pop(event.stream_id, None)
            for stream_id in list(pending):
                body = pending[stream_id]
                window = min(conn.local_flow_control_window(stream_id), conn.max_outbound_frame_size)
                chunk = body[:window]
                if chunk or not body:
                    conn.send_data(stream_id, chunk, end_stream=len(chunk) == len(body))
                    pending[stream_id] = body[len(chunk) :]
                    if len(chunk) == len(body):
                        del pending[stream_id]
                        open_now -= 1
            sock.sendall(conn.data_to_send())
        return f"streams={streams} most={most} acked={int(settings_acked)}"

    def _answer(self, head, body):
        if head.get(":method") == "POST":
            return f"{len(body)} {zlib.crc32(body):08x}".encode()
        wanted = parse_path(head.get(":path", ""))
        if wanted is None:
            return b"no such path"
        return self.stream_bytes(*wanted)


def curl(args, timeout=120):
    run = subprocess.run(["curl", "-sS", *args], capture_output=True, timeout=timeout, check=False)
    return run.returncode, run.stdout, run.stderr.decode(errors="replace")


def curl_in(port, tls, stream_bytes):
    """curl as a client of the image's server: four paths at once on one connection, then a POST. Problems, if any."""
    problems = []
    if tls:
        base = f"https://peer.test:{port}"
        mode = ["--http2", "--cacert", os.path.join(CERTS, "ca-ed25519.pem"), "--resolve", f"peer.test:{port}:{BIND}"]
    else:
        base = f"http://{BIND}:{port}"
        mode = ["--http2-prior-knowledge"]
    wanted = [(70_000, 1), (1, 2), (20_000, 3), (100_000, 4)]
    with tempfile.TemporaryDirectory() as directory:
        args = [*mode, "--parallel", "--parallel-max", "4", "-w", "%{http_version} %{http_code} %{num_connects}\\n"]
        for index, (length, seed) in enumerate(wanted):
            args += ["-o", os.path.join(directory, f"{index}"), f"{base}/bytes/{length}/{seed}"]
        code, out, err = curl(args)
        if code != 0:
            return [f"curl GETs: exit {code}: {err.strip()}"]
        lines = out.decode().split()
        # Each transfer says "2 200 <connections it made>": one connection in all, for all four.
        triples = [lines[i : i + 3] for i in range(0, len(lines), 3)]
        if len(triples) != 4 or any(t[0] != "2" or t[1] != "200" for t in triples):
            problems.append(f"curl said {out.decode().strip()!r}")
        if sum(int(t[2]) for t in triples) != 1:
            problems.append(f"curl made more than one connection: {out.decode().strip()!r}")
        for index, (length, seed) in enumerate(wanted):
            with open(os.path.join(directory, f"{index}"), "rb") as file:
                got = file.read()
            if got != stream_bytes(length, seed):
                problems.append(f"/bytes/{length}/{seed}: {len(got)} bytes, not what was asked for")
        body = stream_bytes(150_000, 9)
        path = os.path.join(directory, "post")
        with open(path, "wb") as file:
            file.write(body)
        code, out, err = curl([*mode, "-w", " %{http_version}", "--data-binary", f"@{path}", f"{base}/upload"])
        want = f"{len(body)} {zlib.crc32(body):08x} 2"
        if code != 0 or out.decode() != want:
            problems.append(f"curl POST: exit {code}, {out.decode()!r} for {want!r}: {err.strip()}")
    return problems


def h2_client_in(port, stream_bytes):
    """h2 as a client of the image's server, with a window of its own of 4096 bytes. Problems, if any."""
    problems = []
    sock = socket.create_connection((BIND, port), timeout=60)
    conn = h2.connection.H2Connection(config=h2.config.H2Configuration(client_side=True, header_encoding="utf-8"))
    conn.local_settings = h2.settings.Settings(
        client=True, initial_values={h2.settings.SettingCodes.INITIAL_WINDOW_SIZE: SMALL_WINDOW}
    )
    conn.initiate_connection()
    wanted = {}
    for length, seed in [(50_000, 11), (30_000, 12), (12_345, 13), (0, 14), (65_536, 15)]:
        stream_id = conn.get_next_available_stream_id()
        conn.send_headers(
            stream_id,
            [(":method", "GET"), (":scheme", "http"), (":authority", "image"), (":path", f"/bytes/{length}/{seed}"),
             ("user-agent", "h2"), ("x-same-every-time", "for the dynamic table")],
            end_stream=True,
        )
        wanted[stream_id] = stream_bytes(length, seed)
    # A malformed one: an upper-case name, which h2 would refuse to send without being told not to check.
    conn.config.validate_outbound_headers = False
    conn.config.normalize_outbound_headers = False
    bad = conn.get_next_available_stream_id()
    conn.send_headers(bad, [(":method", "GET"), (":scheme", "http"), (":authority", "image"), (":path", "/"), ("Bad", "1")], end_stream=True)
    conn.ping(b"h2-ping!")
    sock.sendall(conn.data_to_send())
    got = {stream_id: bytearray() for stream_id in wanted}
    ended = set()
    reset = {}
    pinged = False
    server_settings = {}
    deadline = time.monotonic() + 120
    while (len(ended) < len(wanted) or bad not in reset or not pinged) and time.monotonic() < deadline:
        data = sock.recv(65536)
        if not data:
            problems.append("the image closed the connection")
            break
        for event in conn.receive_data(data):
            if isinstance(event, h2.events.DataReceived):
                got[event.stream_id] += event.data
                conn.acknowledge_received_data(event.flow_controlled_length, event.stream_id)
            elif isinstance(event, h2.events.StreamEnded):
                ended.add(event.stream_id)
            elif isinstance(event, h2.events.StreamReset):
                reset[event.stream_id] = event.error_code
            elif isinstance(event, h2.events.PingAckReceived):
                pinged = event.ping_data == b"h2-ping!"
            elif isinstance(event, h2.events.RemoteSettingsChanged):
                for code, change in event.changed_settings.items():
                    server_settings[int(code)] = change.new_value
        sock.sendall(conn.data_to_send())
    for stream_id, body in wanted.items():
        if bytes(got[stream_id]) != body:
            problems.append(f"stream {stream_id}: {len(got[stream_id])} of {len(body)} bytes, or wrong ones")
    if reset.get(bad) != h2.errors.ErrorCodes.PROTOCOL_ERROR:
        problems.append(f"the malformed request on {bad} got {reset.get(bad)!r}, not PROTOCOL_ERROR")
    if not pinged:
        problems.append("no PING acknowledgment")
    # SETTINGS_MAX_CONCURRENT_STREAMS 8, HEADER_TABLE_SIZE 4096, ENABLE_PUSH 0 from a server is allowed but pointless.
    if server_settings.get(3) != 8 or server_settings.get(1) != 4096:
        problems.append(f"the image's SETTINGS were {server_settings}")
    conn.close_connection()
    sock.sendall(conn.data_to_send())
    sock.close()
    return problems


class H2Services:
    """All of it, for one peer."""

    def __init__(self, peer, stream_bytes):
        self.peer = peer
        self.stream_bytes = stream_bytes
        self.h2c = H2Server(peer, stream_bytes, tls=False)
        self.h2 = H2Server(peer, stream_bytes, tls=True)

    def command(self, words):
        name = words[0]
        if name == "h2-ports":
            return f"h2c={self.h2c.port} h2={self.h2.port}"
        if name == "h2-last":
            server = self.h2 if words[1] == "h2" else self.h2c
            with server.lock:
                return server.last
        if name == "h2-curl":
            if shutil.which("curl") is None:
                return "bad no curl"
            port = self.peer.host_port("tcp", int(words[1]))
            problems = curl_in(port, words[2] == "tls", self.stream_bytes)
            return "ok" if not problems else ("bad " + "; ".join(problems)).replace("\n", " ")[:900]
        if name == "h2-client":
            port = self.peer.host_port("tcp", int(words[1]))
            try:
                problems = h2_client_in(port, self.stream_bytes)
            except (OSError, h2.exceptions.ProtocolError) as error:
                problems = [repr(error)]
            return "ok" if not problems else ("bad " + "; ".join(problems)).replace("\n", " ")[:900]
        return f"unknown {name}"
