//! How one log message is laid out, in the queue, in the memory backend and on the wire.
//!
//! All integers are little-endian or LEB128. `tools/log_decode` reads the same layout.
//!
//! ```text
//! byte 0   bits 0-1  kind: 0 text, 1 dictionary, 2 messages dropped
//!          bits 2-4  level: 1 error to 4 debug; 0 in a report of drops
//!          bit  5    from an interrupt handler
//!          bit  6    cut short, for lack of room
//!          bit  7    zero; anything else is a later version of this format
//! LEB128   thread ID
//! LEB128   timestamp, in ticks
//!
//! text:       1 byte length, that many of module name, then the message to the end
//! dictionary: 2 bytes module ID, 4 bytes call site ID, then arguments to the end
//! drops:      LEB128 how many
//! ```
//!
//! An argument is a tag byte and its value: see [`Arg`].

use super::Level;
use core::fmt;

const KIND_TEXT: u8 = 0;
const KIND_DICTIONARY: u8 = 1;
const KIND_DROPPED: u8 = 2;

const LEVEL_SHIFT: u8 = 2;
const FLAG_ISR: u8 = 1 << 5;
const FLAG_TRUNCATED: u8 = 1 << 6;
const FLAG_FUTURE: u8 = 1 << 7;

const TAG_UINT: u8 = 1;
const TAG_I8: u8 = 2;
const TAG_I16: u8 = 3;
const TAG_I32: u8 = 4;
const TAG_I64: u8 = 5;
const TAG_BOOL: u8 = 6;
const TAG_CHAR: u8 = 7;
const TAG_STR: u8 = 8;

/// The most a record's fixed parts can take, not counting its message and arguments: first byte,
/// thread, timestamp, and a module name.
pub const HEADER_MAX: usize = 1 + 3 + 10 + 1 + hermes_abi::LOG_MODULE_NAME_LEN;

/// The longest possible report of drops.
pub const DROPPED_MAX: usize = 1 + 3 + 10 + 5;

/// The parts of a record that all kinds have.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub thread: u16,
    pub ticks: u64,
    pub from_isr: bool,
}

/// An argument to a binary log message. An unsigned integer is a LEB128 whatever its width, but a
/// signed one keeps its width, because that decides what `{:x}` prints for a negative value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arg<'a> {
    /// Tag 1, LEB128.
    Uint(u64),
    /// Tag 2, one zigzag LEB128.
    I8(i8),
    /// Tag 3, likewise.
    I16(i16),
    /// Tag 4, likewise.
    I32(i32),
    /// Tag 5, likewise.
    I64(i64),
    /// Tag 6, one byte, 0 or 1.
    Bool(bool),
    /// Tag 7, the code point as LEB128.
    Char(char),
    /// Tag 8, LEB128 length, and that many bytes of UTF-8. Copied, so it needn't be a static.
    Str(&'a str),
}

/// What can be an argument in binary logging. There's deliberately no way for a type to do this
/// for itself: the host tool has to know how to print it.
#[diagnostic::on_unimplemented(
    message = "binary logging can't take a `{Self}` as an argument",
    note = "integers, bool, char and str are all it takes; there's no float or Display in binary mode"
)]
pub trait ToArg {
    fn to_arg(&self) -> Arg<'_>;
}

macro_rules! unsigned_args {
    ($($t:ty),*) => { $(impl ToArg for $t {
        fn to_arg(&self) -> Arg<'_> { Arg::Uint(*self as u64) }
    })* };
}
unsigned_args!(u8, u16, u32, u64, usize);

macro_rules! signed_args {
    ($($t:ty => $variant:ident as $repr:ty),*) => { $(impl ToArg for $t {
        fn to_arg(&self) -> Arg<'_> { Arg::$variant(*self as $repr) }
    })* };
}
signed_args!(i8 => I8 as i8, i16 => I16 as i16, i32 => I32 as i32, i64 => I64 as i64);

#[cfg(target_pointer_width = "64")]
signed_args!(isize => I64 as i64);
#[cfg(not(target_pointer_width = "64"))]
signed_args!(isize => I32 as i32);

impl ToArg for bool {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Bool(*self)
    }
}

impl ToArg for char {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Char(*self)
    }
}

impl ToArg for str {
    fn to_arg(&self) -> Arg<'_> {
        Arg::Str(self)
    }
}

