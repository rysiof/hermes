//! CoAP's messages, after Zephyr's `net/lib/coap`: RFC 7252, written to and read from bytes. Block-wise transfers
//! and Observe aren't here.

pub const PORT: u16 = 5683;
const VERSION: u8 = 1;
const PAYLOAD_MARKER: u8 = 0xff;
pub const OPTION_URI_PATH: u16 = 11;
pub const OPTION_CONTENT_FORMAT: u16 = 12;
pub const OPTION_URI_QUERY: u16 = 15;
/// RFC 7959: which block of a longer response this is, and which of a longer request it's about.
pub const OPTION_BLOCK2: u16 = 23;
pub const OPTION_BLOCK1: u16 = 27;
/// RFC 7252 §4.8.
pub const ACK_TIMEOUT_MS: u64 = 2000;
pub const MAX_RETRANSMIT: u32 = 4;

/// A message's type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Confirmable = 0,
    NonConfirmable = 1,
    Acknowledgement = 2,
    Reset = 3,
}

/// A request's method or a response's code, as its class and detail: 2.05 is `Code(2, 5)`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Code(pub u8, pub u8);

pub const EMPTY: Code = Code(0, 0);
pub const GET: Code = Code(0, 1);
pub const POST: Code = Code(0, 2);
pub const PUT: Code = Code(0, 3);
pub const DELETE: Code = Code(0, 4);

/// What's wrong with a message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CoapError {
    /// It doesn't fit in the buffer.
    TooLong,
    /// RFC 7252 doesn't have this.
    Malformed,
}

/// A message as read from a datagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message<'a> {
    pub kind: Kind,
    pub code: Code,
    pub id: u16,
    pub token: &'a [u8],
    options: &'a [u8],
    pub payload: &'a [u8],
}

/// Reads an option's extended number or length.
fn extended(nibble: u8, data: &mut &[u8]) -> Result<u32, CoapError> {
    let next = |data: &mut &[u8], count: usize| -> Result<u32, CoapError> {
        let bytes = data.get(..count).ok_or(CoapError::Malformed)?;
        let value = bytes.iter().fold(0u32, |acc, byte| acc << 8 | u32::from(*byte));
        *data = &data[count..];
        Ok(value)
    };
    match nibble {
        0..=12 => Ok(u32::from(nibble)),
        13 => Ok(next(data, 1)? + 13),
        14 => Ok(next(data, 2)? + 269),
        _ => Err(CoapError::Malformed),
    }
}

/// Goes through options in order, as their numbers are written as differences.
#[derive(Clone, Copy, Debug)]
pub struct Options<'a> {
    data: &'a [u8],
    number: u32,
}

impl<'a> Iterator for Options<'a> {
    type Item = (u16, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let (&first, rest) = self.data.split_first()?;
        self.data = rest;
        // It's all been checked once by `parse`, so that nothing here is going to fail.
        let delta = extended(first >> 4, &mut self.data).ok()?;
        let length = extended(first & 0xf, &mut self.data).ok()? as usize;
        self.number += delta;
        let value = self.data.get(..length)?;
        self.data = &self.data[length..];
        Some((self.number as u16, value))
    }
}

/// Whether a Block option's value is of block 0, with no more to come, whatever size it says blocks are.
fn is_whole(value: &[u8]) -> bool {
    value.len() <= 3 && value.iter().fold(0, |acc, byte| acc << 8 | u32::from(*byte)) >> 3 == 0
}

