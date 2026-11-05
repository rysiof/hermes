//! RFC 4944's fragmentation: a datagram too big for a frame goes as a first fragment, FRAG1, with its
//! compressed header and the start of the rest, then FRAGNs, each at an offset in eighths of the datagram as
//! it is uncompressed, all with the datagram's size and a tag that's the sender's.
//!
//! **Reassembly is bounded by what it's told.** A datagram larger than a slot's buffer is never started; a
//! fragment that would go past the size its datagram said, or that isn't a whole number of eighths but the
//! last, or that overlaps one already there, ends the datagram, as §5.3 says; and one that comes with
//! another size under the same tag starts it again. A datagram not finished in time is dropped.

use super::iphc::{self, Contexts, Decompressed, Error, IPV6_HEADER};
use crate::ieee802154::frame::Address;

pub const DISPATCH_FRAG1: u8 = 0b1100_0000;
pub const DISPATCH_FRAGN: u8 = 0b1110_0000;
const DISPATCH_FRAG_MASK: u8 = 0b1111_1000;
pub const FRAG1_HEADER: usize = 4;
pub const FRAGN_HEADER: usize = 5;
/// datagram_size is 11 bits.
pub const MAX_DATAGRAM: usize = 2047;

/// A fragment's header, if `data` starts with one: whether it's the first, the size, the tag, and the
/// offset in bytes.
pub fn header(data: &[u8]) -> Option<(bool, usize, u16, usize)> {
    let dispatch = *data.first()? & DISPATCH_FRAG_MASK;
    let first = match dispatch {
        DISPATCH_FRAG1 => true,
        DISPATCH_FRAGN => false,
        _ => return None,
    };
    let size = usize::from(u16::from_be_bytes([data[0] & 0x07, *data.get(1)?]));
    let tag = u16::from_be_bytes([*data.get(2)?, *data.get(3)?]);
    let offset = if first { 0 } else { usize::from(*data.get(4)?) * 8 };
    Some((first, size, tag, offset))
}

fn write_header(out: &mut [u8], first: bool, size: usize, tag: u16, offset: usize) -> usize {
    let size = (size as u16).to_be_bytes();
    out[0] = if first { DISPATCH_FRAG1 } else { DISPATCH_FRAGN } | (size[0] & 0x07);
    out[1] = size[1];
    out[2..4].copy_from_slice(&tag.to_be_bytes());
    if first {
        FRAG1_HEADER
    } else {
        out[4] = (offset / 8) as u8;
        FRAGN_HEADER
    }
}

/// Splits one compressed datagram into frames' payloads of at most `room` bytes each.
pub struct Fragmenter<'a> {
    /// The compressed header.
    header: &'a [u8],
    /// What the compressed header stands for, uncompressed.
    consumed: usize,
    /// The rest of the datagram, after what the header stands for.
    rest: &'a [u8],
    size: usize,
    tag: u16,
    room: usize,
    /// How far through the uncompressed datagram the fragments have got.
    sent: usize,
    whole: bool,
    done: bool,
}

impl<'a> Fragmenter<'a> {
    /// `header` is what [`iphc::compress`] wrote, standing for `consumed` bytes of `datagram`. Fails if a
    /// datagram that needs fragments is too big for them, or `room` too small for any.
    pub fn new(header: &'a [u8], consumed: usize, datagram: &'a [u8], tag: u16, room: usize) -> Result<Self, Error> {
        let rest = datagram.get(consumed..).ok_or(Error::Length)?;
        let whole = header.len() + rest.len() <= room;
        if !whole
            && (datagram.len() > MAX_DATAGRAM || room < FRAG1_HEADER + header.len() + 8 || room < FRAGN_HEADER + 8)
        {
            return Err(Error::Length);
        }
        Ok(Fragmenter {
            header,
            consumed,
            rest,
            size: datagram.len(),
            tag,
            room,
            sent: 0,
            whole,
            done: false,
        })
    }

    /// Writes the next frame's payload, and returns its length, or None when there are no more.
    pub fn next(&mut self, out: &mut [u8]) -> Option<usize> {
        if self.done {
            return None;
        }
        if self.whole {
            self.done = true;
            let length = self.header.len() + self.rest.len();
            out[..self.header.len()].copy_from_slice(self.header);
            out[self.header.len()..length].copy_from_slice(self.rest);
            return Some(length);
        }
        if self.sent == 0 {
            let at = write_header(out, true, self.size, self.tag, 0);
            out[at..at + self.header.len()].copy_from_slice(self.header);
            let at = at + self.header.len();
            // What's covered, uncompressed, has to end on an eighth.
            let covered = (self.consumed + (self.room - at)) & !7;
            let take = covered - self.consumed;
            out[at..at + take].copy_from_slice(&self.rest[..take]);
            self.sent = covered;
            return Some(at + take);
        }
        let from = self.sent - self.consumed;
        let left = self.rest.len() - from;
        let take = left.min((self.room - FRAGN_HEADER) & !7);
        let at = write_header(out, false, self.size, self.tag, self.sent);
        out[at..at + take].copy_from_slice(&self.rest[from..from + take]);
        self.sent += take;
        if self.sent >= self.size {
            self.done = true;
        }
        Some(at + take)
    }
}

#[derive(Clone, Copy)]
struct Key {
    src: Address,
    dst: Address,
    size: u16,
    tag: u16,
}

/// One datagram being put back together.
struct Slot<const SIZE: usize> {
    key: Option<Key>,
    deadline: u64,
    buffer: [u8; SIZE],
    /// Which eighths are there.
    have: [u32; 8],
    received: usize,
    header: Option<Decompressed>,
}

