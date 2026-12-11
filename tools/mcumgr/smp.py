"""An MCUmgr client, written from the protocol's documentation rather than from Hermes's code: Zephyr's
"SMP Protocol Specification", "SMP transport over UART/serial" and the image and OS management groups'
pages, and RFC 8949 for CBOR. Python's standard library only, so it's the stranger on the other end of a
test, and also a tool:

    mcumgr.py --serial /dev/ttyUSB0 image list
    mcumgr.py --udp 192.0.2.1:1337 image upload signed.bin

The SMP header is eight bytes: op (with the version in bits 3-4), flags, length, group, sequence, command,
with length and group big-endian. Over a serial line a packet is preceded by its length plus two and
followed by its CRC-16/XMODEM, both big-endian, all of it base64, in lines of at most 127 bytes that start
0x06 0x09, or 0x04 0x14 for the lines after the first.
"""

import base64
import hashlib
import struct

# --- CBOR, RFC 8949: enough for SMP, both ways ---


class CborError(ValueError):
    pass


def _head(major, value):
    if value < 24:
        return bytes([major << 5 | value])
    for additional, size in ((24, 1), (25, 2), (26, 4), (27, 8)):
        if value < 1 << (8 * size):
            return bytes([major << 5 | additional]) + value.to_bytes(size, "big")
    raise CborError("too big")


def dumps(value):
    """Encodes ints, bytes, str, bool, None, lists and dicts, in the shortest forms."""
    if value is True:
        return b"\xf5"
    if value is False:
        return b"\xf4"
    if value is None:
        return b"\xf6"
    if isinstance(value, int):
        return _head(0, value) if value >= 0 else _head(1, -1 - value)
    if isinstance(value, (bytes, bytearray)):
        return _head(2, len(value)) + bytes(value)
    if isinstance(value, str):
        data = value.encode()
        return _head(3, len(data)) + data
    if isinstance(value, (list, tuple)):
        return _head(4, len(value)) + b"".join(dumps(item) for item in value)
    if isinstance(value, dict):
        return _head(5, len(value)) + b"".join(dumps(k) + dumps(v) for k, v in value.items())
    raise CborError(f"can't encode {type(value).__name__}")


_BREAK = object()


class _Reader:
    def __init__(self, data):
        self.data = bytes(data)
        self.at = 0

    def take(self, size):
        if self.at + size > len(self.data):
            raise CborError("truncated")
        piece = self.data[self.at : self.at + size]
        self.at += size
        return piece

    def argument(self, additional):
        if additional < 24:
            return additional
        if additional in (24, 25, 26, 27):
            return int.from_bytes(self.take(1 << (additional - 24)), "big")
        if additional == 31:
            return None
        raise CborError("reserved additional information")

    def item(self, depth=0):
        if depth > 32:
            raise CborError("too deep")
        initial = self.take(1)[0]
        major, additional = initial >> 5, initial & 0x1F
        if major == 7:
            return self.simple(additional)
        argument = self.argument(additional)
        if major == 0:
            return argument
        if major == 1:
            return -1 - argument
        if major in (2, 3):
            if argument is None:
                chunks = []
                while (chunk := self.item(depth + 1)) is not _BREAK:
                    chunks.append(chunk)
                return (b"" if major == 2 else "").join(chunks)
            data = self.take(argument)
            return data if major == 2 else data.decode("utf-8")
        if major == 4:
            items = []
            while argument is None or len(items) < argument:
                item = self.item(depth + 1)
                if item is _BREAK and argument is None:
                    break
                items.append(item)
            return items
        if major == 5:
            out = {}
            while argument is None or len(out) < argument:
                key = self.item(depth + 1)
                if key is _BREAK and argument is None:
                    break
                out[key] = self.item(depth + 1)
            return out
        if major == 6:
            return self.item(depth + 1)
        raise CborError("unknown major type")

    def simple(self, additional):
        if additional == 20:
            return False
        if additional == 21:
            return True
        if additional in (22, 23):
            return None
        if additional == 25:
            return _half(int.from_bytes(self.take(2), "big"))
        if additional == 26:
            return struct.unpack(">f", self.take(4))[0]
        if additional == 27:
            return struct.unpack(">d", self.take(8))[0]
        if additional == 31:
            return _BREAK
        if additional < 20:
            return additional
        if additional == 24:
            return self.take(1)[0]
        raise CborError("reserved simple value")


