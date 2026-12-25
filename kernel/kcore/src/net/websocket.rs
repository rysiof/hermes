//! WebSocket framing, after Zephyr's `net/lib/websocket`: RFC 6455's handshake and frames, from a client's side,
//! with SHA-1 and base64 for just what the handshake needs. SHA-1 isn't used for anything secret here: it's the
//! protocol's way of showing a server has read the request.

/// A frame's kind.
pub const OPCODE_CONTINUATION: u8 = 0;
pub const OPCODE_TEXT: u8 = 1;
pub const OPCODE_BINARY: u8 = 2;
pub const OPCODE_CLOSE: u8 = 8;
pub const OPCODE_PING: u8 = 9;
pub const OPCODE_PONG: u8 = 10;

const GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// What 16 bytes of key come to in base64.
pub const KEY_TEXT: usize = 24;
/// What a SHA-1 comes to in base64.
const ACCEPT_TEXT: usize = 28;

/// What's wrong with a frame or a handshake.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WsError {
    /// RFC 6455 doesn't have it.
    Malformed,
    /// It doesn't fit in the buffer.
    TooLong,
}

/// SHA-1, as a whole message given at once.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476, 0xc3d2_e1f0];
    let mut process = |block: &[u8]| {
        let mut w = [0u32; 80];
        for (index, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[index] = u32::from_be_bytes(*word);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | (!b & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6u32),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    };
    let (chunks, rest) = data.as_chunks::<64>();
    for chunk in chunks {
        process(chunk);
    }
    let mut last = [0u8; 128];
    last[..rest.len()].copy_from_slice(rest);
    last[rest.len()] = 0x80;
    let blocks = if rest.len() < 56 { 1 } else { 2 };
    let bits = (data.len() as u64) * 8;
    last[blocks * 64 - 8..blocks * 64].copy_from_slice(&bits.to_be_bytes());
    for block in last[..blocks * 64].as_chunks::<64>().0 {
        process(block);
    }
    let mut out = [0; 20];
    for (slot, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        slot.copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Base64, with padding, of bytes into a buffer exactly the right size.
fn base64(data: &[u8], out: &mut [u8]) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for (input, output) in data.chunks(3).zip(out.as_chunks_mut::<4>().0) {
        let bytes = [input[0], *input.get(1).unwrap_or(&0), *input.get(2).unwrap_or(&0)];
        let number = u32::from(bytes[0]) << 16 | u32::from(bytes[1]) << 8 | u32::from(bytes[2]);
        output[0] = ALPHABET[(number >> 18) as usize & 63];
        output[1] = ALPHABET[(number >> 12) as usize & 63];
        output[2] = if input.len() > 1 {
            ALPHABET[(number >> 6) as usize & 63]
        } else {
            b'='
        };
        output[3] = if input.len() > 2 {
            ALPHABET[number as usize & 63]
        } else {
            b'='
        };
    }
}

/// The key a client sends, from 16 random bytes.
pub fn encode_key(random: &[u8; 16]) -> [u8; KEY_TEXT] {
    let mut out = [0; KEY_TEXT];
    base64(random, &mut out);
    out
}

/// What a server has to say to that key.
pub fn accept_for(key: &[u8; KEY_TEXT]) -> [u8; ACCEPT_TEXT] {
    let mut input = [0; KEY_TEXT + GUID.len()];
    input[..KEY_TEXT].copy_from_slice(key);
    input[KEY_TEXT..].copy_from_slice(GUID);
    let mut out = [0; ACCEPT_TEXT];
    base64(&sha1(&input), &mut out);
    out
}

/// Writes the handshake's request. Says how long it is.
pub fn encode_handshake(out: &mut [u8], host: &str, path: &str, key: &[u8; KEY_TEXT]) -> Result<usize, WsError> {
    let mut at = 0;
    let mut put = |text: &[u8]| -> Result<(), WsError> {
        let end = at + text.len();
        out.get_mut(at..end).ok_or(WsError::TooLong)?.copy_from_slice(text);
        at = end;
        Ok(())
    };
    // Whatever's in these goes in a request, so nothing in them may end a line.
    if host.contains(['\r', '\n']) || path.contains(['\r', '\n', ' ']) || !path.starts_with('/') {
        return Err(WsError::Malformed);
    }
    put(b"GET ")?;
    put(path.as_bytes())?;
    put(b" HTTP/1.1\r\nHost: ")?;
    put(host.as_bytes())?;
    put(b"\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: ")?;
    put(key)?;
    put(b"\r\nSec-WebSocket-Version: 13\r\n\r\n")?;
    Ok(at)
}

/// Whether a value of a comma-separated header has this word in it.
fn has_token(value: &str, token: &str) -> bool {
    value.split(',').any(|part| part.trim().eq_ignore_ascii_case(token))
}

/// Whether a server's response to the handshake is the one this key needs.
pub fn check_handshake(head: &super::http::ResponseHead<'_>, key: &[u8; KEY_TEXT]) -> bool {
    head.status == 101
        && head
            .headers
            .get("upgrade")
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
        && head
            .headers
            .get("connection")
            .is_some_and(|value| has_token(value, "upgrade"))
        && head
            .headers
            .get("sec-websocket-accept")
            .is_some_and(|value| value.as_bytes() == accept_for(key))
}

/// Writes a frame, whole and masked, as anything from a client has to be. Says how long it is.
pub fn encode_frame(out: &mut [u8], opcode: u8, mask: [u8; 4], payload: &[u8]) -> Result<usize, WsError> {
    if payload.len() > 125 && matches!(opcode, OPCODE_CLOSE | OPCODE_PING | OPCODE_PONG) {
        return Err(WsError::Malformed);
    }
    if out.len() < 2 {
        return Err(WsError::TooLong);
    }
    let mut at = 2;
    out[0] = 0x80 | opcode;
    if payload.len() < 126 {
        out[1] = 0x80 | payload.len() as u8;
    } else if let Ok(short) = u16::try_from(payload.len()) {
        out[1] = 0x80 | 126;
        out.get_mut(2..4)
            .ok_or(WsError::TooLong)?
            .copy_from_slice(&short.to_be_bytes());
        at = 4;
    } else {
        out[1] = 0x80 | 127;
        out.get_mut(2..10)
            .ok_or(WsError::TooLong)?
            .copy_from_slice(&(payload.len() as u64).to_be_bytes());
        at = 10;
    }
    out.get_mut(at..at + 4).ok_or(WsError::TooLong)?.copy_from_slice(&mask);
    at += 4;
    let body = out.get_mut(at..at + payload.len()).ok_or(WsError::TooLong)?;
    for (index, (slot, byte)) in body.iter_mut().zip(payload).enumerate() {
        *slot = byte ^ mask[index % 4];
    }
    Ok(at + payload.len())
}

/// A frame from a server, which isn't masked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Frame<'a> {
    pub fin: bool,
    pub opcode: u8,
    pub payload: &'a [u8],
}

