"""A reader of CTF 1.8 streams, by their TSDL metadata, for as much of TSDL as Zephyr's
`subsys/tracing/ctf/tsdl/metadata` uses: integer type aliases (size, alignment, signedness, ASCII), a
`trace` block's byte order, a `stream` whose event header is a struct, and events whose fields are a
struct of those integers and of fixed arrays of them. Babeltrace 2 would do, but isn't installed here;
this reads the metadata the same way, rather than knowing the layout itself, so the stream is held to
Zephyr's description and not Hermes's.

With packets in the metadata, as Zephyr's has (a packet header with the stream's id, a context with `packet_size`),
the stream is packets end to end, each held to its size; without, events end to end, as babeltrace reads a stream
with no packets.

    python3 ctf_read.py --metadata METADATA STREAM     prints each event, one to a line
"""

import argparse
import re
import sys


class CtfError(Exception):
    pass


class Integer:
    def __init__(self, size, align, signed, ascii_):
        if size % 8 or align % 8:
            raise CtfError("only whole bytes are supported")
        self.size = size // 8
        self.align = align // 8
        self.signed = signed
        self.ascii = ascii_


class Array:
    def __init__(self, element, length):
        self.element = element
        self.length = length


def _strip_comments(text):
    return re.sub(r"/\*.*?\*/", " ", text, flags=re.S)


def _tokens(text):
    return re.findall(r":=|[A-Za-z_][A-Za-z0-9_.]*|0[xX][0-9a-fA-F]+|\d+|[{}\[\];=,]", text)


class Metadata:
    """What a TSDL file says: the event header's fields and each event's, by id."""

    def __init__(self, text):
        self.types = {}
        self.byte_order = "little"
        self.structs = {}
        self.header = None
        self.packet_header = None
        self.packet_context = None
        self.events = {}
        self._t = _tokens(_strip_comments(text))
        self._i = 0
        while self._i < len(self._t):
            self._top()
        if self.header is None:
            raise CtfError("no stream event header")
        for name in ("timestamp", "id"):
            if name not in [field for field, _ in self.header]:
                raise CtfError(f"the event header has no {name}")

    # The tokenizer's cursor.
    def _peek(self):
        return self._t[self._i] if self._i < len(self._t) else None

    def _next(self):
        token = self._peek()
        if token is None:
            raise CtfError("the metadata ends early")
        self._i += 1
        return token

    def _expect(self, token):
        got = self._next()
        if got != token:
            raise CtfError(f"expected {token!r}, got {got!r}")

    def _top(self):
        word = self._next()
        if word == "typealias":
            self._expect("integer")
            integer = self._integer()
            self._expect(":=")
            self.types[self._next()] = integer
            self._expect(";")
        elif word == "struct":
            name = self._next()
            self.structs[name] = self._fields()
            self._expect(";")
        elif word == "trace":
            values, structs = self._block()
            byte_order = values.get("byte_order", "le")
            if byte_order not in ("le", "be"):
                raise CtfError(f"byte order {byte_order}")
            self.byte_order = "little" if byte_order == "le" else "big"
            self.packet_header = structs.get("packet.header")
        elif word == "stream":
            _, structs = self._block()
            self.header = structs.get("event.header")
            self.packet_context = structs.get("packet.context")
        elif word == "event":
            self._event()
        else:
            raise CtfError(f"unknown block {word!r}")

    def _block(self):
        """A `{ ... };` of `key = value;` and `key := struct NAME;` or `key := struct { fields };`."""
        self._expect("{")
        values, structs = {}, {}
        while self._peek() != "}":
            key = self._next()
            if self._peek() == ":=":
                self._next()
                self._expect("struct")
                if self._peek() == "{":
                    structs[key] = self._fields()
                else:
                    name = self._next()
                    if name not in self.structs:
                        raise CtfError(f"unknown struct {name!r}")
                    structs[key] = self.structs[name]
            else:
                self._expect("=")
                values[key] = self._next()
            self._expect(";")
        self._expect("}")
        self._expect(";")
        return values, structs

    def _assignments(self):
        """A `{ key = value; ... }` block, which only has words and numbers."""
        self._expect("{")
        values = {}
        while self._peek() != "}":
            key = self._next()
            self._expect("=")
            values[key] = self._next()
            self._expect(";")
        self._expect("}")
        return values

    def _integer(self):
        values = self._assignments()
        try:
            size = int(values["size"], 0)
        except KeyError:
            raise CtfError("an integer with no size") from None
        align = int(values.get("align", "8"), 0)
        signed = values.get("signed", "false") == "true"
        return Integer(size, align, signed, values.get("encoding") == "ASCII")

    def _fields(self):
        self._expect("{")
        fields = []
        while self._peek() != "}":
            type_name = self._next()
            if type_name not in self.types:
                raise CtfError(f"unknown type {type_name!r}")
            kind = self.types[type_name]
            name = self._next()
            if self._peek() == "[":
                self._next()
                kind = Array(kind, int(self._next(), 0))
                self._expect("]")
            self._expect(";")
            fields.append((name, kind))
        self._expect("}")
        return fields

    def _event(self):
        self._expect("{")
        name = None
        number = None
        fields = []
        while self._peek() != "}":
            key = self._next()
            if key == "fields":
                self._expect(":=")
                self._expect("struct")
                fields = self._fields()
                self._expect(";")
                continue
            self._expect("=")
            value = self._next()
            self._expect(";")
            if key == "name":
                name = value
            elif key == "id":
                number = int(value, 0)
        self._expect("}")
        self._expect(";")
        if name is None or number is None:
            raise CtfError("an event with no name or id")
        if number in self.events:
            raise CtfError(f"two events with id {number:#x}")
        self.events[number] = (name, fields)


