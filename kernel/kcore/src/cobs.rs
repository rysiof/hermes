//! Consistent Overhead Byte Stuffing, after Zephyr's `lib/utils/cobs.c`: a frame with no zeros in it, so
//! that a zero can mark where frames end, at a cost of one byte in 254. A delimiter other than zero is
//! the zero-free frame XORed with it, which leaves that one byte value absent instead.

/// Why a conversion stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CobsError {
    TooSmall,
    /// Not something `encode` could have made.
    Invalid,
}

/// The most a frame of `input_len` bytes can encode to, without a trailing delimiter.
pub const fn max_encoded_len(input_len: usize) -> usize {
    if input_len == 0 {
        1
    } else {
        input_len + input_len.div_ceil(254)
    }
}

/// Encodes a frame, adding the delimiter after it if `trailing`. Returns the length written.
pub fn encode(input: &[u8], output: &mut [u8], delimiter: u8, trailing: bool) -> Result<usize, CobsError> {
    let mut code_at = 0;
    let mut code = 1u8;
    let mut written = 1;
    if output.is_empty() {
        return Err(CobsError::TooSmall);
    }
    for (index, byte) in input.iter().enumerate() {
        if *byte == 0 {
            output[code_at] = code;
            code_at = written;
            written += 1;
            code = 1;
            if code_at >= output.len() {
                return Err(CobsError::TooSmall);
            }
        } else {
            *output.get_mut(written).ok_or(CobsError::TooSmall)? = *byte;
            written += 1;
            code += 1;
            if code == 0xff && index + 1 < input.len() {
                output[code_at] = code;
                code_at = written;
                written += 1;
                code = 1;
                if code_at >= output.len() {
                    return Err(CobsError::TooSmall);
                }
            }
        }
    }
    output[code_at] = code;
    if delimiter != 0 {
        output[..written].iter_mut().for_each(|byte| *byte ^= delimiter);
    }
    if trailing {
        *output.get_mut(written).ok_or(CobsError::TooSmall)? = delimiter;
        written += 1;
    }
    Ok(written)
}

