#!/usr/bin/env python3
"""Turns Hermes's binary logs back into text, and reads its telemetry.

An image built with CONFIG_LOG_DICTIONARY_SUPPORT has no format strings in it. Its console carries
lines like `HLOG1:DQEAws+Tg53hAQU=*fb04` among anything else that's printed, and the strings are
in the ELF file, in a section that isn't loaded. So:

    log_decode.py decode --elf image.elf console.txt   # the text of everything logged
    log_decode.py dictionary image.elf                 # what's in the section
    log_decode.py telemetry console.txt                # telemetry replies, as text
    log_decode.py size image.elf other.elf             # what each image takes up in memory

The layouts are described in kernel/kcore/src/log/record.rs, log/frame.rs and telemetry.rs. Nothing
here trusts its input: damage shows up as a DecodeError, or a line saying so, and not a traceback.
"""

import argparse
import base64
import binascii
import dataclasses
import re
import struct
import sys

LOG_PREFIX = "HLOG1:"
TELEMETRY_PREFIX = "HTEL1:"
FRAME_RE = re.compile(r"(HLOG1|HTEL1):([A-Za-z0-9+/=]*)\*([0-9a-fA-F]{4})")
TEXT_LINE_RE = re.compile(r"^\[\d{5,}\.\d{3}\] (?:<(?:err|wrn|inf|dbg)> (?:isr|t\d+) |--- )")
LEVELS = {1: "err", 2: "wrn", 3: "inf", 4: "dbg"}

DICT_SECTION = "hermes_log_dict"
DICT_MAGIC = b"HD"
DICT_KIND_SITE = 1
DICT_KIND_IMAGE = 2
RECORD_VERSION = 1

KIND_TEXT = 0
KIND_DICTIONARY = 1
KIND_DROPPED = 2

TAG_UINT = 1
TAG_I8 = 2
TAG_I16 = 3
TAG_I32 = 4
TAG_I64 = 5
TAG_BOOL = 6
TAG_CHAR = 7
TAG_STR = 8
SIGNED_BITS = {TAG_I8: 8, TAG_I16: 16, TAG_I32: 32, TAG_I64: 64}


class DecodeError(Exception):
    """Something can't be read: bad data, rather than a bug here."""


# ---------------------------------------------------------------------------------------------
# ELF files. Only the little-endian ones that Hermes makes.


def _elf_layout(data):
    if len(data) < 52 or data[:4] != b"\x7fELF":
        raise DecodeError("not an ELF file")
    elf_class, encoding = data[4], data[5]
    if encoding != 1 or elf_class not in (1, 2):
        raise DecodeError("not a little-endian ELF file of a known class")
    return elf_class == 2


SHT_NOBITS = 8
SHF_ALLOC = 2


def _section_headers(data):
    """Yields (name, type, flags, contents) for every section."""
    wide = _elf_layout(data)
    try:
        if wide:
            shoff = struct.unpack_from("<Q", data, 0x28)[0]
            shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x3a)
            entry = "<IIQQQQIIQQ"
        else:
            shoff = struct.unpack_from("<I", data, 0x20)[0]
            shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 0x2e)
            entry = "<IIIIIIIIII"
        headers = [struct.unpack_from(entry, data, shoff + i * shentsize) for i in range(shnum)]
        names = headers[shstrndx]
    except (struct.error, IndexError) as error:
        raise DecodeError(f"bad section table: {error}") from error
    names = data[names[4] : names[4] + names[5]]
    for header in headers:
        name_at, sh_type, flags, offset, size = header[0], header[1], header[2], header[4], header[5]
        end = names.find(b"\0", name_at)
        name = names[name_at : end if end >= 0 else None].decode("utf-8", "replace")
        yield name, sh_type, flags, data[offset : offset + size]


def elf_sections(data):
    """Returns {name: bytes} for every section that occupies space in the file."""
    return {name: contents for name, sh_type, _, contents in _section_headers(data) if sh_type != SHT_NOBITS}


