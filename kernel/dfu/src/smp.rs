//! The Simple Management Protocol, as MCUmgr speaks it: an 8-byte header and a CBOR map, and how it goes over
//! a serial line.
//!
//! ```text
//! header: [ res:3 ver:2 op:3 ][ flags ][ length:u16 BE ][ group:u16 BE ][ seq ][ command id ]
//! ```
//!
//! **Over a serial line**, as Zephyr's `mcumgr_serial`: the packet's length plus two, big-endian, then the
//! packet, then CRC-16/XMODEM of the packet (`crc16_itu_t` with seed 0), big-endian; all of that in base64,
//! split into lines of at most 127 bytes, each starting with 0x06 0x09 for the first and 0x04 0x14 for the
//! rest. A line decodes on its own. So the console can carry SMP and text at once, and each side picks out
//! the lines that start that way.

use hermes_kcore::base64;
use hermes_kcore::crc::crc16_itu_t;

pub const HEADER_LEN: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Read = 0,
    ReadResponse = 1,
    Write = 2,
    WriteResponse = 3,
}

pub mod group {
    pub const OS: u16 = 0;
    pub const IMAGE: u16 = 1;
    pub const STAT: u16 = 2;
    pub const SETTINGS: u16 = 3;
    pub const FS: u16 = 8;
    pub const SHELL: u16 = 9;
}

/// Zephyr's `MGMT_ERR_*`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rc {
    Ok = 0,
    Unknown = 1,
    NoMemory = 2,
    Invalid = 3,
    Timeout = 4,
    NoEntry = 5,
    BadState = 6,
    TooBig = 7,
    NotSupported = 8,
    Corrupt = 9,
    Busy = 10,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub op: Op,
    /// 0 for SMP version 1, 1 for version 2, which only differs in how errors are said.
    pub version: u8,
    pub flags: u8,
    pub length: u16,
    pub group: u16,
    pub seq: u8,
    pub id: u8,
}

impl Header {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; HEADER_LEN] = bytes.get(..HEADER_LEN)?.try_into().ok()?;
        let op = match bytes[0] & 7 {
            0 => Op::Read,
            1 => Op::ReadResponse,
            2 => Op::Write,
            3 => Op::WriteResponse,
            _ => return None,
        };
        Some(Self {
            op,
            version: (bytes[0] >> 3) & 3,
            flags: bytes[1],
            length: u16::from_be_bytes([bytes[2], bytes[3]]),
            group: u16::from_be_bytes([bytes[4], bytes[5]]),
            seq: bytes[6],
            id: bytes[7],
        })
    }

    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let length = self.length.to_be_bytes();
        let group = self.group.to_be_bytes();
        [
            (self.version & 3) << 3 | self.op as u8,
            self.flags,
            length[0],
            length[1],
            group[0],
            group[1],
            self.seq,
            self.id,
        ]
    }
}

pub mod serial {
    use super::*;

    pub const FIRST: [u8; 2] = [0x06, 0x09];
    pub const CONTINUATION: [u8; 2] = [0x04, 0x14];
    /// Marker, base64 and newline.
    pub const MAX_FRAME: usize = 127;
    /// Raw bytes in a line: what 124 characters of base64 hold.
    const PER_LINE: usize = (MAX_FRAME - 3) / 4 * 3;

    fn crc(packet: &[u8]) -> u16 {
        crc16_itu_t(0, packet)
    }

