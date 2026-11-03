//! Hexadecimal text, after Zephyr's `lib/utils/hex.c`, including its reading of an odd number of digits:
//! the first stands alone as the low half of the first byte.

/// Why a conversion stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HexError {
    TooSmall,
    NotADigit,
}

pub const fn digit_value(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

/// The lower case digit for the low four bits of `value`.
pub const fn digit(value: u8) -> u8 {
    b"0123456789abcdef"[(value & 0xf) as usize]
}

/// Writes two digits per byte, and returns how many digits that was.
pub fn bin2hex(input: &[u8], output: &mut [u8]) -> Result<usize, HexError> {
    let needed = input.len() * 2;
    let output = output.get_mut(..needed).ok_or(HexError::TooSmall)?;
    for (byte, out) in input.iter().zip(output.as_chunks_mut::<2>().0.iter_mut()) {
        out[0] = digit(byte >> 4);
        out[1] = digit(*byte);
    }
    Ok(needed)
}

/// Reads digits to bytes, and returns how many bytes that was.
pub fn hex2bin(input: &[u8], output: &mut [u8]) -> Result<usize, HexError> {
    let needed = input.len().div_ceil(2);
    let output = output.get_mut(..needed).ok_or(HexError::TooSmall)?;
    let (first, pairs) = if input.len() % 2 == 1 {
        input.split_at(1)
    } else {
        input.split_at(0)
    };
    let mut out = output.iter_mut();
    if let (Some(digit), Some(to)) = (first.first(), first.first().and_then(|_| out.next())) {
        *to = digit_value(*digit).ok_or(HexError::NotADigit)?;
    }
    for (pair, to) in pairs.as_chunks::<2>().0.iter().zip(out) {
        let high = digit_value(pair[0]).ok_or(HexError::NotADigit)?;
        let low = digit_value(pair[1]).ok_or(HexError::NotADigit)?;
        *to = high << 4 | low;
    }
    Ok(needed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_answers() {
        let mut text = [0; 8];
        assert_eq!(bin2hex(&[0xde, 0xad, 0x00, 0x7f], &mut text), Ok(8));
        assert_eq!(&text, b"dead007f");
        let mut bytes = [0; 4];
        assert_eq!(hex2bin(b"DeAd007F", &mut bytes), Ok(4));
        assert_eq!(bytes, [0xde, 0xad, 0x00, 0x7f]);
        assert_eq!(hex2bin(b"", &mut bytes), Ok(0));
    }

    #[test]
    fn an_odd_digit_stands_for_the_first_byte() {
        let mut bytes = [0; 2];
        assert_eq!(hex2bin(b"abc", &mut bytes), Ok(2));
        assert_eq!(bytes, [0x0a, 0xbc]);
        assert_eq!(hex2bin(b"f", &mut bytes), Ok(1));
        assert_eq!(bytes[0], 0x0f);
    }

    #[test]
    fn refusals() {
        let mut bytes = [0; 2];
        assert_eq!(hex2bin(b"0g", &mut bytes), Err(HexError::NotADigit));
        assert_eq!(hex2bin(b"g00", &mut bytes), Err(HexError::NotADigit));
        assert_eq!(hex2bin(b"00000", &mut bytes), Err(HexError::TooSmall));
        let mut text = [0; 3];
        assert_eq!(bin2hex(&[1, 2], &mut text), Err(HexError::TooSmall));
    }

    #[test]
    fn every_byte_there_and_back() {
        for value in 0..=255u8 {
            let mut text = [0; 2];
            bin2hex(&[value], &mut text).unwrap();
            let mut byte = [0; 1];
            hex2bin(&text, &mut byte).unwrap();
            assert_eq!(byte[0], value);
        }
    }
}
