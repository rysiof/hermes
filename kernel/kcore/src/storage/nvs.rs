//! A key-to-value store on flash that survives losing power at any moment, like Zephyr's
//! `subsys/fs/nvs`, whose shape this has. Keys are small numbers. Nothing here keeps a table in RAM,
//! so the only limit on what's stored is the flash, and each read walks the log.
//!
//! **The layout.** Each erase block is a sector. A sector starts with a header holding a sequence
//! number that goes up by one for each sector opened, and the newest is where writing happens. In a
//! sector, values grow up from the header and fixed-size slots describing them grow down from the end:
//!
//! ```text
//! | header | value | value | ...free...  | slot n | ... | slot 1 | slot 0 |
//! ```
//!
//! Sectors form a ring, oldest following newest, with the one after the newest always erased. When the
//! newest fills up the next is opened, whatever is still live in the oldest is copied into it, a slot
//! says that's done, and the oldest is erased. So every sector gets its turn to be erased, static
//! values get moved along with the rest, and wear evens out to within one erase across the ring.
//!
//! **What makes it safe.** A write puts the value down first, and then its slot, whose checksum makes
//! the slot the moment of commitment: until it's all there the write hasn't happened, and once it is
//! the write has. Each piece of flash is programmed once between erases, so this also suits flash
//! whose error correction can't take a second go. What losing power can leave behind:
//!
//! | Where it stops | What's found | What mounting does |
//! |---|---|---|
//! | In a value | Dirty bytes past the last slot's value | Starts the next value after them |
//! | In a slot | A slot that isn't blank and isn't valid, last in its sector | The next write puts a `Skip` after it |
//! | In a new sector's header | A sector after the newest that isn't blank | Erases it |
//! | Copying into a new sector | The newest has no `GcDone`, and the oldest is whole | Erases the new one, and later starts over |
//! | Erasing the oldest | The newest has `GcDone`, and the next isn't blank | Finishes erasing it |
//!
//! **What damage looks like.** Anything read from flash is checked and can only cause an error. A slot
//! that's bad with a good one after it, other than a `Skip`, can't be from losing power, so it's damage.
//! It could have held the newest value of any key, so a read that has to look past it gets
//! [`NvsError::Corrupt`] rather than maybe an old value. It's the same for a missing sector.

use super::{Flash, StorageError};

/// A value's key.
pub type Id = u16;

/// Why an operation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NvsError {
    /// The flash itself failed. Whatever was in progress hasn't happened, or may have if this was
    /// the power going, and the next call tries to pick up the pieces.
    Flash(StorageError),
    /// The flash has nothing recognisable on it. [`Nvs::format`] makes it usable.
    NotFormatted,
    /// There's no value for this key.
    NotFound,
    /// A value's checks failed, or the log is damaged somewhere before it could be found.
    Corrupt,
    /// The value is bigger than a sector can hold, so it could never be written.
    TooBig,
    /// There's no room left for this, even after reclaiming everything possible.
    NoSpace,
    /// The buffer is too small for the value, which is this many bytes.
    BufferTooSmall(usize),
    /// The key is more than the memory lent to this can keep track of.
    IdOutOfRange,
    /// The flash's shape won't do: see [`Nvs::new`].
    BadGeometry,
}

impl From<StorageError> for NvsError {
    fn from(error: StorageError) -> Self {
        Self::Flash(error)
    }
}

/// CRC-32, with a small table because these are short and frequent.
fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    const TABLE: [u32; 16] = {
        let mut table = [0; 16];
        let mut index = 0;
        while index < 16 {
            let mut value = index as u32;
            let mut bit = 0;
            while bit < 4 {
                value = if value & 1 != 0 {
                    value >> 1 ^ 0xedb8_8320
                } else {
                    value >> 1
                };
                bit += 1;
            }
            table[index] = value;
            index += 1;
        }
        table
    };
    for byte in bytes {
        crc = TABLE[((crc ^ u32::from(*byte)) & 15) as usize] ^ crc >> 4;
        crc = TABLE[((crc ^ u32::from(*byte) >> 4) & 15) as usize] ^ crc >> 4;
    }
    crc
}

const CRC_START: u32 = 0xffff_ffff;