impl<T: ToArg + ?Sized> ToArg for &T {
    fn to_arg(&self) -> Arg<'_> {
        (**self).to_arg()
    }
}

const fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

const fn unzigzag(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

/// Builds a record in a caller's buffer. Whatever doesn't fit is left out, and the record says
/// so. A buffer of at least [`HEADER_MAX`] holds the fixed parts of any record.
pub struct Writer<'a> {
    buffer: &'a mut [u8],
    len: usize,
    truncated: bool,
}

impl<'a> Writer<'a> {
    fn start(buffer: &'a mut [u8], kind: u8, level: u8, header: Header) -> Self {
        let mut writer = Self {
            buffer,
            len: 0,
            truncated: false,
        };
        let isr = if header.from_isr { FLAG_ISR } else { 0 };
        writer.byte(kind | level << LEVEL_SHIFT | isr);
        writer.varint(header.thread as u64);
        writer.varint(header.ticks);
        writer
    }

    /// Starts a text message, whose text then comes through [`fmt::Write`]. A name too long for
    /// the format is cut off.
    pub fn text(buffer: &'a mut [u8], level: Level, header: Header, module: &str) -> Self {
        let mut writer = Self::start(buffer, KIND_TEXT, level as u8, header);
        let name = cut(module, hermes_abi::LOG_MODULE_NAME_LEN);
        writer.byte(name.len() as u8);
        writer.bytes(name.as_bytes());
        writer
    }

    /// Starts a dictionary message, whose arguments then come through [`Writer::arg`].
    pub fn dictionary(buffer: &'a mut [u8], level: Level, header: Header, module: u16, site: u32) -> Self {
        let mut writer = Self::start(buffer, KIND_DICTIONARY, level as u8, header);
        writer.bytes(&module.to_le_bytes());
        writer.bytes(&site.to_le_bytes());
        writer
    }

    /// Writes a report that `count` messages went missing. Returns its length.
    pub fn dropped(buffer: &'a mut [u8], header: Header, count: u32) -> usize {
        let mut writer = Self::start(buffer, KIND_DROPPED, 0, header);
        writer.varint(count as u64);
        writer.finish()
    }

    fn room(&self) -> usize {
        self.buffer.len() - self.len
    }

    fn byte(&mut self, byte: u8) {
        self.bytes(&[byte]);
    }

    /// All of `bytes`, or none of them.
    fn bytes(&mut self, bytes: &[u8]) {
        if self.truncated || bytes.len() > self.room() {
            self.truncated = true;
            return;
        }
        self.buffer[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }

    fn varint(&mut self, value: u64) {
        let (encoded, len) = encode_varint(value);
        self.bytes(&encoded[..len]);
    }

    /// Adds an argument. A string is cut to fit, if some of it can.
    pub fn arg(&mut self, arg: Arg<'_>) {
        let mut scratch = [0u8; 12];
        let simple = |scratch: &mut [u8; 12], tag: u8, value: u64| {
            let (encoded, len) = encode_varint(value);
            scratch[0] = tag;
            scratch[1..1 + len].copy_from_slice(&encoded[..len]);
            1 + len
        };
        let len = match arg {
            Arg::Uint(value) => simple(&mut scratch, TAG_UINT, value),
            Arg::I8(value) => simple(&mut scratch, TAG_I8, zigzag(value as i64)),
            Arg::I16(value) => simple(&mut scratch, TAG_I16, zigzag(value as i64)),
            Arg::I32(value) => simple(&mut scratch, TAG_I32, zigzag(value as i64)),
            Arg::I64(value) => simple(&mut scratch, TAG_I64, zigzag(value)),
            Arg::Bool(value) => simple(&mut scratch, TAG_BOOL, value as u64),
            Arg::Char(value) => simple(&mut scratch, TAG_CHAR, value as u64),
            Arg::Str(text) => {
                // The length comes before the text, so room for it comes off first.
                let (_, width) = encode_varint(text.len() as u64);
                let room = self.room().saturating_sub(1 + width);
                let kept = cut(text, room);
                let cut_short = kept.len() < text.len();
                let (encoded, width) = encode_varint(kept.len() as u64);
                self.byte(TAG_STR);
                self.bytes(&encoded[..width]);
                self.bytes(kept.as_bytes());
                self.truncated |= cut_short;
                return;
            }
        };
        self.bytes(&scratch[..len]);
    }

    /// Finishes the record, and returns its length.
    pub fn finish(self) -> usize {
        if self.truncated && !self.buffer.is_empty() {
            self.buffer[0] |= FLAG_TRUNCATED;
        }
        self.len
    }
}

impl fmt::Write for Writer<'_> {
    /// Never fails. Text past the end is dropped at a character boundary.
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if !self.truncated {
            let kept = cut(text, self.room());
            self.bytes(kept.as_bytes());
            self.truncated = kept.len() < text.len();
        }
        Ok(())
    }
}

