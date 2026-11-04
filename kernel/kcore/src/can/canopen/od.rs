//! The object dictionary: every value a node has, by a 16-bit index and an 8-bit subindex, with its type
//! and who may read and write it. It's read from an electronic data sheet, CiA 306's EDS, at start: the
//! same file a master is given to know the node by, so there's one description and not two to keep in step.
//!
//! What's read of an EDS: sections `[iiii]` for a variable and `[iiiisubS]` for an array's or a record's
//! members, with `DataType`, `AccessType`, `DefaultValue`, `PDOMapping`, `LowLimit` and `HighLimit`, and
//! `$NODEID` in a default. Strings take as much room as their default has, octet strings their default's
//! bytes, and a domain `HermesCapacity` bytes, a key of this repository's that other tools pass over.

/// Why an SDO transfer was refused, as CiA 301's abort codes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Abort {
    Toggle = 0x0503_0000,
    Timeout = 0x0504_0000,
    Command = 0x0504_0001,
    BlockSize = 0x0504_0002,
    Sequence = 0x0504_0003,
    Crc = 0x0504_0004,
    Unsupported = 0x0601_0000,
    WriteOnly = 0x0601_0001,
    ReadOnly = 0x0601_0002,
    NoObject = 0x0602_0000,
    NotMappable = 0x0604_0041,
    PdoTooLong = 0x0604_0042,
    Incompatible = 0x0604_0043,
    Length = 0x0607_0010,
    TooLong = 0x0607_0012,
    TooShort = 0x0607_0013,
    NoSubindex = 0x0609_0011,
    Value = 0x0609_0030,
    ValueHigh = 0x0609_0031,
    ValueLow = 0x0609_0032,
    General = 0x0800_0000,
    Store = 0x0800_0020,
    State = 0x0800_0022,
}

impl Abort {
    pub const fn code(self) -> u32 {
        self as u32
    }
}

/// The types of CiA 301 that this keeps, by their index in the dictionary.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DataType {
    Boolean,
    Integer8,
    Integer16,
    Integer32,
    Integer64,
    Unsigned8,
    Unsigned16,
    Unsigned32,
    Unsigned64,
    Real32,
    VisibleString,
    OctetString,
    Domain,
}

impl DataType {
    pub fn from_code(code: i64) -> Option<Self> {
        Some(match code {
            0x01 => Self::Boolean,
            0x02 => Self::Integer8,
            0x03 => Self::Integer16,
            0x04 => Self::Integer32,
            0x05 => Self::Unsigned8,
            0x06 => Self::Unsigned16,
            0x07 => Self::Unsigned32,
            0x08 => Self::Real32,
            0x09 => Self::VisibleString,
            0x0a => Self::OctetString,
            0x0f => Self::Domain,
            0x15 => Self::Integer64,
            0x1b => Self::Unsigned64,
            _ => return None,
        })
    }

    /// How many bytes a value is, for those that are always as long.
    pub const fn size(self) -> Option<usize> {
        Some(match self {
            Self::Boolean | Self::Integer8 | Self::Unsigned8 => 1,
            Self::Integer16 | Self::Unsigned16 => 2,
            Self::Integer32 | Self::Unsigned32 | Self::Real32 => 4,
            Self::Integer64 | Self::Unsigned64 => 8,
            Self::VisibleString | Self::OctetString | Self::Domain => return None,
        })
    }

    const fn signed(self) -> bool {
        matches!(
            self,
            Self::Integer8 | Self::Integer16 | Self::Integer32 | Self::Integer64
        )
    }

    const fn integer(self) -> bool {
        !matches!(
            self,
            Self::Real32 | Self::VisibleString | Self::OctetString | Self::Domain
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    ReadOnly,
    WriteOnly,
    ReadWrite,
    /// Read only, and never changes.
    Const,
}

impl Access {
    pub const fn readable(self) -> bool {
        !matches!(self, Self::WriteOnly)
    }

    pub const fn writable(self) -> bool {
        matches!(self, Self::WriteOnly | Self::ReadWrite)
    }
}

/// One value of the dictionary, and where it's kept.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub index: u16,
    pub sub: u8,
    pub kind: DataType,
    pub access: Access,
    /// Whether a PDO can carry it.
    pub mappable: bool,
    offset: u16,
    capacity: u16,
    len: u16,
    /// Its `LowLimit` and `HighLimit`, if it has them, which only reach 32 bits here.
    limits: Option<(i32, i32)>,
}

impl Entry {
    const fn key(&self) -> u32 {
        (self.index as u32) << 8 | self.sub as u32
    }

