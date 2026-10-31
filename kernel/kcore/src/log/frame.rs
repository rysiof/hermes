//! Binary records on a line of text, so that they survive sharing a console with anything else:
//!
//! ```text
//! HLOG1:<record in base64>*<CRC-16/XMODEM of the record, in four hex digits>
//! ```
//!
//! A reader looks for the prefix anywhere in a line, so text already there on the line does no
//! harm. A damaged frame fails its check and costs only that one message.

use core::fmt::{self, Write};

pub const PREFIX: &str = "HLOG1:";
/// The same again, for a reply from the telemetry service.
pub const TELEMETRY_PREFIX: &str = "HTEL1:";

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// CRC-16/XMODEM, which is simple, and which Python's `binascii.crc_hqx` also computes.
pub fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for byte in bytes {
        crc ^= (*byte as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Writes one frame, without a line ending. Needs no memory for the record, however long.
pub fn write_frame<W: Write + ?Sized>(record: &[u8], out: &mut W) -> fmt::Result {
    write_frame_as(PREFIX, record, out)
}

/// As [`write_frame`], under another prefix.
pub fn write_frame_as<W: Write + ?Sized>(prefix: &str, record: &[u8], out: &mut W) -> fmt::Result {
    out.write_str(prefix)?;
    for chunk in record.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let symbols = [
            ALPHABET[(b[0] >> 2) as usize],
            ALPHABET[((b[0] & 3) << 4 | b[1] >> 4) as usize],
            if chunk.len() > 1 {
                ALPHABET[((b[1] & 15) << 2 | b[2] >> 6) as usize]
            } else {
                b'='
            },
            if chunk.len() > 2 {
                ALPHABET[(b[2] & 63) as usize]
            } else {
                b'='
            },
        ];
        for symbol in symbols {
            out.write_char(symbol as char)?;
        }
    }
    write!(out, "*{:04x}", crc16(record))
}

/// Why a line didn't give up a frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameError {
    /// There's no frame in it.
    NoFrame,
    /// It isn't laid out as a frame should be.
    Malformed,
    /// The record is longer than the buffer it's going to.
    TooLong,
    /// It's been damaged.
    BadChecksum,
}

fn symbol_value(symbol: u8) -> Option<u8> {
    ALPHABET.iter().position(|s| *s == symbol).map(|p| p as u8)
}

fn hex_value(digit: u8) -> Option<u16> {
    (digit as char).to_digit(16).map(|d| d as u16)
}

