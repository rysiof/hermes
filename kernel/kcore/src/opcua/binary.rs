//! OPC UA's binary encoding, as Part 6 §5.2 has it: little-endian numbers, length-prefixed strings, and the
//! built-in types' own encodings, of which this has those a Micro Embedded Device's server needs.

use super::status::{self, StatusCode};

/// What couldn't be read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DecodeError;

impl From<DecodeError> for StatusCode {
    fn from(_: DecodeError) -> Self {
        status::BAD_DECODING_ERROR
    }
}

pub type Decoded<T> = Result<T, DecodeError>;

/// The longest array a request may have, past which it's refused rather than looped over.
pub const MAX_ARRAY: i32 = 1024;

/// Reads from a message, borrowing strings from it.
pub struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    pub fn position(&self) -> usize {
        self.at
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.at..]
    }

    pub fn bytes(&mut self, count: usize) -> Decoded<&'a [u8]> {
        let end = self.at.checked_add(count).ok_or(DecodeError)?;
        let taken = self.data.get(self.at..end).ok_or(DecodeError)?;
        self.at = end;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Decoded<[u8; N]> {
        let mut out = [0; N];
        out.copy_from_slice(self.bytes(N)?);
        Ok(out)
    }

    pub fn u8(&mut self) -> Decoded<u8> {
        Ok(self.array::<1>()?[0])
    }

    pub fn bool(&mut self) -> Decoded<bool> {
        Ok(self.u8()? != 0)
    }

    pub fn u16(&mut self) -> Decoded<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    pub fn u32(&mut self) -> Decoded<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub fn i32(&mut self) -> Decoded<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    pub fn i64(&mut self) -> Decoded<i64> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    pub fn u64(&mut self) -> Decoded<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    pub fn f32(&mut self) -> Decoded<f32> {
        Ok(f32::from_le_bytes(self.array()?))
    }

    pub fn f64(&mut self) -> Decoded<f64> {
        Ok(f64::from_le_bytes(self.array()?))
    }

    /// A String or ByteString: `None` for null, which is a length of -1.
    pub fn byte_string(&mut self) -> Decoded<Option<&'a [u8]>> {
        let length = self.i32()?;
        if length < 0 {
            return Ok(None);
        }
        Ok(Some(self.bytes(length as usize)?))
    }

    /// A String, as UTF-8 that's checked.
    pub fn string(&mut self) -> Decoded<Option<&'a str>> {
        match self.byte_string()? {
            None => Ok(None),
            Some(bytes) => core::str::from_utf8(bytes).map(Some).map_err(|_| DecodeError),
        }
    }

    /// An array's length: zero for null.
    pub fn array_len(&mut self) -> Decoded<usize> {
        let length = self.i32()?;
        if length > MAX_ARRAY {
            return Err(DecodeError);
        }
        Ok(length.max(0) as usize)
    }

    pub fn node_id(&mut self) -> Decoded<NodeId<'a>> {
        let mask = self.u8()?;
        self.node_id_body(mask & 0x3f)
    }

    fn node_id_body(&mut self, encoding: u8) -> Decoded<NodeId<'a>> {
        Ok(match encoding {
            0 => NodeId::numeric(0, u32::from(self.u8()?)),
            1 => {
                let ns = u16::from(self.u8()?);
                NodeId::numeric(ns, u32::from(self.u16()?))
            }
            2 => {
                let ns = self.u16()?;
                NodeId::numeric(ns, self.u32()?)
            }
            3 => {
                let ns = self.u16()?;
                NodeId {
                    ns,
                    id: Identifier::String(self.string()?.unwrap_or("")),
                }
            }
            4 => {
                let ns = self.u16()?;
                NodeId {
                    ns,
                    id: Identifier::Guid(self.array()?),
                }
            }
            5 => {
                let ns = self.u16()?;
                NodeId {
                    ns,
                    id: Identifier::Opaque(self.byte_string()?.unwrap_or(&[])),
                }
            }
            _ => return Err(DecodeError),
        })
    }

    /// An ExpandedNodeId, of which only what's local is kept: one that names another server or a namespace
    /// by its URI is a node that isn't here.
    pub fn expanded_node_id(&mut self) -> Decoded<(NodeId<'a>, bool)> {
        let mask = self.u8()?;
        let node = self.node_id_body(mask & 0x3f)?;
        let mut local = true;
        if mask & 0x80 != 0 {
            self.byte_string()?;
            local = false;
        }
        if mask & 0x40 != 0 && self.u32()? != 0 {
            local = false;
        }
        Ok((node, local))
    }

    pub fn qualified_name(&mut self) -> Decoded<(u16, &'a str)> {
        let ns = self.u16()?;
        Ok((ns, self.string()?.unwrap_or("")))
    }

    pub fn localized_text(&mut self) -> Decoded<Option<&'a str>> {
        let mask = self.u8()?;
        if mask & 0x01 != 0 {
            self.string()?;
        }
        if mask & 0x02 != 0 {
            return self.string();
        }
        Ok(None)
    }

    /// An ExtensionObject: its type and, if it's in binary, its body.
    pub fn extension_object(&mut self) -> Decoded<(NodeId<'a>, Option<&'a [u8]>)> {
        let kind = self.node_id()?;
        match self.u8()? {
            0 => Ok((kind, None)),
            1 | 2 => Ok((kind, self.byte_string()?)),
            _ => Err(DecodeError),
        }
    }

    /// Skips a DiagnosticInfo, which a client has no reason to send.
    pub fn diagnostic_info(&mut self) -> Decoded<()> {
        let mask = self.u8()?;
        for bit in [0x01, 0x02, 0x04, 0x08] {
            if mask & bit != 0 {
                self.i32()?;
            }
        }
        if mask & 0x10 != 0 {
            self.string()?;
        }
        if mask & 0x20 != 0 {
            self.u32()?;
        }
        if mask & 0x40 != 0 {
            self.diagnostic_info()?;
        }
        Ok(())
    }

    /// A Variant, of the scalar types [`Value`] has.
    pub fn variant(&mut self) -> Decoded<Option<Value<'a>>> {
        let mask = self.u8()?;
        if mask == 0 {
            return Ok(None);
        }
        if mask & 0xc0 != 0 {
            // Arrays aren't written to anything here.
            return Err(DecodeError);
        }
        Ok(Some(match mask {
            1 => Value::Boolean(self.bool()?),
            2 => Value::SByte(self.u8()? as i8),
            3 => Value::Byte(self.u8()?),
            4 => Value::Int16(self.u16()? as i16),
            5 => Value::UInt16(self.u16()?),
            6 => Value::Int32(self.i32()?),
            7 => Value::UInt32(self.u32()?),
            8 => Value::Int64(self.i64()?),
            9 => Value::UInt64(self.u64()?),
            10 => Value::Float(self.f32()?),
            11 => Value::Double(self.f64()?),
            12 => Value::String(self.string()?.unwrap_or("")),
            13 => Value::DateTime(self.i64()?),
            19 => Value::StatusCode(self.u32()?),
            _ => return Err(DecodeError),
        }))
    }

    /// A DataValue's value, which is all a write takes of it.
    pub fn data_value(&mut self) -> Decoded<Option<Value<'a>>> {
        let mask = self.u8()?;
        let value = if mask & 0x01 != 0 { self.variant()? } else { None };
        if mask & 0x02 != 0 {
            self.u32()?;
        }
        if mask & 0x04 != 0 {
            self.i64()?;
        }
        if mask & 0x10 != 0 {
            self.u16()?;
        }
        if mask & 0x08 != 0 {
            self.i64()?;
        }
        if mask & 0x20 != 0 {
            self.u16()?;
        }
        Ok(value)
    }
}