def elf_segments(data):
    """Returns (file offset, bytes in the file, bytes in memory) for every loaded segment."""
    wide = _elf_layout(data)
    try:
        if wide:
            phoff = struct.unpack_from("<Q", data, 0x20)[0]
            phentsize, phnum = struct.unpack_from("<HH", data, 0x36)
        else:
            phoff = struct.unpack_from("<I", data, 0x1c)[0]
            phentsize, phnum = struct.unpack_from("<HH", data, 0x2a)
        segments = []
        for i in range(phnum):
            at = phoff + i * phentsize
            if wide:
                p_type, _, offset, _, _, filesz, memsz = struct.unpack_from("<IIQQQQQ", data, at)
            else:
                p_type, offset, _, _, filesz, memsz = struct.unpack_from("<IIIIII", data, at)
            if p_type == 1:  # PT_LOAD
                segments.append((offset, filesz, memsz))
    except struct.error as error:
        raise DecodeError(f"bad program headers: {error}") from error
    return segments


def image_size(data):
    """What an image takes in memory: bytes it brings with it, and all it occupies when running."""
    segments = elf_segments(data)
    return sum(s[1] for s in segments), sum(s[2] for s in segments)


def used_size(data):
    """Bytes loaded, less the zeros at the end of each section. Linker scripts pad sections to pages,
    inside segments too, so this is what shows a difference smaller than a page. Measuring whole
    segments would make a section crossing a page boundary look like a real change in size."""
    return sum(
        len(contents.rstrip(b"\0"))
        for _, sh_type, flags, contents in _section_headers(data)
        if sh_type != SHT_NOBITS and flags & SHF_ALLOC
    )


def loaded_bytes(data):
    """Everything that gets into memory from the file."""
    return b"".join(data[offset : offset + filesz] for offset, filesz, _ in elf_segments(data))


# ---------------------------------------------------------------------------------------------
# The dictionary.


@dataclasses.dataclass(frozen=True)
class Site:
    site_id: int
    level: int
    line: int
    module: str
    file: str
    format: str


@dataclasses.dataclass
class Dictionary:
    sites: dict
    tick_hz: int
    modules: dict


def module_id(name):
    hash_value = _fnv(0x811C9DC5, name.encode())
    return (hash_value ^ (hash_value >> 16)) & 0xFFFF


def site_id(module, file, line, text):
    hash_value = _fnv(0x811C9DC5, module.encode())
    hash_value = _fnv(hash_value, file.encode())
    hash_value = _fnv(hash_value, struct.pack("<I", line))
    return _fnv(hash_value, text.encode())


def _fnv(hash_value, data):
    for byte in data:
        hash_value = ((hash_value ^ byte) * 0x01000193) & 0xFFFFFFFF
    return hash_value


def parse_dictionary(section):
    """Reads the dictionary section. Different call sites with one number are an error: that
    would give wrong text with no sign of it. The cure is to reword one of the messages."""
    at, sites, tick_hz, modules = 0, {}, 0, {}
    while at < len(section):
        # Anything but a magic number is padding the linker added.
        if section[at : at + 2] != DICT_MAGIC:
            if section[at] != 0:
                raise DecodeError(f"dictionary is damaged at offset {at:#x}")
            at += 1
            continue
        if at + 5 > len(section):
            raise DecodeError(f"dictionary ends early at offset {at:#x}")
        kind = section[at + 2]
        length = struct.unpack_from("<H", section, at + 3)[0]
        entry = section[at : at + length]
        if length < 5 or len(entry) != length:
            raise DecodeError(f"dictionary entry has a bad length at offset {at:#x}")
        if kind == DICT_KIND_IMAGE:
            if length != 10:
                raise DecodeError(f"dictionary's image entry has a bad length at offset {at:#x}")
            tick_hz = struct.unpack_from("<I", entry, 5)[0]
            if entry[9] != RECORD_VERSION:
                raise DecodeError(f"this tool doesn't know record format {entry[9]}")
        elif kind == DICT_KIND_SITE:
            site = _parse_site(entry, at)
            if sites.setdefault(site.site_id, site) != site:
                other = sites[site.site_id]
                raise DecodeError(
                    f"two call sites share number {site.site_id:#x}: "
                    f"{site.file}:{site.line} and {other.file}:{other.line}. Reword one of them."
                )
            modules[module_id(site.module)] = site.module
        else:
            raise DecodeError(f"dictionary entry of unknown kind {kind} at offset {at:#x}")
        at += length
    return Dictionary(sites, tick_hz, modules)


