//! JSON by RFC 8259, after what Zephyr's `lib/utils/json.c` is for. Zephyr's fills in a struct from a table of
//! descriptors. Rust has no way to do that without a proc macro, and the crates that do it want more than
//! is here, so this is what they're built on: a `Reader` that hands over what it finds one piece at a time,
//! and refuses what isn't JSON, and a `Writer` that can't be made to produce what isn't. Neither allocates or
//! recurses, and a depth limit is the only thing that can use up stack, in a bit per level.
//!
//! Both are in a fixed buffer. Strings come out raw, with escapes unresolved, and `JsonStr` turns them into
//! text in a buffer of the caller's, or compares them with text without one.

use core::fmt::Write as _;

/// Why it stopped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JsonError {
    /// The text isn't JSON, at about this many bytes in.
    Syntax(usize),
    /// Nested deeper than the limit.
    TooDeep,
    /// A buffer is too small.
    TooSmall,
    /// The writer was asked for something that wouldn't be JSON.
    Misuse,
    /// A number that isn't one of those it was asked to be, by range or by form.
    NotRepresentable,
}

/// A string as it stands in the text, without its quotes. It's already been checked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct JsonStr<'a>(&'a str);

/// One thing the text holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event<'a> {
    ObjectStart,
    ObjectEnd,
    ArrayStart,
    ArrayEnd,
    /// The name of the member whose value is next.
    Key(JsonStr<'a>),
    Str(JsonStr<'a>),
    /// A number as it was written, to be read as the caller wants it.
    Number(JsonNumber<'a>),
    Bool(bool),
    Null,
}

/// A number's text, already known to be well formed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct JsonNumber<'a>(&'a str);

impl JsonNumber<'_> {
    pub fn as_i64(&self) -> Result<i64, JsonError> {
        self.0.parse().map_err(|_| JsonError::NotRepresentable)
    }

    pub fn as_u64(&self) -> Result<u64, JsonError> {
        self.0.parse().map_err(|_| JsonError::NotRepresentable)
    }

    pub fn as_f64(&self) -> Result<f64, JsonError> {
        self.0.parse().map_err(|_| JsonError::NotRepresentable)
    }

    pub const fn text(&self) -> &str {
        self.0
    }
}

fn four_hex(bytes: &[u8]) -> Option<u32> {
    let mut value = 0;
    for byte in bytes.get(..4)? {
        value = value << 4 | u32::from(crate::hex::digit_value(*byte)?);
    }
    Some(value)
}

/// An escape's character from just after the backslash, and how many bytes that took. Lone surrogates
/// aren't characters, so they're `None`.
fn escape(rest: &[u8]) -> Option<(char, usize)> {
    Some(match *rest.first()? {
        b'"' => ('"', 1),
        b'\\' => ('\\', 1),
        b'/' => ('/', 1),
        b'b' => ('\u{8}', 1),
        b'f' => ('\u{c}', 1),
        b'n' => ('\n', 1),
        b'r' => ('\r', 1),
        b't' => ('\t', 1),
        b'u' => {
            let first = four_hex(&rest[1..])?;
            match first {
                0xd800..=0xdbff => {
                    if rest.get(5..7)? != b"\\u" {
                        return None;
                    }
                    let second = four_hex(&rest[7..])?;
                    if !(0xdc00..=0xdfff).contains(&second) {
                        return None;
                    }
                    (
                        char::from_u32(0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00))?,
                        11,
                    )
                }
                _ => (char::from_u32(first)?, 5),
            }
        }
        _ => return None,
    })
}