/// As much of `text` as fits in `room` bytes, whole characters only.
pub fn cut(text: &str, room: usize) -> &str {
    if text.len() <= room {
        return text;
    }
    let mut end = room;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn encode_varint(mut value: u64) -> ([u8; 10], usize) {
    let mut out = [0; 10];
    let mut len = 0;
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        out[len] = if value == 0 { low } else { low | 0x80 };
        len += 1;
        if value == 0 {
            return (out, len);
        }
    }
}

/// Why a record can't be read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DecodeError {
    /// It ends in the middle of something.
    Short,
    /// A kind, level, tag or flag that doesn't exist.
    BadField,
    /// A number too long for its type, or text that isn't text.
    BadValue,
    /// There's more after the end of a record of a kind with a fixed length.
    Trailing,
}

/// A record, as read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Record<'a> {
    pub header: Header,
    /// Something was left out for lack of room.
    pub truncated: bool,
    pub body: Body<'a>,
}

/// What a record says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Body<'a> {
    Text {
        level: Level,
        module: &'a str,
        message: &'a str,
    },
    Dictionary {
        level: Level,
        module: u16,
        site: u32,
        args: Args<'a>,
    },
    Dropped {
        count: u32,
    },
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        if len > self.bytes.len() {
            return Err(DecodeError::Short);
        }
        let (taken, rest) = self.bytes.split_at(len);
        self.bytes = rest;
        Ok(taken)
    }

    fn varint(&mut self) -> Result<u64, DecodeError> {
        let mut value = 0u64;
        for i in 0..10 {
            let byte = self.take(1)?[0];
            let bits = (byte & 0x7f) as u64;
            // The tenth byte has room for only one bit.
            if i == 9 && bits > 1 {
                return Err(DecodeError::BadValue);
            }
            value |= bits << (7 * i);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(DecodeError::BadValue)
    }

    fn signed(&mut self, min: i64, max: i64) -> Result<i64, DecodeError> {
        let value = unzigzag(self.varint()?);
        if value < min || value > max {
            return Err(DecodeError::BadValue);
        }
        Ok(value)
    }
}

/// Reads a record, whatever state it's in.
pub fn decode(bytes: &[u8]) -> Result<Record<'_>, DecodeError> {
    let mut reader = Reader { bytes };
    let first = reader.take(1)?[0];
    if first & FLAG_FUTURE != 0 {
        return Err(DecodeError::BadField);
    }
    let thread = reader.varint()?;
    let thread = u16::try_from(thread).map_err(|_| DecodeError::BadValue)?;
    let ticks = reader.varint()?;
    let header = Header {
        thread,
        ticks,
        from_isr: first & FLAG_ISR != 0,
    };
    let level = (first >> LEVEL_SHIFT) & 7;
    let body = match first & 3 {
        KIND_TEXT => {
            let level = Level::from_raw(level as usize).ok_or(DecodeError::BadField)?;
            let len = reader.take(1)?[0] as usize;
            let module = reader.take(len)?;
            Body::Text {
                level,
                module: core::str::from_utf8(module).map_err(|_| DecodeError::BadValue)?,
                message: core::str::from_utf8(reader.bytes).map_err(|_| DecodeError::BadValue)?,
            }
        }
        KIND_DICTIONARY => {
            let level = Level::from_raw(level as usize).ok_or(DecodeError::BadField)?;
            let module = u16::from_le_bytes([reader.take(1)?[0], reader.take(1)?[0]]);
            let site = reader.take(4)?;
            Body::Dictionary {
                level,
                module,
                site: u32::from_le_bytes([site[0], site[1], site[2], site[3]]),
                args: Args { bytes: reader.bytes },
            }
        }
        KIND_DROPPED => {
            if level != 0 {
                return Err(DecodeError::BadField);
            }
            let count = u32::try_from(reader.varint()?).map_err(|_| DecodeError::BadValue)?;
            if !reader.bytes.is_empty() {
                return Err(DecodeError::Trailing);
            }
            Body::Dropped { count }
        }
        _ => return Err(DecodeError::BadField),
    };
    Ok(Record {
        header,
        truncated: first & FLAG_TRUNCATED != 0,
        body,
    })
}

