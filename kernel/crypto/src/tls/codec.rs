//! TLS's presentation language on the wire (RFC 8446 §3): big-endian integers and vectors with a length
//! in front of one, two or three bytes.

/// What's being read isn't what RFC 8446 says it should be: TLS's `decode_error`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Decode;

/// There isn't room to write it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Full;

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

    /// How many bytes are left to read.
    pub fn remaining(&self) -> usize {
        self.data.len()
    }

    pub fn bytes(&mut self, count: usize) -> Result<&'a [u8], Decode> {
        if count > self.data.len() {
            return Err(Decode);
        }
        let (taken, rest) = self.data.split_at(count);
        self.data = rest;
        Ok(taken)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], Decode> {
        Ok(self.bytes(N)?.try_into().expect("N bytes"))
    }

    pub fn u8(&mut self) -> Result<u8, Decode> {
        Ok(self.bytes(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16, Decode> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    pub fn u24(&mut self) -> Result<usize, Decode> {
        let [a, b, c] = self.array()?;
        Ok(usize::from(a) << 16 | usize::from(b) << 8 | usize::from(c))
    }

    pub fn vec8(&mut self) -> Result<&'a [u8], Decode> {
        let length = self.u8()?.into();
        self.bytes(length)
    }

    pub fn vec16(&mut self) -> Result<&'a [u8], Decode> {
        let length = self.u16()?.into();
        self.bytes(length)
    }

    pub fn vec24(&mut self) -> Result<&'a [u8], Decode> {
        let length = self.u24()?;
        self.bytes(length)
    }

    /// That there's nothing left, as every message and extension has to end where it says it does.
    pub fn finish(&self) -> Result<(), Decode> {
        if self.is_empty() { Ok(()) } else { Err(Decode) }
    }
}

/// Writes into a buffer from a position, keeping its place.
pub struct Writer<'b> {
    buffer: &'b mut [u8],
    at: usize,
}

impl<'b> Writer<'b> {
    pub fn new(buffer: &'b mut [u8], at: usize) -> Self {
        Self { buffer, at }
    }

    pub fn position(&self) -> usize {
        self.at
    }

    pub fn bytes(&mut self, data: &[u8]) -> Result<(), Full> {
        let end = self.at + data.len();
        self.buffer.get_mut(self.at..end).ok_or(Full)?.copy_from_slice(data);
        self.at = end;
        Ok(())
    }

    pub fn u8(&mut self, value: u8) -> Result<(), Full> {
        self.bytes(&[value])
    }

    pub fn u16(&mut self, value: u16) -> Result<(), Full> {
        self.bytes(&value.to_be_bytes())
    }

    /// A vector whose length in `width` bytes comes first, with what `contents` writes in it.
    pub fn vector(&mut self, width: usize, contents: impl FnOnce(&mut Self) -> Result<(), Full>) -> Result<(), Full> {
        let start = self.at;
        self.bytes(&[0; 3][..width])?;
        contents(self)?;
        let length = self.at - start - width;
        if length >= 1 << (8 * width) {
            return Err(Full);
        }
        let bytes = (length as u32).to_be_bytes();
        self.buffer[start..start + width].copy_from_slice(&bytes[4 - width..]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_say_how_long_they_are() {
        let mut buffer = [0; 16];
        let mut writer = Writer::new(&mut buffer, 0);
        writer.vector(2, |w| w.vector(1, |w| w.bytes(b"ab"))).unwrap();
        writer.vector(3, |w| w.bytes(b"c")).unwrap();
        let end = writer.position();
        assert_eq!(&buffer[..end], b"\x00\x03\x02ab\x00\x00\x01c");
        let mut reader = Reader::new(&buffer[..end]);
        let mut inner = Reader::new(reader.vec16().unwrap());
        assert_eq!(inner.vec8().unwrap(), b"ab");
        inner.finish().unwrap();
        assert_eq!(reader.vec24(), Ok(&b"c"[..]));
        assert_eq!(reader.u8(), Err(Decode));
    }

    #[test]
    fn nothing_runs_past_its_end() {
        assert_eq!(Reader::new(b"\x00\x05abc").vec16(), Err(Decode));
        assert_eq!(Reader::new(b"\x01").vec8(), Err(Decode));
        let mut small = [0; 3];
        assert_eq!(Writer::new(&mut small, 0).vector(1, |w| w.bytes(b"abc")), Err(Full));
        let mut big = [0; 300];
        assert_eq!(Writer::new(&mut big, 0).vector(1, |w| w.bytes(&[0; 256])), Err(Full));
    }
}