impl<'a> Message<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, CoapError> {
        if data.len() < 4 {
            return Err(CoapError::Malformed);
        }
        let first = data[0];
        if first >> 6 != VERSION {
            return Err(CoapError::Malformed);
        }
        let kind = match (first >> 4) & 3 {
            0 => Kind::Confirmable,
            1 => Kind::NonConfirmable,
            2 => Kind::Acknowledgement,
            _ => Kind::Reset,
        };
        let token_length = usize::from(first & 0xf);
        if token_length > 8 {
            return Err(CoapError::Malformed);
        }
        let code = Code(data[1] >> 5, data[1] & 0x1f);
        let id = u16::from_be_bytes([data[2], data[3]]);
        let token = data.get(4..4 + token_length).ok_or(CoapError::Malformed)?;
        let mut rest = &data[4 + token_length..];
        if code == EMPTY && (token_length != 0 || !rest.is_empty()) {
            return Err(CoapError::Malformed);
        }
        let start = rest;
        let mut number = 0u32;
        let mut payload: &[u8] = &[];
        while let Some((&first, after)) = rest.split_first() {
            if first == PAYLOAD_MARKER {
                if after.is_empty() {
                    return Err(CoapError::Malformed);
                }
                payload = after;
                rest = &[];
                break;
            }
            rest = after;
            let delta = extended(first >> 4, &mut rest)?;
            let length = extended(first & 0xf, &mut rest)? as usize;
            number += delta;
            if number > u32::from(u16::MAX) {
                return Err(CoapError::Malformed);
            }
            rest = rest.get(length..).ok_or(CoapError::Malformed)?;
        }
        let options_length = start.len()
            - if payload.is_empty() {
                rest.len()
            } else {
                payload.len() + 1
            };
        Ok(Self {
            kind,
            code,
            id,
            token,
            options: &start[..options_length],
            payload,
        })
    }

    pub fn options(&self) -> Options<'a> {
        Options {
            data: self.options,
            number: 0,
        }
    }

    /// The first option a response has that says it can't be understood without it, by its odd number: a critical
    /// one, of which this end knows none. RFC 7252 §5.4.1 has it rejected. A payload that's only one block of
    /// a longer one is told by such an option, Block2, which may also say that it's the first block and the last, and
    /// so the whole of it.
    pub fn critical_option(&self) -> Option<u16> {
        self.options()
            .filter(|(number, value)| *number != OPTION_BLOCK2 || !is_whole(value))
            .map(|(number, _)| number)
            .find(|number| number % 2 == 1)
    }
}

/// Writes a message, a part at a time. Options have to come in order of their numbers.
pub struct Builder<'a> {
    out: &'a mut [u8],
    at: usize,
    number: u16,
}

fn nibble_for(value: u32) -> (u8, u32, usize) {
    match value {
        0..=12 => (value as u8, 0, 0),
        13..=268 => (13, value - 13, 1),
        _ => (14, value - 269, 2),
    }
}

impl<'a> Builder<'a> {
    pub fn new(out: &'a mut [u8], kind: Kind, code: Code, id: u16, token: &[u8]) -> Result<Self, CoapError> {
        if token.len() > 8 {
            return Err(CoapError::Malformed);
        }
        let at = 4 + token.len();
        if out.len() < at {
            return Err(CoapError::TooLong);
        }
        out[0] = (VERSION << 6) | ((kind as u8) << 4) | token.len() as u8;
        out[1] = (code.0 << 5) | code.1;
        out[2..4].copy_from_slice(&id.to_be_bytes());
        out[4..at].copy_from_slice(token);
        Ok(Self { out, at, number: 0 })
    }

    pub fn option(&mut self, number: u16, value: &[u8]) -> Result<(), CoapError> {
        if number < self.number || value.len() > 65_535 {
            return Err(CoapError::Malformed);
        }
        let (delta, delta_extra, delta_bytes) = nibble_for(u32::from(number - self.number));
        let (length, length_extra, length_bytes) = nibble_for(value.len() as u32);
        let needed = 1 + delta_bytes + length_bytes + value.len();
        let end = self.at + needed;
        if end > self.out.len() {
            return Err(CoapError::TooLong);
        }
        self.out[self.at] = (delta << 4) | length;
        let mut at = self.at + 1;
        if delta_bytes > 0 {
            self.out[at..at + delta_bytes].copy_from_slice(&delta_extra.to_be_bytes()[4 - delta_bytes..]);
            at += delta_bytes;
        }
        if length_bytes > 0 {
            self.out[at..at + length_bytes].copy_from_slice(&length_extra.to_be_bytes()[4 - length_bytes..]);
            at += length_bytes;
        }
        self.out[at..end].copy_from_slice(value);
        self.at = end;
        self.number = number;
        Ok(())
    }

    /// Adds a path, as one option per part.
    pub fn path(&mut self, path: &str) -> Result<(), CoapError> {
        for part in path.split('/').filter(|part| !part.is_empty()) {
            self.option(OPTION_URI_PATH, part.as_bytes())?;
        }
        Ok(())
    }