const MAGIC: u32 = 0x5356_4e48;
const VERSION: u32 = 1;
const HEADER_BYTES: usize = 24;
const SLOT_BYTES: usize = 20;
const SLOT_MARK: u8 = 0xa5;
/// The most that goes through the stack at once. Also the largest write size that can be handled.
const CHUNK: usize = 64;
/// What a sector needs besides its values. Each write of a value leaves this many slots: for its own,
/// for `GcDone` when it's all copied elsewhere, for a deletion, and one kept blank. So a store that's
/// full of values can always have one deleted, which is the way out of being full.
const RESERVED_SLOTS: usize = 4;
/// What a deletion needs: its slot, and the one kept blank.
const DELETION_SLOTS: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A key's value.
    Data = 1,
    /// A key's value is gone.
    Tombstone = 2,
    /// All that was to be copied into this sector has been.
    GcDone = 3,
    /// The slots just before this were being written when the power went.
    Skip = 4,
}

impl Kind {
    fn from_raw(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Data),
            2 => Some(Self::Tombstone),
            3 => Some(Self::GcDone),
            4 => Some(Self::Skip),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    kind: Kind,
    id: Id,
    /// Where in the sector its value starts.
    offset: usize,
    length: usize,
    data_crc: u32,
}

#[derive(Clone, Copy, Debug)]
enum Slot {
    Blank,
    Bad,
    Entry(Entry),
}

/// How a sector's slots stand, found by walking down them.
#[derive(Clone, Copy, Debug)]
struct Chain {
    /// How many slots are in use, or as good as.
    count: usize,
    /// One past the last byte that a value there is known to use.
    data_end: usize,
    done: bool,
    /// How many at the end are bad: what's there if the power went while one was being written.
    torn: usize,
}

/// Where to write next, in a sector open for writing.
#[derive(Clone, Copy, Debug)]
struct Target {
    sector: usize,
    seq: u32,
    data_end: usize,
    /// Slots used.
    count: usize,
}

/// A value found in the log, however long ago it was written.
#[derive(Clone, Copy, Debug)]
pub struct Found {
    pub id: Id,
    pub length: usize,
    sector: usize,
    offset: usize,
    data_crc: u32,
}

/// What a walk down the log found the end of it to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WalkEnd {
    /// All the way to the oldest.
    Complete,
    /// Stopped by damage, so whatever is older can't be trusted.
    Damaged,
}

/// A place in the log, from the newest back.
#[derive(Clone, Copy)]
struct Cursor {
    /// How many sectors back from the newest.
    depth: usize,
    sector: usize,
    seq: u32,
    /// Slots in this sector not looked at yet.
    remaining: usize,
    /// No entry has been seen in this sector yet, so a bad slot could be from losing power.
    at_end: bool,
    /// The entry just newer than here was a `Skip`, so a bad slot is explained.
    after_skip: bool,
    end: Option<WalkEnd>,
}

/// For going through what's live, with [`Nvs::next_live`].
pub struct LiveCursor(Cursor);

/// A store on flash. `memory` is lent to keep track of keys during a walk, a bit for each. Eight bytes
/// allow keys up to 63, and 8 KiB allows any key.
pub struct Nvs<F: Flash, M: AsMut<[u8]>> {
    flash: F,
    memory: M,
    id_limit: usize,
    sector_size: usize,
    sector_count: usize,
    write_size: usize,
    slot_size: usize,
    header_size: usize,
    /// The newest sector, and where writing has got to in it.
    target: Target,
    /// How many slots at the end of the newest sector want a `Skip` after them.
    torn: usize,
    /// Mounted, and nothing has gone wrong since.
    ready: bool,
    /// The smallest value that's been refused after going right round the ring, since anything last
    /// changed. Trying again would wear the flash out and come to the same thing.
    refused: Option<usize>,
}

const NO_SECTOR: Target = Target {
    sector: 0,
    seq: 0,
    data_end: 0,
    count: 0,
};

