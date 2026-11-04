//! OMA's TLV, LwM2M 1.1 Core §7.4.3: a type byte saying what the identifier is of and how long it and the
//! length are, then the identifier, the length, and the value, which for an object instance or a multiple
//! resource is more TLVs.

/// What an identifier is of: the top two bits of the type byte.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tag {
    ObjectInstance = 0,
    ResourceInstance = 1,
    MultipleResource = 2,
    Resource = 3,
}

/// One TLV, its value still as bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tlv<'a> {
    pub tag: Tag,
    pub id: u16,
    pub value: &'a [u8],
}

/// Reads TLVs one after another until the data ends. Anything malformed ends it with `Err`.
pub struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }
}

impl<'a> Iterator for Reader<'a> {
    type Item = Result<Tlv<'a>, ()>;

    fn next(&mut self) -> Option<Self::Item> {
        let (&kind, rest) = self.data.split_first()?;
        match parse(kind, rest) {
            Some((tlv, rest)) => {
                self.data = rest;
                Some(Ok(tlv))
            }
            None => {
                self.data = &[];
                Some(Err(()))
            }
        }
    }
}

fn take(rest: &mut &[u8], count: usize) -> Option<usize> {
    let bytes = rest.get(..count)?;
    *rest = &rest[count..];
    Some(bytes.iter().fold(0usize, |acc, b| acc << 8 | usize::from(*b)))
}

fn parse(kind: u8, mut rest: &[u8]) -> Option<(Tlv<'_>, &[u8])> {
    let id = take(&mut rest, if kind & 0x20 != 0 { 2 } else { 1 })? as u16;
    let length = match (kind >> 3) & 3 {
        0 => usize::from(kind & 7),
        n => take(&mut rest, usize::from(n))?,
    };
    let value = rest.get(..length)?;
    let tag = match kind >> 6 {
        0 => Tag::ObjectInstance,
        1 => Tag::ResourceInstance,
        2 => Tag::MultipleResource,
        _ => Tag::Resource,
    };
    Some((Tlv { tag, id, value }, &rest[length..]))
}

/// Writes a TLV's header for a value of `length` bytes, and says how long the header is.
pub fn header(tag: Tag, id: u16, length: usize, out: &mut [u8]) -> Option<usize> {
    let mut kind = (tag as u8) << 6;
    let mut at = 1;
    let mut put = |bytes: &[u8], at: &mut usize| -> Option<()> {
        out.get_mut(*at..*at + bytes.len())?.copy_from_slice(bytes);
        *at += bytes.len();
        Some(())
    };
    if id > 0xff {
        kind |= 0x20;
        put(&id.to_be_bytes(), &mut at)?;
    } else {
        put(&[id as u8], &mut at)?;
    }
    match length {
        0..=7 => kind |= length as u8,
        8..=0xff => {
            kind |= 1 << 3;
            put(&[length as u8], &mut at)?;
        }
        0x100..=0xffff => {
            kind |= 2 << 3;
            put(&(length as u16).to_be_bytes(), &mut at)?;
        }
        0x1_0000..=0xff_ffff => {
            kind |= 3 << 3;
            put(&(length as u32).to_be_bytes()[1..], &mut at)?;
        }
        _ => return None,
    }
    *out.first_mut()? = kind;
    Some(at)
}

/// A whole TLV, header and value.
pub fn write(tag: Tag, id: u16, value: &[u8], out: &mut [u8]) -> Option<usize> {
    let at = header(tag, id, value.len(), out)?;
    out.get_mut(at..at + value.len())?.copy_from_slice(value);
    Some(at + value.len())
}

/// An integer in as few of 1, 2, 4 or 8 bytes as hold it, as TLV wants.
pub fn integer(value: i64, out: &mut [u8; 8]) -> &[u8] {
    let bytes = value.to_be_bytes();
    let size = if i8::try_from(value).is_ok() {
        1
    } else if i16::try_from(value).is_ok() {
        2
    } else if i32::try_from(value).is_ok() {
        4
    } else {
        8
    };
    out[..size].copy_from_slice(&bytes[8 - size..]);
    &out[..size]
}