/// How a node is named in its namespace.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Identifier<'a> {
    Numeric(u32),
    String(&'a str),
    Guid([u8; 16]),
    Opaque(&'a [u8]),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NodeId<'a> {
    pub ns: u16,
    pub id: Identifier<'a>,
}

impl<'a> NodeId<'a> {
    pub const NULL: NodeId<'static> = NodeId::numeric(0, 0);

    pub const fn numeric(ns: u16, id: u32) -> Self {
        Self {
            ns,
            id: Identifier::Numeric(id),
        }
    }

    pub const fn string(ns: u16, id: &'a str) -> Self {
        Self {
            ns,
            id: Identifier::String(id),
        }
    }

    /// Its number, if it's one of namespace 0's.
    pub fn ns0(&self) -> Option<u32> {
        match self.id {
            Identifier::Numeric(id) if self.ns == 0 => Some(id),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        self.ns0() == Some(0)
    }
}

/// A scalar value, of the built-in types a node here can hold.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Value<'a> {
    Boolean(bool),
    SByte(i8),
    Byte(u8),
    Int16(i16),
    UInt16(u16),
    Int32(i32),
    UInt32(u32),
    Int64(i64),
    UInt64(u64),
    Float(f32),
    Double(f64),
    String(&'a str),
    DateTime(i64),
    StatusCode(u32),
}

impl Value<'_> {
    /// Its built-in type's number, which is also its DataType's NodeId in namespace 0.
    pub fn type_id(&self) -> u8 {
        match self {
            Self::Boolean(_) => 1,
            Self::SByte(_) => 2,
            Self::Byte(_) => 3,
            Self::Int16(_) => 4,
            Self::UInt16(_) => 5,
            Self::Int32(_) => 6,
            Self::UInt32(_) => 7,
            Self::Int64(_) => 8,
            Self::UInt64(_) => 9,
            Self::Float(_) => 10,
            Self::Double(_) => 11,
            Self::String(_) => 12,
            Self::DateTime(_) => 13,
            Self::StatusCode(_) => 19,
        }
    }
}

/// Writes a message into a buffer, remembering if it ran out of room rather than stopping at each step.
pub struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
    full: bool,
}

impl<'a> Writer<'a> {
    pub fn new(out: &'a mut [u8]) -> Self {
        Self {
            out,
            at: 0,
            full: false,
        }
    }

    pub fn position(&self) -> usize {
        self.at
    }

    /// Whether it ran out of room.
    pub fn full(&self) -> bool {
        self.full
    }

    /// Goes back to `at`, for writing something else instead.
    pub fn truncate(&mut self, at: usize) {
        self.at = at.min(self.at);
        self.full = false;
    }

    pub fn bytes(&mut self, data: &[u8]) {
        match self.out.get_mut(self.at..self.at + data.len()) {
            Some(room) => {
                room.copy_from_slice(data);
                self.at += data.len();
            }
            None => self.full = true,
        }
    }

    /// Writes over what's already been written at `at`.
    pub fn patch_u32(&mut self, at: usize, value: u32) {
        if let Some(room) = self.out.get_mut(at..at + 4) {
            room.copy_from_slice(&value.to_le_bytes());
        }
    }

    pub fn u8(&mut self, value: u8) {
        self.bytes(&[value]);
    }

    pub fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    pub fn u16(&mut self, value: u16) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn u32(&mut self, value: u32) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn i32(&mut self, value: i32) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn i64(&mut self, value: i64) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn f64(&mut self, value: f64) {
        self.bytes(&value.to_le_bytes());
    }

    pub fn byte_string(&mut self, value: Option<&[u8]>) {
        match value {
            None => self.i32(-1),
            Some(bytes) => {
                self.i32(bytes.len() as i32);
                self.bytes(bytes);
            }
        }
    }

    pub fn string(&mut self, value: &str) {
        self.byte_string(Some(value.as_bytes()));
    }

    pub fn null_string(&mut self) {
        self.i32(-1);
    }

    pub fn node_id(&mut self, node: &NodeId<'_>) {
        self.node_id_masked(node, 0);
    }

    fn node_id_masked(&mut self, node: &NodeId<'_>, flags: u8) {
        match node.id {
            Identifier::Numeric(id) if node.ns == 0 && id <= 0xff => {
                self.u8(flags);
                self.u8(id as u8);
            }
            Identifier::Numeric(id) if node.ns <= 0xff && id <= 0xffff => {
                self.u8(flags | 1);
                self.u8(node.ns as u8);
                self.u16(id as u16);
            }
            Identifier::Numeric(id) => {
                self.u8(flags | 2);
                self.u16(node.ns);
                self.u32(id);
            }
            Identifier::String(id) => {
                self.u8(flags | 3);
                self.u16(node.ns);
                self.string(id);
            }
            Identifier::Guid(id) => {
                self.u8(flags | 4);
                self.u16(node.ns);
                self.bytes(&id);
            }
            Identifier::Opaque(id) => {
                self.u8(flags | 5);
                self.u16(node.ns);
                self.byte_string(Some(id));
            }
        }
    }

    /// A local ExpandedNodeId: no namespace URI and no server index.
    pub fn expanded_node_id(&mut self, node: &NodeId<'_>) {
        self.node_id_masked(node, 0);
    }

    pub fn qualified_name(&mut self, ns: u16, name: &str) {
        self.u16(ns);
        self.string(name);
    }

    /// Text with no locale, or nothing.
    pub fn localized_text(&mut self, text: Option<&str>) {
        match text {
            None => self.u8(0),
            Some(text) => {
                self.u8(0x02);
                self.string(text);
            }
        }
    }

    /// An ExtensionObject with no body.
    pub fn null_extension_object(&mut self) {
        self.node_id(&NodeId::NULL);
        self.u8(0);
    }

    /// Starts an ExtensionObject in binary of type `encoding`: the body follows, then [`Writer::end_extension_object`]
    /// with what this returns.
    pub fn begin_extension_object(&mut self, encoding: u32) -> usize {
        self.node_id(&NodeId::numeric(0, encoding));
        self.u8(1);
        let at = self.at;
        self.i32(0);
        at
    }

    pub fn end_extension_object(&mut self, at: usize) {
        let length = self.at.saturating_sub(at + 4) as u32;
        self.patch_u32(at, length);
    }

    pub fn variant(&mut self, value: &Value<'_>) {
        self.u8(value.type_id());
        self.variant_body(value);
    }

    fn variant_body(&mut self, value: &Value<'_>) {
        match *value {
            Value::Boolean(v) => self.bool(v),
            Value::SByte(v) => self.u8(v as u8),
            Value::Byte(v) => self.u8(v),
            Value::Int16(v) => self.u16(v as u16),
            Value::UInt16(v) => self.u16(v),
            Value::Int32(v) => self.i32(v),
            Value::UInt32(v) => self.u32(v),
            Value::Int64(v) => self.i64(v),
            Value::UInt64(v) => self.bytes(&v.to_le_bytes()),
            Value::Float(v) => self.bytes(&v.to_le_bytes()),
            Value::Double(v) => self.f64(v),
            Value::String(v) => self.string(v),
            Value::DateTime(v) => self.i64(v),
            Value::StatusCode(v) => self.u32(v),
        }
    }

    /// A Variant that's an array of strings.
    pub fn string_array_variant(&mut self, values: &[&str]) {
        self.u8(0x80 | 12);
        self.i32(values.len() as i32);
        for value in values {
            self.string(value);
        }
    }
}

/// OPC UA's DateTime: hundreds of nanoseconds since the start of 1601, UTC.
pub type DateTime = i64;

/// From 1601 to 1970, in hundreds of nanoseconds.
pub const UNIX_EPOCH: DateTime = 116_444_736_000_000_000;