impl<F: Flash, M: AsMut<[u8]>> Nvs<F, M> {
    /// Prepares to use a flash, or a piece of one, of at least two erase blocks. Writes have to be 64
    /// bytes or less, and a block has to hold a header, four slots and a little room. Nothing is
    /// touched until [`Nvs::mount`].
    pub fn new(flash: F, mut memory: M) -> Result<Self, NvsError> {
        let geometry = flash.geometry();
        let write_size = geometry.write_size;
        if write_size == 0 || write_size > CHUNK || geometry.erase_size == 0 {
            return Err(NvsError::BadGeometry);
        }
        let header_size = HEADER_BYTES.next_multiple_of(write_size);
        let slot_size = SLOT_BYTES.next_multiple_of(write_size);
        let sector_count = geometry.size / geometry.erase_size;
        if sector_count < 2
            || !geometry.erase_size.is_multiple_of(write_size)
            || geometry.erase_size <= header_size + RESERVED_SLOTS * slot_size
        {
            return Err(NvsError::BadGeometry);
        }
        let id_limit = memory.as_mut().len().saturating_mul(8).min(usize::from(Id::MAX) + 1);
        Ok(Self {
            flash,
            memory,
            id_limit,
            sector_size: geometry.erase_size,
            sector_count,
            write_size,
            slot_size,
            header_size,
            target: NO_SECTOR,
            torn: 0,
            ready: false,
            refused: None,
        })
    }

    pub fn flash_mut(&mut self) -> &mut F {
        &mut self.flash
    }

    /// Gives the flash and the memory back.
    pub fn release(self) -> (F, M) {
        (self.flash, self.memory)
    }

    /// The largest value that can be stored, which is what fits in a sector.
    pub fn max_value(&self) -> usize {
        self.sector_size - self.header_size - RESERVED_SLOTS * self.slot_size
    }

    fn next_sector(&self, sector: usize) -> usize {
        (sector + 1) % self.sector_count
    }

    fn sector_back(&self, sector: usize, depth: usize) -> usize {
        (sector + self.sector_count - depth % self.sector_count) % self.sector_count
    }

    fn base(&self, sector: usize) -> usize {
        sector * self.sector_size
    }

    fn slot_offset(&self, index: usize) -> Option<usize> {
        let below = (index + 1).checked_mul(self.slot_size)?;
        let offset = self.sector_size.checked_sub(below)?;
        (offset >= self.header_size).then_some(offset)
    }

    fn align_up(&self, value: usize) -> usize {
        value.next_multiple_of(self.write_size)
    }

    fn slot_crc(&self, seq: u32, offset: usize, bytes: &[u8]) -> u32 {
        let crc = crc32_update(CRC_START, &seq.to_le_bytes());
        let crc = crc32_update(crc, &(offset as u32).to_le_bytes());
        crc32_update(crc, bytes)
    }

    fn read_slot(&mut self, sector: usize, seq: u32, offset: usize) -> Result<Slot, NvsError> {
        let mut bytes = [0; CHUNK];
        let slot = &mut bytes[..self.slot_size];
        self.flash.read(self.base(sector) + offset, slot)?;
        if slot.iter().all(|byte| *byte == 0xff) {
            return Ok(Slot::Blank);
        }
        let stored = u32::from_le_bytes([slot[16], slot[17], slot[18], slot[19]]);
        let body = &bytes[..16];
        if self.slot_crc(seq, offset, body) != stored || body[1] != SLOT_MARK {
            return Ok(Slot::Bad);
        }
        let Some(kind) = Kind::from_raw(body[0]) else {
            return Ok(Slot::Bad);
        };
        let start = u32::from_le_bytes([body[4], body[5], body[6], body[7]]) as usize;
        let length = u32::from_le_bytes([body[8], body[9], body[10], body[11]]) as usize;
        let entry = Entry {
            kind,
            id: Id::from_le_bytes([body[2], body[3]]),
            offset: start,
            length,
            data_crc: u32::from_le_bytes([body[12], body[13], body[14], body[15]]),
        };
        // A value has to be in the part of the sector for values, below its own slot.
        let in_range = start >= self.header_size
            && start.is_multiple_of(self.write_size)
            && start.checked_add(length).is_some_and(|end| end <= offset);
        if kind == Kind::Data && !in_range {
            return Ok(Slot::Bad);
        }
        if kind != Kind::Data && length != 0 {
            return Ok(Slot::Bad);
        }
        Ok(Slot::Entry(entry))
    }

    /// The sequence number a sector's header gives, if it's a good header.
    fn read_header(&mut self, sector: usize) -> Result<Option<u32>, NvsError> {
        let mut bytes = [0; HEADER_BYTES];
        self.flash.read(self.base(sector), &mut bytes)?;
        let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let good = word(0) == MAGIC
            && word(4) == VERSION
            && word(8) as usize == self.sector_size
            && word(12) as usize == self.write_size
            && word(20) == crc32_update(CRC_START, &bytes[..20]);
        Ok(good.then(|| word(16)))
    }