    /// How long the value is now.
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub const fn capacity(&self) -> usize {
        self.capacity as usize
    }

    /// The bits a PDO mapping says for it: only whole values of a fixed size are mapped.
    pub fn bits(&self) -> Option<u8> {
        self.kind.size().map(|size| (size * 8) as u8)
    }
}

/// Where in an EDS it didn't make sense, by line from 1.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EdsError {
    pub line: usize,
    pub what: &'static str,
}

/// What an EDS says of one value.
#[derive(Clone, Copy, Debug)]
pub struct Spec<'a> {
    pub index: u16,
    pub sub: u8,
    pub kind: DataType,
    pub access: Access,
    pub mappable: bool,
    pub default: &'a str,
    pub low: Option<i64>,
    pub high: Option<i64>,
    pub capacity: Option<usize>,
    line: usize,
}

/// Reads a number as an EDS writes it: decimal, `0x` hexadecimal, or a sum with `$NODEID` in it.
pub fn parse_number(text: &str, node_id: u8) -> Option<i64> {
    let text = text.trim();
    if text.is_empty() {
        return Some(0);
    }
    let mut total: i64 = 0;
    for term in text.split('+') {
        let term = term.trim();
        let value = if term.eq_ignore_ascii_case("$NODEID") {
            i64::from(node_id)
        } else if let Some(hex) = term.strip_prefix("0x").or_else(|| term.strip_prefix("0X")) {
            i64::from_str_radix(hex, 16).ok()?
        } else if let Some(hex) = term.strip_prefix("-0x").or_else(|| term.strip_prefix("-0X")) {
            -i64::from_str_radix(hex, 16).ok()?
        } else {
            term.parse::<i64>().ok()?
        };
        total = total.checked_add(value)?;
    }
    Some(total)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Puts a value of this type, as the EDS writes it, into `out`, little-endian as on the bus.
pub fn encode(kind: DataType, text: &str, node_id: u8, out: &mut [u8]) -> Result<usize, &'static str> {
    match kind {
        DataType::VisibleString => {
            let bytes = text.as_bytes();
            out.get_mut(..bytes.len()).ok_or("too long")?.copy_from_slice(bytes);
            Ok(bytes.len())
        }
        DataType::OctetString | DataType::Domain => {
            let mut digits = text.bytes().filter(|byte| !byte.is_ascii_whitespace());
            let mut count = 0;
            while let Some(high) = digits.next() {
                let low = digits.next().ok_or("an odd number of hex digits")?;
                let byte = hex_digit(high).zip(hex_digit(low)).ok_or("not hex")?;
                *out.get_mut(count).ok_or("too long")? = byte.0 << 4 | byte.1;
                count += 1;
            }
            Ok(count)
        }
        DataType::Real32 => {
            let value: f32 = if text.trim().is_empty() {
                0.0
            } else {
                text.trim().parse().map_err(|_| "not a number")?
            };
            out.get_mut(..4)
                .ok_or("too long")?
                .copy_from_slice(&value.to_le_bytes());
            Ok(4)
        }
        _ => {
            let value = parse_number(text, node_id).ok_or("not a number")?;
            let size = kind.size().unwrap_or(0);
            if !fits(kind, value) {
                return Err("out of the type's range");
            }
            out.get_mut(..size)
                .ok_or("too long")?
                .copy_from_slice(&value.to_le_bytes()[..size]);
            Ok(size)
        }
    }
}