/// The arguments of a dictionary record, read as they're asked for. Stops at the first it can't
/// read, after reporting it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Args<'a> {
    bytes: &'a [u8],
}

fn read_arg<'a>(reader: &mut Reader<'a>) -> Result<Arg<'a>, DecodeError> {
    let tag = reader.take(1)?[0];
    Ok(match tag {
        TAG_UINT => Arg::Uint(reader.varint()?),
        TAG_I8 => Arg::I8(reader.signed(i8::MIN as i64, i8::MAX as i64)? as i8),
        TAG_I16 => Arg::I16(reader.signed(i16::MIN as i64, i16::MAX as i64)? as i16),
        TAG_I32 => Arg::I32(reader.signed(i32::MIN as i64, i32::MAX as i64)? as i32),
        TAG_I64 => Arg::I64(reader.signed(i64::MIN, i64::MAX)?),
        TAG_BOOL => match reader.varint()? {
            0 => Arg::Bool(false),
            1 => Arg::Bool(true),
            _ => return Err(DecodeError::BadValue),
        },
        TAG_CHAR => {
            let code = u32::try_from(reader.varint()?).map_err(|_| DecodeError::BadValue)?;
            Arg::Char(char::from_u32(code).ok_or(DecodeError::BadValue)?)
        }
        TAG_STR => {
            let len = usize::try_from(reader.varint()?).map_err(|_| DecodeError::BadValue)?;
            Arg::Str(core::str::from_utf8(reader.take(len)?).map_err(|_| DecodeError::BadValue)?)
        }
        _ => return Err(DecodeError::BadField),
    })
}

impl<'a> Iterator for Args<'a> {
    type Item = Result<Arg<'a>, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.bytes.is_empty() {
            return None;
        }
        let mut reader = Reader { bytes: self.bytes };
        let result = read_arg(&mut reader);
        // After an error there's no telling where the next argument would start.
        self.bytes = if result.is_ok() { reader.bytes } else { &[] };
        Some(result)
    }
}