/// Decodes a frame, which stops at a delimiter if `trailing` says one's expected, and may not have one
/// in it otherwise. Returns the length written.
pub fn decode(input: &[u8], output: &mut [u8], delimiter: u8, trailing: bool) -> Result<usize, CobsError> {
    let input = if trailing {
        match input.split_last() {
            Some((last, rest)) if *last == delimiter => rest,
            _ => return Err(CobsError::Invalid),
        }
    } else {
        input
    };
    if input.is_empty() {
        return Err(CobsError::Invalid);
    }
    let mut read = 0;
    let mut written = 0;
    while read < input.len() {
        let code = input[read] ^ delimiter;
        if code == 0 {
            return Err(CobsError::Invalid);
        }
        read += 1;
        let run = usize::from(code) - 1;
        let bytes = input.get(read..read + run).ok_or(CobsError::Invalid)?;
        let out = output.get_mut(written..written + run).ok_or(CobsError::TooSmall)?;
        for (to, from) in out.iter_mut().zip(bytes) {
            *to = from ^ delimiter;
            if *to == 0 {
                return Err(CobsError::Invalid);
            }
        }
        read += run;
        written += run;
        if code != 0xff && read < input.len() {
            *output.get_mut(written).ok_or(CobsError::TooSmall)? = 0;
            written += 1;
        }
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::{vec, vec::Vec};

    fn check(plain: &[u8], coded: &[u8]) {
        let mut out = vec![0xaa; coded.len()];
        assert_eq!(encode(plain, &mut out, 0, false), Ok(coded.len()), "{plain:02x?}");
        assert_eq!(out, coded);
        let mut back = vec![0xaa; plain.len()];
        assert_eq!(decode(coded, &mut back, 0, false), Ok(plain.len()), "{coded:02x?}");
        assert_eq!(back, plain);
    }

    // The examples in the paper's and Wikipedia's tables.
    #[test]
    fn the_published_examples() {
        check(&[], &[1]);
        check(&[0], &[1, 1]);
        check(&[0, 0], &[1, 1, 1]);
        check(&[0, 0x11, 0], &[1, 2, 0x11, 1]);
        check(&[0x11, 0x22, 0, 0x33], &[3, 0x11, 0x22, 2, 0x33]);
        check(&[0x11, 0x22, 0x33, 0x44], &[5, 0x11, 0x22, 0x33, 0x44]);
        check(&[0x11, 0, 0, 0], &[2, 0x11, 1, 1, 1]);
    }

    #[test]
    fn long_runs_at_the_edges_of_a_block() {
        let run: Vec<u8> = (1..=0xfe).collect();
        // Exactly a block: no further code byte is needed.
        let mut coded = vec![0xff];
        coded.extend_from_slice(&run);
        check(&run, &coded);
        // A zero first.
        let mut plain = vec![0];
        plain.extend_from_slice(&run);
        let mut coded = vec![1, 0xff];
        coded.extend_from_slice(&run);
        check(&plain, &coded);
        // One over a block.
        let plain: Vec<u8> = (1..=0xff).collect();
        let mut coded = vec![0xff];
        coded.extend(1..=0xfe);
        coded.extend([2, 0xff]);
        check(&plain, &coded);
        // A block, with a zero after it.
        let mut plain: Vec<u8> = (2..=0xff).collect();
        plain.push(0);
        let mut coded = vec![0xff];
        coded.extend(2..=0xff);
        coded.extend([1, 1]);
        check(&plain, &coded);
        // A block less one, a zero, and a byte.
        let mut plain: Vec<u8> = (3..=0xff).collect();
        plain.extend([0, 1]);
        let mut coded = vec![0xfe];
        coded.extend(3..=0xff);
        coded.extend([2, 1]);
        check(&plain, &coded);
    }

    #[test]
    fn what_encode_couldnt_have_made_is_refused() {
        let mut out = [0; 16];
        for bad in [&[][..], &[0], &[3, 1], &[1, 0], &[2, 0], &[5, 1, 2, 3]] {
            assert_eq!(decode(bad, &mut out, 0, false), Err(CobsError::Invalid), "{bad:02x?}");
        }
        assert_eq!(decode(&[1, 1], &mut out, 0, true), Err(CobsError::Invalid));
    }

    #[test]
    fn any_delimiter_and_never_in_the_frame() {
        let mut rng = Rng::new(2);
        for _ in 0..3000 {
            let longest = if rng.below(4) == 0 { 800 } else { 12 };
            let len = rng.below(longest) as usize;
            let dense = rng.below(2) == 0;
            let data: Vec<u8> = (0..len)
                .map(|_| if dense { rng.below(3) as u8 } else { rng.next() as u8 })
                .collect();
            let delimiter = rng.next() as u8;
            let trailing = rng.below(2) == 0;
            let mut coded = vec![0; max_encoded_len(len) + 1];
            let n = encode(&data, &mut coded, delimiter, trailing).unwrap();
            let body = n - usize::from(trailing);
            assert!(body <= max_encoded_len(len));
            assert!(!coded[..body].contains(&delimiter));
            let mut back = vec![0; len];
            let m = decode(&coded[..n], &mut back, delimiter, trailing).unwrap();
            assert_eq!(&back[..m], &data[..]);
            assert_eq!(m, len);
        }
    }

    #[test]
    fn buffers_too_small_are_said_to_be_at_every_length() {
        let mut rng = Rng::new(3);
        for _ in 0..500 {
            let len = rng.below(600) as usize;
            let data: Vec<u8> = (0..len).map(|_| rng.below(8) as u8).collect();
            let mut full = vec![0; max_encoded_len(len)];
            let n = encode(&data, &mut full, 0, false).unwrap();
            for short in [n - 1, n / 2, 0] {
                let mut out = vec![0; short];
                assert_eq!(encode(&data, &mut out, 0, false), Err(CobsError::TooSmall));
            }
            if len > 0 {
                let mut out = vec![0; len - 1];
                assert_eq!(decode(&full[..n], &mut out, 0, false), Err(CobsError::TooSmall));
            }
        }
    }
}