    fn write_header(&mut self, sector: usize, seq: u32) -> Result<(), NvsError> {
        let mut bytes = [0xff; CHUNK];
        let header = &mut bytes[..HEADER_BYTES];
        header[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        header[4..8].copy_from_slice(&VERSION.to_le_bytes());
        header[8..12].copy_from_slice(&(self.sector_size as u32).to_le_bytes());
        header[12..16].copy_from_slice(&(self.write_size as u32).to_le_bytes());
        header[16..20].copy_from_slice(&seq.to_le_bytes());
        let crc = crc32_update(CRC_START, &bytes[..20]);
        bytes[20..24].copy_from_slice(&crc.to_le_bytes());
        self.flash.write(self.base(sector), &bytes[..self.header_size])?;
        Ok(())
    }

    /// Walks down a sector's slots to where they end.
    fn chain(&mut self, sector: usize, seq: u32) -> Result<Chain, NvsError> {
        let mut chain = Chain {
            count: 0,
            data_end: self.header_size,
            done: false,
            torn: 0,
        };
        while let Some(offset) = self.slot_offset(chain.count) {
            // Past here the slots would be on top of values.
            if offset < chain.data_end {
                break;
            }
            match self.read_slot(sector, seq, offset)? {
                Slot::Blank => break,
                Slot::Bad => chain.torn += 1,
                Slot::Entry(entry) => {
                    chain.torn = 0;
                    match entry.kind {
                        Kind::Data => chain.data_end = chain.data_end.max(self.align_up(entry.offset + entry.length)),
                        Kind::GcDone => chain.done = true,
                        Kind::Tombstone | Kind::Skip => {}
                    }
                }
            }
            chain.count += 1;
        }
        Ok(chain)
    }

    fn is_blank(&mut self, sector: usize) -> Result<bool, NvsError> {
        let mut chunk = [0; CHUNK];
        for start in (0..self.sector_size).step_by(CHUNK) {
            let piece = &mut chunk[..CHUNK.min(self.sector_size - start)];
            self.flash.read(self.base(sector) + start, piece)?;
            if piece.iter().any(|byte| *byte != 0xff) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn erase(&mut self, sector: usize) -> Result<(), NvsError> {
        self.flash.erase(self.base(sector), self.sector_size)?;
        Ok(())
    }

    /// Where a value could next go: past anything that's been written there, even what no slot
    /// mentions, which would be a value that was still being written when the power went.
    fn clear_data_end(&mut self, sector: usize, from: usize, count: usize) -> Result<usize, NvsError> {
        // Up to the top of the first free slot, as that's as far as a value can have gone.
        let Some(limit) = self.slot_offset(count).map(|offset| offset + self.slot_size) else {
            return Ok(self.sector_size);
        };
        let mut end = from;
        let mut chunk = [0; CHUNK];
        let mut start = from;
        while start < limit {
            let piece = &mut chunk[..CHUNK.min(limit - start)];
            self.flash.read(self.base(sector) + start, piece)?;
            if let Some(last) = piece.iter().rposition(|byte| *byte != 0xff) {
                end = start + last + 1;
            }
            start += piece.len();
        }
        Ok(self.align_up(end))
    }

    /// Finds the newest sector and finishes whatever was going on when the power went. This is the
    /// only way to start, and is safe to lose power in, as there's nothing here that isn't a step
    /// of something that can be started again.
    pub fn mount(&mut self) -> Result<(), NvsError> {
        self.ready = false;
        loop {
            let mut newest: Option<(usize, u32)> = None;
            for sector in 0..self.sector_count {
                if let Some(seq) = self.read_header(sector)?
                    && newest.is_none_or(|(_, best)| seq > best)
                {
                    newest = Some((sector, seq));
                }
            }
            let Some((sector, seq)) = newest else {
                return Err(NvsError::NotFormatted);
            };
            // There's nothing a sequence number could do after this, and flash wouldn't last this long.
            if seq == u32::MAX {
                return Err(NvsError::Corrupt);
            }
            let chain = self.chain(sector, seq)?;
            let after = self.next_sector(sector);
            let after_blank = self.is_blank(after)?;
            // Copying was cut short only if the sector it's copied from is really still there, as it's
            // erased only once the slot saying it's finished is written. Otherwise there's nothing to be
            // lost: this sector was young, or that slot has been damaged, and what's in it is the only
            // copy. Anything else that's next is a new sector's torn header, or an erase unfinished.
            if !chain.done
                && seq as usize >= self.sector_count
                && self.read_header(after)? == Some(seq - (self.sector_count as u32 - 1))
            {
                self.erase(sector)?;
                continue;
            }
            if !after_blank {
                self.erase(after)?;
            }
            let data_end = self.clear_data_end(sector, chain.data_end, chain.count)?;
            self.target = Target {
                sector,
                seq,
                data_end,
                count: chain.count,
            };
            self.torn = chain.torn;
            self.ready = true;
            return Ok(());
        }
    }

    /// Starts a new, empty store, wiping out what's there. Losing power in here leaves something
    /// [`Nvs::mount`] says is `NotFormatted`, or an empty store.
    pub fn format(&mut self) -> Result<(), NvsError> {
        self.ready = false;
        for sector in 0..self.sector_count {
            if !self.is_blank(sector)? {
                self.erase(sector)?;
            }
        }
        self.write_header(0, 1)?;
        self.mount()
    }

    /// Mounts, and if there's nothing here that makes sense, starts a new store.
    pub fn mount_or_format(&mut self) -> Result<(), NvsError> {
        match self.mount() {
            Err(NvsError::NotFormatted) => self.format(),
            other => other,
        }
    }

    /// Mounted, or picking up after a failure, which from here looks the same as losing power.
    fn ensure_ready(&mut self) -> Result<(), NvsError> {
        if self.ready { Ok(()) } else { self.mount() }
    }

    fn start_walk(&self) -> Cursor {
        Cursor {
            depth: 0,
            sector: self.target.sector,
            seq: self.target.seq,
            remaining: self.target.count,
            at_end: true,
            after_skip: false,
            end: None,
        }
    }

    /// How many sectors the log should be at the moment. All of them but the blank one, once it has
    /// been round, and before that as many as have been opened.
    fn chain_length(&self) -> usize {
        (self.target.seq as usize).min(self.sector_count - 1)
    }

    /// The next entry back that says something about a key, or `None` at the end of the log.
    fn walk(&mut self, cursor: &mut Cursor) -> Result<Option<(Entry, usize)>, NvsError> {
        while cursor.end.is_none() {
            if cursor.remaining == 0 {
                cursor.depth += 1;
                if cursor.depth >= self.chain_length() {
                    cursor.end = Some(WalkEnd::Complete);
                    return Ok(None);
                }
                let sector = self.sector_back(self.target.sector, cursor.depth);
                let seq = self.target.seq - cursor.depth as u32;
                if self.read_header(sector)? != Some(seq) {
                    cursor.end = Some(WalkEnd::Damaged);
                    return Ok(None);
                }
                cursor.sector = sector;
                cursor.seq = seq;
                cursor.remaining = self.chain(sector, seq)?.count;
                cursor.at_end = true;
                cursor.after_skip = false;
                continue;
            }
            cursor.remaining -= 1;
            let Some(offset) = self.slot_offset(cursor.remaining) else {
                cursor.end = Some(WalkEnd::Damaged);
                return Ok(None);
            };
            match self.read_slot(cursor.sector, cursor.seq, offset)? {
                Slot::Blank | Slot::Bad => {
                    if !cursor.at_end && !cursor.after_skip {
                        cursor.end = Some(WalkEnd::Damaged);
                        return Ok(None);
                    }
                }
                Slot::Entry(entry) => {
                    cursor.at_end = false;
                    cursor.after_skip = entry.kind == Kind::Skip;
                    if matches!(entry.kind, Kind::Data | Kind::Tombstone) {
                        return Ok(Some((entry, cursor.depth)));
                    }
                }
            }
        }
        Ok(None)
    }

    fn found(&self, entry: &Entry, sector: usize) -> Found {
        Found {
            id: entry.id,
            length: entry.length,
            sector,
            offset: entry.offset,
            data_crc: entry.data_crc,
        }
    }

    /// The latest word on a key.
    fn find(&mut self, id: Id) -> Result<Option<Found>, NvsError> {
        self.ensure_ready()?;
        let mut cursor = self.start_walk();
        while let Some((entry, _)) = self.walk(&mut cursor)? {
            if entry.id == id {
                return Ok((entry.kind == Kind::Data).then(|| self.found(&entry, cursor.sector)));
            }
        }
        if cursor.end == Some(WalkEnd::Damaged) {
            return Err(NvsError::Corrupt);
        }
        Ok(None)
    }

    /// How long a key's value is.
    pub fn length(&mut self, id: Id) -> Result<usize, NvsError> {
        self.find(id)?.map(|found| found.length).ok_or(NvsError::NotFound)
    }

    /// Reads a key's value, and returns how long it is.
    pub fn read(&mut self, id: Id, buffer: &mut [u8]) -> Result<usize, NvsError> {
        let found = self.find(id)?.ok_or(NvsError::NotFound)?;
        self.read_found(&found, buffer)
    }

    /// Reads a value that's been found. It's checked, so what comes back is what was written.
    pub fn read_found(&mut self, found: &Found, buffer: &mut [u8]) -> Result<usize, NvsError> {
        let target = buffer
            .get_mut(..found.length)
            .ok_or(NvsError::BufferTooSmall(found.length))?;
        self.flash.read(self.base(found.sector) + found.offset, target)?;
        if crc32_update(CRC_START, target) != found.data_crc {
            return Err(NvsError::Corrupt);
        }
        Ok(found.length)
    }

    fn matches_stored(&mut self, found: &Found, value: &[u8]) -> Result<bool, NvsError> {
        if found.length != value.len() || found.data_crc != crc32_update(CRC_START, value) {
            return Ok(false);
        }
        let mut chunk = [0; CHUNK];
        for (index, piece) in value.chunks(CHUNK).enumerate() {
            let stored = &mut chunk[..piece.len()];
            self.flash
                .read(self.base(found.sector) + found.offset + index * CHUNK, stored)?;
            if stored != piece {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Stores a value. By the time this returns `Ok` it'll survive anything but damage. If it returns
    /// an error, or the power goes first, the old value is still there. It can take a while, if it's
    /// time to reclaim space. A value the same as what's there writes nothing, to save the flash.
    pub fn write(&mut self, id: Id, value: &[u8]) -> Result<(), NvsError> {
        if usize::from(id) >= self.id_limit {
            return Err(NvsError::IdOutOfRange);
        }
        if value.len() > self.max_value() {
            return Err(NvsError::TooBig);
        }
        match self.find(id) {
            Ok(Some(found)) => {
                if self.matches_stored(&found, value)? {
                    return Ok(());
                }
            }
            Ok(None) | Err(NvsError::Corrupt) => {}
            Err(error) => return Err(error),
        }
        self.append(Kind::Data, id, value)
    }

    /// Removes a key's value. Not there to start with is fine.
    pub fn delete(&mut self, id: Id) -> Result<(), NvsError> {
        if usize::from(id) >= self.id_limit {
            return Err(NvsError::IdOutOfRange);
        }
        match self.find(id) {
            Ok(None) => Ok(()),
            Ok(Some(_)) | Err(NvsError::Corrupt) => self.append(Kind::Tombstone, id, &[]),
            Err(error) => Err(error),
        }
    }

    /// Whether anything's wrong with the log that it couldn't have got from losing power.
    pub fn damaged(&mut self) -> Result<bool, NvsError> {
        self.ensure_ready()?;
        let mut cursor = self.start_walk();
        while self.walk(&mut cursor)?.is_some() {}
        Ok(cursor.end == Some(WalkEnd::Damaged))
    }

    /// Whether there's room for this in the newest sector, with its slot, and one blank after that, so
    /// that an unfinished value can never be taken for slots.
    fn fits(&self, kind: Kind, length: usize) -> bool {
        let Some(top) = self
            .slot_offset(self.target.count)
            .map(|offset| offset + self.slot_size)
        else {
            return false;
        };
        let reserved = if kind == Kind::Data {
            RESERVED_SLOTS
        } else {
            DELETION_SLOTS
        };
        let slots = (reserved + usize::from(self.torn != 0)) * self.slot_size;
        self.target.data_end + self.align_up(length) + slots <= top
    }

    fn write_slot(&mut self, target: &mut Target, kind: Kind, entry: Entry) -> Result<(), NvsError> {
        let Some(offset) = self.slot_offset(target.count) else {
            return Err(NvsError::NoSpace);
        };
        let mut bytes = [0xff; CHUNK];
        bytes[0] = kind as u8;
        bytes[1] = SLOT_MARK;
        bytes[2..4].copy_from_slice(&entry.id.to_le_bytes());
        bytes[4..8].copy_from_slice(&(entry.offset as u32).to_le_bytes());
        bytes[8..12].copy_from_slice(&(entry.length as u32).to_le_bytes());
        bytes[12..16].copy_from_slice(&entry.data_crc.to_le_bytes());
        let crc = self.slot_crc(target.seq, offset, &bytes[..16]);
        bytes[16..20].copy_from_slice(&crc.to_le_bytes());
        self.flash
            .write(self.base(target.sector) + offset, &bytes[..self.slot_size])?;
        target.count += 1;
        Ok(())
    }

    /// Writes whole write units, with what's left of the last filled out in ones so it stays as erased.
    fn write_value(&mut self, sector: usize, offset: usize, value: &[u8]) -> Result<(), NvsError> {
        let mut chunk = [0xff; CHUNK];
        let whole = CHUNK - CHUNK % self.write_size;
        for (index, piece) in value.chunks(whole).enumerate() {
            let size = self.align_up(piece.len());
            chunk[..piece.len()].copy_from_slice(piece);
            chunk[piece.len()..size].fill(0xff);
            self.flash
                .write(self.base(sector) + offset + index * whole, &chunk[..size])?;
        }
        Ok(())
    }

    fn append(&mut self, kind: Kind, id: Id, value: &[u8]) -> Result<(), NvsError> {
        let result = self.append_inner(kind, id, value);
        // Anything from the flash leaves things unknown, so start from what's there next time.
        if matches!(result, Err(NvsError::Flash(_))) {
            self.ready = false;
        }
        result
    }

    fn append_inner(&mut self, kind: Kind, id: Id, value: &[u8]) -> Result<(), NvsError> {
        // Each of these reclaims a sector, and if the whole lot has gone round, there's no more to get.
        let mut turns = 0;
        while !self.fits(kind, value.len()) {
            if kind == Kind::Data {
                let refused = self.refused.is_some_and(|refused| value.len() >= refused);
                if turns == 0 && (refused || !self.room_after_reclaiming(value.len())?) {
                    return Err(NvsError::NoSpace);
                }
            }
            if turns == self.sector_count {
                self.refused = Some(value.len());
                return Err(NvsError::NoSpace);
            }
            self.rotate()?;
            turns += 1;
        }
        let mut target = self.target;
        if self.torn != 0 {
            let skip = Entry {
                kind: Kind::Skip,
                id: 0,
                offset: 0,
                length: 0,
                data_crc: 0,
            };
            self.write_slot(&mut target, Kind::Skip, skip)?;
            self.torn = 0;
            self.target = target;
        }
        let entry = Entry {
            kind,
            id,
            offset: target.data_end,
            length: value.len(),
            data_crc: crc32_update(CRC_START, value),
        };
        self.write_value(target.sector, target.data_end, value)?;
        self.write_slot(&mut target, kind, entry)?;
        target.data_end += self.align_up(value.len());
        self.target = target;
        self.refused = None;
        Ok(())
    }

    fn seen_reset(&mut self) {
        self.memory.as_mut().fill(0);
    }

    /// Notes a key, and says if it's the first time. A key too big to note counts as seen, since the
    /// memory lent can't tell, and only flash from elsewhere can have one.
    fn seen_first(&mut self, id: Id) -> bool {
        let index = usize::from(id);
        if index >= self.id_limit {
            return false;
        }
        let (byte, bit) = (index / 8, 1 << (index % 8));
        let memory = self.memory.as_mut();
        let first = memory[byte] & bit == 0;
        memory[byte] |= bit;
        first
    }

    /// How much what's live takes, in the form it takes when copied.
    fn live_size(&mut self) -> Result<Option<usize>, NvsError> {
        self.seen_reset();
        let mut cursor = self.start_walk();
        let mut size = 0;
        while let Some((entry, _)) = self.walk(&mut cursor)? {
            if self.seen_first(entry.id) && entry.kind == Kind::Data {
                size += self.align_up(entry.length) + self.slot_size;
            }
        }
        Ok((cursor.end == Some(WalkEnd::Complete)).then_some(size))
    }

    /// Whether going round the ring could ever make room, which it can't if the sectors are all full
    /// of what's live, and if not, going round would only wear them out to no purpose.
    fn room_after_reclaiming(&mut self, length: usize) -> Result<bool, NvsError> {
        let Some(live) = self.live_size()? else {
            return Ok(true);
        };
        let each = self.max_value();
        let wanted = live + self.align_up(length) + self.slot_size;
        Ok(wanted <= each * (self.sector_count - 1))
    }

    /// Opens the next sector, moves what's live out of the oldest and erases it.
    fn rotate(&mut self) -> Result<(), NvsError> {
        let new_sector = self.next_sector(self.target.sector);
        let source = self.next_sector(new_sector);
        let new_seq = self.target.seq.checked_add(1).ok_or(NvsError::Corrupt)?;
        self.write_header(new_sector, new_seq)?;
        let mut target = Target {
            sector: new_sector,
            seq: new_seq,
            data_end: self.header_size,
            count: 0,
        };
        // Until it's been round the ring there's nothing to move, and the walk ends before it gets to
        // anything that isn't there, so this is the same whatever the age of the store.
        let source_depth = self.sector_count - 2;
        let source_in_log = self.target.seq as usize >= self.sector_count - 1;
        if source_in_log {
            self.seen_reset();
            let mut cursor = self.start_walk();
            while let Some((entry, depth)) = self.walk(&mut cursor)? {
                let first = self.seen_first(entry.id);
                if depth == source_depth && first && entry.kind == Kind::Data {
                    self.copy_value(cursor.sector, &entry, &mut target)?;
                }
            }
        }
        let done = Entry {
            kind: Kind::GcDone,
            id: 0,
            offset: 0,
            length: 0,
            data_crc: 0,
        };
        self.write_slot(&mut target, Kind::GcDone, done)?;
        if !self.is_blank(source)? {
            self.erase(source)?;
        }
        self.target = target;
        self.torn = 0;
        Ok(())
    }

    /// Moves a value as it stands, checksum and all, so that a value that's gone bad still says so.
    fn copy_value(&mut self, from_sector: usize, entry: &Entry, target: &mut Target) -> Result<(), NvsError> {
        let at = target.data_end;
        let whole = CHUNK - CHUNK % self.write_size;
        let mut chunk = [0xff; CHUNK];
        let mut done = 0;
        while done < entry.length {
            let size = whole.min(entry.length - done);
            self.flash
                .read(self.base(from_sector) + entry.offset + done, &mut chunk[..size])?;
            let rounded = self.align_up(size);
            chunk[size..rounded].fill(0xff);
            self.flash
                .write(self.base(target.sector) + at + done, &chunk[..rounded])?;
            done += size;
        }
        let copied = Entry { offset: at, ..*entry };
        self.write_slot(target, Kind::Data, copied)?;
        target.data_end = at + self.align_up(entry.length);
        Ok(())
    }

    /// Starts going through what's live, newest first.
    pub fn live(&mut self) -> Result<LiveCursor, NvsError> {
        self.ensure_ready()?;
        self.seen_reset();
        Ok(LiveCursor(self.start_walk()))
    }

    /// The next key with a value, which [`Nvs::read_found`] can read. Nothing can be written in
    /// between, which the borrow can't stop, so the cursor doesn't outlive the walk in any useful way
    /// if it happens. If the log turns out to be damaged, what's older can't be believed, and the end
    /// of the walk is an error rather than `None`.
    pub fn next_live(&mut self, cursor: &mut LiveCursor) -> Result<Option<Found>, NvsError> {
        while let Some((entry, _)) = self.walk(&mut cursor.0)? {
            if self.seen_first(entry.id) && entry.kind == Kind::Data {
                return Ok(Some(self.found(&entry, cursor.0.sector)));
            }
        }
        if cursor.0.end == Some(WalkEnd::Damaged) {
            return Err(NvsError::Corrupt);
        }
        Ok(None)
    }
}

#[cfg(test)]
#[path = "nvs_tests.rs"]
mod tests;