    /// Hands `emit` each line of `packet`, marker and newline included.
    pub fn encode(packet: &[u8], mut emit: impl FnMut(&[u8])) {
        let length = (packet.len() as u16 + 2).to_be_bytes();
        let check = crc(packet).to_be_bytes();
        let total = packet.len() + 4;
        // The byte at `index` of length, packet and CRC, without putting them together anywhere.
        let byte = |index: usize| -> u8 {
            match index {
                0 | 1 => length[index],
                i if i < 2 + packet.len() => packet[i - 2],
                i => check[i - 2 - packet.len()],
            }
        };
        let mut at = 0;
        let mut first = true;
        while at < total {
            let take = PER_LINE.min(total - at);
            let mut raw = [0; PER_LINE];
            for (index, slot) in raw[..take].iter_mut().enumerate() {
                *slot = byte(at + index);
            }
            let mut line = [0; MAX_FRAME];
            line[..2].copy_from_slice(if first { &FIRST } else { &CONTINUATION });
            let encoded =
                base64::encode(&raw[..take], &mut line[2..MAX_FRAME - 1]).expect("124 characters hold 93 bytes");
            line[2 + encoded] = b'\n';
            emit(&line[..3 + encoded]);
            at += take;
            first = false;
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum FrameError {
        /// Not base64, or a continuation with nothing to continue.
        Garbled,
        /// Longer than the buffer, or than it said it would be.
        TooLong,
        /// The CRC is wrong.
        BadCrc,
    }

    /// Puts packets back together from lines, for a buffer of `N` bytes.
    pub struct Reassembler<const N: usize> {
        buffer: [u8; N],
        filled: usize,
        /// What the first line said: packet and CRC.
        expected: Option<usize>,
    }

    impl<const N: usize> Default for Reassembler<N> {
        fn default() -> Self {
            Self::new()
        }
    }

    impl<const N: usize> Reassembler<N> {
        pub const fn new() -> Self {
            Self {
                buffer: [0; N],
                filled: 0,
                expected: None,
            }
        }

        /// Whether a line is one of SMP's.
        pub fn is_frame(line: &[u8]) -> bool {
            line.starts_with(&FIRST) || line.starts_with(&CONTINUATION)
        }

        /// Takes a line, without its newline. Returns a whole packet once its last line is in.
        pub fn feed(&mut self, line: &[u8]) -> Option<Result<&[u8], FrameError>> {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let first = line.starts_with(&FIRST);
            if !first && !line.starts_with(&CONTINUATION) {
                return None;
            }
            if first {
                self.filled = 0;
                self.expected = None;
            } else if self.expected.is_none() {
                return Some(Err(FrameError::Garbled));
            }
            let text = &line[2..];
            let mut raw = [0; PER_LINE + 3];
            if text.len() > (PER_LINE + 3) / 3 * 4 {
                return self.fail(FrameError::Garbled);
            }
            let Ok(length) = base64::decode(text, &mut raw) else {
                return self.fail(FrameError::Garbled);
            };
            let mut raw = &raw[..length];
            if first {
                if raw.len() < 2 {
                    return self.fail(FrameError::Garbled);
                }
                let expected = u16::from_be_bytes([raw[0], raw[1]]) as usize;
                if expected < 2 || expected > N {
                    return self.fail(FrameError::TooLong);
                }
                self.expected = Some(expected);
                raw = &raw[2..];
            }
            let expected = self.expected.unwrap_or(0);
            if self.filled + raw.len() > expected {
                return self.fail(FrameError::TooLong);
            }
            self.buffer[self.filled..self.filled + raw.len()].copy_from_slice(raw);
            self.filled += raw.len();
            if self.filled < expected {
                return None;
            }
            self.expected = None;
            let (packet, check) = self.buffer[..expected].split_at(expected - 2);
            if crc(packet).to_be_bytes() != *check {
                return Some(Err(FrameError::BadCrc));
            }
            Some(Ok(packet))
        }

        fn fail(&mut self, error: FrameError) -> Option<Result<&[u8], FrameError>> {
            self.expected = None;
            self.filled = 0;
            Some(Err(error))
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::serial::*;
    use super::*;
    use std::vec;
    use std::vec::Vec;

    #[test]
    fn headers_both_ways() {
        let header = Header {
            op: Op::Write,
            version: 1,
            flags: 0,
            length: 300,
            group: group::IMAGE,
            seq: 42,
            id: 1,
        };
        let bytes = header.to_bytes();
        assert_eq!(bytes, [0x0a, 0, 0x01, 0x2c, 0, 1, 42, 1]);
        assert_eq!(Header::parse(&bytes), Some(header));
        assert_eq!(Header::parse(&[4, 0, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(Header::parse(&bytes[..7]), None);
    }

    fn lines(packet: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        encode(packet, |line| out.push(line.to_vec()));
        out
    }

    /// An echo request of "hello", framed as the protocol says, piece by piece.
    #[test]
    fn an_echo_framed_by_the_rules() {
        let packet = [
            0x02, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x00, 0xa1, 0x61, 0x64, 0x65, 0x68, 0x65, 0x6c, 0x6c, 0x6f,
        ];
        let lines = lines(&packet);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with(&FIRST) && lines[0].ends_with(b"\n"));
        let crc = crc16_itu_t(0, &packet);
        let mut raw = vec![0, 17 + 2];
        raw.extend_from_slice(&packet);
        raw.extend_from_slice(&crc.to_be_bytes());
        let mut text = vec![0; 40];
        let n = base64::encode(&raw, &mut text).unwrap();
        assert_eq!(&lines[0][2..lines[0].len() - 1], &text[..n]);
        // CRC-16/XMODEM's check value, for the CRC itself.
        assert_eq!(crc16_itu_t(0, b"123456789"), 0x31c3);
    }

    #[test]
    fn long_packets_go_in_lines_that_fit_and_come_back() {
        for size in [1, 89, 90, 91, 92, 93, 500, 2000] {
            let packet: Vec<u8> = (0..size).map(|i| (i * 13) as u8).collect();
            let lines = lines(&packet);
            assert!(lines.iter().all(|line| line.len() <= MAX_FRAME));
            assert!(lines[1..].iter().all(|line| line.starts_with(&CONTINUATION)));
            let mut reassembler = Reassembler::<2048>::new();
            let mut whole = None;
            for (index, line) in lines.iter().enumerate() {
                let result = reassembler.feed(&line[..line.len() - 1]).map(|r| r.map(|p| p.to_vec()));
                if index + 1 < lines.len() {
                    assert_eq!(result, None);
                } else {
                    whole = result;
                }
            }
            assert_eq!(whole, Some(Ok(packet)), "{size}");
        }
    }

    #[test]
    fn damage_is_seen() {
        let packet = [7u8; 300];
        let mut lines = lines(&packet);
        let mut reassembler = Reassembler::<512>::new();
        // A character changed in the second line.
        lines[1][10] = if lines[1][10] == b'A' { b'B' } else { b'A' };
        let count = lines.len();
        for line in &lines[..count - 1] {
            assert_eq!(reassembler.feed(&line[..line.len() - 1]), None);
        }
        let last = &lines[count - 1];
        assert_eq!(reassembler.feed(&last[..last.len() - 1]), Some(Err(FrameError::BadCrc)));
        // A continuation from nowhere, and text, which isn't SMP's at all.
        assert_eq!(reassembler.feed(&lines[1]), Some(Err(FrameError::Garbled)));
        assert_eq!(reassembler.feed(b"hello"), None);
        // A packet too big for the buffer.
        let big = [1u8; 600];
        let lines = self::lines(&big);
        assert_eq!(
            reassembler.feed(&lines[0][..lines[0].len() - 1]),
            Some(Err(FrameError::TooLong))
        );
        // Not base64.
        assert_eq!(reassembler.feed(b"\x06\x09!!!!"), Some(Err(FrameError::Garbled)));
    }
}