fn fits(kind: DataType, value: i64) -> bool {
    match kind {
        DataType::Boolean => (0..=1).contains(&value),
        DataType::Integer8 => i8::try_from(value).is_ok(),
        DataType::Integer16 => i16::try_from(value).is_ok(),
        DataType::Integer32 => i32::try_from(value).is_ok(),
        DataType::Unsigned8 => u8::try_from(value).is_ok(),
        DataType::Unsigned16 => u16::try_from(value).is_ok(),
        DataType::Unsigned32 => u32::try_from(value).is_ok(),
        // An i64 holds only half of an UNSIGNED64's values, which is what's read of an EDS.
        DataType::Integer64 | DataType::Unsigned64 => true,
        _ => true,
    }
}

/// A value's bytes as a number, for checking it against limits.
fn as_number(kind: DataType, bytes: &[u8]) -> Option<i64> {
    if !kind.integer() {
        return None;
    }
    let mut wide = [0u8; 8];
    wide[..bytes.len()].copy_from_slice(bytes);
    if kind.signed() && bytes.last().is_some_and(|top| top & 0x80 != 0) {
        wide[bytes.len()..].fill(0xff);
    }
    Some(i64::from_le_bytes(wide))
}

#[derive(Default)]
struct Keys<'a> {
    index: u16,
    sub: Option<u8>,
    object_type: Option<i64>,
    data_type: Option<i64>,
    access: Option<&'a str>,
    default: &'a str,
    pdo: bool,
    low: Option<i64>,
    high: Option<i64>,
    capacity: Option<usize>,
    line: usize,
}

/// `1018` for an object, `1018sub2` for its member, or something else that isn't either.
fn object_section(name: &str) -> Option<(u16, Option<u8>)> {
    let index = u16::from_str_radix(name.get(..4)?, 16).ok()?;
    let rest = &name[4..];
    if rest.is_empty() {
        return Some((index, None));
    }
    let sub = rest.strip_prefix("sub").or_else(|| rest.strip_prefix("Sub"))?;
    Some((index, Some(u8::from_str_radix(sub, 16).ok()?)))
}

fn finish<'a>(
    keys: &Keys<'a>,
    node_id: u8,
    visit: &mut dyn FnMut(Spec<'a>) -> Result<(), EdsError>,
) -> Result<(), EdsError> {
    let error = |what| EdsError { line: keys.line, what };
    let sub = match keys.sub {
        Some(sub) => sub,
        // An array or a record is its members, each with a section of its own.
        None if matches!(keys.object_type, Some(0x8 | 0x9)) => return Ok(()),
        // A domain's object type is 2, and a variable's 7 or nothing.
        None if matches!(keys.object_type, None | Some(0x2 | 0x7)) => 0,
        None => return Ok(()),
    };
    let kind = DataType::from_code(keys.data_type.ok_or(error("no DataType"))?).ok_or(error("a DataType not kept"))?;
    let access = match keys.access.map(str::trim) {
        Some(text) if text.eq_ignore_ascii_case("ro") => Access::ReadOnly,
        Some(text) if text.eq_ignore_ascii_case("wo") => Access::WriteOnly,
        Some(text) if ["rw", "rwr", "rww"].iter().any(|kind| text.eq_ignore_ascii_case(kind)) => Access::ReadWrite,
        Some(text) if text.eq_ignore_ascii_case("const") => Access::Const,
        _ => return Err(error("no AccessType that's one of ro, wo, rw, rwr, rww or const")),
    };
    let _ = node_id;
    visit(Spec {
        index: keys.index,
        sub,
        kind,
        access,
        mappable: keys.pdo,
        default: keys.default,
        low: keys.low,
        high: keys.high,
        capacity: keys.capacity,
        line: keys.line,
    })
}

