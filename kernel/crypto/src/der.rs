//! Reading DER (X.690), as far as certificates need: tag, length and value, with nothing copied.
//!
//! What it reads is assumed hostile. Tags are one byte, as X.509's all are, so the long form is refused;
//! lengths are definite and minimal, at most 65535; and a value never runs past what holds it. Anything
//! else is `Malformed`.

/// It isn't DER, or not DER of the shape expected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Malformed;

pub const BOOLEAN: u8 = 0x01;
pub const INTEGER: u8 = 0x02;
pub const BIT_STRING: u8 = 0x03;
pub const OCTET_STRING: u8 = 0x04;
pub const NULL: u8 = 0x05;
pub const OID: u8 = 0x06;
pub const UTC_TIME: u8 = 0x17;
pub const GENERALIZED_TIME: u8 = 0x18;
pub const SEQUENCE: u8 = 0x30;
pub const SET: u8 = 0x31;

/// `[n]`, constructed, as `EXPLICIT` tagging has it.
pub const fn context_constructed(n: u8) -> u8 {
    0xa0 | n
}

/// `[n]`, primitive, as `IMPLICIT` tagging of a primitive type has it.
pub const fn context_primitive(n: u8) -> u8 {
    0x80 | n
}

/// One element: its tag, its contents, and the whole of it, header and all.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Element<'a> {
    pub tag: u8,
    pub value: &'a [u8],
    pub whole: &'a [u8],
}

impl<'a> Element<'a> {
    /// The contents, read as elements in turn.
    pub fn reader(&self) -> Reader<'a> {
        Reader::new(self.value)
    }
}

/// Elements one after another.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn peek_tag(&self) -> Option<u8> {
        self.data.first().copied()
    }

    pub fn read(&mut self) -> Result<Element<'a>, Malformed> {
        let [tag, first, rest @ ..] = self.data else {
            return Err(Malformed);
        };
        if tag & 0x1f == 0x1f {
            return Err(Malformed);
        }
        let (length, header) = match *first {
            short @ 0..=0x7f => (usize::from(short), 2),
            0x81 => match rest {
                [length @ 0x80..=0xff, ..] => (usize::from(*length), 3),
                _ => return Err(Malformed),
            },
            0x82 => match rest {
                [high @ 1..=0xff, low, ..] => (usize::from(*high) << 8 | usize::from(*low), 4),
                _ => return Err(Malformed),
            },
            _ => return Err(Malformed),
        };
        let end = header + length;
        if end > self.data.len() {
            return Err(Malformed);
        }
        let (whole, after) = self.data.split_at(end);
        self.data = after;
        Ok(Element {
            tag: *tag,
            value: &whole[header..],
            whole,
        })
    }

    /// The next element, which has to have this tag.
    pub fn expect(&mut self, tag: u8) -> Result<Element<'a>, Malformed> {
        let element = self.read()?;
        if element.tag == tag {
            Ok(element)
        } else {
            Err(Malformed)
        }
    }

    /// The next element if it has this tag, and otherwise nothing, with nothing read.
    pub fn optional(&mut self, tag: u8) -> Result<Option<Element<'a>>, Malformed> {
        if self.peek_tag() == Some(tag) {
            self.expect(tag).map(Some)
        } else {
            Ok(None)
        }
    }

    /// That there's nothing left.
    pub fn finish(&self) -> Result<(), Malformed> {
        if self.is_empty() { Ok(()) } else { Err(Malformed) }
    }
}

/// The one element `data` is, with nothing after it.
pub fn single(data: &[u8], tag: u8) -> Result<Element<'_>, Malformed> {
    let mut reader = Reader::new(data);
    let element = reader.expect(tag)?;
    reader.finish()?;
    Ok(element)
}

/// A BOOLEAN, which DER writes as 0x00 or 0xff and nothing else.
pub fn boolean(element: &Element<'_>) -> Result<bool, Malformed> {
    match (element.tag, element.value) {
        (BOOLEAN, [0x00]) => Ok(false),
        (BOOLEAN, [0xff]) => Ok(true),
        _ => Err(Malformed),
    }
}

/// A small non-negative INTEGER, minimally encoded.
pub fn small_unsigned(element: &Element<'_>) -> Result<u32, Malformed> {
    let value = match element.value {
        [] => return Err(Malformed),
        [0, next, ..] if next & 0x80 == 0 => return Err(Malformed),
        [first, ..] if first & 0x80 != 0 => return Err(Malformed),
        [0, rest @ ..] => rest,
        all => all,
    };
    if element.tag != INTEGER || value.len() > 4 {
        return Err(Malformed);
    }
    Ok(value.iter().fold(0, |sum, byte| sum << 8 | u32::from(*byte)))
}

/// A BIT STRING's bits, which have to be a whole number of bytes, as keys and signatures are.
pub fn whole_bytes<'a>(element: &Element<'a>) -> Result<&'a [u8], Malformed> {
    match (element.tag, element.value) {
        (BIT_STRING, [0, bits @ ..]) => Ok(bits),
        _ => Err(Malformed),
    }
}

/// A BIT STRING of flags, as `KeyUsage` is, with bit 0 the first: DER drops trailing zero bits.
pub fn flags(element: &Element<'_>) -> Result<u32, Malformed> {
    let [unused, bits @ ..] = element.value else {
        return Err(Malformed);
    };
    if element.tag != BIT_STRING || *unused > 7 || bits.len() > 4 || (bits.is_empty() && *unused != 0) {
        return Err(Malformed);
    }
    if let Some(last) = bits.last()
        && last & ((1 << unused) - 1) != 0
    {
        return Err(Malformed);
    }
    let mut out = 0;
    for (index, byte) in bits.iter().enumerate() {
        for bit in 0..8 {
            if byte & (0x80 >> bit) != 0 {
                out |= 1 << (index * 8 + bit);
            }
        }
    }
    Ok(out)
}