def _parse_site(entry, at):
    if len(entry) < 21:
        raise DecodeError(f"dictionary entry too short at offset {at:#x}")
    site, level, line, module_len, file_len, format_len = struct.unpack_from("<IBIBHH", entry, 5)
    if 19 + module_len + file_len + format_len != len(entry):
        raise DecodeError(f"dictionary entry's lengths don't add up at offset {at:#x}")
    strings = entry[19:]
    try:
        module = strings[:module_len].decode()
        file = strings[module_len : module_len + file_len].decode()
        text = strings[module_len + file_len :].decode()
    except UnicodeDecodeError as error:
        raise DecodeError(f"dictionary entry isn't text at offset {at:#x}") from error
    return Site(site, level, line, module, file, text)


def load_dictionary_bytes(data):
    sections = elf_sections(data)
    if DICT_SECTION not in sections:
        raise DecodeError(f"there's no {DICT_SECTION} section: it wasn't built for binary logging")
    return parse_dictionary(sections[DICT_SECTION])


def load_dictionary(path):
    with open(path, "rb") as f:
        return load_dictionary_bytes(f.read())


# ---------------------------------------------------------------------------------------------
# Records.


@dataclasses.dataclass
class Record:
    kind: int
    level: int
    from_isr: bool
    truncated: bool
    thread: int
    ticks: int
    module: str = ""
    message: str = ""
    module_id: int = 0
    site: int = 0
    args: list = dataclasses.field(default_factory=list)
    args_damaged: bool = False
    count: int = 0


class _Reader:
    def __init__(self, data):
        self.data, self.at = data, 0

    def take(self, length):
        if length > len(self.data) - self.at:
            raise DecodeError("record ends early")
        taken = self.data[self.at : self.at + length]
        self.at += length
        return taken

    def varint(self):
        value = 0
        for i in range(10):
            byte = self.take(1)[0]
            bits = byte & 0x7F
            if i == 9 and bits > 1:
                raise DecodeError("number too big")
            value |= bits << (7 * i)
            if not byte & 0x80:
                return value
        raise DecodeError("number too long")

    def signed(self, bits):
        raw = self.varint()
        value = (raw >> 1) ^ -(raw & 1)
        if not -(1 << (bits - 1)) <= value < (1 << (bits - 1)):
            raise DecodeError("number out of range for its type")
        return value

    def rest(self):
        return self.take(len(self.data) - self.at)


def _text(raw):
    try:
        return raw.decode()
    except UnicodeDecodeError as error:
        raise DecodeError("text that isn't text") from error


def decode_record(data):
    reader = _Reader(data)
    first = reader.take(1)[0]
    if first & 0x80:
        raise DecodeError("a later version of the record format")
    kind, level = first & 3, (first >> 2) & 7
    thread = reader.varint()
    if thread > 0xFFFF:
        raise DecodeError("thread number out of range")
    record = Record(kind, level, bool(first & 0x20), bool(first & 0x40), thread, reader.varint())
    if kind == KIND_TEXT:
        _check_level(level)
        record.module = _text(reader.take(reader.take(1)[0]))
        record.message = _text(reader.rest())
    elif kind == KIND_DICTIONARY:
        _check_level(level)
        record.module_id, record.site = struct.unpack("<HI", reader.take(6))
        try:
            while reader.at < len(data):
                record.args.append(_decode_arg(reader))
        except DecodeError:
            record.args_damaged = True
    elif kind == KIND_DROPPED:
        if level != 0:
            raise DecodeError("a level on a report of drops")
        record.count = reader.varint()
        if record.count > 0xFFFFFFFF:
            raise DecodeError("count out of range")
        if reader.at != len(data):
            raise DecodeError("bytes after the end of a report of drops")
    else:
        raise DecodeError(f"unknown kind {kind}")
    return record


def _check_level(level):
    if level not in LEVELS:
        raise DecodeError(f"unknown level {level}")