impl<'a> JsonStr<'a> {
    /// As it stands in the text.
    pub const fn raw(&self) -> &'a str {
        self.0
    }

    /// Each character it stands for.
    pub fn chars(&self) -> impl Iterator<Item = char> + 'a {
        let mut rest = self.0;
        core::iter::from_fn(move || {
            let mut chars = rest.chars();
            let first = chars.next()?;
            if first != '\\' {
                rest = chars.as_str();
                return Some(first);
            }
            // The reader has seen that this is a good escape.
            let (character, taken) = escape(&rest.as_bytes()[1..])?;
            rest = &rest[1 + taken..];
            Some(character)
        })
    }

    /// Whether it stands for this text, escaped or not.
    pub fn eq_str(&self, text: &str) -> bool {
        self.chars().eq(text.chars())
    }

    /// Resolves its escapes into a buffer.
    pub fn unescape<'b>(&self, out: &'b mut [u8]) -> Result<&'b str, JsonError> {
        let mut written = 0;
        for character in self.chars() {
            let length = character.len_utf8();
            let slot = out.get_mut(written..written + length).ok_or(JsonError::TooSmall)?;
            character.encode_utf8(slot);
            written += length;
        }
        core::str::from_utf8(&out[..written]).map_err(|_| JsonError::NotRepresentable)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Expect {
    /// A value, at the very start.
    Value,
    /// A value, or the end of the array, right after `[`.
    FirstElement,
    /// A key, or the end of the object, right after `{`.
    FirstKey,
    /// `,` then a key, or the end of the object.
    NextKey,
    /// `,` then a value, or the end of the array.
    NextElement,
    /// `:` then a member's value.
    Colon,
    /// Only white space.
    End,
}

/// Goes through a text, an `Event` at a time, with up to 64 levels. See the module's description.
#[derive(Clone, Debug)]
pub struct Reader<'a> {
    text: &'a str,
    at: usize,
    /// A bit per level: set for an object.
    stack: u64,
    depth: u8,
    limit: u8,
    expect: Expect,
}

impl<'a> Reader<'a> {
    pub const fn new(text: &'a str) -> Self {
        Self::with_depth(text, 32)
    }

    /// With a limit on the nesting. Up to 64 can be kept.
    pub const fn with_depth(text: &'a str, limit: u8) -> Self {
        assert!(limit <= 64, "only 64 levels can be kept");
        Self {
            text,
            at: 0,
            stack: 0,
            depth: 0,
            limit,
            expect: Expect::Value,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn syntax<T>(&self) -> Result<T, JsonError> {
        Err(JsonError::Syntax(self.at))
    }

    fn push(&mut self, object: bool) -> Result<(), JsonError> {
        if self.depth >= self.limit {
            return Err(JsonError::TooDeep);
        }
        let bit = 1u64 << self.depth;
        self.stack = if object { self.stack | bit } else { self.stack & !bit };
        self.depth += 1;
        Ok(())
    }

    fn after_value(&mut self) {
        self.expect = match self.depth {
            0 => Expect::End,
            depth if self.stack >> (depth - 1) & 1 != 0 => Expect::NextKey,
            _ => Expect::NextElement,
        };
    }

    fn pop(&mut self) {
        self.depth -= 1;
        self.after_value();
    }

    fn read_string(&mut self) -> Result<JsonStr<'a>, JsonError> {
        self.at += 1;
        let start = self.at;
        loop {
            match self.peek() {
                None => return self.syntax(),
                Some(b'"') => {
                    let text = &self.text[start..self.at];
                    self.at += 1;
                    return Ok(JsonStr(text));
                }
                Some(b'\\') => match escape(&self.text.as_bytes()[self.at + 1..]) {
                    Some((_, taken)) => self.at += 1 + taken,
                    None => return self.syntax(),
                },
                Some(0..=0x1f) => return self.syntax(),
                Some(_) => self.at += 1,
            }
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.at;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
        self.at - start
    }

    fn read_number(&mut self) -> Result<JsonNumber<'a>, JsonError> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek() {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return self.syntax(),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if self.digits() == 0 {
                return self.syntax();
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if self.digits() == 0 {
                return self.syntax();
            }
        }
        Ok(JsonNumber(&self.text[start..self.at]))
    }

    fn word(&mut self, word: &str) -> Result<(), JsonError> {
        if self.text[self.at..].starts_with(word) {
            self.at += word.len();
            Ok(())
        } else {
            self.syntax()
        }
    }

