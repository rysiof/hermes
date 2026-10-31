//! The telemetry service's wire format.
//!
//! The kernel offers a service named `telemetry`, with one thing to ask: read entries, from a
//! place in the list. The reply holds as many whole entries as fit, and where to carry on from, so
//! a client with a small buffer just asks more often. All integers are little-endian.
//!
//! ```text
//! request:  1 byte op           1 read a page
//!           2 bytes cursor      0 to start, then `next` from the last reply
//!
//!           1 byte op           2 read one entry, by its full name
//!           the name, to the end of the request
//!
//! reply:    2 bytes magic       0x4854
//!           1 byte version      1
//!           1 byte op           as asked
//!           2 bytes total       how many entries exist now
//!           2 bytes next        cursor for the next page, 0xffff if this is the last
//!           2 bytes count       how many entries follow
//!
//! entry:    1 byte kind         1 counter, which only goes up and may wrap, 2 gauge
//!           1 byte name length
//!           the name, as "group.stat"
//!           8 bytes value
//! ```
//!
//! Each entry is read when its page is built: there's no snapshot of the whole list at a single
//! instant, and an entry that appears between pages can cause one to be seen twice.

/// A request or reply too small to be anything.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WireError {
    /// It ends early.
    Short,
    /// A magic number, version, op or kind that doesn't exist.
    BadField,
    /// A name that isn't text, or there's more after the end.
    BadValue,
}

pub const MAGIC: u16 = 0x4854;
pub const VERSION: u8 = 1;
pub const OP_READ: u8 = 1;
pub const OP_GET: u8 = 2;
pub const HEADER_LEN: usize = 10;
pub const END: u16 = 0xffff;
/// The longest a name can be.
pub const NAME_MAX: usize = 47;
/// The most an entry can take up.
pub const ENTRY_MAX: usize = 2 + NAME_MAX + 8;

/// What a statistic means.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    Counter = 1,
    Gauge = 2,
}

/// What a client asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Request<'a> {
    Read { cursor: u16 },
    Get { name: &'a str },
}

/// Reads a request, which came from someone who can't be trusted.
pub fn parse_request(bytes: &[u8]) -> Result<Request<'_>, WireError> {
    match bytes {
        [] => Err(WireError::Short),
        [OP_READ, low, high] => Ok(Request::Read {
            cursor: u16::from_le_bytes([*low, *high]),
        }),
        [OP_READ, ..] => Err(WireError::BadValue),
        [OP_GET, name @ ..] if !name.is_empty() && name.len() <= NAME_MAX => Ok(Request::Get {
            name: core::str::from_utf8(name).map_err(|_| WireError::BadValue)?,
        }),
        [OP_GET, ..] => Err(WireError::BadValue),
        _ => Err(WireError::BadField),
    }
}

/// Makes the request for a page.
pub fn read_request(cursor: u16) -> [u8; 3] {
    let cursor = cursor.to_le_bytes();
    [OP_READ, cursor[0], cursor[1]]
}

/// Builds a reply in a buffer.
pub struct ReplyWriter<'a> {
    buffer: &'a mut [u8],
    len: usize,
    count: u16,
}

impl<'a> ReplyWriter<'a> {
    /// Starts a reply. `None` if the buffer can't even hold the header.
    pub fn new(buffer: &'a mut [u8], op: u8) -> Option<Self> {
        if buffer.len() < HEADER_LEN {
            return None;
        }
        buffer[..2].copy_from_slice(&MAGIC.to_le_bytes());
        buffer[2] = VERSION;
        buffer[3] = op;
        buffer[4..HEADER_LEN].fill(0);
        Some(Self {
            buffer,
            len: HEADER_LEN,
            count: 0,
        })
    }

    /// Adds an entry, if there's room for it. A longer name than the format allows is cut.
    pub fn entry(&mut self, kind: Kind, name: &str, value: u64) -> bool {
        let name = crate::log::record::cut(name, NAME_MAX);
        let needed = 2 + name.len() + 8;
        if needed > self.buffer.len() - self.len {
            return false;
        }
        let at = self.len;
        self.buffer[at] = kind as u8;
        self.buffer[at + 1] = name.len() as u8;
        self.buffer[at + 2..at + 2 + name.len()].copy_from_slice(name.as_bytes());
        self.buffer[at + 2 + name.len()..at + needed].copy_from_slice(&value.to_le_bytes());
        self.len += needed;
        self.count += 1;
        true
    }

    pub fn count(&self) -> u16 {
        self.count
    }

