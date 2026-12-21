//! SSH's data types (RFC 4251 §5): bytes, `uint32`s, `string`s, `mpint`s and name-lists, read and written.

/// Something ended before it should have.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Short;

/// A message being read, from the front.
#[derive(Clone, Copy)]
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

    pub fn bytes(&mut self, count: usize) -> Result<&'a [u8], Short> {
        if self.data.len() < count {
            return Err(Short);
        }
        let (taken, rest) = self.data.split_at(count);
        self.data = rest;
        Ok(taken)
    }

    pub fn u8(&mut self) -> Result<u8, Short> {
        Ok(self.bytes(1)?[0])
    }

    pub fn bool(&mut self) -> Result<bool, Short> {
        Ok(self.u8()? != 0)
    }

    pub fn u32(&mut self) -> Result<u32, Short> {
        Ok(u32::from_be_bytes(self.bytes(4)?.try_into().unwrap()))
    }

    pub fn string(&mut self) -> Result<&'a [u8], Short> {
        let length = self.u32()? as usize;
        self.bytes(length)
    }
}

/// Each name of a comma-separated name-list.
pub fn names(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split(|byte| *byte == b',').filter(|name| !name.is_empty())
}

/// A message being written into a buffer that may be too small.
pub struct Writer<'a> {
    buffer: &'a mut [u8],
    length: usize,
}

impl<'a> Writer<'a> {
    pub fn new(buffer: &'a mut [u8]) -> Self {
        Self { buffer, length: 0 }
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    pub fn written(&self) -> &[u8] {
        &self.buffer[..self.length]
    }

    pub fn bytes(&mut self, bytes: &[u8]) -> Result<(), Short> {
        let end = self.length + bytes.len();
        self.buffer
            .get_mut(self.length..end)
            .ok_or(Short)?
            .copy_from_slice(bytes);
        self.length = end;
        Ok(())
    }

    pub fn u8(&mut self, value: u8) -> Result<(), Short> {
        self.bytes(&[value])
    }

    pub fn bool(&mut self, value: bool) -> Result<(), Short> {
        self.u8(u8::from(value))
    }

    pub fn u32(&mut self, value: u32) -> Result<(), Short> {
        self.bytes(&value.to_be_bytes())
    }

    pub fn string(&mut self, bytes: &[u8]) -> Result<(), Short> {
        self.u32(bytes.len() as u32)?;
        self.bytes(bytes)
    }

    /// A non-negative `mpint` of these bytes, most significant first: without leading zeros, and with one if the
    /// top bit's set, so it isn't negative.
    pub fn mpint(&mut self, bytes: &[u8]) -> Result<(), Short> {
        let start = bytes.iter().position(|byte| *byte != 0).unwrap_or(bytes.len());
        let value = &bytes[start..];
        let pad = value.first().is_some_and(|byte| byte & 0x80 != 0);
        self.u32((value.len() + usize::from(pad)) as u32)?;
        if pad {
            self.u8(0)?;
        }
        self.bytes(value)
    }
}

/// An `mpint` of these bytes, as `Writer::mpint` writes it, into `out`: how long it is.
pub fn mpint_into(bytes: &[u8; 32], out: &mut [u8; 37]) -> usize {
    let mut writer = Writer::new(out);
    writer.mpint(bytes).expect("37 is enough for 32 bytes");
    writer.len()
}
