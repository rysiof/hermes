//! Base64 by RFC 4648's standard alphabet, after Zephyr's `lib/utils/base64.c`, but stricter about what
//! it takes: padding is required, nothing is skipped, and bits left over at the end must be zero, so
//! each byte string has one spelling. Output is checked before anything's written past the buffer.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Why a conversion stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Base64Error {
    /// The output buffer can't hold the result. `encoded_len` and `decoded_len` say how much it needs.
    TooSmall,
    /// The input isn't base64.
    Invalid,
}

/// How many bytes `input_len` bytes encode to.
pub const fn encoded_len(input_len: usize) -> usize {
    input_len.div_ceil(3) * 4
}

/// The most bytes that `input_len` bytes of base64 can decode to, which is exact without padding.
pub const fn decoded_len(input_len: usize) -> usize {
    input_len / 4 * 3
}

/// Encodes `input`, returning the length written to `output`.
pub fn encode(input: &[u8], output: &mut [u8]) -> Result<usize, Base64Error> {
    let needed = encoded_len(input.len());
    let output = output.get_mut(..needed).ok_or(Base64Error::TooSmall)?;
    for (group, out) in input.chunks(3).zip(output.as_chunks_mut::<4>().0.iter_mut()) {
        let mut word = [0; 3];
        word[..group.len()].copy_from_slice(group);
        let bits = u32::from(word[0]) << 16 | u32::from(word[1]) << 8 | u32::from(word[2]);
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = if i <= group.len() {
                ALPHABET[(bits >> (18 - 6 * i)) as usize & 0x3f]
            } else {
                b'='
            };
        }
    }
    Ok(needed)
}

fn value(byte: u8) -> Option<u32> {
    Some(u32::from(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    }))
}

/// Decodes `input`, returning the length written to `output`.
pub fn decode(input: &[u8], output: &mut [u8]) -> Result<usize, Base64Error> {
    if !input.len().is_multiple_of(4) {
        return Err(Base64Error::Invalid);
    }
    let mut written = 0;
    let groups = input.len() / 4;
    for (index, group) in input.as_chunks::<4>().0.iter().enumerate() {
        let padding = match group {
            [_, _, b'=', b'='] => 2,
            [_, _, _, b'='] => 1,
            _ => 0,
        };
        if padding != 0 && index + 1 != groups {
            return Err(Base64Error::Invalid);
        }
        let mut bits = 0;
        for byte in &group[..4 - padding] {
            bits = bits << 6 | value(*byte).ok_or(Base64Error::Invalid)?;
        }
        bits <<= 6 * padding;
        if padding != 0 && bits & (0xff_ffff >> (24 - 8 * padding)) != 0 {
            return Err(Base64Error::Invalid);
        }
        let bytes = [(bits >> 16) as u8, (bits >> 8) as u8, bits as u8];
        let count = 3 - padding;
        output
            .get_mut(written..written + count)
            .ok_or(Base64Error::TooSmall)?
            .copy_from_slice(&bytes[..count]);
        written += count;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec;

    // RFC 4648 section 10.
    const VECTORS: [(&str, &str); 7] = [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ];

    #[test]
    fn the_rfc_s_vectors_each_way() {
        for (plain, coded) in VECTORS {
            let mut out = [0; 16];
            let n = encode(plain.as_bytes(), &mut out).unwrap();
            assert_eq!(&out[..n], coded.as_bytes());
            let n = decode(coded.as_bytes(), &mut out).unwrap();
            assert_eq!(&out[..n], plain.as_bytes());
        }
    }

    #[test]
    fn what_isnt_base64_is_refused() {
        let mut out = [0; 16];
        for bad in [
            &b"Zg="[..],
            b"Zg",
            b"Z===",
            b"====",
            b"Zh==",     // bits left over
            b"Zm9=",     // bits left over
            b"Zg==Zg==", // padding before the end
            b"Zm9v\n",
            b"Zm 9",
            b"Zm-v",
            b"=m9v",
            b"Z=9v",
        ] {
            assert_eq!(decode(bad, &mut out), Err(Base64Error::Invalid), "{bad:?}");
        }
    }

    #[test]
    fn a_small_buffer_is_said_to_be_and_not_overrun() {
        let mut out = [0xaa; 8];
        assert_eq!(encode(b"foob", &mut out[..7]), Err(Base64Error::TooSmall));
        assert_eq!(encode(b"foob", &mut out), Ok(8));
        let mut out = [0xaa; 3];
        assert_eq!(decode(b"Zm9vYg==", &mut out), Err(Base64Error::TooSmall));
        let mut out = [0xaa; 4];
        assert_eq!(decode(b"Zm9vYg==", &mut out), Ok(4));
    }

    #[test]
    fn anything_goes_there_and_back() {
        let mut rng = Rng::new(1);
        for _ in 0..2000 {
            let len = rng.below(64) as usize;
            let data: std::vec::Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            let mut coded = vec![0; encoded_len(len)];
            assert_eq!(encode(&data, &mut coded), Ok(coded.len()));
            let mut plain = vec![0; decoded_len(coded.len())];
            let n = decode(&coded, &mut plain).unwrap();
            assert_eq!(&plain[..n], &data[..]);
        }
    }
}
