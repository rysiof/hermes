//! HPACK (RFC 7541), HTTP/2's header compression: integers and strings with their prefixes, the Huffman
//! code, the static table, and a dynamic table each way, all in fixed buffers.
//!
//! Zephyr's `http_hpack.c` keeps no dynamic table (it decodes the static one and Huffman, and asks for a table
//! of none); this keeps one of `N` bytes each way, as RFC 7541 has it, evicting oldest first. What a peer can
//! make it do is bounded: a size update past what this end allowed, or anywhere but a block's start, an index
//! past both tables, an integer past 32 bits, Huffman's EOS or bad padding, and a string bigger than the
//! caller's buffer are each an error, which HTTP/2 makes a COMPRESSION_ERROR of.

mod huffman_tables;
#[cfg(test)]
mod rfc7541;
#[cfg(test)]
mod tests;

use huffman_tables::{BY_CODE, CODES, COUNT, FIRST, OFFSET};

/// What's wrong with a header block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HpackError {
    /// It ended in the middle of something.
    Truncated,
    /// An integer past 32 bits.
    Overflow,
    /// An index of nothing: 0, or past the static and dynamic tables.
    BadIndex,
    /// A dynamic table size update past what this end allowed, or after a field.
    BadTableSize,
    /// Huffman's EOS in a string, or padding longer than 7 bits or not all ones (§5.2).
    BadHuffman,
    /// More than the buffer it's going into.
    TooLong,
}

/// RFC 7541 Appendix A.
pub const STATIC_TABLE: [(&[u8], &[u8]); 61] = [
    (b":authority", b""),
    (b":method", b"GET"),
    (b":method", b"POST"),
    (b":path", b"/"),
    (b":path", b"/index.html"),
    (b":scheme", b"http"),
    (b":scheme", b"https"),
    (b":status", b"200"),
    (b":status", b"204"),
    (b":status", b"206"),
    (b":status", b"304"),
    (b":status", b"400"),
    (b":status", b"404"),
    (b":status", b"500"),
    (b"accept-charset", b""),
    (b"accept-encoding", b"gzip, deflate"),
    (b"accept-language", b""),
    (b"accept-ranges", b""),
    (b"accept", b""),
    (b"access-control-allow-origin", b""),
    (b"age", b""),
    (b"allow", b""),
    (b"authorization", b""),
    (b"cache-control", b""),
    (b"content-disposition", b""),
    (b"content-encoding", b""),
    (b"content-language", b""),
    (b"content-length", b""),
    (b"content-location", b""),
    (b"content-range", b""),
    (b"content-type", b""),
    (b"cookie", b""),
    (b"date", b""),
    (b"etag", b""),
    (b"expect", b""),
    (b"expires", b""),
    (b"from", b""),
    (b"host", b""),
    (b"if-match", b""),
    (b"if-modified-since", b""),
    (b"if-none-match", b""),
    (b"if-range", b""),
    (b"if-unmodified-since", b""),
    (b"last-modified", b""),
    (b"link", b""),
    (b"location", b""),
    (b"max-forwards", b""),
    (b"proxy-authenticate", b""),
    (b"proxy-authorization", b""),
    (b"range", b""),
    (b"referer", b""),
    (b"refresh", b""),
    (b"retry-after", b""),
    (b"server", b""),
    (b"set-cookie", b""),
    (b"strict-transport-security", b""),
    (b"transfer-encoding", b""),
    (b"user-agent", b""),
    (b"vary", b""),
    (b"via", b""),
    (b"www-authenticate", b""),
];

/// What an entry costs in the table, by RFC 7541 §4.1: its strings and 32 more.
pub const fn entry_size(name: &[u8], value: &[u8]) -> usize {
    32 + name.len() + value.len()
}

