//! What the key-value service and those who use it say to each other, in the kernel and in modules alike.
//!
//! A request is an operation's byte, then for most of them a key, as a byte for its length and then
//! the key, then for some a value. A reply is a status byte, then whatever the operation gives back.

// Each side uses only its half of this.
#![allow(dead_code)]

/// The name the service registers, whichever version of it is running.
pub const SERVICE: &str = "kv";
pub const MAX_KEY: usize = 16;
pub const MAX_ENTRIES: usize = 16;
pub const MAX_REQUEST: usize = 2 + MAX_KEY + 4;
pub const MAX_REPLY: usize = 2 + MAX_ENTRIES * (1 + MAX_KEY + 4);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Request<'a> {
    Get(&'a str),
    /// Adds to a value, which starts at nothing, and gives back what it is now.
    Add(&'a str, u32),
    /// Refuses changes from now on, so that what it holds can be copied out in one piece.
    Freeze,
    /// Everything it holds.
    Dump,
    Version,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Ok = 0,
    Missing = 1,
    Frozen = 2,
    Full = 3,
    Malformed = 4,
}

impl Status {
    fn from_byte(byte: u8) -> Self {
        match byte {
            0 => Self::Ok,
            1 => Self::Missing,
            2 => Self::Frozen,
            3 => Self::Full,
            _ => Self::Malformed,
        }
    }
}

const GET: u8 = b'G';
const ADD: u8 = b'A';
const FREEZE: u8 = b'F';
const DUMP: u8 = b'D';
const VERSION: u8 = b'V';

impl<'a> Request<'a> {
    /// Writes the request into `out`, giving back how long it is. A key too long for the service is cut short.
    pub fn encode(&self, out: &mut [u8; MAX_REQUEST]) -> usize {
        let key_then = |out: &mut [u8; MAX_REQUEST], op, key: &str| {
            let key = &key.as_bytes()[..key.len().min(MAX_KEY)];
            out[0] = op;
            out[1] = key.len() as u8;
            out[2..2 + key.len()].copy_from_slice(key);
            2 + key.len()
        };
        match *self {
            Self::Get(key) => key_then(out, GET, key),
            Self::Add(key, amount) => {
                let at = key_then(out, ADD, key);
                out[at..at + 4].copy_from_slice(&amount.to_le_bytes());
                at + 4
            }
            Self::Freeze => {
                out[0] = FREEZE;
                1
            }
            Self::Dump => {
                out[0] = DUMP;
                1
            }
            Self::Version => {
                out[0] = VERSION;
                1
            }
        }
    }

    pub fn decode(bytes: &'a [u8]) -> Option<Self> {
        let key = || {
            let len = usize::from(*bytes.get(1)?);
            let key = core::str::from_utf8(bytes.get(2..2 + len)?).ok()?;
            Some((key, &bytes[2 + len..]))
        };
        match *bytes.first()? {
            GET => Some(Self::Get(key()?.0)),
            ADD => {
                let (key, rest) = key()?;
                Some(Self::Add(key, u32::from_le_bytes(rest.try_into().ok()?)))
            }
            FREEZE => Some(Self::Freeze),
            DUMP => Some(Self::Dump),
            VERSION => Some(Self::Version),
            _ => None,
        }
    }
}

/// A reply of a status and a value, as for all but `Dump`.
pub fn encode_value(status: Status, value: u32, out: &mut [u8]) -> usize {
    out[0] = status as u8;
    out[1..5].copy_from_slice(&value.to_le_bytes());
    5
}

pub fn decode_value(reply: &[u8]) -> Result<u32, Status> {
    match (reply.first().copied().map(Status::from_byte), reply.get(1..5)) {
        (Some(Status::Ok), Some(value)) => Ok(u32::from_le_bytes(value.try_into().unwrap_or_default())),
        (Some(Status::Ok), None) | (None, _) => Err(Status::Malformed),
        (Some(status), _) => Err(status),
    }
}

/// Writes a dump of `entries`, giving back how long it is. There's always room, as there are never
/// more than `MAX_ENTRIES` of them, each with a key of at most `MAX_KEY`.
pub fn encode_dump<'k>(entries: impl Iterator<Item = (&'k str, u32)>, out: &mut [u8; MAX_REPLY]) -> usize {
    out[0] = Status::Ok as u8;
    let (mut count, mut at) = (0, 2);
    for (key, value) in entries.take(MAX_ENTRIES) {
        let key = &key.as_bytes()[..key.len().min(MAX_KEY)];
        out[at] = key.len() as u8;
        out[at + 1..at + 1 + key.len()].copy_from_slice(key);
        at += 1 + key.len();
        out[at..at + 4].copy_from_slice(&value.to_le_bytes());
        at += 4;
        count += 1;
    }
    out[1] = count;
    at
}

/// What a dump holds, as long as it makes sense.
pub fn decode_dump(reply: &[u8]) -> impl Iterator<Item = (&str, u32)> {
    let count = match reply {
        [0, count, ..] => usize::from(*count),
        _ => 0,
    };
    let mut at = 2;
    (0..count).map_while(move |_| {
        let len = usize::from(*reply.get(at)?);
        let key = core::str::from_utf8(reply.get(at + 1..at + 1 + len)?).ok()?;
        let value = u32::from_le_bytes(reply.get(at + 1 + len..at + 5 + len)?.try_into().ok()?);
        at += 5 + len;
        Some((key, value))
    })
}
