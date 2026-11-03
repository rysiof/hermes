"""Makes Rust message definitions for kcore::mavlink from MAVLink's XML, in the standard library only.

What it does with a message is what the MAVLink specification says a generator does, written from that
and not from pymavlink's:

- On the wire the fields go largest type first, by the size of one element for an array, keeping the order
  of the XML among those of a size. Extension fields, after `<extensions/>`, aren't moved, and go last.
- CRC_EXTRA is the CRC-16/MCRF4XX of the message's name and a space, then for each field in wire order
  without the extensions, its type and a space, its name and a space, and for an array its length as one
  byte; and then that CRC's two bytes XORed together. A type is the base type: `uint8_t_mavlink_version` is
  `uint8_t`, and `char[16]` is `char`.

    mavgen.py tools/mavgen/messages.xml > kernel/kcore/src/mavlink/messages.rs
"""

import re
import sys
import xml.etree.ElementTree as ET

# Size, Rust type, and how a byte of it is taken, for each base type.
TYPES = {
    "uint8_t": (1, "u8"),
    "int8_t": (1, "i8"),
    "char": (1, "u8"),
    "uint16_t": (2, "u16"),
    "int16_t": (2, "i16"),
    "uint32_t": (4, "u32"),
    "int32_t": (4, "i32"),
    "float": (4, "f32"),
    "uint64_t": (8, "u64"),
    "int64_t": (8, "i64"),
    "double": (8, "f64"),
}

# Names that Rust has kept for itself.
RENAMED = {"type": "mav_type"}


def x25(data, crc=0xFFFF):
    for byte in data:
        tmp = byte ^ (crc & 0xFF)
        tmp = (tmp ^ (tmp << 4)) & 0xFF
        crc = ((crc >> 8) ^ (tmp << 8) ^ (tmp << 3) ^ (tmp >> 4)) & 0xFFFF
    return crc


class Field:
    def __init__(self, element, extension):
        self.name = element.get("name")
        kind = element.get("type")
        if kind == "uint8_t_mavlink_version":
            kind = "uint8_t"
        match = re.fullmatch(r"(\w+)\[(\d+)\]", kind)
        self.base = match[1] if match else kind
        self.array = int(match[2]) if match else 0
        if self.base not in TYPES:
            raise ValueError(f"{self.name}: no such type as {kind}")
        self.size, self.rust = TYPES[self.base]
        self.extension = extension
        self.description = " ".join((element.text or "").split())
        self.units = element.get("units")
        self.offset = 0

    @property
    def length(self):
        return self.size * (self.array or 1)

    @property
    def rust_name(self):
        return RENAMED.get(self.name, self.name)

    @property
    def rust_type(self):
        return f"[{self.rust}; {self.array}]" if self.array else self.rust


class Message:
    def __init__(self, element):
        self.id = int(element.get("id"))
        self.name = element.get("name")
        self.description = " ".join((element.findtext("description") or "").split())
        self.fields = []
        extension = False
        for child in element:
            if child.tag == "extensions":
                extension = True
            elif child.tag == "field":
                self.fields.append(Field(child, extension))
        base = [f for f in self.fields if not f.extension]
        extensions = [f for f in self.fields if f.extension]
        # sorted() is stable, which keeps the XML's order among fields of a size.
        self.wire = sorted(base, key=lambda f: -f.size) + extensions
        offset = 0
        for field in self.wire:
            field.offset = offset
            offset += field.length
        self.length = offset
        self.base_length = sum(f.length for f in base)
        if self.length > 255:
            raise ValueError(f"{self.name} is {self.length} bytes, more than a frame holds")

    @property
    def crc_extra(self):
        crc = x25((self.name + " ").encode())
        for field in self.wire:
            if field.extension:
                continue
            crc = x25((field.base + " ").encode(), crc)
            crc = x25((field.name + " ").encode(), crc)
            if field.array:
                crc = x25([field.array], crc)
        return (crc & 0xFF) ^ (crc >> 8)

    @property
    def rust_name(self):
        return "".join(word.capitalize() for word in self.name.split("_"))


def doc(text, indent):
    return f"{indent}/// {text}\n" if text else ""


def decode_expression(field):
    at = field.offset
    if field.array:
        if field.size == 1 and field.rust == "u8":
            return f"wire::bytes(p, {at})"
        return f"core::array::from_fn(|i| {field.rust}::from_le_bytes(wire::bytes(p, {at} + i * {field.size})))"
    if field.rust == "u8":
        return f"p[{at}]"
    if field.rust == "i8":
        return f"p[{at}] as i8"
    return f"{field.rust}::from_le_bytes(wire::bytes(p, {at}))"


