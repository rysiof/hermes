//! TFTP's packets, after Zephyr's `net/lib/tftp`: RFC 1350, in octet mode, with blocks of 512 bytes. Each is a
//! datagram, so what's here is reading and writing them, and whether a block is the next one.

pub const PORT: u16 = 69;
pub const BLOCK: usize = 512;
/// A whole data packet.
pub const MAX_PACKET: usize = 4 + BLOCK;
const RRQ: u16 = 1;
const WRQ: u16 = 2;
const DATA: u16 = 3;
const ACK: u16 = 4;
const ERROR: u16 = 5;

/// What arrived.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Packet<'a> {
    Data { block: u16, data: &'a [u8] },
    Ack { block: u16 },
    Error { code: u16, message: &'a [u8] },
}

/// Reads a packet, which only a server's replies are. `None` if it's not something it could be.
pub fn parse(data: &[u8]) -> Option<Packet<'_>> {
    let word = |at: usize| Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]));
    match word(0)? {
        DATA => {
            let payload = data.get(4..)?;
            (payload.len() <= BLOCK).then_some(Packet::Data {
                block: word(2)?,
                data: payload,
            })
        }
        ACK => (data.len() == 4).then_some(Packet::Ack { block: word(2)? }),
        ERROR => {
            let message = data.get(4..)?;
            let end = message.iter().position(|&byte| byte == 0).unwrap_or(message.len());
            Some(Packet::Error {
                code: word(2)?,
                message: &message[..end],
            })
        }
        _ => None,
    }
}

fn encode_request(out: &mut [u8], opcode: u16, name: &str) -> Option<usize> {
    const MODE: &[u8] = b"octet\0";
    if name.is_empty() || name.as_bytes().contains(&0) {
        return None;
    }
    let total = 2 + name.len() + 1 + MODE.len();
    let packet = out.get_mut(..total)?;
    packet[..2].copy_from_slice(&opcode.to_be_bytes());
    packet[2..2 + name.len()].copy_from_slice(name.as_bytes());
    packet[2 + name.len()] = 0;
    packet[3 + name.len()..].copy_from_slice(MODE);
    Some(total)
}

/// Asks to read a file. `None` if the name can't be sent, or won't fit.
pub fn encode_read_request(out: &mut [u8], name: &str) -> Option<usize> {
    encode_request(out, RRQ, name)
}

/// Asks to write a file.
pub fn encode_write_request(out: &mut [u8], name: &str) -> Option<usize> {
    encode_request(out, WRQ, name)
}

pub fn encode_ack(block: u16) -> [u8; 4] {
    let bytes = block.to_be_bytes();
    let opcode = ACK.to_be_bytes();
    [opcode[0], opcode[1], bytes[0], bytes[1]]
}

/// Writes a block of data. It has to be no longer than [`BLOCK`], and one shorter than that is the last.
pub fn encode_data(out: &mut [u8], block: u16, data: &[u8]) -> Option<usize> {
    if data.len() > BLOCK {
        return None;
    }
    let total = 4 + data.len();
    let packet = out.get_mut(..total)?;
    packet[..2].copy_from_slice(&DATA.to_be_bytes());
    packet[2..4].copy_from_slice(&block.to_be_bytes());
    packet[4..].copy_from_slice(data);
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    #[test]
    fn requests_are_as_the_rfc_has_them() {
        let mut out = [0; 32];
        let length = encode_read_request(&mut out, "a.bin").unwrap();
        assert_eq!(out[..length], *b"\x00\x01a.bin\x00octet\x00");
        let length = encode_write_request(&mut out, "a.bin").unwrap();
        assert_eq!(out[..length], *b"\x00\x02a.bin\x00octet\x00");
        assert_eq!(encode_read_request(&mut out, ""), None);
        assert_eq!(encode_read_request(&mut out, "a\0b"), None);
        assert_eq!(encode_read_request(&mut [0; 4], "a.bin"), None);
    }

    #[test]
    fn packets_read_back() {
        let mut out = [0; MAX_PACKET];
        let length = encode_data(&mut out, 7, b"hello").unwrap();
        assert_eq!(
            parse(&out[..length]),
            Some(Packet::Data {
                block: 7,
                data: b"hello"
            })
        );
        assert_eq!(parse(&encode_ack(9)), Some(Packet::Ack { block: 9 }));
        assert_eq!(
            parse(b"\x00\x05\x00\x01no such file\x00"),
            Some(Packet::Error {
                code: 1,
                message: b"no such file"
            })
        );
        assert_eq!(
            parse(b"\x00\x05\x00\x01"),
            Some(Packet::Error { code: 1, message: b"" })
        );
        // With no end to the message, what's there will have to do.
        assert_eq!(
            parse(b"\x00\x05\x00\x01abc"),
            Some(Packet::Error {
                code: 1,
                message: b"abc"
            })
        );
    }

    #[test]
    fn nonsense_is_refused() {
        for bad in [
            &b""[..],
            b"\x00",
            b"\x00\x03\x00",
            b"\x00\x04\x00",
            b"\x00\x04\x00\x01\x00",
            b"\x00\x01a\0octet\0",
            b"\xff\xff\0\0",
        ] {
            assert_eq!(parse(bad), None, "{bad:x?}");
        }
        let long = [0; MAX_PACKET + 1];
        let mut packet = long;
        packet[1] = 3;
        assert_eq!(parse(&packet), None);
        assert_eq!(encode_data(&mut [0; 1024], 1, &[0; BLOCK + 1]), None);
    }

    #[test]
    fn nothing_anyone_sends_panics_it() {
        let mut rng = Rng::new(12);
        for _ in 0..100_000 {
            let mut data: std::vec::Vec<u8> = (0..rng.below(600)).map(|_| rng.next() as u8).collect();
            if data.len() >= 2 {
                data[0] = 0;
                data[1] = rng.below(7) as u8;
            }
            let _ = parse(&data);
        }
    }
}