/// Every value an EDS describes, in the order it has them.
pub fn visit_eds<'a>(
    eds: &'a str,
    node_id: u8,
    visit: &mut dyn FnMut(Spec<'a>) -> Result<(), EdsError>,
) -> Result<(), EdsError> {
    let mut current: Option<Keys<'a>> = None;
    for (number, raw) in eds.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            if let Some(keys) = current.take() {
                finish(&keys, node_id, visit)?;
            }
            current = object_section(name.trim()).map(|(index, sub)| Keys {
                index,
                sub,
                line: number + 1,
                ..Keys::default()
            });
            continue;
        }
        let Some(keys) = current.as_mut() else {
            continue;
        };
        let Some((key, value)) = line.split_once('=') else {
            return Err(EdsError {
                line: number + 1,
                what: "not a key and a value",
            });
        };
        let (key, value) = (key.trim(), value.trim());
        let number_of = |text| {
            parse_number(text, node_id).ok_or(EdsError {
                line: number + 1,
                what: "not a number",
            })
        };
        if key.eq_ignore_ascii_case("ObjectType") {
            keys.object_type = Some(number_of(value)?);
        } else if key.eq_ignore_ascii_case("DataType") {
            keys.data_type = Some(number_of(value)?);
        } else if key.eq_ignore_ascii_case("AccessType") {
            keys.access = Some(value);
        } else if key.eq_ignore_ascii_case("DefaultValue") {
            keys.default = value;
        } else if key.eq_ignore_ascii_case("PDOMapping") {
            keys.pdo = number_of(value)? != 0;
        } else if key.eq_ignore_ascii_case("LowLimit") && !value.is_empty() {
            keys.low = Some(number_of(value)?);
        } else if key.eq_ignore_ascii_case("HighLimit") && !value.is_empty() {
            keys.high = Some(number_of(value)?);
        } else if key.eq_ignore_ascii_case("HermesCapacity") {
            keys.capacity = Some(number_of(value)? as usize);
        }
    }
    if let Some(keys) = current.take() {
        finish(&keys, node_id, visit)?;
    }
    Ok(())
}

/// The dictionary: up to `E` values in `B` bytes, read from an EDS.
pub struct Dictionary<const E: usize = 160, const B: usize = 2048> {
    eds: &'static str,
    node_id: u8,
    entries: [Entry; E],
    count: usize,
    values: [u8; B],
    used: usize,
}

const EMPTY: Entry = Entry {
    index: 0,
    sub: 0,
    kind: DataType::Unsigned8,
    access: Access::ReadOnly,
    mappable: false,
    offset: 0,
    capacity: 0,
    len: 0,
    limits: None,
};

impl<const E: usize, const B: usize> Default for Dictionary<E, B> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const E: usize, const B: usize> Dictionary<E, B> {
    /// An empty dictionary, for `load` to fill where it is: it's big to be moving about.
    pub const fn new() -> Self {
        Self {
            eds: "",
            node_id: 0,
            entries: [EMPTY; E],
            count: 0,
            values: [0; B],
            used: 0,
        }
    }

    /// The dictionary an EDS describes, with its defaults, for the node with this ID.
    pub fn from_eds(eds: &'static str, node_id: u8) -> Result<Self, EdsError> {
        let mut dictionary = Self::new();
        dictionary.load(eds, node_id)?;
        Ok(dictionary)
    }

    /// Takes on what an EDS describes, in place of whatever it held.
    pub fn load(&mut self, eds: &'static str, node_id: u8) -> Result<(), EdsError> {
        self.eds = eds;
        self.node_id = node_id;
        self.count = 0;
        self.used = 0;
        let Self {
            entries,
            count,
            values,
            used,
            ..
        } = self;
        visit_eds(eds, node_id, &mut |spec| {
            let error = |what| EdsError { line: spec.line, what };
            if *count == E {
                return Err(error("more values than the dictionary has room for"));
            }
            let mut scratch = [0u8; 256];
            let length = encode(spec.kind, spec.default, node_id, &mut scratch).map_err(error)?;
            let capacity = match (spec.kind.size(), spec.capacity) {
                (Some(size), _) => size,
                (None, Some(capacity)) => capacity.max(length),
                (None, None) => length,
            };
            let room = values
                .get_mut(*used..*used + capacity)
                .ok_or(error("more bytes than the dictionary has"))?;
            room[..length].copy_from_slice(&scratch[..length]);
            entries[*count] = Entry {
                index: spec.index,
                sub: spec.sub,
                kind: spec.kind,
                access: spec.access,
                mappable: spec.mappable,
                offset: *used as u16,
                capacity: capacity as u16,
                len: length as u16,
                limits: match (spec.low, spec.high) {
                    (None, None) => None,
                    (low, high) => Some((
                        i32::try_from(low.unwrap_or(i64::from(i32::MIN))).map_err(|_| error("a limit past 32 bits"))?,
                        i32::try_from(high.unwrap_or(i64::from(i32::MAX)))
                            .map_err(|_| error("a limit past 32 bits"))?,
                    )),
                },
            };
            *used += capacity;
            *count += 1;
            Ok(())
        })?;
        // Sorted, for finding by halves.
        let live = &mut self.entries[..self.count];
        live.sort_unstable_by_key(Entry::key);
        if live.windows(2).any(|pair| pair[0].key() == pair[1].key()) {
            self.count = 0;
            return Err(EdsError {
                line: 0,
                what: "a value described twice",
            });
        }
        Ok(())
    }