class Reader:
    def __init__(self, metadata, data):
        self.m = metadata
        self.data = data
        self.at = 0

    def _integer(self, kind):
        # Alignment is from the start of the packet, here the stream; Zephyr's is all 8 bits.
        self.at += -self.at % kind.align
        end = self.at + kind.size
        if end > len(self.data):
            raise CtfError(f"an event cut short at byte {self.at}")
        value = int.from_bytes(self.data[self.at : end], self.m.byte_order, signed=kind.signed)
        self.at = end
        return value

    def _value(self, kind):
        if isinstance(kind, Array):
            values = [self._integer(kind.element) for _ in range(kind.length)]
            if kind.element.ascii:
                text = bytes(values)
                return text.split(b"\0", 1)[0].decode("ascii", errors="replace")
            return values
        return self._integer(kind)

    def _struct(self, fields):
        return {name: self._value(kind) for name, kind in fields}

    def _event(self):
        start = self.at
        header = self._struct(self.m.header)
        number = header["id"]
        if number not in self.m.events:
            raise CtfError(f"unknown event id {number:#x} at byte {start}")
        name, fields = self.m.events[number]
        return header["timestamp"], name, self._struct(fields)

    def events(self):
        """Each event, as (timestamp, name, fields). With packets in the metadata, the stream is packets end to end,
        each as long as its context's `packet_size` says in bits, and holding whole events to its end exactly; without,
        events end to end, until the stream ends between two of them."""
        if self.m.packet_header is None and self.m.packet_context is None:
            while self.at < len(self.data):
                yield self._event()
            return
        while self.at < len(self.data):
            start = self.at
            if self.m.packet_header:
                self._struct(self.m.packet_header)
            context = self._struct(self.m.packet_context or [])
            bits = context.get("packet_size")
            if bits is None or bits % 8:
                raise CtfError(f"a packet at byte {start} with a size of {bits} bits")
            end = start + bits // 8
            if end <= self.at or end > len(self.data):
                raise CtfError(f"a packet at byte {start} of {bits // 8} bytes, which doesn't fit")
            while self.at < end:
                event = self._event()
                if self.at > end:
                    raise CtfError(f"an event past its packet's end at byte {end}")
                yield event


def read(metadata_text, data):
    return list(Reader(Metadata(metadata_text), data).events())


def format_event(event):
    timestamp, name, fields = event
    shown = ", ".join(f"{key} = {value!r}" if isinstance(value, str) else f"{key} = {value}" for key, value in fields.items())
    return f"[{timestamp}] {name}: {{ {shown} }}"


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--metadata", required=True)
    parser.add_argument("stream")
    args = parser.parse_args()
    with open(args.metadata, encoding="utf-8") as f:
        text = f.read()
    with open(args.stream, "rb") as f:
        data = f.read()
    try:
        for event in read(text, data):
            print(format_event(event))
    except CtfError as error:
        print(f"ctf_read: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