def _half(bits):
    exponent, mantissa = (bits >> 10) & 0x1F, bits & 0x3FF
    if exponent == 0:
        value = mantissa * 2.0**-24
    elif exponent == 31:
        value = float("inf") if mantissa == 0 else float("nan")
    else:
        value = (1024 + mantissa) * 2.0 ** (exponent - 25)
    return -value if bits & 0x8000 else value


def loads(data):
    """Decodes one item, which has to be all of `data`."""
    reader = _Reader(data)
    value = reader.item()
    if value is _BREAK or reader.at != len(reader.data):
        raise CborError("not one item")
    return value


# --- SMP ---

OP_READ, OP_READ_RSP, OP_WRITE, OP_WRITE_RSP = 0, 1, 2, 3
GROUP_OS, GROUP_IMAGE = 0, 1
OS_ECHO, OS_RESET, OS_PARAMS = 0, 5, 6
IMAGE_STATE, IMAGE_UPLOAD, IMAGE_ERASE = 0, 1, 5
# The other groups, from Zephyr's MCUmgr documentation: statistics, settings ("config"), files and the shell.
GROUP_STAT, GROUP_SETTINGS, GROUP_FS, GROUP_SHELL = 2, 3, 8, 9
STAT_SHOW, STAT_LIST = 0, 1
SETTINGS_VALUE, SETTINGS_DELETE, SETTINGS_COMMIT, SETTINGS_LOAD_SAVE = 0, 1, 2, 3
FS_FILE, FS_STATUS, FS_HASH, FS_SUPPORTED, FS_CLOSE = 0, 1, 2, 3, 4
SHELL_EXEC = 0
HEADER = struct.Struct(">BBHHBB")


def packet(op, group, command, body, seq, version=1):
    payload = dumps(body)
    return HEADER.pack(version << 3 | op, 0, len(payload), group, seq, command) + payload


def parse_packet(data):
    if len(data) < HEADER.size:
        raise CborError("shorter than a header")
    first, flags, length, group, seq, command = HEADER.unpack(data[: HEADER.size])
    body = data[HEADER.size :]
    if len(body) != length:
        raise CborError(f"header says {length} bytes, {len(body)} came")
    return {"op": first & 7, "version": first >> 3 & 3, "flags": flags, "group": group, "seq": seq, "id": command, "body": loads(body)}


def crc16_xmodem(data):
    crc = 0
    for byte in data:
        crc ^= byte << 8
        for _ in range(8):
            crc = (crc << 1 ^ 0x1021) if crc & 0x8000 else crc << 1
            crc &= 0xFFFF
    return crc


FIRST, CONTINUATION = b"\x06\x09", b"\x04\x14"
MAX_FRAME = 127


def frames(data):
    """The lines a packet goes in on a serial line, each with its newline."""
    raw = struct.pack(">H", len(data) + 2) + data + struct.pack(">H", crc16_xmodem(data))
    per_line = (MAX_FRAME - 3) // 4 * 3
    out = []
    for at in range(0, len(raw), per_line):
        marker = FIRST if at == 0 else CONTINUATION
        out.append(marker + base64.b64encode(raw[at : at + per_line]) + b"\n")
    return out