    /// Finishes the reply, and returns its length.
    pub fn finish(self, total: u16, next: u16) -> usize {
        self.buffer[4..6].copy_from_slice(&total.to_le_bytes());
        self.buffer[6..8].copy_from_slice(&next.to_le_bytes());
        self.buffer[8..10].copy_from_slice(&self.count.to_le_bytes());
        self.len
    }
}

/// A reply, as read. Entries are read as they're asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reply<'a> {
    pub op: u8,
    pub total: u16,
    pub next: u16,
    pub count: u16,
    entries: &'a [u8],
}

/// One statistic.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry<'a> {
    pub kind: Kind,
    pub name: &'a str,
    pub value: u64,
}

/// Reads a reply. Doesn't trust it any more than a client should.
pub fn parse_reply(bytes: &[u8]) -> Result<Reply<'_>, WireError> {
    if bytes.len() < HEADER_LEN {
        return Err(WireError::Short);
    }
    if u16::from_le_bytes([bytes[0], bytes[1]]) != MAGIC || bytes[2] != VERSION {
        return Err(WireError::BadField);
    }
    let op = bytes[3];
    if op != OP_READ && op != OP_GET {
        return Err(WireError::BadField);
    }
    Ok(Reply {
        op,
        total: u16::from_le_bytes([bytes[4], bytes[5]]),
        next: u16::from_le_bytes([bytes[6], bytes[7]]),
        count: u16::from_le_bytes([bytes[8], bytes[9]]),
        entries: &bytes[HEADER_LEN..],
    })
}

impl<'a> Reply<'a> {
    /// The entries, in order. Stops at the first it can't read, after reporting it, and reports
    /// it too if the count was wrong.
    pub fn entries(&self) -> Entries<'a> {
        Entries {
            bytes: self.entries,
            left: self.count,
            failed: false,
        }
    }
}

pub struct Entries<'a> {
    bytes: &'a [u8],
    left: u16,
    failed: bool,
}

impl<'a> Entries<'a> {
    fn read(&mut self) -> Result<Entry<'a>, WireError> {
        let [kind, len, rest @ ..] = self.bytes else {
            return Err(WireError::Short);
        };
        let kind = match kind {
            1 => Kind::Counter,
            2 => Kind::Gauge,
            _ => return Err(WireError::BadField),
        };
        let len = *len as usize;
        if rest.len() < len + 8 {
            return Err(WireError::Short);
        }
        let (name, rest) = rest.split_at(len);
        let (value, rest) = rest.split_at(8);
        let mut raw = [0; 8];
        raw.copy_from_slice(value);
        self.bytes = rest;
        Ok(Entry {
            kind,
            name: core::str::from_utf8(name).map_err(|_| WireError::BadValue)?,
            value: u64::from_le_bytes(raw),
        })
    }
}

