//! Cutting UTF-8 without leaving half a character, after Zephyr's `lib/utils/utf8.c`. For `str`s, Rust has
//! the rest of it: this is for bytes off a wire, or going into a buffer that may be too short.

/// How much of `bytes` is left when a character cut off at the very end is dropped. Anything earlier
/// isn't looked at, so this doesn't say the rest is valid.
pub fn trunc(bytes: &[u8]) -> usize {
    let mut at = bytes.len();
    // A character is 4 bytes at most, so its lead is within 4 of the end.
    for back in 1..=bytes.len().min(4) {
        let byte = bytes[bytes.len() - back];
        if byte & 0xc0 == 0x80 {
            continue;
        }
        let length = match byte {
            0x00..=0x7f => 1,
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => 1,
        };
        if length > back {
            at = bytes.len() - back;
        }
        break;
    }
    at
}

/// Copies as much of `source` as fits in `dest` with a zero after it, cut between characters. Returns the
/// length without the zero. An empty `dest` gets nothing.
pub fn lcpy(dest: &mut [u8], source: &str) -> usize {
    let Some(room) = dest.len().checked_sub(1) else {
        return 0;
    };
    let length = source.floor_char_boundary_compat(room);
    dest[..length].copy_from_slice(&source.as_bytes()[..length]);
    dest[length] = 0;
    length
}

trait FloorCharBoundary {
    fn floor_char_boundary_compat(&self, index: usize) -> usize;
}

impl FloorCharBoundary for str {
    fn floor_char_boundary_compat(&self, index: usize) -> usize {
        if index >= self.len() {
            return self.len();
        }
        (0..=index).rev().find(|at| self.is_char_boundary(*at)).unwrap_or(0)
    }
}

/// How many characters there are, counting whatever isn't a continuation byte, as Zephyr's does.
pub fn count_chars(bytes: &[u8]) -> usize {
    bytes.iter().filter(|byte| **byte & 0xc0 != 0x80).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_character_goes() {
        let text = "aé€😀".as_bytes(); // 1, 2, 3 and 4 bytes
        assert_eq!(text.len(), 10);
        let expected = [
            (0, 0),
            (1, 1),
            (2, 1),
            (3, 3),
            (4, 3),
            (5, 3),
            (6, 6),
            (7, 6),
            (8, 6),
            (9, 6),
            (10, 10),
        ];
        for (length, kept) in expected {
            assert_eq!(trunc(&text[..length]), kept, "{length}");
            assert!(core::str::from_utf8(&text[..kept]).is_ok());
        }
    }

    #[test]
    fn nonsense_at_the_end_is_left_alone() {
        assert_eq!(trunc(&[0x80, 0x80, 0x80, 0x80, 0x80]), 5);
        assert_eq!(trunc(&[b'a', 0xff]), 2);
    }

    #[test]
    fn copies_stop_between_characters_with_a_zero() {
        let mut dest = [0xaa; 5];
        assert_eq!(lcpy(&mut dest, "a€b"), 4);
        assert_eq!(&dest, b"a\xe2\x82\xac\0");
        let mut dest = [0xaa; 4];
        assert_eq!(lcpy(&mut dest, "a€b"), 1);
        assert_eq!(&dest[..2], b"a\0");
        let mut dest = [0xaa; 1];
        assert_eq!(lcpy(&mut dest, "a"), 0);
        assert_eq!(dest[0], 0);
        assert_eq!(lcpy(&mut [], "a"), 0);
    }

    #[test]
    fn counts_characters() {
        assert_eq!(count_chars("aé€😀".as_bytes()), 4);
        assert_eq!(count_chars(b""), 0);
    }
}
