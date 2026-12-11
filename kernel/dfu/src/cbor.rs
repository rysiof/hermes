//! As much of CBOR, RFC 8949, as SMP needs: a writer of what its answers hold, and a reader of anything
//! well-formed, which skips what it doesn't want. Definite lengths are written; both are read. Tags are
//! read past, and floats read as such. Nothing is allocated: strings are borrowed from the input.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CborError {
    /// The output is full.
    Full,
    /// The input ends in the middle of something.
    Truncated,
    /// Not well-formed: a reserved additional value, a break where none can be, text that isn't UTF-8.
    Malformed,
    /// Well-formed, but not what was expected here.
    Unexpected,
    /// Nested deeper than this reads.
    TooDeep,
}

/// Writes CBOR into a buffer.
pub struct Encoder<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl<'a> Encoder<'a> {
    pub fn new(out: &'a mut [u8]) -> Self {
        Self { out, at: 0 }
    }

    pub fn len(&self) -> usize {
        self.at
    }

    pub fn is_empty(&self) -> bool {
        self.at == 0
    }

    /// Bytes left to write into.
    pub fn room(&self) -> usize {
        self.out.len() - self.at
    }

    fn raw(&mut self, bytes: &[u8]) -> Result<&mut Self, CborError> {
        let end = self.at + bytes.len();
        if end > self.out.len() {
            return Err(CborError::Full);
        }
        self.out[self.at..end].copy_from_slice(bytes);
        self.at = end;
        Ok(self)
    }

    /// A head: major type and argument, in the shortest form, as RFC 8949's preferred serialisation.
    fn head(&mut self, major: u8, value: u64) -> Result<&mut Self, CborError> {
        let major = major << 5;
        match value {
            0..=23 => self.raw(&[major | value as u8]),
            24..=0xff => self.raw(&[major | 24, value as u8]),
            0x100..=0xffff => {
                self.raw(&[major | 25])?;
                self.raw(&(value as u16).to_be_bytes())
            }
            0x1_0000..=0xffff_ffff => {
                self.raw(&[major | 26])?;
                self.raw(&(value as u32).to_be_bytes())
            }
            _ => {
                self.raw(&[major | 27])?;
                self.raw(&value.to_be_bytes())
            }
        }
    }

    pub fn unsigned(&mut self, value: u64) -> Result<&mut Self, CborError> {
        self.head(0, value)
    }

    pub fn int(&mut self, value: i64) -> Result<&mut Self, CborError> {
        if value >= 0 {
            self.head(0, value as u64)
        } else {
            self.head(1, !(value as u64))
        }
    }

    pub fn bytes(&mut self, value: &[u8]) -> Result<&mut Self, CborError> {
        self.head(2, value.len() as u64)?;
        self.raw(value)
    }

    pub fn text(&mut self, value: &str) -> Result<&mut Self, CborError> {
        self.head(3, value.len() as u64)?;
        self.raw(value.as_bytes())
    }

    pub fn array(&mut self, length: usize) -> Result<&mut Self, CborError> {
        self.head(4, length as u64)
    }

    pub fn map(&mut self, pairs: usize) -> Result<&mut Self, CborError> {
        self.head(5, pairs as u64)
    }

    pub fn bool(&mut self, value: bool) -> Result<&mut Self, CborError> {
        self.raw(&[if value { 0xf5 } else { 0xf4 }])
    }

    pub fn null(&mut self) -> Result<&mut Self, CborError> {
        self.raw(&[0xf6])
    }
}

/// One thing read: a value, or the start of an array or a map, with its length if it has one.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Item<'a> {
    Unsigned(u64),
    /// -1 - the number, as CBOR has it, so that all of them fit.
    Negative(u64),
    Bytes(&'a [u8]),
    Text(&'a str),
    Array(Option<u64>),
    Map(Option<u64>),
    Bool(bool),
    Null,
    Undefined,
    Simple(u8),
    Float(f64),
    /// The end of an array or map of no stated length.
    Break,
}

impl Item<'_> {
    /// As a number that fits in an i64, if it is one.
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Item::Unsigned(value) => i64::try_from(value).ok(),
            Item::Negative(value) => i64::try_from(value).ok().map(|value| -1 - value),
            _ => None,
        }
    }
}