/// Finds a frame in a line, and puts the record it holds in `out`. Returns the record's length.
pub fn parse_line(line: &[u8], out: &mut [u8]) -> Result<usize, FrameError> {
    let prefix = PREFIX.as_bytes();
    let start = line
        .windows(prefix.len())
        .position(|w| w == prefix)
        .ok_or(FrameError::NoFrame)?;
    let body = &line[start + prefix.len()..];
    let star = body.iter().position(|b| *b == b'*').ok_or(FrameError::Malformed)?;
    let (encoded, rest) = body.split_at(star);
    if rest.len() < 5 || !encoded.len().is_multiple_of(4) {
        return Err(FrameError::Malformed);
    }
    let mut expected = 0u16;
    for digit in &rest[1..5] {
        expected = expected << 4 | hex_value(*digit).ok_or(FrameError::Malformed)?;
    }
    let mut len = 0;
    for (index, group) in encoded.chunks(4).enumerate() {
        let padding = group.iter().filter(|b| **b == b'=').count();
        let last = (index + 1) * 4 == encoded.len();
        // Padding only ends the last group, and only its last one or two symbols.
        if padding > 2 || (padding > 0 && !last) || group[..4 - padding].contains(&b'=') {
            return Err(FrameError::Malformed);
        }
        let mut value = 0u32;
        for symbol in group {
            let digit = if *symbol == b'=' {
                0
            } else {
                symbol_value(*symbol).ok_or(FrameError::Malformed)?
            };
            value = value << 6 | digit as u32;
        }
        let decoded = value.to_be_bytes();
        for byte in &decoded[1..4 - padding] {
            *out.get_mut(len).ok_or(FrameError::TooLong)? = *byte;
            len += 1;
        }
    }
    if crc16(&out[..len]) != expected {
        return Err(FrameError::BadChecksum);
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::format;
    use std::string::String;
    use std::vec::Vec;

    fn framed(record: &[u8]) -> String {
        let mut line = String::new();
        write_frame(record, &mut line).unwrap();
        line
    }

    #[test]
    fn the_check_is_the_standard_one() {
        assert_eq!(crc16(b"123456789"), 0x31c3);
        assert_eq!(crc16(b""), 0);
    }

    #[test]
    fn frames_look_as_documented() {
        // The host tool's tests have these same lines.
        assert_eq!(framed(b""), "HLOG1:*0000");
        assert_eq!(
            framed(b"f"),
            "HLOG1:Zg==*ab9b".replace("ab9b", &format!("{:04x}", crc16(b"f")))
        );
        assert_eq!(framed(b"fo"), format!("HLOG1:Zm8=*{:04x}", crc16(b"fo")));
        assert_eq!(framed(b"foo"), format!("HLOG1:Zm9v*{:04x}", crc16(b"foo")));
        assert_eq!(framed(b"foobar"), format!("HLOG1:Zm9vYmFy*{:04x}", crc16(b"foobar")));
    }

    #[test]
    fn another_prefix_is_only_that() {
        let mut line = String::new();
        write_frame_as(TELEMETRY_PREFIX, b"foo", &mut line).unwrap();
        assert_eq!(line, format!("HTEL1:Zm9v*{:04x}", crc16(b"foo")));
    }

    #[test]
    fn frames_round_trip_at_every_length() {
        let mut rng = Rng::new(4);
        for len in 0..200 {
            let record: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            let mut out = [0; 200];
            assert_eq!(parse_line(framed(&record).as_bytes(), &mut out), Ok(len));
            assert_eq!(&out[..len], record);
        }
    }

    #[test]
    fn text_around_a_frame_does_no_harm() {
        let line = format!("HERMES-CASE half a line {} and then some", framed(b"xyz"));
        let mut out = [0; 8];
        assert_eq!(parse_line(line.as_bytes(), &mut out), Ok(3));
        assert_eq!(&out[..3], b"xyz");
    }

    #[test]
    fn what_is_not_a_frame_is_said_to_be_so() {
        let mut out = [0; 8];
        assert_eq!(parse_line(b"plain text", &mut out), Err(FrameError::NoFrame));
        assert_eq!(parse_line(b"", &mut out), Err(FrameError::NoFrame));
        for line in [
            "HLOG1:",
            "HLOG1:Zm9v",
            "HLOG1:Zm9v*",
            "HLOG1:Zm9v*12",
            "HLOG1:Zm9v*zzzz",
            "HLOG1:Zm9*0000",
            "HLOG1:Z=9v*0000",
            "HLOG1:=m9v*0000",
            "HLOG1:Zg==Zg==*0000",
            "HLOG1:====*0000",
            "HLOG1:Zm9!*0000",
        ] {
            assert_eq!(
                parse_line(line.as_bytes(), &mut out),
                Err(FrameError::Malformed),
                "{line}"
            );
        }
    }

    #[test]
    fn a_frame_too_long_for_the_buffer_is_refused() {
        let mut out = [0; 2];
        assert_eq!(
            parse_line(framed(b"foo").as_bytes(), &mut out),
            Err(FrameError::TooLong)
        );
    }

    #[test]
    fn any_one_damaged_byte_is_noticed() {
        let record = b"some record";
        let line = framed(record);
        for at in 0..line.len() {
            for value in [b'A', b'z', b'0', b'=', b'*', 0, 0xff] {
                let mut bytes = line.clone().into_bytes();
                if bytes[at] == value {
                    continue;
                }
                bytes[at] = value;
                let mut out = [0; 32];
                match parse_line(&bytes, &mut out) {
                    Ok(len) => assert_eq!(&out[..len], record, "damage at {at} to {value:#x} got through"),
                    Err(_) => {}
                }
            }
        }
    }

    #[test]
    fn random_lines_never_panic() {
        let mut rng = Rng::new(5);
        for _ in 0..200_000 {
            let mut line = Vec::from(PREFIX.as_bytes());
            for _ in 0..rng.below(40) {
                line.push(b"ABCxyz019+/=*\n\xff"[rng.below(15) as usize]);
            }
            let mut out = [0; 16];
            let _ = parse_line(&line, &mut out);
        }
    }
}