def _decode_arg(reader):
    tag = reader.take(1)[0]
    if tag == TAG_UINT:
        return ("uint", 64, reader.varint())
    if tag in SIGNED_BITS:
        bits = SIGNED_BITS[tag]
        return ("int", bits, reader.signed(bits))
    if tag == TAG_BOOL:
        value = reader.varint()
        if value > 1:
            raise DecodeError("a bool that's neither")
        return ("bool", 0, value == 1)
    if tag == TAG_CHAR:
        code = reader.varint()
        if code > 0x10FFFF or 0xD800 <= code <= 0xDFFF:
            raise DecodeError("not a character")
        return ("char", 0, chr(code))
    if tag == TAG_STR:
        return ("str", 0, _text(reader.take(reader.varint())))
    raise DecodeError(f"unknown argument tag {tag}")


# ---------------------------------------------------------------------------------------------
# Rust's formatting, for what kcore::log::format lets through.

SPEC_RE = re.compile(r"^(?:(?P<fill>.)?(?P<align>[<^>]))?(?P<plus>\+)?(?P<alt>#)?(?P<zero>0)?(?P<width>\d+)?(?P<type>[?xXbo])?$", re.S)
RADIX = {"x": ("x", "0x"), "X": ("X", "0x"), "b": ("b", "0b"), "o": ("o", "0o")}


