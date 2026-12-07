"""Eclipse Leshan's demo LwM2M server, run from its jar on the host's Java, and driven by its REST API: the
server an LwM2M client registers with, and which reads, writes, executes and observes it. Leshan is the
Eclipse Foundation's own implementation, on Californium's CoAP, so what it accepts has been read by code that
isn't Hermes'.

Everything binds to 127.0.0.1 on ports the kernel picks, except its CoAP-over-TLS endpoint, which Leshan
2.0.0-M18 binds with its TCP endpoint's port when given an address (LeshanServerDemo.java, line 275), so it's
given a port alone.
"""

import json
import os
import queue
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

START_TIMEOUT = 120


def free_port(kind=socket.SOCK_DGRAM):
    with socket.socket(socket.AF_INET, kind) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Leshan:
    def __init__(self, jar, log=print):
        self.log = log
        self.directory = tempfile.mkdtemp(prefix="leshan.")
        for attempt in range(3):
            self.coap_port = free_port()
            # CoAP over DTLS, Californium's Scandium: for clients whose PSKs `add_psk` gives it.
            self.coaps_port = free_port()
            self.web_port = free_port(socket.SOCK_STREAM)
            ports = {
                "-lp": self.coap_port,
                "-slp": self.coaps_port,
                "-wp": self.web_port,
                "-jp": free_port(),
                "-tp": free_port(socket.SOCK_STREAM),
                "-tsp": free_port(socket.SOCK_STREAM),
            }
            hosts = ["-lh", "127.0.0.1", "-slh", "127.0.0.1", "-wh", "127.0.0.1", "-jh", "127.0.0.1", "-th", "127.0.0.1"]
            command = ["java", "-Xmx256m", "-jar", jar, *hosts]
            for flag, port in ports.items():
                command += [flag, str(port)]
            self.output = open(os.path.join(self.directory, "leshan.log"), "w")
            self.process = subprocess.Popen(command, cwd=self.directory, stdout=self.output, stderr=subprocess.STDOUT)
            if self._wait_started():
                break
            self.stop()
            log(f"leshan didn't start, attempt {attempt + 1}")
        else:
            raise RuntimeError("Leshan never started: " + self.log_tail())
        self.events = queue.Queue()
        threading.Thread(target=self._events, daemon=True).start()

    def log_tail(self):
        try:
            with open(os.path.join(self.directory, "leshan.log")) as f:
                return f.read()[-2000:]
        except OSError:
            return ""

    def _wait_started(self):
        deadline = time.monotonic() + START_TIMEOUT
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                return False
            try:
                status, _ = self.rest("GET", "/api/clients", timeout=2)
                if status == 200:
                    return True
            except OSError:
                pass
            time.sleep(0.3)
        return False

    def stop(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(10)
            except subprocess.TimeoutExpired:
                self.process.kill()
        self.output.close()

    def add_psk(self, endpoint, identity, key_hex):
        """That `endpoint` is to use DTLS with this PSK, as the demo's Security tab says it: Leshan then
        refuses it in the clear, and anyone else by that identity."""
        body = {"endpoint": endpoint, "tls": {"mode": "psk", "details": {"identity": identity, "key": key_hex}}}
        status, reply = self.rest("PUT", "/api/security/clients/", body)
        if status not in (200, 201, 204):
            raise RuntimeError(f"Leshan refused the PSK: {status} {reply}")

    def rest(self, method, path, body=None, query=None, timeout=30):
        url = f"http://127.0.0.1:{self.web_port}{path}"
        if query:
            url += "?" + urllib.parse.urlencode(query)
        data = json.dumps(body).encode() if body is not None else None
        request = urllib.request.Request(url, data=data, method=method)
        if data is not None:
            request.add_header("Content-Type", "application/json")
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                text = response.read().decode()
                return response.status, json.loads(text) if text else None
        except urllib.error.HTTPError as error:
            return error.code, error.read().decode(errors="replace")

    def _events(self):
        """Server-sent events, all endpoints': each as (event, data) on the queue."""
        while True:
            try:
                # Jetty's event source servlet only answers what asks for an event stream.
                request = urllib.request.Request(
                    f"http://127.0.0.1:{self.web_port}/api/event", headers={"Accept": "text/event-stream"}
                )
                with urllib.request.urlopen(request, timeout=None) as stream:
                    event, data = None, []
                    for raw in stream:
                        text = raw.decode().rstrip("\r\n")
                        if text.startswith("event:"):
                            event = text[6:].strip()
                        elif text.startswith("data:"):
                            data.append(text[5:].strip())
                        elif not text and event:
                            joined = "\n".join(data)
                            try:
                                parsed = json.loads(joined)
                            except ValueError:
                                parsed = joined
                            if event != "COAPLOG":
                                self.events.put((event, parsed))
                            event, data = None, []
            except OSError:
                if self.process.poll() is not None:
                    return
                time.sleep(0.5)

    def wait_event(self, wanted, endpoint, timeout, test=lambda data: True):
        """The next event of this kind for this endpoint, that passes `test`; None if it doesn't come."""
        deadline = time.monotonic() + timeout
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                return None
            try:
                event, data = self.events.get(timeout=left)
            except queue.Empty:
                return None
            # An update's registration is inside it, a notification's endpoint is "ep".
            inner = data.get("registration", data) if isinstance(data, dict) else {}
            ep = inner.get("endpoint", data.get("ep")) if isinstance(data, dict) else None
            if event == wanted and ep == endpoint and test(data):
                return data