    /// Finishes it, with a payload if it's not empty, and says how long it is.
    pub fn finish(self, payload: &[u8]) -> Result<usize, CoapError> {
        let mut at = self.at;
        if !payload.is_empty() {
            let end = at + 1 + payload.len();
            if end > self.out.len() {
                return Err(CoapError::TooLong);
            }
            self.out[at] = PAYLOAD_MARKER;
            self.out[at + 1..end].copy_from_slice(payload);
            at = end;
        }
        Ok(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn a_response_that_cant_be_understood_without_an_option_says_which() {
        // As aiocoap sends the first kilobyte of 3000: Content-Format 0, and Block2, block 0 with more to come.
        let first_block = b"\x64\x45\x00\x0btoke\xc0\xb1\x0e\xffxxxx";
        assert_eq!(
            Message::parse(first_block).unwrap().critical_option(),
            Some(OPTION_BLOCK2)
        );
        // What isn't block 0, by one bit of a number of three bytes, and a block of a request.
        for (number, value) in [
            (OPTION_BLOCK2, &[0x16][..]),
            (OPTION_BLOCK2, &[0x80, 0, 6]),
            (OPTION_BLOCK2, &[0, 0, 0, 0]),
            (OPTION_BLOCK1, &[6]),
        ] {
            let mut out = [0; 64];
            let mut builder = Builder::new(&mut out, Kind::Acknowledgement, Code(2, 5), 1, b"t").unwrap();
            builder.option(number, value).unwrap();
            let length = builder.finish(b"part").unwrap();
            assert_eq!(
                Message::parse(&out[..length]).unwrap().critical_option(),
                Some(number),
                "{value:?}"
            );
        }
        // The one block there is, of 1024 bytes and, as nothing's how zero is written, of 16.
        for value in [&[6][..], &[], &[0, 0, 6]] {
            let mut out = [0; 64];
            let mut builder = Builder::new(&mut out, Kind::Acknowledgement, Code(2, 5), 1, b"t").unwrap();
            builder.option(OPTION_BLOCK2, value).unwrap();
            let length = builder.finish(b"whole").unwrap();
            assert_eq!(
                Message::parse(&out[..length]).unwrap().critical_option(),
                None,
                "{value:?}"
            );
            // With something else beside it that isn't known.
            let mut builder = Builder::new(&mut out, Kind::Acknowledgement, Code(2, 5), 1, b"t").unwrap();
            builder.option(OPTION_BLOCK2, value).unwrap();
            builder.option(29, b"").unwrap();
            let length = builder.finish(b"whole").unwrap();
            assert_eq!(Message::parse(&out[..length]).unwrap().critical_option(), Some(29));
        }
        // An ETag, a Content-Format, a Max-Age and Size2 can all be passed over.
        let mut out = [0; 64];
        let mut builder = Builder::new(&mut out, Kind::Acknowledgement, Code(2, 5), 1, b"t").unwrap();
        for number in [4, OPTION_CONTENT_FORMAT, 14, 28] {
            builder.option(number, &[1]).unwrap();
        }
        let length = builder.finish(b"whole").unwrap();
        assert_eq!(Message::parse(&out[..length]).unwrap().critical_option(), None);
    }

    #[test]
    fn a_request_is_as_the_rfc_has_it() {
        let mut out = [0; 64];
        let mut builder = Builder::new(&mut out, Kind::Confirmable, GET, 0x1234, &[0xaa, 0xbb]).unwrap();
        builder.path("/a/bc").unwrap();
        let length = builder.finish(b"hi").unwrap();
        assert_eq!(
            out[..length],
            [
                0x42, 1, 0x12, 0x34, 0xaa, 0xbb, 0xb1, b'a', 0x02, b'b', b'c', 0xff, b'h', b'i'
            ]
        );
    }

    #[test]
    fn what_was_written_reads_back() {
        let mut out = [0; 2048];
        let long = vec![7; 300];
        let mut builder = Builder::new(&mut out, Kind::NonConfirmable, POST, 9, &[1]).unwrap();
        builder.option(OPTION_URI_PATH, b"x").unwrap();
        builder.option(OPTION_CONTENT_FORMAT, &[50]).unwrap();
        builder.option(300, b"far on").unwrap();
        builder.option(2000, &long).unwrap();
        let length = builder.finish(b"body").unwrap();
        let message = Message::parse(&out[..length]).unwrap();
        assert_eq!(message.kind, Kind::NonConfirmable);
        assert_eq!(message.code, POST);
        assert_eq!(message.id, 9);
        assert_eq!(message.token, [1]);
        assert_eq!(message.payload, b"body");
        let options: Vec<_> = message.options().collect();
        assert_eq!(options.len(), 4);
        assert_eq!(options[0], (OPTION_URI_PATH, &b"x"[..]));
        assert_eq!(options[1], (OPTION_CONTENT_FORMAT, &[50][..]));
        assert_eq!(options[2], (300, &b"far on"[..]));
        assert_eq!(options[3], (2000, &long[..]));
    }

    #[test]
    fn options_have_to_come_in_order() {
        let mut out = [0; 64];
        let mut builder = Builder::new(&mut out, Kind::Confirmable, GET, 1, &[]).unwrap();
        builder.option(12, b"").unwrap();
        assert_eq!(builder.option(11, b""), Err(CoapError::Malformed));
    }

    #[test]
    fn a_buffer_too_small_says_so() {
        let mut small = [0; 8];
        assert_eq!(
            Builder::new(&mut small[..3], Kind::Confirmable, GET, 1, &[]).err(),
            Some(CoapError::TooLong)
        );
        let mut builder = Builder::new(&mut small, Kind::Confirmable, GET, 1, &[]).unwrap();
        assert_eq!(builder.option(1, b"longer than this"), Err(CoapError::TooLong));
        let builder = Builder::new(&mut small, Kind::Confirmable, GET, 1, &[]).unwrap();
        assert_eq!(builder.finish(b"longer than this"), Err(CoapError::TooLong));
    }

    #[test]
    fn nonsense_is_refused() {
        for bad in [
            &[][..],
            &[0x40, 0, 0],             // Short.
            &[0x00, 1, 0, 0],          // Version 0.
            &[0x49, 1, 0, 0],          // A token of 9.
            &[0x42, 1, 0, 0, 1],       // A token past the end.
            &[0x40, 1, 0, 0, 0xf0],    // A delta nibble of 15 that isn't a marker.
            &[0x40, 1, 0, 0, 0x0f],    // A length nibble of 15.
            &[0x40, 1, 0, 0, 0xd0],    // An extended delta missing.
            &[0x40, 1, 0, 0, 0xe0, 1], // Half of one.
            &[0x40, 1, 0, 0, 0x02, 1], // A value past the end.
            &[0x40, 1, 0, 0, 0xff],    // A marker with no payload.
            &[0x41, 0, 0, 0, 1],       // An empty message with a token.
            &[0x40, 0, 0, 0, 0x01, 1], // Or with an option.
        ] {
            assert_eq!(Message::parse(bad).err(), Some(CoapError::Malformed), "{bad:x?}");
        }
    }

    #[test]
    fn numbers_can_only_go_so_far() {
        // 269 + 65535, which is past what an option's number can be.
        let mut bad = vec![0x40, 1, 0, 0];
        bad.extend_from_slice(&[0xe0, 0xff, 0xff]);
        assert_eq!(Message::parse(&bad).err(), Some(CoapError::Malformed));
    }

    #[test]
    fn an_empty_message_is_fine() {
        let message = Message::parse(&[0x60, 0, 1, 2]).unwrap();
        assert_eq!(message.kind, Kind::Acknowledgement);
        assert_eq!(message.code, EMPTY);
        assert_eq!(message.id, 0x102);
    }

    #[test]
    fn nothing_anyone_sends_panics_it() {
        let mut rng = Rng::new(11);
        for _ in 0..300_000 {
            let mut data: Vec<u8> = (0..rng.below(40)).map(|_| rng.next() as u8).collect();
            if !data.is_empty() {
                data[0] = (data[0] & 0x3f) | 0x40;
            }
            if let Ok(message) = Message::parse(&data) {
                for _ in message.options() {}
            }
        }
    }
}