/// An integer with an `prefix`-bit prefix (§5.1), from `data[*at..]`, moving `at` past it.
pub fn decode_integer(data: &[u8], at: &mut usize, prefix: u32) -> Result<u32, HpackError> {
    let mask = (1u32 << prefix) - 1;
    let first = u32::from(*data.get(*at).ok_or(HpackError::Truncated)?) & mask;
    *at += 1;
    if first < mask {
        return Ok(first);
    }
    let mut value = u64::from(mask);
    let mut shift = 0;
    loop {
        let byte = *data.get(*at).ok_or(HpackError::Truncated)?;
        *at += 1;
        value += u64::from(byte & 0x7f) << shift;
        if value > u64::from(u32::MAX) {
            return Err(HpackError::Overflow);
        }
        if byte & 0x80 == 0 {
            return Ok(value as u32);
        }
        shift += 7;
        // Past 32 bits even of zeros, which nobody honest sends.
        if shift > 28 {
            return Err(HpackError::Overflow);
        }
    }
}

/// Bytes going into a buffer that may be too small.
pub struct Out<'a> {
    buffer: &'a mut [u8],
    length: usize,
}

impl<'a> Out<'a> {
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

    fn push(&mut self, byte: u8) -> Result<(), HpackError> {
        *self.buffer.get_mut(self.length).ok_or(HpackError::TooLong)? = byte;
        self.length += 1;
        Ok(())
    }

    fn extend(&mut self, bytes: &[u8]) -> Result<(), HpackError> {
        let end = self.length + bytes.len();
        self.buffer
            .get_mut(self.length..end)
            .ok_or(HpackError::TooLong)?
            .copy_from_slice(bytes);
        self.length = end;
        Ok(())
    }
}

/// `value` with an `prefix`-bit prefix, the bits above it in the first byte being `flags`.
pub fn encode_integer(out: &mut Out<'_>, value: u32, prefix: u32, flags: u8) -> Result<(), HpackError> {
    let mask = (1u32 << prefix) - 1;
    if value < mask {
        return out.push(flags | value as u8);
    }
    out.push(flags | mask as u8)?;
    let mut rest = value - mask;
    while rest >= 0x80 {
        out.push(0x80 | (rest & 0x7f) as u8)?;
        rest >>= 7;
    }
    out.push(rest as u8)
}

/// How long `data` is in Huffman's code, in bytes.
pub fn huffman_length(data: &[u8]) -> usize {
    let bits: usize = data.iter().map(|byte| usize::from(CODES[usize::from(*byte)].1)).sum();
    bits.div_ceil(8)
}

/// `data` in Huffman's code, padded with the start of EOS, which is ones.
pub fn huffman_encode(data: &[u8], out: &mut Out<'_>) -> Result<(), HpackError> {
    let mut bits: u64 = 0;
    let mut count = 0;
    for byte in data {
        let (code, length) = CODES[usize::from(*byte)];
        bits = (bits << length) | u64::from(code);
        count += u32::from(length);
        while count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8)?;
        }
    }
    if count > 0 {
        out.push(((bits << (8 - count)) | (0xff >> count)) as u8)?;
    }
    Ok(())
}

/// Huffman's code decoded into `out`, returning how much of it there was.
pub fn huffman_decode(data: &[u8], out: &mut [u8]) -> Result<usize, HpackError> {
    let (mut code, mut length, mut count) = (0u32, 0usize, 0);
    for byte in data {
        for bit in (0..8).rev() {
            code = (code << 1) | u32::from((byte >> bit) & 1);
            length += 1;
            if length >= FIRST.len() {
                return Err(HpackError::BadHuffman);
            }
            let delta = code.wrapping_sub(FIRST[length]);
            if code >= FIRST[length] && delta < u32::from(COUNT[length]) {
                let symbol = BY_CODE[usize::from(OFFSET[length]) + delta as usize];
                if symbol == 256 {
                    return Err(HpackError::BadHuffman);
                }
                *out.get_mut(count).ok_or(HpackError::TooLong)? = symbol as u8;
                count += 1;
                code = 0;
                length = 0;
            }
        }
    }
    // What's left has to be the most significant bits of EOS, all ones, and fewer than 8 of them.
    if length > 7 || code != (1 << length) - 1 {
        return Err(HpackError::BadHuffman);
    }
    Ok(count)
}