def _pad(text, width, fill, align, default):
    missing = width - len(text)
    if missing <= 0:
        return text
    align = align or default
    if align == "<":
        return text + fill * missing
    if align == ">":
        return fill * missing + text
    return fill * (missing // 2) + text + fill * (missing - missing // 2)


def _debug_escape(text, quote):
    out = []
    for ch in text:
        if ch == quote:
            out.append("\\" + ch)
        elif ch == "\\":
            out.append("\\\\")
        elif ch == "\t":
            out.append("\\t")
        elif ch == "\r":
            out.append("\\r")
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\0":
            out.append("\\0")
        elif ch.isprintable():
            out.append(ch)
        else:
            out.append(f"\\u{{{ord(ch):x}}}")
    return "".join(out)


def format_arg(spec, arg):
    """Formats one argument as Rust would for this spec, or raises DecodeError."""
    match = SPEC_RE.match(spec)
    if not match:
        raise DecodeError(f"unsupported format spec {spec!r}")
    kind, bits, value = arg
    width = int(match["width"] or 0)
    fill = match["fill"] or " "
    align = match["align"]
    spec_type = match["type"]
    if kind in ("uint", "int"):
        return _format_integer(match, kind, bits, value, width, fill, align, spec_type)
    if spec_type in RADIX:
        raise DecodeError(f"{{:{spec}}} on a {kind}")
    if kind == "bool":
        return _pad("true" if value else "false", width, fill, align, "<")
    if kind == "char":
        if spec_type == "?":
            return "'" + _debug_escape(value, "'") + "'"
        return _pad(value, width, fill, align, "<")
    if kind == "str":
        if spec_type == "?":
            return '"' + _debug_escape(value, '"') + '"'
        return _pad(value, width, fill, align, "<")
    raise DecodeError(f"unknown kind of argument {kind}")


def _format_integer(match, kind, bits, value, width, fill, align, spec_type):
    prefix = ""
    if spec_type in RADIX:
        # A negative number shows its two's complement, at its own width.
        digits = format(value & ((1 << bits) - 1) if value < 0 else value, RADIX[spec_type][0])
        if match["alt"]:
            prefix = RADIX[spec_type][1]
        sign = "+" if match["plus"] else ""
    else:
        digits = str(abs(value))
        sign = "-" if value < 0 else ("+" if match["plus"] else "")
    if match["zero"]:
        missing = max(0, width - len(sign) - len(prefix) - len(digits))
        return sign + prefix + "0" * missing + digits
    return _pad(sign + prefix + digits, width, fill, align, ">")


def format_message(text, args):
    """Fills in a format string. Missing arguments, of a record cut short, show as <?>."""
    out, at, index, length = [], 0, 0, len(text)
    while at < length:
        ch = text[at]
        if ch == "{" and text[at + 1 : at + 2] == "{":
            out.append("{")
            at += 2
        elif ch == "}" and text[at + 1 : at + 2] == "}":
            out.append("}")
            at += 2
        elif ch == "{":
            # A fill can be a brace of neither kind, as kcore's check refuses those, so the first
            # closing brace ends it.
            end = text.find("}", at)
            if end < 0:
                raise DecodeError(f"bad format string {text!r}")
            inner = text[at + 1 : end]
            if inner and inner[0] != ":":
                raise DecodeError(f"bad format string {text!r}")
            if index < len(args):
                out.append(format_arg(inner[1:], args[index]))
            else:
                out.append("<?>")
            index += 1
            at = end + 1
        elif ch == "}":
            raise DecodeError(f"bad format string {text!r}")
        else:
            out.append(ch)
            at += 1
    if index < len(args):
        raise DecodeError(f"{len(args)} arguments for {index} placeholders in {text!r}")
    return "".join(out)


# ---------------------------------------------------------------------------------------------
# Whole records as lines of text, the same as kcore::log::text writes on the image.


def _prefix(record, tick_hz, show_time):
    if not show_time:
        return ""
    hz = tick_hz or 1000
    return f"[{record.ticks // hz:05}.{(record.ticks % hz) * 1000 // hz:03}] "


def _source(record, level, show_thread):
    if not show_thread:
        return f"<{LEVELS[level]}> "
    return f"<{LEVELS[level]}> isr " if record.from_isr else f"<{LEVELS[level]}> t{record.thread} "


def render_record(record, dictionary, show_time=True, show_thread=True):
    """A record as a line. Raises DecodeError if its dictionary entry can't explain it."""
    hz = dictionary.tick_hz if dictionary else 0
    start = _prefix(record, hz, show_time)
    suffix = " <truncated>" if record.truncated else ""
    if record.kind == KIND_DROPPED:
        return f"{start}--- {record.count} messages dropped ---{suffix}"
    source = _source(record, record.level, show_thread)
    if record.kind == KIND_TEXT:
        return f"{start}{source}{record.module}: {record.message}{suffix}"
    if dictionary is None:
        raise DecodeError("a dictionary record, but no dictionary")
    site = dictionary.sites.get(record.site)
    if site is None:
        raise DecodeError(f"call site {record.site:#x} isn't in this image: the wrong ELF file?")
    if module_id(site.module) != record.module_id:
        raise DecodeError(f"call site {record.site:#x} is in module {site.module}, not {record.module_id:#x}")
    if site.level != record.level:
        raise DecodeError(f"call site {record.site:#x} logs at another level")
    if record.args_damaged:
        raise DecodeError(f"call site {record.site:#x}: damaged arguments")
    return f"{start}{source}{site.module}: {format_message(site.format, record.args)}{suffix}"


# ---------------------------------------------------------------------------------------------
# Streams.


def parse_frame(line):
    """Finds a frame in a line. Returns (prefix, record bytes) or None, or raises DecodeError."""
    match = FRAME_RE.search(line)
    if not match:
        if LOG_PREFIX in line or TELEMETRY_PREFIX in line:
            raise DecodeError("malformed frame")
        return None
    try:
        data = base64.b64decode(match[2], validate=True)
    except (binascii.Error, ValueError) as error:
        raise DecodeError(f"malformed frame: {error}") from error
    if binascii.crc_hqx(data, 0) != int(match[3], 16):
        raise DecodeError("damaged frame: its checksum is wrong")
    return match[1] + ":", data


TIME_RE = re.compile(r"^\[\d{5,}\.\d{3}\] ")
THREAD_RE = re.compile(r"^(<(?:err|wrn|inf|dbg)> )(?:isr|t\d+) ")


def _normalise_text_line(line, show_time, show_thread):
    if not show_time:
        line = TIME_RE.sub("", line)
    if not show_thread:
        line = THREAD_RE.sub(lambda m: m[1], line)
    return line


@dataclasses.dataclass
class StreamResult:
    lines: list
    damaged: int = 0
    telemetry: list = dataclasses.field(default_factory=list)


def decode_stream(text, dictionary, only_logs=False, show_time=True, show_thread=True):
    """Decodes a console's output. Frames become text, others pass through, and anything damaged
    becomes a line saying so, as one bad message shouldn't cost the rest."""
    result = StreamResult([])
    for line in text.splitlines():
        # What's already a log line is that, whatever its message says, or user mode could fake a
        # record of the kernel's by logging the text of one.
        if TEXT_LINE_RE.match(line):
            result.lines.append(_normalise_text_line(line, show_time, show_thread))
            continue
        try:
            frame = parse_frame(line)
        except DecodeError as error:
            result.damaged += 1
            result.lines.append(f"<damaged: {error}>")
            continue
        if frame is None:
            if not only_logs:
                result.lines.append(line)
            continue
        prefix, data = frame
        try:
            if prefix == TELEMETRY_PREFIX:
                result.telemetry.extend(decode_telemetry(data)["entries"])
                continue
            result.lines.append(render_record(decode_record(data), dictionary, show_time, show_thread))
        except DecodeError as error:
            result.damaged += 1
            result.lines.append(f"<damaged: {error}>")
    return result


# ---------------------------------------------------------------------------------------------
# Telemetry.


def decode_telemetry(data):
    """Reads a reply from the telemetry service. See kernel/kcore/src/telemetry.rs."""
    if len(data) < 10:
        raise DecodeError("telemetry reply too short")
    magic, version, op, total, next_cursor, count = struct.unpack_from("<HBBHHH", data)
    if magic != 0x4854 or version != 1 or op not in (1, 2):
        raise DecodeError("not a telemetry reply this tool knows")
    at, entries = 10, []
    for _ in range(count):
        if at + 2 > len(data):
            raise DecodeError("telemetry reply ends early")
        kind, length = data[at], data[at + 1]
        if kind not in (1, 2):
            raise DecodeError(f"unknown kind of statistic {kind}")
        if at + 2 + length + 8 > len(data):
            raise DecodeError("telemetry reply ends early")
        name = _text(data[at + 2 : at + 2 + length])
        value = struct.unpack_from("<Q", data, at + 2 + length)[0]
        entries.append(("counter" if kind == 1 else "gauge", name, value))
        at += 2 + length + 8
    if at != len(data):
        raise DecodeError("bytes after the end of a telemetry reply")
    return {"op": op, "total": total, "next": next_cursor, "entries": entries}


def render_telemetry(entries):
    return [f"{name} {kind} {value}" for kind, name, value in entries]


# ---------------------------------------------------------------------------------------------


def _read_stream(path):
    if path == "-":
        return sys.stdin.buffer.read().decode("utf-8", "replace")
    with open(path, "rb") as f:
        return f.read().decode("utf-8", "replace")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    decode = commands.add_parser("decode", help="turn a console stream into text")
    decode.add_argument("--elf", help="the image; only needed if it logs in binary")
    decode.add_argument("--only-logs", action="store_true", help="leave out everything that isn't a log message")
    decode.add_argument("--no-time", action="store_true", help="leave out timestamps")
    decode.add_argument("--no-thread", action="store_true", help="leave out where each message came from")
    decode.add_argument("--strict", action="store_true", help="fail if anything was damaged")
    decode.add_argument("stream", nargs="?", default="-")
    dictionary = commands.add_parser("dictionary", help="list the format strings in an image")
    dictionary.add_argument("elf")
    telemetry = commands.add_parser("telemetry", help="read telemetry replies from a console stream")
    telemetry.add_argument("stream", nargs="?", default="-")
    size = commands.add_parser("size", help="what images take up in memory")
    size.add_argument("elf", nargs="+")
    args = parser.parse_args(argv)
    try:
        if args.command == "decode":
            loaded = load_dictionary(args.elf) if args.elf else None
            result = decode_stream(
                _read_stream(args.stream), loaded, args.only_logs, not args.no_time, not args.no_thread
            )
            print("\n".join(result.lines))
            if result.damaged:
                print(f"{result.damaged} damaged", file=sys.stderr)
            return 1 if args.strict and result.damaged else 0
        if args.command == "dictionary":
            loaded = load_dictionary(args.elf)
            for site in sorted(loaded.sites.values(), key=lambda s: (s.file, s.line)):
                print(f"{site.site_id:08x} {LEVELS.get(site.level, '?')} {site.module} {site.file}:{site.line} {site.format!r}")
            return 0
        if args.command == "telemetry":
            result = decode_stream(_read_stream(args.stream), None, only_logs=True)
            print("\n".join(render_telemetry(result.telemetry)))
            return 0
        for path in args.elf:
            with open(path, "rb") as f:
                data = f.read()
            loaded, memory = image_size(data)
            print(f"{path}: {loaded} bytes loaded, {used_size(data)} used of those, {memory} in memory")
        return 0
    except DecodeError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
