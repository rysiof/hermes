"""A hawkBit server's Direct Device Integration API, as much of it as a device polling for a deployment uses, on
Python's http.server: written from hawkBit's DDI documentation, as no hawkBit server is installed here. The controller
base resource, a deployment with one artifact whose SHA-256 is hashlib's, the artifact, and the feedback, which is
checked for the shape the API gives it. See docs/DESIGN.md §7.76.
"""

import hashlib
import http.server
import json
import random
import re
import threading

TENANT = "DEFAULT"


class HawkbitServer:
    def __init__(self):
        self.lock = threading.Lock()
        self.action = 0
        self.artifact = None
        self.served = None
        self.feedback = []
        self.problems = []
        server = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format, *args):  # pylint: disable=redefined-builtin
                pass

            def reply(self, code, body, kind="application/hal+json"):
                data = body if isinstance(body, bytes) else json.dumps(body).encode()
                self.send_response(code)
                self.send_header("Content-Type", kind)
                self.send_header("Content-Length", str(len(data)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(data)

            def do_GET(self):  # noqa: N802
                server.check_host(self.headers.get("Host", ""))
                code, body, kind = server.get(self.path, self.headers.get("Host", ""))
                self.reply(code, body, kind)

            def do_POST(self):  # noqa: N802
                server.check_host(self.headers.get("Host", ""))
                length = int(self.headers.get("Content-Length", "0"))
                code = server.post(self.path, self.rfile.read(length))
                self.reply(code, b"", "text/plain")

        self.http = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.http.server_address[1]
        threading.Thread(target=self.http.serve_forever, daemon=True).start()

    def check_host(self, host):
        """The device names the server as it was configured, here its address and this port, not a name of its own."""
        if host != f"10.0.2.2:{self.port}":
            with self.lock:
                self.problems.append(f"a request with Host {host!r}")

    def deploy(self, mode, size):
        """A new action, whose artifact is served as it is (good), with a byte changed (corrupt), or one byte short."""
        with self.lock:
            self.action += 1
            self.artifact = random.Random(self.action).randbytes(size)
            served = bytearray(self.artifact)
            if mode == "corrupt":
                served[size // 2] ^= 0x40
            elif mode == "short":
                del served[-1]
            self.served = bytes(served)
            return f"action={self.action} sha256={hashlib.sha256(self.artifact).hexdigest()}"

    def base(self, controller):
        return f"http://192.0.2.1:8080/{TENANT}/controller/v1/{controller}"

    def get(self, path, host):
        match = re.fullmatch(rf"/{TENANT}/controller/v1/([A-Za-z0-9_-]+)(/.*)?", path)
        if not match:
            return 404, b"", "text/plain"
        controller, rest = match[1], match[2] or ""
        base = self.base(controller)
        with self.lock:
            pending = self.artifact is not None
            if rest == "":
                links = {}
                if pending:
                    links["deploymentBase"] = {"href": f"{base}/deploymentBase/{self.action}?c=-2129030598"}
                return 200, {"config": {"polling": {"sleep": "00:05:00"}}, "_links": links}, "application/hal+json"
            if pending and re.fullmatch(rf"/deploymentBase/{self.action}(\?c=-?\d+)?", rest):
                artifact = {
                    "filename": "app.bin",
                    "hashes": {
                        "sha1": hashlib.sha1(self.artifact).hexdigest(),
                        "md5": hashlib.md5(self.artifact).hexdigest(),
                        "sha256": hashlib.sha256(self.artifact).hexdigest(),
                    },
                    "size": len(self.artifact),
                    "_links": {
                        "download-http": {"href": f"{base}/softwaremodules/7/artifacts/app.bin"},
                        "md5sum-http": {"href": f"{base}/softwaremodules/7/artifacts/app.bin.MD5SUM"},
                    },
                }
                body = {
                    "id": str(self.action),
                    "deployment": {
                        "download": "forced",
                        "update": "forced",
                        "chunks": [{"part": "os", "version": "1.1.0", "name": "app", "artifacts": [artifact]}],
                    },
                }
                return 200, body, "application/hal+json"
            if pending and rest == "/softwaremodules/7/artifacts/app.bin":
                return 200, self.served, "application/octet-stream"
        return 404, b"", "text/plain"

    def post(self, path, data):
        match = re.fullmatch(rf"/{TENANT}/controller/v1/[A-Za-z0-9_-]+/deploymentBase/(\d+)/feedback", path)
        if not match:
            self.problems.append(f"feedback to {path}")
            return 404
        try:
            body = json.loads(data)
            status = body["status"]
            entry = {
                "action": int(match[1]),
                "id": body["id"],
                "execution": status["execution"],
                "finished": status["result"]["finished"],
                "details": status.get("details", []),
            }
        except (ValueError, KeyError, TypeError) as error:
            self.problems.append(f"feedback that isn't DDI's: {data!r}: {error!r}")
            return 400
        with self.lock:
            if entry["id"] != str(entry["action"]) or entry["action"] != self.action:
                self.problems.append(f"feedback for another action: {entry}")
            if entry["execution"] == "closed":
                # Closed: no more deployment until the next.
                self.artifact = None
            self.feedback.append(entry)
        return 200

    def last_feedback(self):
        with self.lock:
            if not self.feedback:
                return "none"
            entry = self.feedback[-1]
            return f"action={entry['action']} execution={entry['execution']} finished={entry['finished']} count={len(self.feedback)}"