const MAX_DEPTH: usize = 16;

/// Reads CBOR from a buffer, an item at a time.
pub struct Decoder<'a> {
    input: &'a [u8],
    at: usize,
}

impl<'a> Decoder<'a> {
    pub fn new(input: &'a [u8]) -> Self {
        Self { input, at: 0 }
    }

    /// Whether everything's been read.
    pub fn at_end(&self) -> bool {
        self.at == self.input.len()
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], CborError> {
        let end = self.at.checked_add(length).ok_or(CborError::Truncated)?;
        if end > self.input.len() {
            return Err(CborError::Truncated);
        }
        let bytes = &self.input[self.at..end];
        self.at = end;
        Ok(bytes)
    }

    fn argument(&mut self, additional: u8) -> Result<Option<u64>, CborError> {
        Ok(Some(match additional {
            0..=23 => u64::from(additional),
            24 => u64::from(self.take(1)?[0]),
            25 => u64::from(u16::from_be_bytes(self.take(2)?.try_into().unwrap())),
            26 => u64::from(u32::from_be_bytes(self.take(4)?.try_into().unwrap())),
            27 => u64::from_be_bytes(self.take(8)?.try_into().unwrap()),
            31 => return Ok(None),
            _ => return Err(CborError::Malformed),
        }))
    }

    /// The next item.
    pub fn item(&mut self) -> Result<Item<'a>, CborError> {
        let initial = self.take(1)?[0];
        let (major, additional) = (initial >> 5, initial & 0x1f);
        let argument = self.argument(additional)?;
        match (major, argument) {
            (0, Some(value)) => Ok(Item::Unsigned(value)),
            (1, Some(value)) => Ok(Item::Negative(value)),
            (2, Some(length)) => Ok(Item::Bytes(
                self.take(usize::try_from(length).map_err(|_| CborError::Truncated)?)?,
            )),
            (3, Some(length)) => {
                let bytes = self.take(usize::try_from(length).map_err(|_| CborError::Truncated)?)?;
                core::str::from_utf8(bytes)
                    .map(Item::Text)
                    .map_err(|_| CborError::Malformed)
            }
            // Strings in chunks aren't something SMP's peers send.
            (2 | 3, None) => Err(CborError::Unexpected),
            (4, length) => Ok(Item::Array(length)),
            (5, length) => Ok(Item::Map(length)),
            (6, Some(_)) => self.item(),
            (7, _) => match additional {
                20 => Ok(Item::Bool(false)),
                21 => Ok(Item::Bool(true)),
                22 => Ok(Item::Null),
                23 => Ok(Item::Undefined),
                0..=19 => Ok(Item::Simple(additional)),
                24 => match argument {
                    Some(value @ 32..) => Ok(Item::Simple(value as u8)),
                    _ => Err(CborError::Malformed),
                },
                25 => Ok(Item::Float(half(argument.unwrap() as u16))),
                26 => Ok(Item::Float(f64::from(f32::from_bits(argument.unwrap() as u32)))),
                27 => Ok(Item::Float(f64::from_bits(argument.unwrap()))),
                31 => Ok(Item::Break),
                _ => Err(CborError::Malformed),
            },
            _ => Err(CborError::Malformed),
        }
    }

    /// Reads past one whole item, with everything inside it.
    pub fn skip(&mut self) -> Result<(), CborError> {
        let item = self.item()?;
        self.skip_from(item, 0)
    }

    fn skip_from(&mut self, item: Item<'a>, depth: usize) -> Result<(), CborError> {
        if depth > MAX_DEPTH {
            return Err(CborError::TooDeep);
        }
        let (count, per) = match item {
            Item::Array(count) => (count, 1),
            Item::Map(count) => (count, 2),
            Item::Break => return Err(CborError::Malformed),
            _ => return Ok(()),
        };
        match count {
            Some(count) => {
                for _ in 0..count.saturating_mul(per) {
                    let inner = self.item()?;
                    self.skip_from(inner, depth + 1)?;
                }
            }
            None => loop {
                let inner = self.item()?;
                if inner == Item::Break {
                    break;
                }
                self.skip_from(inner, depth + 1)?;
                if per == 2 {
                    let value = self.item()?;
                    self.skip_from(value, depth + 1)?;
                }
            },
        }
        Ok(())
    }

    /// Goes through a map whose keys are text, handing each value's key to `each`, which reads the value
    /// or returns false to have it skipped. Other keys are skipped with their values.
    pub fn map(&mut self, mut each: impl FnMut(&str, &mut Self) -> Result<bool, CborError>) -> Result<(), CborError> {
        let count = match self.item()? {
            Item::Map(count) => count,
            _ => return Err(CborError::Unexpected),
        };
        let mut index = 0u64;
        loop {
            if count.is_some_and(|count| index == count) {
                return Ok(());
            }
            let key = self.item()?;
            match key {
                Item::Break if count.is_none() => return Ok(()),
                Item::Text(key) => {
                    if !each(key, self)? {
                        self.skip()?;
                    }
                }
                other => {
                    self.skip_from(other, 1)?;
                    self.skip()?;
                }
            }
            index += 1;
        }
    }

    pub fn read_bytes(&mut self) -> Result<&'a [u8], CborError> {
        match self.item()? {
            Item::Bytes(bytes) => Ok(bytes),
            _ => Err(CborError::Unexpected),
        }
    }

    pub fn read_text(&mut self) -> Result<&'a str, CborError> {
        match self.item()? {
            Item::Text(text) => Ok(text),
            _ => Err(CborError::Unexpected),
        }
    }

    pub fn read_unsigned(&mut self) -> Result<u64, CborError> {
        match self.item()? {
            Item::Unsigned(value) => Ok(value),
            _ => Err(CborError::Unexpected),
        }
    }

    pub fn read_bool(&mut self) -> Result<bool, CborError> {
        match self.item()? {
            Item::Bool(value) => Ok(value),
            _ => Err(CborError::Unexpected),
        }
    }
}