def encode_statement(field):
    at = field.offset
    name = field.rust_name
    if field.array:
        if field.size == 1 and field.rust == "u8":
            return f"out[{at}..{at + field.length}].copy_from_slice(&self.{name});"
        return (
            f"for (i, value) in self.{name}.iter().enumerate() {{\n"
            f"            out[{at} + i * {field.size}..{at} + (i + 1) * {field.size}].copy_from_slice(&value.to_le_bytes());\n"
            f"        }}"
        )
    if field.rust == "u8":
        return f"out[{at}] = self.{name};"
    if field.rust == "i8":
        return f"out[{at}] = self.{name} as u8;"
    return f"out[{at}..{at + field.length}].copy_from_slice(&self.{name}.to_le_bytes());"


def field_doc(field):
    text = field.description
    if field.units:
        text = f"{text} In {field.units}." if text else f"In {field.units}."
    if field.extension:
        text = f"{text} An extension: zero from a sender that doesn't know it." if text else "An extension."
    return text


def generate(path):
    root = ET.parse(path).getroot()
    messages = sorted((Message(m) for m in root.iter("message")), key=lambda m: m.id)
    out = [
        "//! The messages, made by `tools/mavgen/mavgen.py` from `tools/mavgen/messages.xml`, which is MAVLink's own\n",
        "//! definitions: don't change this by hand. Fields are in wire order, largest first, extensions last.\n",
        "\n",
        "use super::{Message, wire};\n",
    ]
    for m in messages:
        out.append("\n")
        out.append(doc(m.description, ""))
        out.append("#[derive(Clone, Copy, PartialEq, Debug, Default)]\n")
        out.append(f"pub struct {m.rust_name} {{\n")
        for f in m.wire:
            out.append(doc(field_doc(f), "    "))
            out.append(f"    pub {f.rust_name}: {f.rust_type},\n")
        out.append("}\n\n")
        out.append(f"impl Message for {m.rust_name} {{\n")
        out.append(f"    const ID: u32 = {m.id};\n")
        out.append(f'    const NAME: &\'static str = "{m.name}";\n')
        out.append(f"    const CRC_EXTRA: u8 = {m.crc_extra};\n")
        out.append(f"    const LEN: usize = {m.length};\n")
        out.append(f"    const BASE_LEN: usize = {m.base_length};\n\n")
        out.append("    fn encode(&self, out: &mut [u8]) {\n")
        for f in m.wire:
            out.append(f"        {encode_statement(f)}\n")
        out.append("    }\n\n")
        out.append("    fn decode(p: &[u8]) -> Self {\n")
        out.append("        Self {\n")
        for f in m.wire:
            out.append(f"            {f.rust_name}: {decode_expression(f)},\n")
        out.append("        }\n")
        out.append("    }\n")
        out.append("}\n")
    out.append("\n/// Any of the messages above, as a frame's payload says.\n")
    out.append("#[derive(Clone, Copy, PartialEq, Debug)]\n")
    out.append("pub enum MavMessage {\n")
    for m in messages:
        out.append(f"    {m.rust_name}({m.rust_name}),\n")
    out.append("}\n\n")
    out.append("impl MavMessage {\n")
    out.append("    /// The message a payload with this ID holds, if it's one of these. The payload can be cut short, as\n")
    out.append("    /// MAVLink 2 does, or come from a sender that knows no extensions: what's missing is zero.\n")
    out.append("    pub fn parse(id: u32, payload: &[u8]) -> Option<Self> {\n")
    out.append("        Some(match id {\n")
    for m in messages:
        out.append(f"            {m.rust_name}::ID => Self::{m.rust_name}({m.rust_name}::from_payload(payload)),\n")
    out.append("            _ => return None,\n")
    out.append("        })\n")
    out.append("    }\n\n")
    out.append("    pub fn id(&self) -> u32 {\n")
    out.append("        match self {\n")
    for m in messages:
        out.append(f"            Self::{m.rust_name}(_) => {m.rust_name}::ID,\n")
    out.append("        }\n")
    out.append("    }\n")
    out.append("}\n\n")
    out.append("/// What a message with this ID mixes into its CRC, if it's one of these.\n")
    out.append("pub fn crc_extra(id: u32) -> Option<u8> {\n")
    out.append("    Some(match id {\n")
    for m in messages:
        out.append(f"        {m.rust_name}::ID => {m.rust_name}::CRC_EXTRA,\n")
    out.append("        _ => return None,\n")
    out.append("    })\n")
    out.append("}\n")
    return "".join(out)


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__.strip().splitlines()[-1].strip())
    sys.stdout.write(generate(sys.argv[1]))


if __name__ == "__main__":
    main()