/// What frames of data make together: a message is a frame of text or of binary, and as many continuations after it as
/// it takes, up to one that's the last. Control frames can come between them, and aren't given to this.
#[derive(Clone, Copy, Default)]
pub struct Fragments {
    /// In a message that has more to come, whether it's text.
    text: Option<bool>,
}

impl Fragments {
    /// Takes the next frame of data, and says whether it's of a text message.
    pub fn next(&mut self, opcode: u8, fin: bool) -> Result<bool, WsError> {
        let text = match (opcode, self.text) {
            (OPCODE_CONTINUATION, Some(text)) => text,
            (OPCODE_TEXT, None) => true,
            (OPCODE_BINARY, None) => false,
            // A continuation of nothing, or a message begun inside another: RFC 6455 §5.4.
            _ => return Err(WsError::Malformed),
        };
        self.text = (!fin).then_some(text);
        Ok(text)
    }
}

/// Reads a frame from the start of what's come in so far. `Ok(None)` if that isn't all of it, and otherwise
/// what it is and how much it took up.
pub fn decode_frame(data: &[u8]) -> Result<Option<(Frame<'_>, usize)>, WsError> {
    let (Some(&first), Some(&second)) = (data.first(), data.get(1)) else {
        return Ok(None);
    };
    let opcode = first & 0xf;
    if first & 0x70 != 0 || second & 0x80 != 0 {
        // Reserved bits, for extensions nobody's agreed on, and a server has to not mask.
        return Err(WsError::Malformed);
    }
    let fin = first & 0x80 != 0;
    match opcode {
        OPCODE_CONTINUATION | OPCODE_TEXT | OPCODE_BINARY => {}
        OPCODE_CLOSE | OPCODE_PING | OPCODE_PONG => {
            if !fin || second & 0x7f > 125 {
                return Err(WsError::Malformed);
            }
        }
        _ => return Err(WsError::Malformed),
    }
    let (length, header): (usize, usize) = match second & 0x7f {
        126 => {
            let Some(bytes) = data.get(2..4) else {
                return Ok(None);
            };
            let value = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
            if value < 126 {
                return Err(WsError::Malformed);
            }
            (value, 4)
        }
        127 => {
            let Some(bytes) = data.get(2..10) else {
                return Ok(None);
            };
            let mut word = [0; 8];
            word.copy_from_slice(bytes);
            let value = u64::from_be_bytes(word);
            // RFC 6455: the top bit isn't to be set, and the shortest form has to be used.
            if value >> 63 != 0 || value < 65_536 {
                return Err(WsError::Malformed);
            }
            (usize::try_from(value).map_err(|_| WsError::TooLong)?, 10)
        }
        short => (usize::from(short), 2),
    };
    let Some(end) = header.checked_add(length) else {
        return Err(WsError::TooLong);
    };
    let Some(payload) = data.get(header..end) else {
        return Ok(None);
    };
    Ok(Some((Frame { fin, opcode, payload }, end)))
}