/// A string literal (§5.2) from `data[*at..]` into `out`, Huffman's or not: how long it is.
fn decode_string(data: &[u8], at: &mut usize, out: &mut [u8]) -> Result<usize, HpackError> {
    let huffman = *data.get(*at).ok_or(HpackError::Truncated)? & 0x80 != 0;
    let length = decode_integer(data, at, 7)? as usize;
    let end = at.checked_add(length).ok_or(HpackError::Truncated)?;
    let raw = data.get(*at..end).ok_or(HpackError::Truncated)?;
    *at = end;
    if huffman {
        huffman_decode(raw, out)
    } else {
        out.get_mut(..length).ok_or(HpackError::TooLong)?.copy_from_slice(raw);
        Ok(length)
    }
}

/// A string literal, in Huffman's code when that's no longer, if `huffman`.
fn encode_string(out: &mut Out<'_>, data: &[u8], huffman: bool) -> Result<(), HpackError> {
    let coded = huffman_length(data);
    if huffman && coded <= data.len() {
        encode_integer(out, coded as u32, 7, 0x80)?;
        huffman_encode(data, out)
    } else {
        encode_integer(out, data.len() as u32, 7, 0)?;
        out.extend(data)
    }
}

/// The dynamic table (§2.3.2, §4): newest first by index, in `N` bytes, each entry stored as its two
/// lengths and its two strings, which is never more than the 32 bytes and strings it counts for.
pub struct DynamicTable<const N: usize> {
    bytes: [u8; N],
    /// How much of `bytes` the entries take, oldest first.
    used: usize,
    count: usize,
    /// Their size by §4.1.
    size: usize,
    /// What the size may be: at most `N`.
    max_size: usize,
}

impl<const N: usize> Default for DynamicTable<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> DynamicTable<N> {
    /// Lengths are kept in 16 bits.
    const FITS: () = assert!(N <= u16::MAX as usize);

    pub const fn new() -> Self {
        let () = Self::FITS;
        Self {
            bytes: [0; N],
            used: 0,
            count: 0,
            size: 0,
            max_size: N,
        }
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Its size by §4.1.
    pub fn size(&self) -> usize {
        self.size
    }

    pub fn max_size(&self) -> usize {
        self.max_size
    }

    /// The entry starting at `at` in `bytes`, and where the next one starts.
    fn entry_at(&self, at: usize) -> ((&[u8], &[u8]), usize) {
        let name = usize::from(u16::from_be_bytes([self.bytes[at], self.bytes[at + 1]]));
        let value = usize::from(u16::from_be_bytes([self.bytes[at + 2], self.bytes[at + 3]]));
        let start = at + 4;
        (
            (
                &self.bytes[start..start + name],
                &self.bytes[start + name..start + name + value],
            ),
            start + name + value,
        )
    }

    /// Entry `index`, 1 being the newest.
    pub fn get(&self, index: usize) -> Option<(&[u8], &[u8])> {
        if index == 0 || index > self.count {
            return None;
        }
        let mut at = 0;
        for _ in 0..self.count - index {
            at = self.entry_at(at).1;
        }
        Some(self.entry_at(at).0)
    }

    fn evict_oldest(&mut self) {
        let ((name, value), next) = self.entry_at(0);
        self.size -= entry_size(name, value);
        self.bytes.copy_within(next..self.used, 0);
        self.used -= next;
        self.count -= 1;
    }

    /// Adds an entry, evicting the oldest until it fits, or emptying the table if it never would (§4.4).
    pub fn insert(&mut self, name: &[u8], value: &[u8]) {
        let size = entry_size(name, value);
        while self.count > 0 && self.size + size > self.max_size {
            self.evict_oldest();
        }
        if size > self.max_size {
            return;
        }
        let at = self.used;
        self.bytes[at..at + 2].copy_from_slice(&(name.len() as u16).to_be_bytes());
        self.bytes[at + 2..at + 4].copy_from_slice(&(value.len() as u16).to_be_bytes());
        self.bytes[at + 4..at + 4 + name.len()].copy_from_slice(name);
        self.bytes[at + 4 + name.len()..at + 4 + name.len() + value.len()].copy_from_slice(value);
        self.used += 4 + name.len() + value.len();
        self.size += size;
        self.count += 1;
    }

    /// A new maximum size, at most `N`, evicting what no longer fits (§4.3).
    pub fn set_max_size(&mut self, size: usize) {
        self.max_size = size.min(N);
        while self.size > self.max_size {
            self.evict_oldest();
        }
    }

    /// The index of an entry with this name and value, or failing that one with this name, and which it is.
    fn find(&self, name: &[u8], value: &[u8]) -> Option<(usize, bool)> {
        let mut found = None;
        let mut at = 0;
        for from_oldest in 0..self.count {
            let ((entry_name, entry_value), next) = self.entry_at(at);
            let index = self.count - from_oldest;
            if entry_name == name {
                if entry_value == value {
                    found = Some((index, true));
                } else if !matches!(found, Some((_, true))) {
                    found = Some((index, false));
                }
            }
            at = next;
        }
        found
    }
}

/// Entry `index` of the static table followed by the dynamic one (§2.3.3).
fn lookup<const N: usize>(table: &DynamicTable<N>, index: usize) -> Result<(&[u8], &[u8]), HpackError> {
    match index {
        0 => Err(HpackError::BadIndex),
        1..=61 => Ok(STATIC_TABLE[index - 1]),
        _ => table.get(index - STATIC_TABLE.len()).ok_or(HpackError::BadIndex),
    }
}

/// A decoder's side: its dynamic table, and what this end said the table may be.
pub struct Decoder<const N: usize> {
    table: DynamicTable<N>,
    /// SETTINGS_HEADER_TABLE_SIZE as this end sent it, the most a size update may ask for.
    allowed: usize,
}

impl<const N: usize> Default for Decoder<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Decoder<N> {
    /// With the table HTTP/2 starts with, 4096 bytes (RFC 9113 §6.5.2), or `N` if that's less, in which case
    /// this end must say `N` in its SETTINGS.
    pub const fn new() -> Self {
        let mut table = DynamicTable::new();
        let allowed = if N < 4096 { N } else { 4096 };
        table.max_size = allowed;
        Self { table, allowed }
    }