    pub fn node_id(&self) -> u8 {
        self.node_id
    }

    /// Takes on another node ID: values with `$NODEID` in their default get it, as at a reset.
    pub fn set_node_id(&mut self, node_id: u8) {
        self.node_id = node_id;
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries[..self.count]
    }

    /// Where a value is, or why it isn't there: no such object, or no such member of one.
    pub fn find(&self, index: u16, sub: u8) -> Result<usize, Abort> {
        let key = u32::from(index) << 8 | u32::from(sub);
        let live = self.entries();
        live.binary_search_by_key(&key, Entry::key).map_err(|at| {
            let object = |entry: Option<&Entry>| entry.is_some_and(|entry| entry.index == index);
            if object(live.get(at)) || object(at.checked_sub(1).and_then(|before| live.get(before))) {
                Abort::NoSubindex
            } else {
                Abort::NoObject
            }
        })
    }

    pub fn entry(&self, at: usize) -> &Entry {
        &self.entries[at]
    }

    pub fn has(&self, index: u16, sub: u8) -> bool {
        self.find(index, sub).is_ok()
    }

    /// A value's bytes, for the node itself, whatever its access.
    pub fn bytes(&self, at: usize) -> &[u8] {
        let entry = &self.entries[at];
        &self.values[usize::from(entry.offset)..][..entry.len()]
    }

    pub fn get(&self, index: u16, sub: u8) -> Option<&[u8]> {
        self.find(index, sub).ok().map(|at| self.bytes(at))
    }

    /// A value of up to 32 bits, as a number, for the node's own objects.
    pub fn get_u32(&self, index: u16, sub: u8) -> Option<u32> {
        let bytes = self.get(index, sub)?;
        let mut word = [0; 4];
        let length = bytes.len().min(4);
        word[..length].copy_from_slice(&bytes[..length]);
        Some(u32::from_le_bytes(word))
    }

    /// What a master may read: the bytes, unless they're write only.
    pub fn read(&self, index: u16, sub: u8) -> Result<(usize, &[u8]), Abort> {
        let at = self.find(index, sub)?;
        if !self.entries[at].access.readable() {
            return Err(Abort::WriteOnly);
        }
        Ok((at, self.bytes(at)))
    }

    /// Whether a master may write this to it, by its access, its length and its limits.
    pub fn check_write(&self, index: u16, sub: u8, data: &[u8]) -> Result<usize, Abort> {
        let at = self.find(index, sub)?;
        let entry = &self.entries[at];
        if !entry.access.writable() {
            return Err(Abort::ReadOnly);
        }
        self.check_value(at, data)?;
        Ok(at)
    }

    /// Whether a value fits an entry, by its length and its limits.
    pub fn check_value(&self, at: usize, data: &[u8]) -> Result<(), Abort> {
        let entry = &self.entries[at];
        match entry.kind.size() {
            Some(size) if data.len() > size => return Err(Abort::TooLong),
            Some(size) if data.len() < size => return Err(Abort::TooShort),
            None if data.len() > entry.capacity() => return Err(Abort::TooLong),
            _ => {}
        }
        if entry.kind == DataType::Boolean && data[0] > 1 {
            return Err(Abort::Value);
        }
        if let (Some(value), Some((low, high))) = (as_number(entry.kind, data), entry.limits) {
            if value > i64::from(high) {
                return Err(Abort::ValueHigh);
            }
            if value < i64::from(low) {
                return Err(Abort::ValueLow);
            }
        }
        Ok(())
    }