/// IEEE 754's binary16, for reading.
fn half(bits: u16) -> f64 {
    let exponent = (bits >> 10) & 0x1f;
    let mantissa = f64::from(bits & 0x3ff);
    let value = match exponent {
        0 => mantissa * f64::from_bits(0x3e70_0000_0000_0000), // 2^-24
        31 if mantissa == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        _ => (1024.0 + mantissa) * f64::from_bits((1023 + i64::from(exponent) - 25) as u64 * (1 << 52)),
    };
    if bits & 0x8000 != 0 { -value } else { value }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn encoded(build: impl FnOnce(&mut Encoder) -> Result<(), CborError>) -> Vec<u8> {
        let mut out = [0; 64];
        let mut encoder = Encoder::new(&mut out);
        build(&mut encoder).unwrap();
        let length = encoder.len();
        out[..length].to_vec()
    }

    /// RFC 8949's Appendix A, for what's written here.
    #[test]
    fn written_as_appendix_a_has_it() {
        let cases: [(i64, &str); 12] = [
            (0, "00"),
            (1, "01"),
            (10, "0a"),
            (23, "17"),
            (24, "1818"),
            (25, "1819"),
            (100, "1864"),
            (1000, "1903e8"),
            (1000000, "1a000f4240"),
            (1000000000000, "1b000000e8d4a51000"),
            (-1, "20"),
            (-1000, "3903e7"),
        ];
        for (value, expected) in cases {
            assert_eq!(encoded(|e| e.int(value).map(|_| ())), hex(expected), "{value}");
        }
        assert_eq!(encoded(|e| e.int(i64::MIN).map(|_| ())), hex("3b7fffffffffffffff"));
        assert_eq!(encoded(|e| e.unsigned(u64::MAX).map(|_| ())), hex("1bffffffffffffffff"));
        assert_eq!(encoded(|e| e.bytes(&[1, 2, 3, 4]).map(|_| ())), hex("4401020304"));
        assert_eq!(encoded(|e| e.text("IETF").map(|_| ())), hex("6449455446"));
        assert_eq!(encoded(|e| e.text("\u{6c34}").map(|_| ())), hex("63e6b0b4"));
        assert_eq!(
            encoded(|e| e.bool(false)?.bool(true)?.null().map(|_| ())),
            hex("f4f5f6")
        );
        assert_eq!(
            encoded(|e| e
                .map(2)?
                .text("a")?
                .int(1)?
                .text("b")?
                .array(2)?
                .int(2)?
                .int(3)
                .map(|_| ())),
            hex("a26161016162820203")
        );
        let mut tiny = [0; 2];
        assert_eq!(Encoder::new(&mut tiny).text("IETF").err(), Some(CborError::Full));
    }

    /// And Appendix A, for reading, including what's only read.
    #[test]
    fn read_as_appendix_a_has_it() {
        let mut decoder = Decoder::new(&[0x3b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(decoder.item(), Ok(Item::Negative(u64::MAX)));
        let input = hex("c074323031332d30332d32315432303a30343a30305a");
        assert_eq!(Decoder::new(&input).item(), Ok(Item::Text("2013-03-21T20:04:00Z")));
        let floats: [(&str, f64); 8] = [
            ("f90000", 0.0),
            ("f93c00", 1.0),
            ("f97bff", 65504.0),
            ("f90001", 5.960464477539063e-8),
            ("f9c400", -4.0),
            ("fa47c35000", 100000.0),
            ("fb3ff199999999999a", 1.1),
            ("f97c00", f64::INFINITY),
        ];
        for (text, value) in floats {
            assert_eq!(Decoder::new(&hex(text)).item(), Ok(Item::Float(value)), "{text}");
        }
        assert_eq!(Decoder::new(&hex("f0")).item(), Ok(Item::Simple(16)));
        assert_eq!(Decoder::new(&hex("f8ff")).item(), Ok(Item::Simple(255)));
        assert_eq!(Decoder::new(&hex("f7")).item(), Ok(Item::Undefined));
        // Indefinite lengths, nested, skipped whole.
        for text in [
            "9f018202039f0405ffff",
            "bf61610161629f0203ffff",
            "83019f0203ff820405",
            "a56161614161626142616361436164614461656145",
        ] {
            let input = hex(text);
            let mut decoder = Decoder::new(&input);
            decoder.skip().unwrap();
            assert!(decoder.at_end(), "{text}");
        }
    }

    #[test]
    fn what_is_not_well_formed_is_refused() {
        for text in ["1c", "ff", "5f", "18", "62e6", "6280ff", "f818", "a1"] {
            let input = hex(text);
            assert!(Decoder::new(&input).skip().is_err(), "{text}");
        }
        let deep = [0x81u8; 40];
        assert_eq!(Decoder::new(&deep).skip(), Err(CborError::TooDeep));
    }

    #[test]
    fn a_map_s_keys_are_found_and_the_rest_skipped() {
        let input = hex("bf63666f6f01636261728203046164a1617801616443010203ff");
        let mut decoder = Decoder::new(&input);
        let mut foo = None;
        let mut data = None;
        decoder
            .map(|key, decoder| match key {
                "foo" => {
                    foo = Some(decoder.read_unsigned()?);
                    Ok(true)
                }
                "dE" | "d" => Ok(false),
                _ => Ok(false),
            })
            .unwrap();
        assert!(decoder.at_end());
        assert_eq!(foo, Some(1));
        let input = hex("a26164430102036161f5");
        Decoder::new(&input)
            .map(|key, decoder| {
                if key == "d" {
                    data = Some(decoder.read_bytes()?.to_vec());
                    return Ok(true);
                }
                Ok(false)
            })
            .unwrap();
        assert_eq!(data.as_deref(), Some(&[1u8, 2, 3][..]));
    }
}