    pub fn table(&self) -> &DynamicTable<N> {
        &self.table
    }

    /// What this end says the table may be, as SETTINGS_HEADER_TABLE_SIZE: at most `N`.
    pub fn allow(&mut self, size: usize) {
        self.allowed = size.min(N);
        if self.table.max_size > self.allowed {
            self.table.set_max_size(self.allowed);
        }
    }

    /// Each field of a header block, in order, to `field`, decoded into `scratch`, which has to hold a
    /// field's name and value together.
    pub fn decode(
        &mut self,
        block: &[u8],
        scratch: &mut [u8],
        mut field: impl FnMut(&[u8], &[u8]) -> Result<(), HpackError>,
    ) -> Result<(), HpackError> {
        let mut at = 0;
        let mut fields = 0;
        while at < block.len() {
            let first = block[at];
            if first & 0x80 != 0 {
                // An indexed field (§6.1).
                let index = decode_integer(block, &mut at, 7)? as usize;
                let (name, value) = lookup(&self.table, index)?;
                field(name, value)?;
                fields += 1;
                continue;
            }
            if first & 0xe0 == 0x20 {
                // A dynamic table size update (§6.3): only at the start of a block (§4.2), and only as big as
                // this end allowed.
                let size = decode_integer(block, &mut at, 5)? as usize;
                if fields > 0 || size > self.allowed {
                    return Err(HpackError::BadTableSize);
                }
                self.table.set_max_size(size);
                continue;
            }
            // A literal (§6.2): with indexing, without, or never indexed.
            let (prefix, indexing) = if first & 0xc0 == 0x40 { (6, true) } else { (4, false) };
            let index = decode_integer(block, &mut at, prefix)? as usize;
            let name_length = if index == 0 {
                decode_string(block, &mut at, scratch)?
            } else {
                let (name, _) = lookup(&self.table, index)?;
                scratch
                    .get_mut(..name.len())
                    .ok_or(HpackError::TooLong)?
                    .copy_from_slice(name);
                name.len()
            };
            let (name, rest) = scratch.split_at_mut(name_length);
            let value_length = decode_string(block, &mut at, rest)?;
            let value = &rest[..value_length];
            field(name, value)?;
            fields += 1;
            if indexing {
                self.table.insert(name, value);
            }
        }
        Ok(())
    }
}

/// How a field is to be written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Indexing {
    /// Into the dynamic table, both ends', for next time.
    Incremental,
    /// Not into it this time.
    Without,
    /// Never into it, by this end or any that forwards it, for secrets (§7.1.3).
    Never,
}