impl<const SIZE: usize> Slot<SIZE> {
    const EMPTY: Self = Slot {
        key: None,
        deadline: 0,
        buffer: [0; SIZE],
        have: [0; 8],
        received: 0,
        header: None,
    };

    fn clear(&mut self) {
        self.key = None;
        self.have = [0; 8];
        self.received = 0;
        self.header = None;
    }

    /// Marks bytes `from..to` as there, and says false if any of them already was.
    fn mark(&mut self, from: usize, to: usize) -> bool {
        let units = from / 8..to.div_ceil(8);
        if units.clone().any(|u| self.have[u / 32] & 1 << (u % 32) != 0) {
            return false;
        }
        for u in units {
            self.have[u / 32] |= 1 << (u % 32);
        }
        self.received += to - from;
        true
    }
}

/// Why a fragment didn't make a datagram.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// Its datagram is bigger than there's room for.
    TooBig,
    /// It doesn't fit the datagram it says it's part of, so the datagram's dropped.
    OutOfBounds,
    /// It overlaps what's there already, so the datagram's dropped.
    Overlap,
    /// Every slot is busy with another datagram.
    NoSlot,
    /// Its header didn't decompress.
    Header(Error),
}

/// Datagrams being put back together, `SLOTS` at once, each up to `SIZE` bytes, at most 2047.
pub struct Reassembler<const SLOTS: usize, const SIZE: usize> {
    slots: [Slot<SIZE>; SLOTS],
}

impl<const SLOTS: usize, const SIZE: usize> Default for Reassembler<SLOTS, SIZE> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const SLOTS: usize, const SIZE: usize> Reassembler<SLOTS, SIZE> {
    const _FITS: () = assert!(SIZE <= MAX_DATAGRAM + 1 && SIZE.div_ceil(8) <= 8 * 32);

    pub const fn new() -> Self {
        #[allow(clippy::let_unit_value)]
        let _ = Self::_FITS;
        Reassembler {
            slots: [const { Slot::EMPTY }; SLOTS],
        }
    }

    /// Drops what's not been finished by its deadline.
    pub fn expire(&mut self, now: u64) {
        for slot in &mut self.slots {
            if slot.key.is_some() && now >= slot.deadline {
                slot.clear();
            }
        }
    }

    /// How many datagrams are part done.
    pub fn in_progress(&self) -> usize {
        self.slots.iter().filter(|s| s.key.is_some()).count()
    }

    /// Takes a fragment, with its header, that came from `src` to `dst`. When it's the last a datagram
    /// needed, gives the datagram, whole, to `done`. `timeout` is how long from `now` a datagram has.
    #[allow(clippy::too_many_arguments)]
    pub fn input(
        &mut self,
        fragment: &[u8],
        src: Address,
        dst: Address,
        contexts: &Contexts,
        now: u64,
        timeout: u64,
        done: impl FnOnce(&[u8]),
    ) -> Result<(), Refused> {
        let (first, size, tag, offset) = header(fragment).ok_or(Refused::OutOfBounds)?;
        if size > SIZE {
            return Err(Refused::TooBig);
        }
        if size < IPV6_HEADER {
            return Err(Refused::OutOfBounds);
        }
        let matches = |k: &Key| k.src == src && k.dst == dst && k.tag == tag;
        // The same tag with another size is another datagram: the old one's given up.
        let index = match self.slots.iter().position(|s| s.key.as_ref().is_some_and(matches)) {
            Some(index) if self.slots[index].key.is_some_and(|k| usize::from(k.size) == size) => index,
            found => {
                let index = match found {
                    Some(index) => index,
                    None => self.slots.iter().position(|s| s.key.is_none()).ok_or(Refused::NoSlot)?,
                };
                let slot = &mut self.slots[index];
                slot.clear();
                slot.key = Some(Key {
                    src,
                    dst,
                    size: size as u16,
                    tag,
                });
                slot.deadline = now + timeout;
                index
            }
        };
        let slot = &mut self.slots[index];
        let result = if first {
            let data = &fragment[FRAG1_HEADER..];
            match iphc::decompress(data, src, dst, contexts, &mut slot.buffer[..size]) {
                Err(error) => Err(Refused::Header(error)),
                Ok(header) => {
                    let rest = &data[header.consumed..];
                    let end = header.written + rest.len();
                    if end > size || (!end.is_multiple_of(8) && end != size) {
                        Err(Refused::OutOfBounds)
                    } else if !slot.mark(0, end) {
                        Err(Refused::Overlap)
                    } else {
                        slot.buffer[header.written..end].copy_from_slice(rest);
                        slot.header = Some(header);
                        Ok(())
                    }
                }
            }
        } else {
            let data = &fragment[FRAGN_HEADER.min(fragment.len())..];
            let end = offset + data.len();
            if end > size || (!end.is_multiple_of(8) && end != size) || data.is_empty() {
                Err(Refused::OutOfBounds)
            } else if !slot.mark(offset, end) {
                Err(Refused::Overlap)
            } else {
                slot.buffer[offset..end].copy_from_slice(data);
                Ok(())
            }
        };
        if result.is_err() {
            slot.clear();
            return result;
        }
        if slot.received == size
            && let Some(header) = slot.header
        {
            let datagram = &mut slot.buffer[..size];
            let finished = iphc::finish(datagram, &header);
            if finished.is_ok() {
                done(datagram);
            }
            slot.clear();
            return finished.map_err(Refused::Header);
        }
        Ok(())
    }
}