/// A UTCTime or GeneralizedTime, as RFC 5280 §4.1.2.5 restricts them: in UTC, to the second, ending in
/// `Z`. Returns seconds since 1970.
pub fn time(element: &Element<'_>) -> Result<i64, Malformed> {
    let digits = |text: &[u8]| -> Result<i64, Malformed> {
        text.iter().try_fold(0, |sum, byte| match byte {
            b'0'..=b'9' => Ok(sum * 10 + i64::from(byte - b'0')),
            _ => Err(Malformed),
        })
    };
    let (year, rest) = match (element.tag, element.value) {
        (UTC_TIME, [y @ .., b'Z']) if y.len() == 12 => {
            let year = digits(&y[..2])?;
            (if year < 50 { 2000 + year } else { 1900 + year }, &y[2..])
        }
        (GENERALIZED_TIME, [y @ .., b'Z']) if y.len() == 14 => (digits(&y[..4])?, &y[4..]),
        _ => return Err(Malformed),
    };
    let [month, day, hour, minute, second] = [0, 2, 4, 6, 8].map(|at| digits(&rest[at..at + 2]));
    let (month, day, hour, minute, second) = (month?, day?, hour?, minute?, second?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month[month as usize - 1] {
        return Err(Malformed);
    }
    if hour > 23 || minute > 59 || second > 59 {
        return Err(Malformed);
    }
    Ok(days_from_civil(year, month, day) * 86400 + hour * 3600 + minute * 60 + second)
}

/// Days from 1970-01-01 to a date of the proleptic Gregorian calendar, by Howard Hinnant's algorithm.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_are_minimal_and_inside() {
        assert_eq!(Reader::new(&[0x04, 0x02, 1, 2]).read().unwrap().value, &[1, 2]);
        // Long form where short would do, and a length with a leading zero.
        assert_eq!(Reader::new(&[0x04, 0x81, 0x02, 1, 2]).read(), Err(Malformed));
        let mut long = [0u8; 300];
        long[..4].copy_from_slice(&[0x04, 0x82, 0x00, 0x80]);
        assert_eq!(Reader::new(&long).read(), Err(Malformed));
        long[..4].copy_from_slice(&[0x04, 0x82, 0x01, 0x00]);
        assert_eq!(Reader::new(&long[..260]).read().unwrap().value.len(), 256);
        assert_eq!(Reader::new(&long[..259]).read(), Err(Malformed));
        // Indefinite, too long to bother with, and the high tag form.
        assert_eq!(Reader::new(&[0x30, 0x80, 0, 0]).read(), Err(Malformed));
        assert_eq!(Reader::new(&[0x04, 0x83, 0, 0, 1, 0]).read(), Err(Malformed));
        assert_eq!(Reader::new(&[0x1f, 0x01, 0x00]).read(), Err(Malformed));
        assert_eq!(Reader::new(&[0x04]).read(), Err(Malformed));
        assert_eq!(single(&[0x05, 0x00, 0x00], NULL), Err(Malformed));
    }

    #[test]
    fn booleans_and_integers_as_der_writes_them() {
        let element = |tag, value| Element { tag, value, whole: &[] };
        assert_eq!(boolean(&element(BOOLEAN, &[0xff])), Ok(true));
        assert_eq!(boolean(&element(BOOLEAN, &[0x01])), Err(Malformed));
        assert_eq!(small_unsigned(&element(INTEGER, &[0x00])), Ok(0));
        assert_eq!(small_unsigned(&element(INTEGER, &[0x00, 0x80])), Ok(128));
        assert_eq!(small_unsigned(&element(INTEGER, &[0x00, 0x7f])), Err(Malformed));
        assert_eq!(small_unsigned(&element(INTEGER, &[0x80])), Err(Malformed));
        assert_eq!(small_unsigned(&element(INTEGER, &[])), Err(Malformed));
    }

    #[test]
    fn key_usage_bits_count_from_the_top() {
        let element = |value| Element {
            tag: BIT_STRING,
            value,
            whole: &[],
        };
        // digitalSignature alone, and keyCertSign with cRLSign.
        assert_eq!(flags(&element(&[0x07, 0x80])), Ok(1));
        assert_eq!(flags(&element(&[0x01, 0x06])), Ok(1 << 5 | 1 << 6));
        assert_eq!(flags(&element(&[0x01, 0x07])), Err(Malformed));
    }

    #[test]
    fn times_are_seconds_since_1970() {
        let element = |tag, value| Element { tag, value, whole: &[] };
        assert_eq!(time(&element(UTC_TIME, b"700101000000Z")), Ok(0));
        assert_eq!(time(&element(UTC_TIME, b"491231235959Z")), Ok(2524607999));
        assert_eq!(time(&element(GENERALIZED_TIME, b"20000229120000Z")), Ok(951825600));
        assert_eq!(time(&element(GENERALIZED_TIME, b"21000229120000Z")), Err(Malformed));
        assert_eq!(time(&element(UTC_TIME, b"700101000000+0100")), Err(Malformed));
        assert_eq!(time(&element(UTC_TIME, b"701301000000Z")), Err(Malformed));
        assert_eq!(time(&element(GENERALIZED_TIME, b"21260101000000Z")), Ok(4922899200));
    }
}
