"""What Leshan does with a client once it's registered, and what has to come of it, for the LwM2M tests and
samples: reads in three formats, a write read back, Discover, Write-Attributes, Observe with notifications,
a new lifetime and the Update it brings, Security refused, and at the end an Execute of Reboot, which the
client answers by de-registering. Each step is said as it's done; what went wrong is returned at the end."""

import threading


class Checks:
    def __init__(self, server, endpoint, log=print, lifetime=30, temperature=True, secure=False):
        self.secure = secure
        self.server = server
        self.endpoint = endpoint
        self.log = log
        self.lifetime = lifetime
        self.temperature = temperature
        self.problems = []
        self.done = []
        self.thread = threading.Thread(target=self._run, daemon=True)

    def start(self):
        self.thread.start()

    def _client(self, method, path, body=None, query=None):
        return self.server.rest(method, f"/api/clients/{self.endpoint}{path}", body, query)

    def _expect(self, name, condition, detail):
        if condition:
            self.done.append(name)
            self.log(f"lwm2m: {name}")
        else:
            self.problems.append(f"{name}: {detail}")
        return condition

    def _read(self, path, fmt):
        status, reply = self._client("GET", path, query={"format": fmt, "timeout": 20})
        ok = status == 200 and isinstance(reply, dict) and reply.get("success")
        return ok, reply

    def _run(self):
        try:
            self._steps()
        except Exception as error:  # A peer that crashes says why, rather than leaving the run to time out.
            self.problems.append(f"the checks failed with {error!r}")

    def _steps(self):
        server, ep = self.server, self.endpoint
        # By its event, or by asking, should it have registered before the event stream was open.
        registration = None
        for _ in range(150):
            registration = server.wait_event("REGISTRATION", ep, 2)
            if registration is None:
                status, reply = server.rest("GET", f"/api/clients/{ep}")
                registration = reply if status == 200 and isinstance(reply, dict) else None
            if registration is not None:
                break
        if not self._expect("registered", registration is not None, "no REGISTRATION within 300 s"):
            return
        if self.secure:
            # Leshan's own word that it's over DTLS, by the PSK it was given.
            status, reply = server.rest("GET", f"/api/clients/{ep}")
            self._expect("registered over DTLS", status == 200 and reply.get("secure") is True, f"{status} {reply}")
        links = " ".join(str(link.get("url", link)) for link in registration.get("objectLinks", []))
        self._expect(
            "registration as LwM2M 1.1 with its lifetime and objects",
            registration.get("lwM2mVersion") == "1.1"
            and registration.get("lifetime") == self.lifetime
            and "/3/0" in links
            and "/1/0" in links
            and ("/3303/0" in links) == self.temperature
            and "/0/" not in links,
            registration,
        )
        ok, reply = self._read("/3/0/0", "TEXT")
        self._expect("read /3/0/0 as text", ok and reply["content"].get("value") == "Hermes", reply)
        ok, reply = self._read("/3/0", "TLV")
        values = {r["id"]: r.get("value", r.get("values")) for r in (reply or {}).get("content", {}).get("resources", [])} if ok else {}
        self._expect(
            "read /3/0 as TLV",
            ok and values.get(0) == "Hermes" and values.get(16) == "U" and 4 not in values,
            reply,
        )
        ok, reply = self._read("/1/0", "SENML_JSON")
        values = {r["id"]: r.get("value") for r in reply["content"].get("resources", [])} if ok else {}
        # Leshan gives numbers here as text.
        self._expect("read /1/0 as SenML-JSON", ok and str(values.get(1)) == str(self.lifetime) and values.get(7) == "U", reply)
        status, reply = self._client("GET", "/0/0", query={"format": "TLV", "timeout": 20})
        self._expect(
            "Security refused to the server",
            isinstance(reply, dict) and str(reply.get("status")).startswith("UNAUTHORIZED"),
            (status, reply),
        )
        if self.temperature:
            self._temperature()
        status, reply = self._client(
            "PUT", "/1/0/1", {"id": 1, "kind": "singleResource", "value": 45, "type": "integer"}, {"format": "TEXT"}
        )
        self._expect("write of the lifetime", status == 200 and reply.get("success"), (status, reply))
        update = server.wait_event("UPDATED", ep, 60, lambda d: d.get("registration", d).get("lifetime") == 45)
        self._expect("an Update with the new lifetime", update is not None, "no UPDATED with lifetime 45")
        # The next before the lifetime runs out: it's 45 s, and the client means to be 10 s early.
        update = server.wait_event("UPDATED", ep, 42)
        self._expect("an Update before the lifetime ends", update is not None, "no UPDATED within 42 s")
        status, reply = self._client("POST", "/3/0/4", query={"timeout": 20})
        self._expect("execute of Reboot", status == 200 and reply.get("success"), (status, reply))
        gone = server.wait_event("DEREGISTRATION", ep, 60)
        self._expect("de-registered", gone is not None, "no DEREGISTRATION within 60 s")

    def _temperature(self):
        server, ep = self.server, self.endpoint
        ok, reply = self._read("/3303/0", "SENML_JSON")
        values = {r["id"]: r.get("value") for r in reply["content"].get("resources", [])} if ok else {}
        self._expect(
            "read /3303/0 as SenML-JSON",
            ok and -40 <= float(values.get(5700, "nan")) <= 85 and values.get(5701) == "Cel",
            reply,
        )
        status, reply = self._client(
            "PUT",
            "/3303/0/5750",
            {"id": 5750, "kind": "singleResource", "value": "greenhouse", "type": "string"},
            {"format": "TLV"},
        )
        self._expect("write of /3303/0/5750 in TLV", status == 200 and reply.get("success"), (status, reply))
        ok, reply = self._read("/3303/0/5750", "TEXT")
        self._expect("read back what was written", ok and reply["content"].get("value") == "greenhouse", reply)
        status, reply = self._client("GET", "/3303/0/discover", query={"timeout": 20})
        links = " ".join(str(link.get("url", link)) for link in (reply or {}).get("objectLinks", [])) if status == 200 else ""
        self._expect("discover of /3303/0", "/3303/0/5700" in links and "/3303/0/5605" in links, (status, reply))
        status, reply = self._client("PUT", "/3303/0/5700/attributes", query={"pmin": 1, "pmax": 4})
        self._expect("write-attributes pmin=1 pmax=4", status == 200 and reply.get("success"), (status, reply))
        status, reply = self._client("POST", "/3303/0/5700/observe", query={"format": "TEXT", "timeout": 20})
        self._expect("observe of /3303/0/5700", status == 200 and reply.get("success"), (status, reply))
        seen = []
        for _ in range(3):
            note = server.wait_event("NOTIFICATION", ep, 30, lambda d: d.get("res") == "/3303/0/5700")
            if note is None:
                break
            seen.append(note["val"].get("value"))
        self._expect("three notifications, of changing values", len(seen) == 3 and len(set(seen)) > 1, seen)
        status, reply = self._client("DELETE", "/3303/0/5700/observe", query={"active": "true"})
        self._expect("observation cancelled", status == 200, (status, reply))

    def finish(self):
        self.thread.join(5)
        if self.thread.is_alive():
            self.problems.append(f"the checks hadn't finished: done {self.done}")
        if not self.done:
            self.problems.append("nothing was checked")
        return self.problems