    fn read_value(&mut self) -> Result<Event<'a>, JsonError> {
        match self.peek() {
            Some(b'{') => {
                self.push(true)?;
                self.at += 1;
                self.expect = Expect::FirstKey;
                Ok(Event::ObjectStart)
            }
            Some(b'[') => {
                self.push(false)?;
                self.at += 1;
                self.expect = Expect::FirstElement;
                Ok(Event::ArrayStart)
            }
            Some(b'"') => {
                let text = self.read_string()?;
                self.after_value();
                Ok(Event::Str(text))
            }
            Some(b't') => {
                self.word("true")?;
                self.after_value();
                Ok(Event::Bool(true))
            }
            Some(b'f') => {
                self.word("false")?;
                self.after_value();
                Ok(Event::Bool(false))
            }
            Some(b'n') => {
                self.word("null")?;
                self.after_value();
                Ok(Event::Null)
            }
            Some(b'-' | b'0'..=b'9') => {
                let number = self.read_number()?;
                self.after_value();
                Ok(Event::Number(number))
            }
            _ => self.syntax(),
        }
    }

    fn read_key(&mut self) -> Result<Event<'a>, JsonError> {
        if self.peek() != Some(b'"') {
            return self.syntax();
        }
        let key = self.read_string()?;
        self.expect = Expect::Colon;
        Ok(Event::Key(key))
    }

    /// The next piece, or `None` at the proper end of the text.
    pub fn next_event(&mut self) -> Result<Option<Event<'a>>, JsonError> {
        self.skip_space();
        let event = match self.expect {
            Expect::Value => self.read_value()?,
            Expect::FirstElement => {
                if self.peek() == Some(b']') {
                    self.at += 1;
                    self.pop();
                    Event::ArrayEnd
                } else {
                    self.read_value()?
                }
            }
            Expect::FirstKey => {
                if self.peek() == Some(b'}') {
                    self.at += 1;
                    self.pop();
                    Event::ObjectEnd
                } else {
                    self.read_key()?
                }
            }
            Expect::NextKey => match self.peek() {
                Some(b'}') => {
                    self.at += 1;
                    self.pop();
                    Event::ObjectEnd
                }
                Some(b',') => {
                    self.at += 1;
                    self.skip_space();
                    self.read_key()?
                }
                _ => return self.syntax(),
            },
            Expect::NextElement => match self.peek() {
                Some(b']') => {
                    self.at += 1;
                    self.pop();
                    Event::ArrayEnd
                }
                Some(b',') => {
                    self.at += 1;
                    self.skip_space();
                    self.read_value()?
                }
                _ => return self.syntax(),
            },
            Expect::Colon => {
                if self.peek() != Some(b':') {
                    return self.syntax();
                }
                self.at += 1;
                self.skip_space();
                self.expect = Expect::Value;
                self.read_value()?
            }
            Expect::End => {
                return if self.peek().is_none() { Ok(None) } else { self.syntax() };
            }
        };
        Ok(Some(event))
    }

    /// Goes past a value, with all that's in it, having just had its `ObjectStart` or `ArrayStart`, or any
    /// other event, which is all there was. For members that a caller doesn't know.
    pub fn skip(&mut self, event: Event<'a>) -> Result<(), JsonError> {
        if !matches!(event, Event::ObjectStart | Event::ArrayStart) {
            return Ok(());
        }
        let floor = self.depth - 1;
        while self.depth > floor {
            if self.next_event()?.is_none() {
                return self.syntax();
            }
        }
        Ok(())
    }

    /// Checks a whole text. It's what `Reader` does anyway, with nothing kept.
    pub fn validate(text: &'a str) -> Result<(), JsonError> {
        let mut reader = Self::new(text);
        while reader.next_event()?.is_some() {}
        Ok(())
    }
}

/// Writes JSON into a buffer, with up to 64 levels. Anything that wouldn't be JSON is refused, including
/// stopping early: `finish` is how you get the text.
#[derive(Debug)]
pub struct Writer<'a> {
    out: &'a mut [u8],
    written: usize,
    stack: u64,
    depth: u8,
    expect: Expect,
}

struct Sink<'a, 'b>(&'a mut Writer<'b>);

impl core::fmt::Write for Sink<'_, '_> {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        self.0.raw(text.as_bytes()).map_err(|_| core::fmt::Error)
    }
}