#[cfg(test)]
mod tests {
    use super::super::http::ResponseHead;
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    fn hex(bytes: &[u8]) -> std::string::String {
        bytes.iter().map(|b| std::format!("{b:02x}")).collect()
    }

    #[test]
    fn a_continuation_is_of_what_it_continues() {
        let mut frames = Fragments::default();
        assert_eq!(frames.next(OPCODE_TEXT, false), Ok(true));
        assert_eq!(frames.next(OPCODE_CONTINUATION, false), Ok(true));
        assert_eq!(frames.next(OPCODE_CONTINUATION, true), Ok(true));
        assert_eq!(frames.next(OPCODE_BINARY, false), Ok(false));
        assert_eq!(frames.next(OPCODE_CONTINUATION, true), Ok(false));
        assert_eq!(frames.next(OPCODE_TEXT, true), Ok(true));
        assert_eq!(
            frames.next(OPCODE_CONTINUATION, true),
            Err(WsError::Malformed),
            "of nothing"
        );
        assert_eq!(frames.next(OPCODE_BINARY, false), Ok(false));
        assert_eq!(
            frames.next(OPCODE_TEXT, true),
            Err(WsError::Malformed),
            "one inside another"
        );
    }

    #[test]
    fn sha1_gives_the_answers_of_fips_180() {
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        let two_blocks = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(hex(&sha1(two_blocks)), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
        assert_eq!(
            hex(&sha1(&vec![b'a'; 1000])),
            "291e9a6c66994949b57ba5e650361e98fc36b1ba"
        );
    }

    #[test]
    fn the_rfcs_own_example_of_a_handshake() {
        // RFC 6455 §1.3.
        let key: [u8; KEY_TEXT] = *b"dGhlIHNhbXBsZSBub25jZQ==";
        assert_eq!(&accept_for(&key), b"s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert_eq!(encode_key(b"the sample nonce"), key);
    }

    #[test]
    fn the_handshake_is_checked() {
        let key: [u8; KEY_TEXT] = *b"dGhlIHNhbXBsZSBub25jZQ==";
        let check = |text: &[u8]| check_handshake(&ResponseHead::parse(text).unwrap().unwrap(), &key);
        assert!(check(b"HTTP/1.1 101 Switching\r\nUpgrade: WebSocket\r\nConnection: keep-alive, upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n"));
        assert!(!check(b"HTTP/1.1 200 OK\r\nUpgrade: websocket\r\nConnection: upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n"));
        assert!(!check(
            b"HTTP/1.1 101 x\r\nConnection: upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n"
        ));
        assert!(!check(
            b"HTTP/1.1 101 x\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n"
        ));
        assert!(!check(b"HTTP/1.1 101 x\r\nUpgrade: websocket\r\nConnection: upgrade\r\nSec-WebSocket-Accept: wrongwrongwrongwrongwrong1=\r\n\r\n"));
        assert!(!check(
            b"HTTP/1.1 101 x\r\nUpgrade: websocket\r\nConnection: upgrade\r\n\r\n"
        ));
    }

    #[test]
    fn a_request_cant_be_made_to_say_more_than_it_should() {
        let key = [b'k'; KEY_TEXT];
        let mut out = [0; 256];
        assert_eq!(
            encode_handshake(&mut out, "h\r\nX: y", "/", &key),
            Err(WsError::Malformed)
        );
        assert_eq!(encode_handshake(&mut out, "h", "/a b", &key), Err(WsError::Malformed));
        assert_eq!(encode_handshake(&mut out, "h", "a", &key), Err(WsError::Malformed));
        assert_eq!(encode_handshake(&mut [0; 16], "h", "/", &key), Err(WsError::TooLong));
        let length = encode_handshake(&mut out, "h", "/p", &key).unwrap();
        assert!(out[..length].starts_with(b"GET /p HTTP/1.1\r\nHost: h\r\n"));
        assert!(out[..length].ends_with(b"\r\n\r\n"));
    }

    fn unmask(frame: &[u8]) -> (u8, Vec<u8>) {
        let (length, at) = match frame[1] & 0x7f {
            126 => (usize::from(u16::from_be_bytes([frame[2], frame[3]])), 4),
            127 => (u64::from_be_bytes(frame[2..10].try_into().unwrap()) as usize, 10),
            short => (usize::from(short), 2),
        };
        assert_ne!(frame[1] & 0x80, 0, "from a client it has to be masked");
        let mask = &frame[at..at + 4];
        let data = frame[at + 4..at + 4 + length]
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ mask[i % 4])
            .collect();
        (frame[0], data)
    }

    #[test]
    fn frames_are_masked_at_every_size() {
        for size in [0, 1, 125, 126, 65_535, 65_536] {
            let payload: Vec<u8> = (0..size).map(|i| i as u8).collect();
            let mut out = vec![0; size + 14];
            let length = encode_frame(&mut out, OPCODE_BINARY, [1, 2, 3, 4], &payload).unwrap();
            let (first, data) = unmask(&out[..length]);
            assert_eq!(first, 0x80 | OPCODE_BINARY);
            assert_eq!(data, payload, "{size}");
        }
    }

    #[test]
    fn a_frame_too_long_for_its_buffer_says_so() {
        assert_eq!(
            encode_frame(&mut [0; 5], OPCODE_TEXT, [0; 4], b""),
            Err(WsError::TooLong)
        );
        assert_eq!(
            encode_frame(&mut [0; 10], OPCODE_TEXT, [0; 4], b"hello"),
            Err(WsError::TooLong)
        );
        assert!(encode_frame(&mut [0; 11], OPCODE_TEXT, [0; 4], b"hello").is_ok());
        assert_eq!(
            encode_frame(&mut [0; 200], OPCODE_PING, [0; 4], &[0; 126]),
            Err(WsError::Malformed)
        );
    }

    #[test]
    fn frames_from_a_server_are_read() {
        assert_eq!(
            decode_frame(b"\x81\x05hello").unwrap().unwrap(),
            (
                Frame {
                    fin: true,
                    opcode: OPCODE_TEXT,
                    payload: b"hello"
                },
                7
            )
        );
        assert_eq!(
            decode_frame(b"\x02\x01x").unwrap().unwrap(),
            (
                Frame {
                    fin: false,
                    opcode: OPCODE_BINARY,
                    payload: b"x"
                },
                3
            )
        );
        let mut long = vec![0x82, 126, 0, 200];
        long.extend_from_slice(&[9; 200]);
        assert_eq!(decode_frame(&long).unwrap().unwrap().1, 204);
        let mut longer = vec![0x82, 127, 0, 0, 0, 0, 0, 1, 0, 0];
        longer.extend_from_slice(&vec![9; 65_536]);
        assert_eq!(decode_frame(&longer).unwrap().unwrap().0.payload.len(), 65_536);
    }

    #[test]
    fn a_partial_frame_needs_more() {
        let whole = b"\x82\x7e\x00\x80";
        assert_eq!(decode_frame(&whole[..0]), Ok(None));
        assert_eq!(decode_frame(&whole[..1]), Ok(None));
        assert_eq!(decode_frame(&whole[..2]), Ok(None));
        assert_eq!(decode_frame(&whole[..4]), Ok(None));
    }

    #[test]
    fn nonsense_is_refused() {
        for bad in [
            &b"\xc1\x00"[..],                            // A reserved bit.
            b"\x81\x80\0\0\0\0",                         // Masked, from a server.
            b"\x83\x00",                                 // An unknown data opcode.
            b"\x8b\x00",                                 // An unknown control opcode.
            b"\x09\x00",                                 // A fragmented control frame.
            b"\x89\x7e\x00\x80",                         // A long control frame.
            b"\x82\x7e\x00\x7d",                         // A long form when a short would do.
            b"\x82\x7f\x00\x00\x00\x00\x00\x00\x00\x01", // Again.
            b"\x82\x7f\x80\x00\x00\x00\x00\x00\x00\x00", // The top bit.
        ] {
            assert_eq!(decode_frame(bad), Err(WsError::Malformed), "{bad:x?}");
        }
    }

    #[test]
    fn a_length_of_everything_doesnt_overflow() {
        // Only the top bit is refused for itself, so this is the largest there is that's valid.
        let frame = b"\x82\x7f\x7f\xff\xff\xff\xff\xff\xff\xff";
        assert!(matches!(decode_frame(frame), Ok(None) | Err(WsError::TooLong)));
    }

    #[test]
    fn nothing_anyone_sends_panics_it() {
        let mut rng = Rng::new(14);
        for _ in 0..300_000 {
            let data: Vec<u8> = (0..rng.below(30)).map(|_| rng.next() as u8).collect();
            let _ = decode_frame(&data);
        }
    }
}