    /// Puts a value in, having been checked: the node's own writes come straight here.
    pub fn set(&mut self, at: usize, data: &[u8]) {
        let entry = &mut self.entries[at];
        let length = data.len().min(entry.capacity());
        entry.len = length as u16;
        self.values[usize::from(entry.offset)..][..length].copy_from_slice(&data[..length]);
    }

    /// The node's own write, which only has to fit.
    pub fn put(&mut self, index: u16, sub: u8, data: &[u8]) -> Result<(), Abort> {
        let at = self.find(index, sub)?;
        self.check_value(at, data)?;
        self.set(at, data);
        Ok(())
    }

    pub fn put_u32(&mut self, index: u16, sub: u8, value: u32) -> Result<(), Abort> {
        let at = self.find(index, sub)?;
        let size = self.entries[at].kind.size().unwrap_or(4).min(4);
        self.put(index, sub, &value.to_le_bytes()[..size])
    }

    /// What the EDS has as this value's default, into `out`.
    pub fn default_of(&self, index: u16, sub: u8, out: &mut [u8]) -> Option<usize> {
        let mut found = None;
        let node_id = self.node_id;
        let _ = visit_eds(self.eds, node_id, &mut |spec| {
            if spec.index == index && spec.sub == sub {
                found = encode(spec.kind, spec.default, node_id, out).ok();
            }
            Ok(())
        });
        found
    }