impl<'a> Writer<'a> {
    pub const fn new(out: &'a mut [u8]) -> Self {
        Self {
            out,
            written: 0,
            stack: 0,
            depth: 0,
            expect: Expect::Value,
        }
    }

    fn raw(&mut self, bytes: &[u8]) -> Result<(), JsonError> {
        let end = self.written + bytes.len();
        self.out
            .get_mut(self.written..end)
            .ok_or(JsonError::TooSmall)?
            .copy_from_slice(bytes);
        self.written = end;
        Ok(())
    }

    /// The comma that a value needs before it, if it's allowed here at all.
    fn before_value(&mut self) -> Result<(), JsonError> {
        match self.expect {
            Expect::Value | Expect::FirstElement | Expect::Colon => Ok(()),
            Expect::NextElement => self.raw(b","),
            _ => Err(JsonError::Misuse),
        }
    }

    fn after_value(&mut self) {
        self.expect = match self.depth {
            0 => Expect::End,
            depth if self.stack >> (depth - 1) & 1 != 0 => Expect::NextKey,
            _ => Expect::NextElement,
        };
    }

    fn quoted(&mut self, text: &str) -> Result<(), JsonError> {
        self.raw(b"\"")?;
        let mut from = 0;
        for (at, byte) in text.bytes().enumerate() {
            let replacement: Option<&[u8]> = match byte {
                b'"' => Some(b"\\\""),
                b'\\' => Some(b"\\\\"),
                b'\n' => Some(b"\\n"),
                b'\r' => Some(b"\\r"),
                b'\t' => Some(b"\\t"),
                0x08 => Some(b"\\b"),
                0x0c => Some(b"\\f"),
                _ => None,
            };
            if replacement.is_some() || byte < 0x20 {
                self.raw(&text.as_bytes()[from..at])?;
                from = at + 1;
                match replacement {
                    Some(bytes) => self.raw(bytes)?,
                    None => {
                        let hex = [crate::hex::digit(byte >> 4), crate::hex::digit(byte)];
                        self.raw(b"\\u00")?;
                        self.raw(&hex)?;
                    }
                }
            }
        }
        self.raw(&text.as_bytes()[from..])?;
        self.raw(b"\"")
    }

    fn open(&mut self, object: bool) -> Result<(), JsonError> {
        if self.depth >= 64 {
            return Err(JsonError::TooDeep);
        }
        self.before_value()?;
        self.raw(if object { b"{" } else { b"[" })?;
        let bit = 1u64 << self.depth;
        self.stack = if object { self.stack | bit } else { self.stack & !bit };
        self.depth += 1;
        self.expect = if object { Expect::FirstKey } else { Expect::FirstElement };
        Ok(())
    }

    fn close(&mut self, object: bool) -> Result<(), JsonError> {
        let allowed = if object {
            matches!(self.expect, Expect::FirstKey | Expect::NextKey)
        } else {
            matches!(self.expect, Expect::FirstElement | Expect::NextElement)
        };
        if !allowed {
            return Err(JsonError::Misuse);
        }
        self.raw(if object { b"}" } else { b"]" })?;
        self.depth -= 1;
        self.after_value();
        Ok(())
    }

    pub fn begin_object(&mut self) -> Result<(), JsonError> {
        self.open(true)
    }

    pub fn end_object(&mut self) -> Result<(), JsonError> {
        self.close(true)
    }

    pub fn begin_array(&mut self) -> Result<(), JsonError> {
        self.open(false)
    }

    pub fn end_array(&mut self) -> Result<(), JsonError> {
        self.close(false)
    }

    /// A member's name, whose value comes next.
    pub fn key(&mut self, name: &str) -> Result<(), JsonError> {
        match self.expect {
            Expect::FirstKey => {}
            Expect::NextKey => self.raw(b",")?,
            _ => return Err(JsonError::Misuse),
        }
        self.quoted(name)?;
        self.raw(b":")?;
        self.expect = Expect::Colon;
        Ok(())
    }

    pub fn string(&mut self, text: &str) -> Result<(), JsonError> {
        self.before_value()?;
        self.quoted(text)?;
        self.after_value();
        Ok(())
    }

