//! Turning a line into arguments: separated by spaces, with `"..."` and `'...'` to keep them
//! together and `\` to take the next character as it is. Also numbers, as commands read them.

/// Why a line can't be split up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParseError {
    /// A quote that doesn't end, or a backslash with nothing after it.
    Unterminated,
    /// More arguments than there's room for.
    TooMany,
    /// A byte that can't be in a command's argument: zero, or anything that isn't UTF-8.
    BadText,
}

/// Splits a line into `args`, and returns how many there are. Quotes come out of `line` in place, so
/// that the arguments can be slices of it, and it's left in no state to look at again.
pub fn split<'a>(line: &'a mut [u8], args: &mut [&'a str]) -> Result<usize, ParseError> {
    // Each argument is moved down to the end of the one before, with a zero between. There's always
    // room, as there was at least a space there, and none of the moves goes upward.
    if line.contains(&0) {
        return Err(ParseError::BadText);
    }
    let mut read = 0;
    let mut write = 0;
    let mut count = 0;
    loop {
        while read < line.len() && (line[read] == b' ' || line[read] == b'\t') {
            read += 1;
        }
        if read == line.len() {
            break;
        }
        if count == args.len() {
            return Err(ParseError::TooMany);
        }
        if count > 0 {
            line[write] = 0;
            write += 1;
        }
        count += 1;
        let mut quote = None;
        loop {
            let Some(&byte) = line.get(read) else {
                if quote.is_some() {
                    return Err(ParseError::Unterminated);
                }
                break;
            };
            read += 1;
            match (quote, byte) {
                (None, b' ' | b'\t') => break,
                (None, b'"' | b'\'') => quote = Some(byte),
                (Some(open), _) if byte == open => quote = None,
                (None | Some(b'"'), b'\\') => {
                    let Some(&next) = line.get(read) else {
                        return Err(ParseError::Unterminated);
                    };
                    read += 1;
                    line[write] = next;
                    write += 1;
                }
                _ => {
                    line[write] = byte;
                    write += 1;
                }
            }
        }
    }
    let text: &'a [u8] = &line[..write];
    if count > 0 {
        for (slot, piece) in args.iter_mut().zip(text.split(|byte| *byte == 0)) {
            *slot = core::str::from_utf8(piece).map_err(|_| ParseError::BadText)?;
        }
    }
    Ok(count)
}

/// A number as a command takes it: decimal, or hexadecimal after `0x`.
pub fn parse_u32(text: &str) -> Option<u32> {
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(digits) if !digits.starts_with('+') => u32::from_str_radix(digits, 16).ok(),
        None if !text.starts_with('+') => text.parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::string::String;
    use std::vec::Vec;

    fn split_text(text: &str) -> Result<Vec<String>, ParseError> {
        let mut line = text.as_bytes().to_vec();
        let mut args = [""; 8];
        let count = split(&mut line, &mut args)?;
        Ok(args[..count].iter().map(|a| String::from(*a)).collect())
    }

    #[test]
    fn plain_words() {
        assert_eq!(split_text("").unwrap(), [""; 0]);
        assert_eq!(split_text("   \t ").unwrap(), [""; 0]);
        assert_eq!(split_text("one").unwrap(), ["one"]);
        assert_eq!(split_text("  one \t two  three ").unwrap(), ["one", "two", "three"]);
    }

    #[test]
    fn quotes_keep_things_together() {
        assert_eq!(split_text(r#"a "b c" d"#).unwrap(), ["a", "b c", "d"]);
        assert_eq!(split_text("a 'b c' d").unwrap(), ["a", "b c", "d"]);
        assert_eq!(split_text(r#"pre"mid dle"post"#).unwrap(), ["premid dlepost"]);
        assert_eq!(split_text(r#""" x ''"#).unwrap(), ["", "x", ""]);
        assert_eq!(split_text(r#"'"' "'""#).unwrap(), ["\"", "'"]);
    }

    #[test]
    fn backslash_takes_the_next_character() {
        assert_eq!(split_text(r"a\ b c").unwrap(), ["a b", "c"]);
        assert_eq!(split_text(r#""a\"b""#).unwrap(), ["a\"b"]);
        assert_eq!(split_text(r"'a\b'").unwrap(), [r"a\b"], "not inside single quotes");
        assert_eq!(split_text(r"\\").unwrap(), [r"\"]);
    }

    #[test]
    fn whats_wrong_with_a_line_is_said() {
        assert_eq!(split_text(r#"a "b"#), Err(ParseError::Unterminated));
        assert_eq!(split_text("a 'b"), Err(ParseError::Unterminated));
        assert_eq!(split_text("a\\"), Err(ParseError::Unterminated));
        assert_eq!(split_text("a b c d e f g h i"), Err(ParseError::TooMany));
        assert_eq!(split_text("a b c d e f g h").unwrap().len(), 8);
        let mut line = [b'a', 0, b'b'];
        assert_eq!(split(&mut line, &mut [""; 2]), Err(ParseError::BadText));
        let mut line = [b'a', 0xff, b'b'];
        assert_eq!(split(&mut line, &mut [""; 2]), Err(ParseError::BadText));
    }

    #[test]
    fn numbers() {
        assert_eq!(parse_u32("0"), Some(0));
        assert_eq!(parse_u32("4294967295"), Some(u32::MAX));
        assert_eq!(parse_u32("4294967296"), None);
        assert_eq!(parse_u32("0x10"), Some(16));
        assert_eq!(parse_u32("0XfF"), Some(255));
        for bad in ["", "x", "0x", "-1", "+1", "0x+1", "1 ", "ten"] {
            assert_eq!(parse_u32(bad), None, "{:?}", bad);
        }
    }

    /// Quoting any argument, any way that's meant to work, has to bring it back the same.
    #[test]
    fn random_arguments_survive_quoting() {
        let mut rng = Rng::new(3);
        let alphabet = b"ab \t\"'\\";
        for _ in 0..20_000 {
            let originals: Vec<String> = (0..rng.below(6))
                .map(|_| {
                    (0..rng.below(6))
                        .map(|_| alphabet[rng.below(7) as usize] as char)
                        .collect()
                })
                .collect();
            let mut line = String::new();
            for argument in &originals {
                match rng.below(3) {
                    0 => {
                        line.push('"');
                        for c in argument.chars() {
                            if c == '"' || c == '\\' {
                                line.push('\\');
                            }
                            line.push(c);
                        }
                        line.push('"');
                    }
                    1 if !argument.contains('\'') => {
                        line.push('\'');
                        line.push_str(argument);
                        line.push('\'');
                    }
                    _ => {
                        line.push('"');
                        line.push('"');
                        for c in argument.chars() {
                            line.push('\\');
                            line.push(c);
                        }
                    }
                }
                line.push(' ');
            }
            assert_eq!(split_text(&line).unwrap(), originals, "{:?}", line);
        }
    }

    #[test]
    fn noise_never_panics() {
        let mut rng = Rng::new(4);
        for _ in 0..50_000 {
            let mut line: Vec<u8> = (0..rng.below(40)).map(|_| rng.below(256) as u8).collect();
            let mut args = [""; 4];
            let _ = split(&mut line, &mut args);
        }
    }
}