impl<'a> Iterator for Entries<'a> {
    type Item = Result<Entry<'a>, WireError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        if self.left == 0 {
            if self.bytes.is_empty() {
                return None;
            }
            self.failed = true;
            return Some(Err(WireError::BadValue));
        }
        self.left -= 1;
        let result = self.read();
        self.failed = result.is_err();
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::format;
    use std::vec::Vec;

    fn sample() -> Vec<u8> {
        let mut buffer = [0; 128];
        let mut writer = ReplyWriter::new(&mut buffer, OP_READ).unwrap();
        assert!(writer.entry(Kind::Counter, "net.rx", 300));
        assert!(writer.entry(Kind::Gauge, "q", u64::MAX));
        let len = writer.finish(9, 2);
        buffer[..len].to_vec()
    }

    #[test]
    fn the_layout_is_as_documented() {
        // The host tool's tests have these same bytes, so a change here has to be made there.
        assert_eq!(
            sample(),
            [
                0x54, 0x48, 1, 1, 9, 0, 2, 0, 2, 0, // header
                1, 6, b'n', b'e', b't', b'.', b'r', b'x', 0x2c, 1, 0, 0, 0, 0, 0, 0, // counter
                2, 1, b'q', 255, 255, 255, 255, 255, 255, 255, 255, // gauge
            ]
        );
    }

    #[test]
    fn replies_round_trip() {
        let bytes = sample();
        let reply = parse_reply(&bytes).unwrap();
        assert_eq!((reply.op, reply.total, reply.next, reply.count), (OP_READ, 9, 2, 2));
        let entries: Vec<_> = reply.entries().map(Result::unwrap).collect();
        assert_eq!(
            entries,
            [
                Entry {
                    kind: Kind::Counter,
                    name: "net.rx",
                    value: 300
                },
                Entry {
                    kind: Kind::Gauge,
                    name: "q",
                    value: u64::MAX
                },
            ]
        );
    }

    #[test]
    fn whole_entries_only() {
        let mut buffer = [0; HEADER_LEN + 2 + 1 + 8];
        let mut writer = ReplyWriter::new(&mut buffer, OP_READ).unwrap();
        assert!(writer.entry(Kind::Counter, "a", 1));
        assert!(!writer.entry(Kind::Counter, "b", 2));
        assert_eq!(writer.count(), 1);
        let mut small = [0; HEADER_LEN - 1];
        assert!(ReplyWriter::new(&mut small, OP_READ).is_none());
    }

    #[test]
    fn a_long_name_is_cut_to_the_format() {
        let mut buffer = [0; 128];
        let name = "x".repeat(200);
        let mut writer = ReplyWriter::new(&mut buffer, OP_READ).unwrap();
        assert!(writer.entry(Kind::Gauge, &name, 1));
        let len = writer.finish(1, END);
        let reply = parse_reply(&buffer[..len]).unwrap();
        assert_eq!(reply.entries().next().unwrap().unwrap().name.len(), NAME_MAX);
    }

    #[test]
    fn requests_are_read_or_refused() {
        assert_eq!(
            parse_request(&read_request(0x1234)),
            Ok(Request::Read { cursor: 0x1234 })
        );
        assert_eq!(parse_request(b"\x02a.b"), Ok(Request::Get { name: "a.b" }));
        assert_eq!(parse_request(b""), Err(WireError::Short));
        assert_eq!(parse_request(b"\x01"), Err(WireError::BadValue));
        assert_eq!(parse_request(b"\x01\x00"), Err(WireError::BadValue));
        assert_eq!(parse_request(b"\x01\x00\x00\x00"), Err(WireError::BadValue));
        assert_eq!(parse_request(b"\x02"), Err(WireError::BadValue));
        assert_eq!(parse_request(b"\x02\xff"), Err(WireError::BadValue));
        let long = format!("\x02{}", "x".repeat(NAME_MAX + 1));
        assert_eq!(parse_request(long.as_bytes()), Err(WireError::BadValue));
        assert_eq!(parse_request(b"\x00"), Err(WireError::BadField));
        assert_eq!(parse_request(b"\x03abc"), Err(WireError::BadField));
    }

    #[test]
    fn damage_is_reported() {
        assert_eq!(parse_reply(&[0; 9]), Err(WireError::Short));
        let good = sample();
        for (at, value) in [(0, 0), (2, 2), (3, 9)] {
            let mut bytes = good.clone();
            bytes[at] = value;
            assert_eq!(parse_reply(&bytes), Err(WireError::BadField), "byte {at}");
        }
        // A count too high runs out of bytes; too low leaves some over.
        let mut bytes = good.clone();
        bytes[8] = 3;
        let results: Vec<_> = parse_reply(&bytes).unwrap().entries().collect();
        assert_eq!(results.last(), Some(&Err(WireError::Short)));
        bytes[8] = 1;
        let results: Vec<_> = parse_reply(&bytes).unwrap().entries().collect();
        assert_eq!(results.last(), Some(&Err(WireError::BadValue)));
        // A kind that doesn't exist, then a name that isn't text.
        let mut bytes = good.clone();
        bytes[10] = 3;
        let results: Vec<_> = parse_reply(&bytes).unwrap().entries().collect();
        assert_eq!(results, [Err(WireError::BadField)]);
        let mut bytes = good.clone();
        bytes[12] = 0xff;
        let results: Vec<_> = parse_reply(&bytes).unwrap().entries().collect();
        assert_eq!(results, [Err(WireError::BadValue)]);
    }

    #[test]
    fn damaged_or_random_replies_never_panic() {
        let original = sample();
        let mut rng = Rng::new(6);
        for _ in 0..100_000 {
            let mut bytes = original.clone();
            for _ in 0..1 + rng.below(4) {
                let at = rng.below(bytes.len() as u64) as usize;
                bytes[at] = rng.next() as u8;
            }
            let len = rng.below(bytes.len() as u64 + 1) as usize;
            if let Ok(reply) = parse_reply(&bytes[..len]) {
                for _ in reply.entries() {}
            }
            let random: Vec<u8> = (0..rng.below(32)).map(|_| rng.next() as u8).collect();
            let _ = parse_request(&random);
            if let Ok(reply) = parse_reply(&random) {
                for _ in reply.entries() {}
            }
        }
    }
}