    pub fn boolean(&mut self, value: bool) -> Result<(), JsonError> {
        self.before_value()?;
        self.raw(if value { b"true" } else { b"false" })?;
        self.after_value();
        Ok(())
    }

    pub fn null(&mut self) -> Result<(), JsonError> {
        self.before_value()?;
        self.raw(b"null")?;
        self.after_value();
        Ok(())
    }

    pub fn int(&mut self, value: i64) -> Result<(), JsonError> {
        self.before_value()?;
        write!(Sink(self), "{value}").map_err(|_| JsonError::TooSmall)?;
        self.after_value();
        Ok(())
    }

    pub fn uint(&mut self, value: u64) -> Result<(), JsonError> {
        self.before_value()?;
        write!(Sink(self), "{value}").map_err(|_| JsonError::TooSmall)?;
        self.after_value();
        Ok(())
    }

    /// A number with a fraction. Infinities and not-a-number have no JSON.
    pub fn float(&mut self, value: f64) -> Result<(), JsonError> {
        if !value.is_finite() {
            return Err(JsonError::NotRepresentable);
        }
        self.before_value()?;
        write!(Sink(self), "{value}").map_err(|_| JsonError::TooSmall)?;
        self.after_value();
        Ok(())
    }

    /// The text, if everything that was opened is closed.
    pub fn finish(self) -> Result<&'a str, JsonError> {
        if self.expect != Expect::End {
            return Err(JsonError::Misuse);
        }
        core::str::from_utf8(&self.out[..self.written]).map_err(|_| JsonError::Misuse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::string::String;
    use std::{vec, vec::Vec};

    fn events(text: &str) -> Result<Vec<Event<'_>>, JsonError> {
        let mut reader = Reader::new(text);
        let mut all = Vec::new();
        while let Some(event) = reader.next_event()? {
            all.push(event);
        }
        Ok(all)
    }

    // The cases are in the manner of Seriot's JSONTestSuite, which every parser gets something wrong in.
    #[test]
    fn what_rfc_8259_says_is_json() {
        for good in [
            "null",
            "true",
            " false ",
            "0",
            "-0",
            "-0.0e-0",
            "1E400",
            "1.5e+3",
            "\"\"",
            "\"\\u0000\"",
            "\"\\uD83D\\uDE00\"",
            "\"\\\"\\\\\\/\\b\\f\\n\\r\\t\"",
            "\"é\u{1F600}\"",
            "\"\u{7f}\"",
            "[]",
            "{}",
            " [ 1 , 2 ] ",
            "{ \"a\" : 1 , \"b\" : [ {} ] }",
            "{\"a\":1,\"a\":2}",
            "[[[[[[]]]]]]",
            "\t\r\n[\t\r\n]\t\r\n",
        ] {
            assert_eq!(Reader::validate(good), Ok(()), "{good}");
        }
    }

    #[test]
    fn what_it_says_isnt() {
        for bad in [
            "",
            " ",
            "nul",
            "nulll",
            "True",
            "01",
            "-",
            "+1",
            ".5",
            "1.",
            "1e",
            "1e+",
            "0x10",
            "-01",
            "NaN",
            "Infinity",
            "\"",
            "\"a",
            "\"\\\"",
            "\"\\x\"",
            "\"\\u12\"",
            "\"\\u123g\"",
            "\"\\uD83D\"",
            "\"\\uDE00\"",
            "\"\\uD83D\\u0041\"",
            "\"\\uD83Dx\"",
            "\"\n\"",
            "\"\t\"",
            "\"\u{1}\"",
            "'a'",
            "[",
            "]",
            "[1",
            "[1,",
            "[1,]",
            "[,1]",
            "[1 2]",
            "[1]]",
            "[]x",
            "{",
            "}",
            "{\"a\"",
            "{\"a\":",
            "{\"a\":1",
            "{\"a\":1,",
            "{\"a\":1,}",
            "{a:1}",
            "{1:1}",
            "{\"a\" 1}",
            "{\"a\":1 \"b\":2}",
            "{,\"a\":1}",
            "[}",
            "{]",
            "{\"a\":1]",
            "[1}",
            "1 2",
            "\"a\" \"b\"",
            "\u{a0}1",
            "\u{feff}1",
        ] {
            assert!(matches!(Reader::validate(bad), Err(JsonError::Syntax(_))), "{bad:?}");
        }
    }