/// Makes bytes from an untrusted source safe to print on a line of their own: text it stays,
/// while control characters and anything that isn't UTF-8 become `?`. So nothing logged from user
/// mode can start a new line in the kernel's log, or turn its terminal into something else.
pub fn sanitize(bytes: &mut [u8]) -> &str {
    let mut at = 0;
    while at < bytes.len() {
        match core::str::from_utf8(&bytes[at..]) {
            Ok(_) => break,
            Err(error) => {
                at += error.valid_up_to();
                bytes[at] = b'?';
                at += 1;
            }
        }
    }
    for byte in bytes.iter_mut() {
        if *byte < 0x20 || *byte == 0x7f {
            *byte = b'?';
        }
    }
    // C1 controls are two bytes of valid UTF-8, and terminals obey them too.
    for i in 1..bytes.len() {
        if bytes[i - 1] == 0xc2 && (0x80..0xa0).contains(&bytes[i]) {
            bytes[i - 1] = b'?';
            bytes[i] = b'?';
        }
    }
    core::str::from_utf8(bytes).unwrap_or("?")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use core::fmt::Write;
    use std::string::String;
    use std::vec;
    use std::vec::Vec;

    const HEADER: Header = Header {
        thread: 3,
        ticks: 1234,
        from_isr: false,
    };

    fn text_record(level: Level, module: &str, message: &str) -> Vec<u8> {
        let mut buffer = [0; 256];
        let mut writer = Writer::text(&mut buffer, level, HEADER, module);
        writer.write_str(message).unwrap();
        let len = writer.finish();
        buffer[..len].to_vec()
    }

    fn dictionary_record(args: &[Arg<'_>]) -> Vec<u8> {
        let mut buffer = [0; 256];
        let mut writer = Writer::dictionary(&mut buffer, Level::Warn, HEADER, 0x1234, 0xdead_beef);
        for arg in args {
            writer.arg(*arg);
        }
        let len = writer.finish();
        buffer[..len].to_vec()
    }

    #[test]
    fn text_round_trips() {
        let bytes = text_record(Level::Info, "sensor", "reading 7");
        let record = decode(&bytes).unwrap();
        assert_eq!(record.header, HEADER);
        assert!(!record.truncated);
        assert_eq!(
            record.body,
            Body::Text {
                level: Level::Info,
                module: "sensor",
                message: "reading 7"
            }
        );
    }

    #[test]
    fn the_layout_is_as_documented() {
        // The host tool's tests have these same bytes, so a change here has to be made there.
        assert_eq!(
            text_record(Level::Info, "m", "hi"),
            [0x0c, 3, 0xd2, 0x09, 1, b'm', b'h', b'i']
        );
        assert_eq!(
            dictionary_record(&[
                Arg::Uint(300),
                Arg::I32(-1),
                Arg::Bool(true),
                Arg::Char('é'),
                Arg::Str("ab"),
                Arg::I8(-128),
                Arg::I16(2),
                Arg::I64(-3),
            ]),
            [
                0x09, 3, 0xd2, 0x09, 0x34, 0x12, 0xef, 0xbe, 0xad, 0xde, // header
                1, 0xac, 0x02, // 300
                4, 1, // -1, as an i32
                6, 1, // true
                7, 0xe9, 0x01, // é
                8, 2, b'a', b'b', // "ab"
                2, 0xff, 0x01, // i8::MIN
                3, 4, // 2i16
                5, 5, // -3i64
            ]
        );
        let mut buffer = [0; 32];
        let len = Writer::dropped(&mut buffer, HEADER, 300);
        assert_eq!(buffer[..len], [0x02, 3, 0xd2, 0x09, 0xac, 0x02]);
    }

    #[test]
    fn every_argument_type_round_trips() {
        let args = [
            Arg::Uint(0),
            Arg::Uint(u64::MAX),
            Arg::I8(i8::MIN),
            Arg::I8(i8::MAX),
            Arg::I16(i16::MIN),
            Arg::I32(i32::MIN),
            Arg::I32(i32::MAX),
            Arg::I64(i64::MIN),
            Arg::I64(i64::MAX),
            Arg::Bool(false),
            Arg::Bool(true),
            Arg::Char('\0'),
            Arg::Char(char::MAX),
            Arg::Str(""),
            Arg::Str("a longer string, with ünïcödé"),
        ];
        let bytes = dictionary_record(&args);
        let record = decode(&bytes).unwrap();
        let Body::Dictionary {
            level,
            module,
            site,
            args: read,
        } = record.body
        else {
            panic!("{:?}", record.body);
        };
        assert_eq!((level, module, site), (Level::Warn, 0x1234, 0xdead_beef));
        let read: Vec<_> = read.map(Result::unwrap).collect();
        assert_eq!(read, args);
    }

    #[test]
    fn to_arg_covers_the_types_it_says_it_does() {
        assert_eq!(1u8.to_arg(), Arg::Uint(1));
        assert_eq!(u64::MAX.to_arg(), Arg::Uint(u64::MAX));
        assert_eq!(7usize.to_arg(), Arg::Uint(7));
        assert_eq!((-1i16).to_arg(), Arg::I16(-1));
        assert_eq!((-1isize).to_arg(), Arg::I64(-1));
        assert_eq!(true.to_arg(), Arg::Bool(true));
        assert_eq!('x'.to_arg(), Arg::Char('x'));
        assert_eq!("s".to_arg(), Arg::Str("s"));
        assert_eq!((&&5u32).to_arg(), Arg::Uint(5));
    }

    #[test]
    fn dropped_reports_round_trip() {
        for count in [0, 1, 127, 128, u32::MAX] {
            let mut buffer = [0; DROPPED_MAX];
            let len = Writer::dropped(
                &mut buffer,
                Header {
                    thread: u16::MAX,
                    ticks: u64::MAX,
                    from_isr: true,
                },
                count,
            );
            let record = decode(&buffer[..len]).unwrap();
            assert_eq!(record.body, Body::Dropped { count });
            assert!(record.header.from_isr);
            assert_eq!(record.header.ticks, u64::MAX);
        }
    }

    #[test]
    fn text_past_the_end_is_cut_at_a_character_and_says_so() {
        let mut buffer = [0; 12];
        let mut writer = Writer::text(&mut buffer, Level::Error, HEADER, "m");
        // Six bytes are taken, so six are left: five letters and half of a two-byte character.
        write!(writer, "{}", "abcdeé").unwrap();
        write!(writer, "more").unwrap();
        let len = writer.finish();
        let record = decode(&buffer[..len]).unwrap();
        assert!(record.truncated);
        assert!(matches!(record.body, Body::Text { message: "abcde", .. }));
    }

    #[test]
    fn an_exact_fit_is_not_cut() {
        let mut buffer = [0; 11];
        let mut writer = Writer::text(&mut buffer, Level::Error, HEADER, "m");
        write!(writer, "abcde").unwrap();
        let len = writer.finish();
        assert_eq!(len, 11);
        assert!(!decode(&buffer[..len]).unwrap().truncated);
    }

    #[test]
    fn arguments_past_the_end_are_left_out_whole() {
        let mut buffer = [0; 13];
        let mut writer = Writer::dictionary(&mut buffer, Level::Error, HEADER, 1, 2);
        writer.arg(Arg::Uint(1)); // Fits, to 12 bytes.
        writer.arg(Arg::Uint(2)); // Doesn't.
        writer.arg(Arg::Bool(true)); // Would fit on its own, but they mustn't come out of order.
        let len = writer.finish();
        let record = decode(&buffer[..len]).unwrap();
        assert!(record.truncated);
        let Body::Dictionary { args, .. } = record.body else {
            panic!();
        };
        assert_eq!(args.collect::<Vec<_>>(), [Ok(Arg::Uint(1))]);
    }

    #[test]
    fn a_string_argument_is_cut_to_what_fits() {
        let mut buffer = [0; 18];
        let mut writer = Writer::dictionary(&mut buffer, Level::Error, HEADER, 1, 2);
        writer.arg(Arg::Str("abcdefghijkl"));
        let len = writer.finish();
        assert_eq!(len, 18);
        let record = decode(&buffer[..len]).unwrap();
        assert!(record.truncated);
        let Body::Dictionary { args, .. } = record.body else {
            panic!();
        };
        assert_eq!(args.collect::<Vec<_>>(), [Ok(Arg::Str("abcdef"))]);
    }

    #[test]
    fn a_buffer_too_small_for_anything_is_not_a_panic() {
        for size in 0..24 {
            let mut buffer = vec![0u8; size];
            let mut writer = Writer::dictionary(&mut buffer, Level::Error, HEADER, 1, 2);
            writer.arg(Arg::Str("text"));
            let _ = writer.finish();
            let mut writer = Writer::text(&mut buffer, Level::Error, HEADER, "a module");
            write!(writer, "text").unwrap();
            let _ = writer.finish();
            let _ = Writer::dropped(&mut buffer, HEADER, 9);
        }
    }

    #[test]
    fn a_long_module_name_is_cut() {
        let long = "x".repeat(100);
        let bytes = text_record(Level::Info, &long, "m");
        let Body::Text { module, .. } = decode(&bytes).unwrap().body else {
            panic!();
        };
        assert_eq!(module.len(), hermes_abi::LOG_MODULE_NAME_LEN);
    }

    #[test]
    fn specific_kinds_of_damage_are_reported() {
        assert_eq!(decode(&[]), Err(DecodeError::Short));
        assert_eq!(decode(&[0x80, 0, 0]), Err(DecodeError::BadField));
        assert_eq!(decode(&[0x03, 0, 0]), Err(DecodeError::BadField));
        // Levels 0, 5, 6 and 7 don't exist on text.
        for level in [0u8, 5, 6, 7] {
            assert_eq!(decode(&[level << 2, 0, 0, 0]), Err(DecodeError::BadField));
        }
        // A level on a report of drops.
        assert_eq!(decode(&[0x02 | 3 << 2, 0, 0, 1]), Err(DecodeError::BadField));
        assert_eq!(decode(&[0x02, 0, 0]), Err(DecodeError::Short));
        assert_eq!(decode(&[0x02, 0, 0, 1, 1]), Err(DecodeError::Trailing));
        // An eleven-byte number, and a ten-byte one too big for 64 bits.
        let mut long = vec![0x02];
        long.extend_from_slice(&[0x80; 10]);
        long.push(1);
        assert_eq!(decode(&long), Err(DecodeError::BadValue));
        let mut over = vec![0x02, 0];
        over.extend_from_slice(&[0xff; 9]);
        over.push(0x02);
        assert_eq!(decode(&over), Err(DecodeError::BadValue));
        // A thread that doesn't fit.
        assert_eq!(decode(&[0x02, 0xff, 0xff, 0x7f, 0, 1]), Err(DecodeError::BadValue));
        // A count that doesn't fit.
        assert_eq!(
            decode(&[0x02, 0, 0, 0xff, 0xff, 0xff, 0xff, 0x7f]),
            Err(DecodeError::BadValue)
        );
        // A module name longer than what's there.
        assert_eq!(decode(&[0x0c, 0, 0, 9, b'x']), Err(DecodeError::Short));
        // Names and messages must be text.
        assert_eq!(decode(&[0x0c, 0, 0, 1, 0xff]), Err(DecodeError::BadValue));
        assert_eq!(decode(&[0x0c, 0, 0, 0, 0xff]), Err(DecodeError::BadValue));
    }

    fn first_arg(bytes: &[u8]) -> Result<Arg<'_>, DecodeError> {
        let mut record = vec![0x05, 0, 0, 0, 0, 0, 0, 0, 0];
        record.extend_from_slice(bytes);
        // The record has to outlive the iterator, so this leaks in a test, which is fine.
        let record = record.leak();
        let Body::Dictionary { mut args, .. } = decode(record).unwrap().body else {
            panic!();
        };
        args.next().unwrap()
    }

    #[test]
    fn specific_bad_arguments_are_reported() {
        assert_eq!(first_arg(&[99]), Err(DecodeError::BadField));
        assert_eq!(first_arg(&[TAG_UINT]), Err(DecodeError::Short));
        // Out of range for its width.
        assert_eq!(first_arg(&[TAG_I8, 0x80, 0x02]), Err(DecodeError::BadValue));
        assert_eq!(first_arg(&[TAG_I16, 0x80, 0x80, 0x04]), Err(DecodeError::BadValue));
        assert_eq!(
            first_arg(&[TAG_I32, 0x80, 0x80, 0x80, 0x80, 0x10]),
            Err(DecodeError::BadValue)
        );
        assert_eq!(first_arg(&[TAG_BOOL, 2]), Err(DecodeError::BadValue));
        // A surrogate, and past the end of Unicode.
        assert_eq!(first_arg(&[TAG_CHAR, 0x80, 0xb0, 0x03]), Err(DecodeError::BadValue));
        assert_eq!(
            first_arg(&[TAG_CHAR, 0x80, 0x80, 0xc4, 0x00]),
            Err(DecodeError::BadValue)
        );
        assert_eq!(first_arg(&[TAG_STR, 9, b'x']), Err(DecodeError::Short));
        assert_eq!(first_arg(&[TAG_STR, 1, 0xff]), Err(DecodeError::BadValue));
    }

    #[test]
    fn iteration_stops_after_an_error() {
        let mut record = dictionary_record(&[Arg::Uint(1)]);
        record.push(99);
        record.push(TAG_UINT);
        record.push(1);
        let Body::Dictionary { args, .. } = decode(&record).unwrap().body else {
            panic!();
        };
        let read: Vec<_> = args.collect();
        assert_eq!(read, [Ok(Arg::Uint(1)), Err(DecodeError::BadField)]);
    }

    fn exercise(bytes: &[u8]) {
        if let Ok(record) = decode(bytes) {
            if let Body::Dictionary { args, .. } = record.body {
                for arg in args {
                    let _ = arg;
                }
            }
            let mut line = String::new();
            let _ = crate::log::text::write_line(&record, 1000, &mut line);
        }
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut rng = Rng::new(1);
        for _ in 0..200_000 {
            let len = rng.below(48) as usize;
            let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            exercise(&bytes);
        }
    }

    #[test]
    fn damaged_records_never_panic() {
        let args = [
            Arg::Uint(300),
            Arg::I64(-3),
            Arg::Str("a string"),
            Arg::Char('é'),
            Arg::Bool(true),
        ];
        let originals = [
            dictionary_record(&args),
            text_record(Level::Debug, "module", "some text ünï"),
        ];
        let mut rng = Rng::new(2);
        for original in &originals {
            for _ in 0..100_000 {
                let mut bytes = original.clone();
                for _ in 0..1 + rng.below(4) {
                    let at = rng.below(bytes.len() as u64) as usize;
                    bytes[at] ^= 1 << rng.below(8);
                }
                let len = 1 + rng.below(bytes.len() as u64) as usize;
                exercise(&bytes[..len]);
                exercise(&bytes);
            }
            // Every byte gets every value, and every truncation.
            for at in 0..original.len() {
                exercise(&original[..at]);
                for value in 0..=255 {
                    let mut bytes = original.clone();
                    bytes[at] = value;
                    exercise(&bytes);
                }
            }
        }
    }

    #[test]
    fn random_records_round_trip_through_the_decoder() {
        for seed in 0..2000 {
            let mut rng = Rng::new(seed);
            let header = Header {
                thread: rng.next() as u16,
                ticks: rng.next() >> rng.below(64),
                from_isr: rng.below(2) == 0,
            };
            let strings = ["", "a", "two words", "ünï"];
            let args: Vec<Arg<'_>> = (0..rng.below(6))
                .map(|_| match rng.below(7) {
                    0 => Arg::Uint(rng.next() >> rng.below(64)),
                    1 => Arg::I8(rng.next() as i8),
                    2 => Arg::I16(rng.next() as i16),
                    3 => Arg::I32(rng.next() as i32),
                    4 => Arg::I64(rng.next() as i64),
                    5 => Arg::Bool(rng.below(2) == 0),
                    _ => Arg::Str(strings[rng.below(4) as usize]),
                })
                .collect();
            let mut buffer = [0; 128];
            let mut writer = Writer::dictionary(&mut buffer, Level::Info, header, 7, 8);
            for arg in &args {
                writer.arg(*arg);
            }
            let len = writer.finish();
            let record = decode(&buffer[..len]).unwrap();
            assert_eq!(record.header, header);
            let Body::Dictionary { args: read, .. } = record.body else {
                panic!();
            };
            assert_eq!(read.map(Result::unwrap).collect::<Vec<_>>(), args, "seed {seed}");
        }
    }

    #[test]
    fn varints_round_trip_at_every_length() {
        for shift in 0..64 {
            for value in [(1u64 << shift) - 1, 1u64 << shift, (1u64 << shift) + 1] {
                let (encoded, len) = encode_varint(value);
                let mut reader = Reader { bytes: &encoded[..len] };
                assert_eq!(reader.varint(), Ok(value));
            }
        }
    }

    #[test]
    fn zigzag_round_trips() {
        for value in [0, 1, -1, 2, -2, i64::MAX, i64::MIN] {
            assert_eq!(unzigzag(zigzag(value)), value);
        }
        assert_eq!(zigzag(-1), 1);
        assert_eq!(zigzag(1), 2);
    }

    fn sanitized(bytes: &[u8]) -> String {
        let mut copy = bytes.to_vec();
        String::from(sanitize(&mut copy))
    }

    #[test]
    fn sanitize_lets_text_through_and_nothing_else() {
        assert_eq!(sanitized(b"plain text, 100%"), "plain text, 100%");
        assert_eq!(sanitized("ünï".as_bytes()), "ünï");
        assert_eq!(sanitized(b"a\nb\rc\td"), "a?b?c?d");
        assert_eq!(sanitized(b"\x1b[2J"), "?[2J");
        assert_eq!(sanitized(b"\x7f"), "?");
        assert_eq!(sanitized(b"a\xffb"), "a?b");
        assert_eq!(sanitized(b"\xc3"), "?");
        assert_eq!(sanitized("\u{85}\u{9b}x".as_bytes()), "????x");
        assert_eq!(sanitized(b""), "");
    }

    #[test]
    fn sanitize_never_leaves_a_control_character_or_panics() {
        let mut rng = Rng::new(3);
        for _ in 0..50_000 {
            let len = rng.below(32) as usize;
            let mut bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            let text = sanitize(&mut bytes);
            assert!(text.chars().all(|c| !c.is_control()), "{text:?}");
        }
    }
}