/// An integer's value, of 1, 2, 4 or 8 bytes, signed.
pub fn read_integer(value: &[u8]) -> Option<i64> {
    Some(match value.len() {
        1 => i64::from(value[0] as i8),
        2 => i64::from(i16::from_be_bytes([value[0], value[1]])),
        4 => i64::from(i32::from_be_bytes([value[0], value[1], value[2], value[3]])),
        8 => i64::from_be_bytes(value.try_into().ok()?),
        _ => return None,
    })
}

/// A float of 4 or 8 bytes.
pub fn read_float(value: &[u8]) -> Option<f64> {
    Some(match value.len() {
        4 => f64::from(f32::from_be_bytes([value[0], value[1], value[2], value[3]])),
        8 => f64::from_be_bytes(value.try_into().ok()?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn the_specifications_example() {
        // LwM2M 1.1 Core §7.4.3.2's single Device instance, its first resources: 0 "Open Mobile Alliance", 1
        // "Lightweight M2M Client", and resource 6 with two instances, 1 and 5.
        let mut out = [0; 128];
        let mut at = write(Tag::Resource, 0, b"Open Mobile Alliance", &mut out).unwrap();
        assert_eq!(&out[..3], &[0xc8, 0x00, 0x14]);
        at += write(Tag::Resource, 1, b"Lightweight M2M Client", &mut out[at..]).unwrap();
        let mut inner = [0; 16];
        let mut n = write(Tag::ResourceInstance, 0, &[1], &mut inner).unwrap();
        n += write(Tag::ResourceInstance, 1, &[5], &mut inner[n..]).unwrap();
        let start = at;
        at += write(Tag::MultipleResource, 6, &inner[..n], &mut out[at..]).unwrap();
        assert_eq!(&out[start..at], &[0x86, 0x06, 0x41, 0x00, 0x01, 0x41, 0x01, 0x05]);
        let read: Vec<_> = Reader::new(&out[..at]).map(Result::unwrap).collect();
        assert_eq!(read.len(), 3);
        assert_eq!(read[1].value, b"Lightweight M2M Client");
        assert_eq!(read[2].tag, Tag::MultipleResource);
        let instances: Vec<_> = Reader::new(read[2].value).map(Result::unwrap).collect();
        assert_eq!(
            instances[1],
            Tlv {
                tag: Tag::ResourceInstance,
                id: 1,
                value: &[5]
            }
        );
    }

    #[test]
    fn long_identifiers_and_lengths() {
        let value = [7u8; 300];
        let mut out = [0; 400];
        let length = write(Tag::Resource, 5700, &value, &mut out).unwrap();
        assert_eq!(&out[..5], &[0xf0, 0x16, 0x44, 0x01, 0x2c]);
        let read: Vec<_> = Reader::new(&out[..length]).collect();
        assert_eq!(
            read,
            [Ok(Tlv {
                tag: Tag::Resource,
                id: 5700,
                value: &value
            })]
        );
    }

    #[test]
    fn integers_and_floats() {
        let mut buffer = [0; 8];
        for (value, size) in [(0i64, 1), (-128, 1), (128, 2), (-32769, 4), (1 << 40, 8)] {
            let bytes = integer(value, &mut buffer).to_vec();
            assert_eq!(bytes.len(), size);
            assert_eq!(read_integer(&bytes), Some(value));
        }
        assert_eq!(read_integer(&[1, 2, 3]), None);
        assert_eq!(read_float(&21.5f32.to_be_bytes()), Some(21.5));
        assert_eq!(read_float(&(-0.25f64).to_be_bytes()), Some(-0.25));
    }

    #[test]
    fn truncated_is_an_error_and_ends_it() {
        let mut out = [0; 32];
        let length = write(Tag::Resource, 1, b"abcdefghij", &mut out).unwrap();
        for cut in 1..length {
            let read: Vec<_> = Reader::new(&out[..cut]).collect();
            assert_eq!(read, [Err(())], "{cut}");
        }
    }
}
