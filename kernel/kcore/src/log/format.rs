//! The part of Rust's format syntax that binary logging supports.
//!
//! With format strings out of the image, `tools/log_decode` has to do the formatting, in another
//! language. So only what it reproduces exactly gets through, and this runs when compiling, to
//! make anything else an error at the call rather than wrong text later:
//!
//! - `{}` and `{:spec}`, taking the arguments in order. Not `{0}` or `{name}`.
//! - In a spec: fill and alignment, `+`, `#`, `0`, a width, then one of `?`, `x`, `X`, `b` or `o`.
//!   Not precision, `e`, `p`, `x?` or widths from arguments.

/// How many arguments a format string takes, if it's one this supports.
pub const fn placeholders(format: &str) -> Result<usize, &'static str> {
    let bytes = format.as_bytes();
    let (mut i, mut count) = (0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'{' if i + 1 < bytes.len() && bytes[i + 1] == b'{' => i += 2,
            b'}' if i + 1 < bytes.len() && bytes[i + 1] == b'}' => i += 2,
            b'}' => return Err("unmatched } in a log format"),
            b'{' => {
                i = match spec(bytes, i + 1) {
                    Ok(next) => next,
                    Err(e) => return Err(e),
                };
                count += 1;
            }
            _ => i += 1,
        }
    }
    Ok(count)
}

/// Checks one placeholder, from just after its opening brace. Returns where it ends.
const fn spec(bytes: &[u8], mut i: usize) -> Result<usize, &'static str> {
    const UNSUPPORTED: &str = "binary logging supports only {} and {:spec} with fill, align, +, #, 0, width, and ?xXbo";
    if i >= bytes.len() {
        return Err("unterminated { in a log format");
    }
    if bytes[i] == b'}' {
        return Ok(i + 1);
    }
    if bytes[i] != b':' {
        return Err("binary logging takes arguments in order: no {0} or {name}");
    }
    i += 1;
    // A fill is only recognised by the alignment after it, and in ASCII here.
    if i + 1 < bytes.len() && is_align(bytes[i + 1]) && bytes[i].is_ascii() && bytes[i] != b'{' && bytes[i] != b'}' {
        i += 2;
    } else if i < bytes.len() && is_align(bytes[i]) {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'+' {
        i += 1;
    }
    let alternate = i < bytes.len() && bytes[i] == b'#';
    if alternate {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'0' {
        i += 1;
    }
    let mut digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if digits > 4 {
        return Err(UNSUPPORTED);
    }
    if i < bytes.len() && (matches!(bytes[i], b'x' | b'X' | b'b' | b'o') || (bytes[i] == b'?' && !alternate)) {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'}' {
        Ok(i + 1)
    } else if i >= bytes.len() {
        Err("unterminated { in a log format")
    } else {
        Err(UNSUPPORTED)
    }
}

const fn is_align(byte: u8) -> bool {
    matches!(byte, b'<' | b'^' | b'>')
}

/// Stops the build if a call to a logging macro won't decode as written.
pub const fn check(format: &str, arguments: usize) {
    match placeholders(format) {
        Ok(count) if count == arguments => {}
        Ok(_) => panic!("a log call has the wrong number of arguments for its format"),
        Err(message) => panic!("{}", message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_formats_count_their_arguments() {
        for (format, count) in [
            ("", 0),
            ("plain", 0),
            ("{{}}", 0),
            ("{{{}}}", 1),
            ("{}", 1),
            ("{} {}", 2),
            ("{:?}", 1),
            ("{:x} {:#X} {:b} {:#o}", 4),
            ("{:08x}", 1),
            ("{:#010x}", 1),
            ("{:>8}", 1),
            ("{:*^8}", 1),
            ("{:-<3}", 1),
            ("{:+}", 1),
            ("{:+05}", 1),
            ("{:_>+#010x}", 1),
        ] {
            assert_eq!(placeholders(format), Ok(count), "{format:?}");
        }
    }

    #[test]
    fn unsupported_formats_are_refused() {
        for format in [
            "{",
            "}",
            "{0}",
            "{name}",
            "{:",
            "{:.3}",
            "{:e}",
            "{:p}",
            "{:x?}",
            "{:#?}",
            "{:w$}",
            "{:123456}",
            "{:é<3}",
            "a{b",
            "a}b",
            "{{}",
        ] {
            assert!(placeholders(format).is_err(), "{format:?}");
        }
    }

    #[test]
    fn checks_run_when_compiling() {
        const _: () = check("x={} y={:x}", 2);
    }

    #[test]
    #[should_panic(expected = "wrong number")]
    fn too_many_arguments() {
        check("{}", 2);
    }

    #[test]
    #[should_panic(expected = "in order")]
    fn a_name_is_refused_with_a_reason() {
        check("{x}", 0);
    }

    #[test]
    fn never_panics_on_anything() {
        let mut rng = crate::testutil::Rng::new(9);
        for _ in 0..20_000 {
            let mut text = [0u8; 12];
            let len = rng.below(13) as usize;
            for byte in &mut text[..len] {
                *byte = b"{}:x#0+<^>?.w1 "[rng.below(15) as usize];
            }
            let _ = placeholders(core::str::from_utf8(&text[..len]).unwrap());
        }
    }
}