/// An encoder's side: its dynamic table, which mirrors the peer's decoder's.
pub struct Encoder<const N: usize> {
    table: DynamicTable<N>,
    huffman: bool,
    /// Size updates owed at the start of the next block (§4.2): the smallest since the last, and the last.
    smallest: Option<usize>,
    last: Option<usize>,
}

impl<const N: usize> Encoder<N> {
    /// With the table HTTP/2 starts with, 4096 bytes, or `N` if that's less, and strings in Huffman's code
    /// when that's no longer, if `huffman`.
    pub const fn new(huffman: bool) -> Self {
        let mut table = DynamicTable::new();
        table.max_size = if N < 4096 { N } else { 4096 };
        Self {
            table,
            huffman,
            smallest: None,
            last: None,
        }
    }

    pub fn table(&self) -> &DynamicTable<N> {
        &self.table
    }

    /// The peer's SETTINGS_HEADER_TABLE_SIZE: this end uses at most that, and at most `N`, and says so at
    /// the start of the next block.
    pub fn peer_allows(&mut self, size: usize) {
        let size = size.min(N);
        self.smallest = Some(self.smallest.map_or(size, |smallest| smallest.min(size)));
        self.last = Some(size);
    }

    /// A header block of `fields`, with `indexing` saying how each is written, into `out`.
    pub fn encode<'f>(
        &mut self,
        fields: impl IntoIterator<Item = (&'f [u8], &'f [u8], Indexing)>,
        out: &mut Out<'_>,
    ) -> Result<(), HpackError> {
        if let (Some(smallest), Some(last)) = (self.smallest.take(), self.last.take()) {
            if smallest < last {
                encode_integer(out, smallest as u32, 5, 0x20)?;
                self.table.set_max_size(smallest);
            }
            encode_integer(out, last as u32, 5, 0x20)?;
            self.table.set_max_size(last);
        }
        for (name, value, indexing) in fields {
            self.field(name, value, indexing, out)?;
        }
        Ok(())
    }

    fn field(&mut self, name: &[u8], value: &[u8], indexing: Indexing, out: &mut Out<'_>) -> Result<(), HpackError> {
        let in_static = STATIC_TABLE
            .iter()
            .position(|entry| entry.0 == name && entry.1 == value);
        let in_dynamic = self.table.find(name, value);
        if indexing != Indexing::Never {
            if let Some(position) = in_static {
                return encode_integer(out, position as u32 + 1, 7, 0x80);
            }
            if let Some((index, true)) = in_dynamic {
                return encode_integer(out, (STATIC_TABLE.len() + index) as u32, 7, 0x80);
            }
        }
        let name_index = STATIC_TABLE
            .iter()
            .position(|entry| entry.0 == name)
            .map(|position| position + 1)
            .or(in_dynamic.map(|(index, _)| STATIC_TABLE.len() + index))
            .unwrap_or(0);
        let (prefix, flags) = match indexing {
            Indexing::Incremental => (6, 0x40),
            Indexing::Without => (4, 0x00),
            Indexing::Never => (4, 0x10),
        };
        encode_integer(out, name_index as u32, prefix, flags)?;
        if name_index == 0 {
            encode_string(out, name, self.huffman)?;
        }
        encode_string(out, value, self.huffman)?;
        if indexing == Indexing::Incremental {
            self.table.insert(name, value);
        }
        Ok(())
    }
}