class OpensslDtls:
    """SMP over DTLS 1.2, as Zephyr's MCUMGR_TRANSPORT_UDP_DTLS has it: `openssl s_client -dtls1_2` as the
    pipe, as Python's standard library has no DTLS. A packet written to its stdin in one write is one read
    for it, so one record and one datagram; what comes back is on its stdout, a packet after another, which
    the SMP header's length splits. With a PSK (identity and hex key), or trusting `ca` for `name`."""

    def __init__(self, address, psk=None, ca=None, name=None, cipher=None, connect_timeout=30):
        import subprocess  # noqa: PLC0415 - only this transport needs it
        import threading  # noqa: PLC0415

        args = ["openssl", "s_client", "-dtls1_2", "-connect", address, "-quiet", "-timeout"]
        if psk is not None:
            identity, key = psk
            args += ["-psk_identity", identity, "-psk", key, "-cipher", "PSK-AES128-CCM8:@SECLEVEL=0"]
        if ca is not None:
            args += ["-CAfile", ca, "-verify_hostname", name, "-verify_return_error"]
        if cipher is not None:
            args += ["-cipher", f"{cipher}:@SECLEVEL=0"]
        self.process = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.pending = b""
        self.lock = threading.Condition()
        self.errors = b""
        threading.Thread(target=self._read, args=(self.process.stdout, False), daemon=True).start()
        threading.Thread(target=self._read, args=(self.process.stderr, True), daemon=True).start()

    def _read(self, stream, errors):
        import os  # noqa: PLC0415

        while True:
            chunk = os.read(stream.fileno(), 65536)
            with self.lock:
                if errors:
                    self.errors += chunk
                else:
                    self.pending += chunk
                self.lock.notify_all()
            if not chunk:
                return

    def send(self, data):
        self.process.stdin.write(data)
        self.process.stdin.flush()

    def receive(self, timeout):
        import time  # noqa: PLC0415

        deadline = time.monotonic() + timeout
        with self.lock:
            while True:
                if len(self.pending) >= HEADER.size:
                    length = HEADER.unpack(self.pending[: HEADER.size])[2]
                    if len(self.pending) >= HEADER.size + length:
                        whole = self.pending[: HEADER.size + length]
                        self.pending = self.pending[HEADER.size + length :]
                        return whole
                left = deadline - time.monotonic()
                if left <= 0 or self.process.poll() is not None and not self.pending:
                    raise TimeoutError(f"no answer over DTLS: {self.errors.decode(errors='replace')[-400:]}")
                self.lock.wait(min(left, 0.2))

    def close(self):
        self.process.kill()
        self.process.wait()


class Reassembler:
    """Packets back from lines, which come with or without their newline."""

    def __init__(self):
        self.buffer = None
        self.expected = None

    def feed(self, line):
        line = line.rstrip(b"\r\n")
        if line.startswith(FIRST):
            raw = base64.b64decode(line[2:], validate=True)
            self.expected = struct.unpack(">H", raw[:2])[0]
            self.buffer = raw[2:]
        elif line.startswith(CONTINUATION) and self.buffer is not None:
            self.buffer += base64.b64decode(line[2:], validate=True)
        else:
            return None
        if len(self.buffer) < self.expected:
            return None
        data, self.buffer = self.buffer, None
        if len(data) != self.expected or crc16_xmodem(data[:-2]) != struct.unpack(">H", data[-2:])[0]:
            raise CborError("bad CRC or length")
        return data[:-2]


class SmpError(Exception):
    def __init__(self, rc, body):
        super().__init__(f"rc {rc}: {body}")
        self.rc = rc
        self.body = body


