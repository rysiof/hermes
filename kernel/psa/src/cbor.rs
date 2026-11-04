//! Just enough of CBOR's encoding (RFC 8949) to write an attestation token: integers, byte and text
//! strings, arrays, maps and tags, each of definite length and in the shortest form, as §4.2.1's
//! deterministic encoding has them. Map keys are written in the order given, which the caller
//! keeps sorted.

/// The buffer filled up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Full;

pub struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl<'a> Writer<'a> {
    pub fn new(out: &'a mut [u8]) -> Self {
        Self { out, at: 0 }
    }

    pub fn len(&self) -> usize {
        self.at
    }

    pub fn is_empty(&self) -> bool {
        self.at == 0
    }

    pub fn written(&self) -> &[u8] {
        &self.out[..self.at]
    }

    fn raw(&mut self, bytes: &[u8]) -> Result<(), Full> {
        let end = self.at.checked_add(bytes.len()).ok_or(Full)?;
        self.out.get_mut(self.at..end).ok_or(Full)?.copy_from_slice(bytes);
        self.at = end;
        Ok(())
    }

    /// A head: the major type and its argument, in as few bytes as it fits.
    fn head(&mut self, major: u8, value: u64) -> Result<(), Full> {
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

    pub fn int(&mut self, value: i64) -> Result<(), Full> {
        if value < 0 {
            self.head(1, !(value as u64))
        } else {
            self.head(0, value as u64)
        }
    }

    pub fn bytes(&mut self, bytes: &[u8]) -> Result<(), Full> {
        self.head(2, bytes.len() as u64)?;
        self.raw(bytes)
    }

    pub fn text(&mut self, text: &str) -> Result<(), Full> {
        self.head(3, text.len() as u64)?;
        self.raw(text.as_bytes())
    }

    pub fn array(&mut self, items: usize) -> Result<(), Full> {
        self.head(4, items as u64)
    }

    pub fn map(&mut self, pairs: usize) -> Result<(), Full> {
        self.head(5, pairs as u64)
    }

    pub fn tag(&mut self, tag: u64) -> Result<(), Full> {
        self.head(6, tag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Write = dyn Fn(&mut Writer) -> Result<(), Full>;

    fn encoded(write: &Write) -> ([u8; 32], usize) {
        let mut out = [0; 32];
        let mut writer = Writer::new(&mut out);
        write(&mut writer).unwrap();
        let len = writer.len();
        (out, len)
    }

    /// RFC 8949's Appendix A, of the kinds written here.
    #[test]
    fn appendix_a() {
        let cases: [(&Write, &[u8]); 12] = [
            (&|w| w.int(0), &[0x00]),
            (&|w| w.int(23), &[0x17]),
            (&|w| w.int(24), &[0x18, 0x18]),
            (&|w| w.int(1000), &[0x19, 0x03, 0xe8]),
            (&|w| w.int(1_000_000), &[0x1a, 0x00, 0x0f, 0x42, 0x40]),
            (
                &|w| w.int(1_000_000_000_000),
                &[0x1b, 0x00, 0x00, 0x00, 0xe8, 0xd4, 0xa5, 0x10, 0x00],
            ),
            (&|w| w.int(-1), &[0x20]),
            (&|w| w.int(-1000), &[0x39, 0x03, 0xe7]),
            (&|w| w.bytes(&[1, 2, 3, 4]), &[0x44, 1, 2, 3, 4]),
            (&|w| w.text("IETF"), &[0x64, 0x49, 0x45, 0x54, 0x46]),
            (
                &|w| w.tag(1).and_then(|_| w.int(1_363_896_240)),
                &[0xc1, 0x1a, 0x51, 0x4b, 0x67, 0xb0],
            ),
            (
                &|w| {
                    w.map(2)
                        .and_then(|_| w.int(1))
                        .and_then(|_| w.int(2))
                        .and_then(|_| w.int(3))
                        .and_then(|_| w.int(4))
                },
                &[0xa2, 0x01, 0x02, 0x03, 0x04],
            ),
        ];
        for (write, expected) in cases {
            let (out, len) = encoded(write);
            assert_eq!(&out[..len], expected);
        }
    }

    #[test]
    fn a_full_buffer_is_said() {
        let mut out = [0; 3];
        let mut writer = Writer::new(&mut out);
        assert_eq!(writer.bytes(&[1, 2, 3]), Err(Full));
    }
}