    #[test]
    fn the_pieces_of_a_document() {
        let found = events(r#"{"n":-12,"s":"a\nb","l":[true,null,{}]}"#).unwrap();
        assert_eq!(found.len(), 13);
        assert_eq!(found[0], Event::ObjectStart);
        let Event::Key(key) = found[1] else { panic!() };
        assert!(key.eq_str("n"));
        let Event::Number(number) = found[2] else { panic!() };
        assert_eq!(number.as_i64(), Ok(-12));
        let Event::Str(text) = found[4] else { panic!() };
        assert!(text.eq_str("a\nb"));
        assert!(!text.eq_str("a\nbc"));
        assert_eq!(text.raw(), "a\\nb");
        assert_eq!(found[6], Event::ArrayStart);
        assert_eq!(found[7], Event::Bool(true));
        assert_eq!(found[8], Event::Null);
        assert_eq!(found[12], Event::ObjectEnd);
    }

    #[test]
    fn escapes_resolve() {
        let found = events(r#""\u00e9\uD83D\uDE00\/\u0041x""#).unwrap();
        let Event::Str(text) = found[0] else { panic!() };
        let mut out = [0; 16];
        assert_eq!(text.unescape(&mut out), Ok("é😀/Ax"));
        assert!(text.eq_str("é😀/Ax"));
        assert_eq!(text.unescape(&mut [0; 7]), Err(JsonError::TooSmall));
    }

    #[test]
    fn numbers_in_and_out_of_range() {
        let number = |text| {
            let found = events(text).unwrap();
            let Event::Number(number) = found[0] else { panic!() };
            number
        };
        assert_eq!(number("9223372036854775807").as_i64(), Ok(i64::MAX));
        assert_eq!(number("9223372036854775808").as_i64(), Err(JsonError::NotRepresentable));
        assert_eq!(number("18446744073709551615").as_u64(), Ok(u64::MAX));
        assert_eq!(number("-1").as_u64(), Err(JsonError::NotRepresentable));
        assert_eq!(number("1.5").as_i64(), Err(JsonError::NotRepresentable));
        assert_eq!(number("1.5e1").as_f64(), Ok(15.0));
    }

    #[test]
    fn depth_is_limited_and_says_so() {
        let mut text = String::new();
        for _ in 0..3 {
            text.push('[');
        }
        for _ in 0..3 {
            text.push(']');
        }
        let mut reader = Reader::with_depth(&text, 2);
        assert_eq!(reader.next_event(), Ok(Some(Event::ArrayStart)));
        assert_eq!(reader.next_event(), Ok(Some(Event::ArrayStart)));
        assert_eq!(reader.next_event(), Err(JsonError::TooDeep));
        let mut reader = Reader::with_depth(&text, 3);
        while reader.next_event().unwrap().is_some() {}
        // All 64 levels work, as the stack's bits are all used, and mixed so it's seen that they're kept.
        let mut text = String::new();
        for level in 0..64 {
            text.push_str(if level % 3 == 0 { "{\"k\":" } else { "[" });
        }
        text.push('1');
        for level in (0..64).rev() {
            text.push(if level % 3 == 0 { '}' } else { ']' });
        }
        let mut reader = Reader::with_depth(&text, 64);
        while reader.next_event().unwrap().is_some() {}
    }

    #[test]
    fn a_value_can_be_skipped_without_looking() {
        let mut reader = Reader::new(r#"{"skip":{"a":[1,{"b":[]}]},"then":[2],"keep":3}"#);
        assert_eq!(reader.next_event(), Ok(Some(Event::ObjectStart)));
        let mut kept = None;
        while let Some(Event::Key(key)) = reader.next_event().unwrap() {
            let value = reader.next_event().unwrap().unwrap();
            if key.eq_str("keep") {
                kept = Some(value);
            }
            reader.skip(value).unwrap();
        }
        let Some(Event::Number(number)) = kept else { panic!() };
        assert_eq!(number.as_i64(), Ok(3));
        // And the end of the text is the end, which an unterminated one isn't.
        let mut reader = Reader::new("[[1,");
        reader.next_event().unwrap();
        let inner = reader.next_event().unwrap().unwrap();
        assert!(reader.skip(inner).is_err());
    }

    #[test]
    fn the_writer_makes_a_document() {
        let mut out = [0; 128];
        let mut writer = Writer::new(&mut out);
        writer.begin_object().unwrap();
        writer.key("a").unwrap();
        writer.int(-3).unwrap();
        writer.key("b\"").unwrap();
        writer.begin_array().unwrap();
        writer.string("x\n\u{1}é").unwrap();
        writer.boolean(false).unwrap();
        writer.null().unwrap();
        writer.uint(u64::MAX).unwrap();
        writer.float(1.5).unwrap();
        writer.begin_array().unwrap();
        writer.end_array().unwrap();
        writer.begin_object().unwrap();
        writer.end_object().unwrap();
        writer.end_array().unwrap();
        writer.end_object().unwrap();
        assert_eq!(
            writer.finish(),
            Ok("{\"a\":-3,\"b\\\"\":[\"x\\n\\u0001é\",false,null,18446744073709551615,1.5,[],{}]}")
        );
    }

    #[test]
    fn the_writer_wont_make_anything_else() {
        let mut out = [0; 64];
        {
            let mut w = Writer::new(&mut out);
            w.begin_object().unwrap();
            assert_eq!(w.int(1), Err(JsonError::Misuse)); // a value with no key
            assert_eq!(w.end_array(), Err(JsonError::Misuse));
            w.key("a").unwrap();
            assert_eq!(w.key("b"), Err(JsonError::Misuse)); // a key after a key
            assert_eq!(w.end_object(), Err(JsonError::Misuse)); // a key with no value
            w.int(1).unwrap();
            w.end_object().unwrap();
            assert_eq!(w.int(1), Err(JsonError::Misuse)); // a second value
            assert_eq!(w.begin_array(), Err(JsonError::Misuse));
            assert_eq!(w.key("a"), Err(JsonError::Misuse));
        }
        {
            let mut w = Writer::new(&mut out);
            assert_eq!(w.end_object(), Err(JsonError::Misuse));
            w.begin_array().unwrap();
            assert_eq!(w.key("a"), Err(JsonError::Misuse));
            assert_eq!(w.float(f64::NAN), Err(JsonError::NotRepresentable));
            assert_eq!(w.float(f64::INFINITY), Err(JsonError::NotRepresentable));
            assert_eq!(w.finish(), Err(JsonError::Misuse)); // still open
        }
        assert_eq!(Writer::new(&mut out).finish(), Err(JsonError::Misuse)); // nothing there
        let mut w = Writer::new(&mut out);
        for _ in 0..64 {
            w.begin_array().unwrap();
        }
        assert_eq!(w.begin_array(), Err(JsonError::TooDeep));
    }

    #[test]
    fn a_full_buffer_is_said_to_be_at_every_length() {
        fn document(out: &mut [u8]) -> Result<usize, JsonError> {
            let mut w = Writer::new(out);
            w.begin_array()?;
            w.string("a\"\n")?;
            w.int(1234)?;
            w.float(0.25)?;
            w.boolean(true)?;
            w.end_array()?;
            Ok(w.finish()?.len())
        }
        let full = document(&mut [0; 64]).unwrap();
        for length in 0..full {
            assert_eq!(document(&mut vec![0; length]), Err(JsonError::TooSmall), "{length}");
        }
    }

    #[derive(Debug, PartialEq)]
    enum Value {
        Null,
        Bool(bool),
        Int(i64),
        Text(String),
        Array(Vec<Value>),
        Object(Vec<(String, Value)>),
    }

    fn text(rng: &mut Rng) -> String {
        let alphabet = ['a', '"', '\\', '\n', '\u{1}', '\u{7f}', 'é', '😀', '/', '\t', ' '];
        (0..rng.below(6))
            .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize])
            .collect()
    }

    fn value(rng: &mut Rng, depth: usize) -> Value {
        match rng.below(if depth > 5 { 4 } else { 6 }) {
            0 => Value::Null,
            1 => Value::Bool(rng.below(2) == 0),
            2 => Value::Int(rng.next() as i64),
            3 => Value::Text(text(rng)),
            4 => Value::Array((0..rng.below(4)).map(|_| value(rng, depth + 1)).collect()),
            _ => Value::Object((0..rng.below(4)).map(|_| (text(rng), value(rng, depth + 1))).collect()),
        }
    }

    fn write(w: &mut Writer, value: &Value) {
        match value {
            Value::Null => w.null().unwrap(),
            Value::Bool(b) => w.boolean(*b).unwrap(),
            Value::Int(i) => w.int(*i).unwrap(),
            Value::Text(t) => w.string(t).unwrap(),
            Value::Array(items) => {
                w.begin_array().unwrap();
                items.iter().for_each(|item| write(w, item));
                w.end_array().unwrap();
            }
            Value::Object(members) => {
                w.begin_object().unwrap();
                for (key, item) in members {
                    w.key(key).unwrap();
                    write(w, item);
                }
                w.end_object().unwrap();
            }
        }
    }

    fn resolve(s: JsonStr) -> String {
        s.chars().collect()
    }

    fn read(r: &mut Reader, event: Event) -> Value {
        match event {
            Event::Null => Value::Null,
            Event::Bool(b) => Value::Bool(b),
            Event::Number(n) => Value::Int(n.as_i64().unwrap()),
            Event::Str(s) => Value::Text(resolve(s)),
            Event::ArrayStart => {
                let mut items = Vec::new();
                loop {
                    match r.next_event().unwrap().unwrap() {
                        Event::ArrayEnd => return Value::Array(items),
                        event => items.push(read(r, event)),
                    }
                }
            }
            Event::ObjectStart => {
                let mut members = Vec::new();
                loop {
                    match r.next_event().unwrap().unwrap() {
                        Event::ObjectEnd => return Value::Object(members),
                        Event::Key(key) => {
                            let event = r.next_event().unwrap().unwrap();
                            members.push((resolve(key), read(r, event)));
                        }
                        _ => panic!("not a key"),
                    }
                }
            }
            _ => panic!("not a value"),
        }
    }

    #[test]
    fn any_document_there_and_back() {
        let mut rng = Rng::new(6);
        for _ in 0..3000 {
            let original = value(&mut rng, 0);
            let mut out = vec![0; 8192];
            let mut writer = Writer::new(&mut out);
            write(&mut writer, &original);
            let text = writer.finish().unwrap();
            let mut reader = Reader::new(text);
            let first = reader.next_event().unwrap().unwrap();
            assert_eq!(read(&mut reader, first), original, "{text}");
            assert_eq!(reader.next_event(), Ok(None));
        }
    }

    #[test]
    fn damaged_documents_dont_panic_and_stay_where_they_should() {
        let mut rng = Rng::new(7);
        for _ in 0..3000 {
            let original = value(&mut rng, 0);
            let mut out = vec![0; 8192];
            let mut writer = Writer::new(&mut out);
            write(&mut writer, &original);
            let mut damaged = String::from(writer.finish().unwrap());
            for _ in 0..1 + rng.below(4) {
                if damaged.is_empty() {
                    break;
                }
                let at = (0..damaged.len())
                    .filter(|at| damaged.is_char_boundary(*at))
                    .nth(rng.below(8) as usize);
                let Some(at) = at else { break };
                match rng.below(3) {
                    0 => {
                        damaged.remove(at);
                    }
                    1 => damaged.insert(
                        at,
                        ['{', '}', '[', ']', ',', ':', '"', '\\', '-', '0'][rng.below(10) as usize],
                    ),
                    _ => damaged.truncate(at),
                }
            }
            let mut reader = Reader::new(&damaged);
            while let Ok(Some(_)) = reader.next_event() {
                assert!(reader.at <= damaged.len());
            }
        }
    }
}