class Client:
    """Requests and their answers, over a transport with `send(packet)` and `receive(timeout)` of whole packets."""

    def __init__(self, transport, version=1):
        self.transport = transport
        self.version = version
        self.seq = 0

    def request(self, op, group, command, body, timeout=10):
        self.seq = (self.seq + 1) & 0xFF
        self.transport.send(packet(op, group, command, body, self.seq, self.version))
        while True:
            answer = parse_packet(self.transport.receive(timeout))
            if answer["seq"] == self.seq and answer["group"] == group and answer["id"] == command:
                break
        if answer["op"] != op + 1:
            raise CborError(f"answered with op {answer['op']}")
        body = answer["body"]
        if isinstance(body, dict) and body.get("rc", 0) != 0:
            raise SmpError(body["rc"], body)
        if isinstance(body, dict) and "err" in body:
            raise SmpError(body["err"].get("rc"), body)
        return body

    def echo(self, text):
        return self.request(OP_WRITE, GROUP_OS, OS_ECHO, {"d": text})["r"]

    def params(self):
        return self.request(OP_READ, GROUP_OS, OS_PARAMS, {})

    def reset(self):
        return self.request(OP_WRITE, GROUP_OS, OS_RESET, {})

    def image_list(self):
        return self.request(OP_READ, GROUP_IMAGE, IMAGE_STATE, {})["images"]

    def image_test(self, hash_):
        return self.request(OP_WRITE, GROUP_IMAGE, IMAGE_STATE, {"hash": hash_, "confirm": False})["images"]

    def image_confirm(self, hash_=None):
        body = {"confirm": True}
        if hash_ is not None:
            body["hash"] = hash_
        return self.request(OP_WRITE, GROUP_IMAGE, IMAGE_STATE, body)["images"]

    def image_erase(self):
        return self.request(OP_WRITE, GROUP_IMAGE, IMAGE_ERASE, {})

    def image_upload(self, image, chunk=None, progress=None):
        """Sends a whole image, in pieces sized to what the device's buffer takes, carrying on from wherever
        it says it's got to."""
        if chunk is None:
            # What's left of the device's buffer after the header, the map around the data, the first
            # request's length and hash, and the CRC.
            chunk = self.params().get("buf_size", 512) - 8 - 128
        sha = hashlib.sha256(image).digest()
        offset = 0
        while offset < len(image):
            piece = image[offset : offset + chunk]
            body = {"off": offset, "data": piece}
            if offset == 0:
                body.update({"image": 0, "len": len(image), "sha": sha})
            answer = self.request(OP_WRITE, GROUP_IMAGE, IMAGE_UPLOAD, body)
            offset = answer["off"]
            if progress:
                progress(offset, len(image))
        return sha

    def fs_upload(self, name, data, chunk=256):
        """A file, in pieces, carrying on from wherever the device says it's got to."""
        offset = 0
        while True:
            body = {"name": name, "off": offset, "data": data[offset : offset + chunk]}
            if offset == 0:
                body["len"] = len(data)
            offset = self.request(OP_WRITE, GROUP_FS, FS_FILE, body)["off"]
            if offset >= len(data):
                return

    def fs_download(self, name):
        data = b""
        total = None
        while total is None or len(data) < total:
            answer = self.request(OP_READ, GROUP_FS, FS_FILE, {"name": name, "off": len(data)})
            if answer["off"] != len(data):
                raise CborError(f"a piece from {answer['off']}, not {len(data)}")
            if total is None:
                total = answer["len"]
            if not answer["data"] and len(data) < total:
                raise CborError("nothing more, short of the length")
            data += answer["data"]
        return data

    def fs_status(self, name):
        return self.request(OP_READ, GROUP_FS, FS_STATUS, {"name": name})["len"]

    def fs_hash(self, name, kind="sha256", off=None, length=None):
        body = {"name": name, "type": kind}
        if off is not None:
            body["off"] = off
        if length is not None:
            body["len"] = length
        return self.request(OP_READ, GROUP_FS, FS_HASH, body)

    def settings_read(self, name):
        return self.request(OP_READ, GROUP_SETTINGS, SETTINGS_VALUE, {"name": name})["val"]

    def settings_write(self, name, value):
        return self.request(OP_WRITE, GROUP_SETTINGS, SETTINGS_VALUE, {"name": name, "val": value})

    def settings_delete(self, name):
        return self.request(OP_WRITE, GROUP_SETTINGS, SETTINGS_DELETE, {"name": name})

    def settings_commit(self):
        return self.request(OP_WRITE, GROUP_SETTINGS, SETTINGS_COMMIT, {})

    def stat_list(self):
        return self.request(OP_READ, GROUP_STAT, STAT_LIST, {})["stat_list"]

    def stat_show(self, group):
        return self.request(OP_READ, GROUP_STAT, STAT_SHOW, {"name": group})["fields"]

    def shell_exec(self, argv):
        answer = self.request(OP_WRITE, GROUP_SHELL, SHELL_EXEC, {"argv": list(argv)})
        return answer["o"], answer["ret"]


def image_hash(image):
    """The hash img_mgmt names an image by: its SHA256 TLV, which is what it says, read the way MCUboot's
    documentation lays an image out."""
    magic, _load, hdr_size, protect_size, img_size = struct.unpack("<IIHHI", image[:16])
    if magic != 0x96F3B83D:
        raise ValueError("not an MCUboot image")
    at = hdr_size + img_size + protect_size
    tlv_magic, total = struct.unpack("<HH", image[at : at + 4])
    if tlv_magic != 0x6907:
        raise ValueError("no TLVs")
    end, at = at + total, at + 4
    while at < end:
        kind, length = struct.unpack("<HH", image[at : at + 4])
        if kind == 0x10:
            return image[at + 4 : at + 4 + length]
        at += 4 + length
    raise ValueError("no SHA256 TLV")


def image_version(image):
    major, minor, revision, build = struct.unpack("<BBHI", image[20:28])
    return f"{major}.{minor}.{revision}" + (f".{build}" if build else "")