    /// Every value with its index in the range back to its default, as at a reset.
    pub fn reset(&mut self, indices: core::ops::RangeInclusive<u16>) {
        let node_id = self.node_id;
        let eds = self.eds;
        let _ = visit_eds(eds, node_id, &mut |spec| {
            if indices.contains(&spec.index)
                && let Ok(at) = self.find(spec.index, spec.sub)
            {
                let mut scratch = [0u8; 256];
                if let Ok(length) = encode(spec.kind, spec.default, node_id, &mut scratch) {
                    self.set(at, &scratch[..length]);
                }
            }
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EDS: &str = "\
[FileInfo]
FileName=test.eds

[1000]
ParameterName=Device type
ObjectType=0x7
DataType=0x0007
AccessType=ro
DefaultValue=0x00020191
PDOMapping=0

[1014]
ParameterName=COB-ID EMCY
DataType=0x0007
AccessType=rw
DefaultValue=$NODEID+0x80

[1018]
ParameterName=Identity
ObjectType=0x9
SubNumber=2

[1018sub0]
DataType=0x0005
AccessType=ro
DefaultValue=1

[1018sub1]
DataType=0x0007
AccessType=ro
DefaultValue=0x48524d53

[1008]
DataType=0x0009
AccessType=const
DefaultValue=Hermes node

[2000]
DataType=0x0003
AccessType=rw
DefaultValue=-5
LowLimit=-100
HighLimit=100
PDOMapping=1

[2001]
DataType=0x000f
AccessType=rw
HermesCapacity=64

[2002]
DataType=0x0006
AccessType=wo
DefaultValue=7
";

    fn dictionary() -> Dictionary<16, 256> {
        Dictionary::from_eds(EDS, 5).unwrap()
    }

    #[test]
    fn it_reads_values_their_types_and_defaults() {
        let od = dictionary();
        assert_eq!(od.entries().len(), 8);
        assert_eq!(od.get(0x1000, 0), Some(&[0x91, 0x01, 0x02, 0x00][..]));
        assert_eq!(od.get_u32(0x1014, 0), Some(0x85));
        assert_eq!(od.get(0x1008, 0), Some(&b"Hermes node"[..]));
        assert_eq!(od.get(0x2000, 0), Some(&(-5i16).to_le_bytes()[..]));
        assert_eq!(od.get(0x2001, 0), Some(&[][..]));
        let at = od.find(0x2001, 0).unwrap();
        assert_eq!(od.entry(at).capacity(), 64);
        assert!(od.entry(od.find(0x2000, 0).unwrap()).mappable);
        // The record itself is its members.
        assert_eq!(od.get_u32(0x1018, 1), Some(0x4852_4d53));
    }

    #[test]
    fn missing_objects_and_members_are_told_apart() {
        let od = dictionary();
        assert_eq!(od.find(0x1018, 2), Err(Abort::NoSubindex));
        assert_eq!(od.find(0x1001, 0), Err(Abort::NoObject));
        assert_eq!(od.find(0x2000, 1), Err(Abort::NoSubindex));
        assert_eq!(od.find(0x0fff, 0), Err(Abort::NoObject));
        assert_eq!(od.find(0x3000, 0), Err(Abort::NoObject));
    }

    #[test]
    fn writes_are_held_to_access_length_and_limits() {
        let od = dictionary();
        assert_eq!(od.check_write(0x1000, 0, &[0; 4]), Err(Abort::ReadOnly));
        assert_eq!(od.check_write(0x1008, 0, b"x"), Err(Abort::ReadOnly));
        assert_eq!(od.check_write(0x2000, 0, &[1]), Err(Abort::TooShort));
        assert_eq!(od.check_write(0x2000, 0, &[1, 0, 0]), Err(Abort::TooLong));
        assert_eq!(od.check_write(0x2000, 0, &101i16.to_le_bytes()), Err(Abort::ValueHigh));
        assert_eq!(
            od.check_write(0x2000, 0, &(-101i16).to_le_bytes()),
            Err(Abort::ValueLow)
        );
        assert!(od.check_write(0x2000, 0, &(-100i16).to_le_bytes()).is_ok());
        assert_eq!(od.check_write(0x2001, 0, &[0; 65]), Err(Abort::TooLong));
        assert!(od.check_write(0x2001, 0, &[0; 64]).is_ok());
        assert_eq!(od.read(0x2002, 0).map(|(_, bytes)| bytes.len()), Err(Abort::WriteOnly));
    }

    #[test]
    fn a_reset_puts_defaults_back_in_its_range_only() {
        let mut od = dictionary();
        od.put_u32(0x1014, 0, 0x8000_0085).unwrap();
        od.put(0x2000, 0, &7i16.to_le_bytes()).unwrap();
        od.reset(0x1000..=0x1fff);
        assert_eq!(od.get_u32(0x1014, 0), Some(0x85));
        assert_eq!(od.get(0x2000, 0), Some(&7i16.to_le_bytes()[..]));
        let mut out = [0; 8];
        assert_eq!(od.default_of(0x2000, 0, &mut out), Some(2));
        assert_eq!(&out[..2], &(-5i16).to_le_bytes());
        od.set_node_id(9);
        od.reset(0x1014..=0x1014);
        assert_eq!(od.get_u32(0x1014, 0), Some(0x89));
    }

    #[test]
    fn numbers_as_an_eds_writes_them() {
        assert_eq!(parse_number("0x180+$NODEID", 3), Some(0x183));
        assert_eq!(parse_number("$nodeid + 0x600", 1), Some(0x601));
        assert_eq!(parse_number("-12", 1), Some(-12));
        assert_eq!(parse_number("", 1), Some(0));
        assert_eq!(parse_number("12x", 1), None);
    }

    #[test]
    fn an_eds_that_doesnt_make_sense_is_refused_with_its_line() {
        let bad = "[2000]\nDataType=0x0005\nAccessType=rw\nDefaultValue=300\n";
        assert_eq!(
            Dictionary::<4, 16>::from_eds(bad, 1).err(),
            Some(EdsError {
                line: 1,
                what: "out of the type's range"
            })
        );
        let no_access = "[2000]\nDataType=0x0005\n";
        assert!(Dictionary::<4, 16>::from_eds(no_access, 1).is_err());
        let twice = "[2000]\nDataType=5\nAccessType=ro\n[2000sub0]\nDataType=5\nAccessType=ro\n";
        assert!(Dictionary::<4, 16>::from_eds(twice, 1).is_err());
        assert!(Dictionary::<1, 16>::from_eds(EDS, 1).is_err(), "too many for it");
    }
}
