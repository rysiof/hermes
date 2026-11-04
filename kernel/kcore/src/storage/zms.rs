//! Zephyr Memory Storage: a key-to-value store on flash for 32-bit keys, in ZMS's own layout, which
//! survives losing power at any moment. Like [`super::nvs`], nothing is kept in RAM but where writing
//! happens, so each read walks the log from the newest entry back.
//!
//! **The layout**, as Zephyr's `subsys/kvss/zms` has it with `ZMS_ID_64BIT` off. The partition is a ring
//! of sectors. In each, allocation table entries (ATEs) of 16 bytes grow down from the end, and data
//! grows up from the start:
//!
//! ```text
//! | data | data | ...free... | ATE n | ... | ATE 0 | close ATE | empty ATE |
//! ```
//!
//! An ATE is `crc8 | cycle_cnt | len (u16) | id (u32) | 8 bytes`, little-endian, with the CRC-8
//! (polynomial 7, seed 0xff) over everything after its first byte. A value of up to 8 bytes is kept in
//! the ATE itself; a longer one is in the sector's data, and the 8 bytes are its offset and its CRC-32.
//! The last ATE of a sector, the *empty ATE*, is written once the sector's been erased: its `len` is
//! 0xffff and its 8 bytes are the times the sector's been erased and `version | magic 0x42 << 8 |
//! format << 16`. Its `cycle_cnt` is the sector's: an ATE whose cycle doesn't match its sector's is
//! left over from before, which is what lets ZMS reuse a sector without erasing it on memories that
//! don't need to. The one before it, the *close ATE*, is written when the sector's full, with the
//! offset of the sector's last ATE, so that a walk can jump from one sector to the one before.
//!
//! **Writing** puts the data down first, then its ATE, whose CRC makes it the moment of commitment.
//! When a sector's full it's closed, the next is opened, and what's still live in the sector after
//! that, the oldest, is copied into it: *garbage collection*. A *GC done* ATE (id 0xffffffff, len 0)
//! then says so, and the oldest is erased and given a new empty ATE. Deleting writes an ATE of length
//! 0. What losing power can leave behind, and what mounting does:
//!
//! | Where it stops | What's found | What mounting does |
//! |---|---|---|
//! | In data | Bytes past the last ATE's data | Starts the next data after the last good ATE's |
//! | In an ATE | An ATE whose CRC fails, last in its sector | Skips it: the next ATE goes below it |
//! | In closing a sector | An open sector, its next one not closed | Carries on writing in it |
//! | Copying into a new sector | The oldest is closed, and the newest has no GC done | Erases the newest and collects again |
//! | Erasing the oldest | The newest has GC done, the next is closed | Erases the next and gives it its empty ATE |
//!
//! **Where this differs from Zephyr's.** Data CRCs are always written and checked, as with
//! `ZMS_DATA_CRC`, and the same value written again writes nothing, as with `ZMS_NO_DOUBLE_WRITE`.
//! There's no lookup cache, so finding a key walks the log. On flash that has to be erased, a sector's
//! unused ATEs aren't filled with junk when it's closed, as they're erased already and nothing stale can
//! be in them. A close ATE has to point within its own sector to be believed. Finding where writing
//! goes on after a reset looks at every ATE of the sector, the first below the close ATE's place too,
//! where Zephyr's starts one lower: the first may be the only one whose data says where data ends. A
//! sector with nothing in it gets its GC done ATE when it's mounted, and the sector being written gets
//! its empty ATE again if losing power left it without one. Data whose ATE never got written
//! is stepped over rather than written on again, and a close ATE torn by losing power, which can't be
//! written again, closes its sector all the same, with its last ATE found by looking: on NOR flash,
//! Zephyr's would program both a second time. Flash that writes in
//! place, such as RRAM, is [`Options::needs_erase`] false, and then nothing is ever erased, and cycle
//! counts alone tell what's current.

use super::{Flash, StorageError};
use crate::crc::{crc8_ccitt, crc32_ieee, crc32_ieee_update};

/// A value's key.
pub type Id = u32;

/// The key of a sector's own ATEs, which nothing else may use.
pub const HEAD_ID: Id = u32::MAX;

/// Values up to this long are kept in their ATE, with no data of their own.
pub const DATA_IN_ATE: usize = 8;

const ATE_BYTES: usize = 16;
/// The most that goes through the stack at once. Also the largest write size that can be handled.
const BLOCK: usize = 32;
const VERSION: u32 = 1;
const MAGIC: u32 = 0x42;
const FORMAT_32BIT: u32 = 0;
/// A sector needs room for the close, empty and GC done ATEs, one for a deletion and one for a value.
const MIN_ATES: u32 = 5;
const SECTOR_SHIFT: u32 = 32;
const OFFSET_MASK: u64 = 0xffff_ffff;
const ERASED: u8 = 0xff;

/// Why an operation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ZmsError {
    /// The flash itself failed. Whatever was in progress hasn't happened, or may have if this was the
    /// power going, and the next mount picks up the pieces.
    Flash(StorageError),
    /// Every sector is closed and none says it's ZMS's: not something this can use. [`Zms::clear`] or
    /// [`Zms::mount_force`] makes it usable.
    NotFormatted,
    /// It's ZMS, of a version this doesn't know.
    UnsupportedVersion,
    /// The write position holds an entry that isn't a deletion where only one could be: damage.
    Damaged,
    /// There's no value for this key.
    NotFound,
    /// A value's data failed its CRC.
    Corrupt,
    /// The value is longer than a sector can take, or than 65535 bytes.
    TooBig,
    /// There's no room left, even after collecting every sector.
    NoSpace,
    /// The flash's shape won't do: see [`Zms::new`].
    BadGeometry,
    /// It hasn't been mounted.
    NotMounted,
}

impl From<StorageError> for ZmsError {
    fn from(error: StorageError) -> Self {
        Self::Flash(error)
    }
}

/// How a store is laid out on its flash.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Options {
    /// A multiple of the erase size. Zero means the erase size.
    pub sector_size: usize,
    /// Whether the flash has to be erased before it can be written, as NOR flash does. If not, nothing's
    /// ever erased, and the flash's writes must replace whatever's there.
    pub needs_erase: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sector_size: 0,
            needs_erase: true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Ate {
    crc8: u8,
    cycle: u8,
    len: u16,
    id: Id,
    data: [u8; 8],
}

impl Ate {
    fn zeroed() -> Self {
        Self {
            crc8: 0,
            cycle: 0,
            len: 0,
            id: 0,
            data: [0; 8],
        }
    }

    fn erased() -> Self {
        Self {
            crc8: ERASED,
            cycle: ERASED,
            len: u16::MAX,
            id: u32::MAX,
            data: [ERASED; 8],
        }
    }

    fn word(&self, index: usize) -> u32 {
        u32::from_le_bytes(self.data[index * 4..index * 4 + 4].try_into().unwrap())
    }

    fn set_word(&mut self, index: usize, value: u32) {
        self.data[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// Where its data is in its sector, or for an empty ATE, how many times the sector's been erased.
    fn offset(&self) -> u32 {
        self.word(0)
    }

    /// Its data's CRC-32, or for an empty ATE, what kind of store this is.
    fn data_crc(&self) -> u32 {
        self.word(1)
    }

    fn metadata(&self) -> u32 {
        self.word(1)
    }

    fn to_bytes(self) -> [u8; ATE_BYTES] {
        let mut bytes = [0; ATE_BYTES];
        bytes[0] = self.crc8;
        bytes[1] = self.cycle;
        bytes[2..4].copy_from_slice(&self.len.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.id.to_le_bytes());
        bytes[8..].copy_from_slice(&self.data);
        bytes
    }

    fn from_bytes(bytes: &[u8; ATE_BYTES]) -> Self {
        Self {
            crc8: bytes[0],
            cycle: bytes[1],
            len: u16::from_le_bytes([bytes[2], bytes[3]]),
            id: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            data: bytes[8..].try_into().unwrap(),
        }
    }

    fn computed_crc(&self) -> u8 {
        crc8_ccitt(0xff, &self.to_bytes()[1..])
    }

    fn seal(&mut self) {
        self.crc8 = self.computed_crc();
    }

    fn crc_ok(&self) -> bool {
        self.computed_crc() == self.crc8
    }
}

fn sector_of(addr: u64) -> u32 {
    (addr >> SECTOR_SHIFT) as u32
}

fn offset_of(addr: u64) -> u32 {
    (addr & OFFSET_MASK) as u32
}

fn base_of(addr: u64) -> u64 {
    addr & !OFFSET_MASK
}

fn sector_addr(sector: u32) -> u64 {
    u64::from(sector) << SECTOR_SHIFT
}

fn version_of(metadata: u32) -> u32 {
    metadata & 0xff
}

fn magic_of(metadata: u32) -> u32 {
    metadata >> 8 & 0xff
}

fn format_of(metadata: u32) -> u32 {
    metadata >> 16 & 0xf
}

/// A place in a walk over every live value, from the newest back. See [`Zms::next_live`].
#[derive(Clone, Copy, Debug)]
pub struct LiveCursor {
    walk: u64,
    end: u64,
    exhausted: bool,
    sector: Option<u32>,
    cycle: u8,
}

/// A store on a flash device, which it owns while it has it.
pub struct Zms<F: Flash> {
    flash: F,
    sector_size: u32,
    sector_count: u32,
    write_size: usize,
    ate_size: u32,
    needs_erase: bool,
    /// Where the next ATE goes.
    ate_wra: u64,
    /// Where the next data goes, in the same sector.
    data_wra: u64,
    sector_cycle: u8,
    ready: bool,
    /// A sector whose close ATE was torn: its number, cycle and erase count, and where its last ATE is.
    torn_close: Option<(u32, u8, u32, u32)>,
}

impl<F: Flash> Zms<F> {
    /// A store over the whole of `flash`, with sectors of its erase size, not yet mounted. There have to
    /// be at least two sectors, each with room for five ATEs, and writes of at most 32 bytes.
    pub fn new(flash: F) -> Result<Self, ZmsError> {
        Self::with_options(flash, Options::default())
    }

    /// As [`Zms::new`], laid out as `options` say.
    pub fn with_options(flash: F, options: Options) -> Result<Self, ZmsError> {
        let geometry = flash.geometry();
        let sector_size = if options.sector_size == 0 {
            geometry.erase_size
        } else {
            options.sector_size
        };
        let write_size = geometry.write_size;
        if write_size == 0 || write_size > BLOCK || !write_size.is_power_of_two() {
            return Err(ZmsError::BadGeometry);
        }
        let ate_size = ATE_BYTES.next_multiple_of(write_size);
        if sector_size == 0
            || sector_size > u32::MAX as usize
            || (options.needs_erase && (geometry.erase_size == 0 || !sector_size.is_multiple_of(geometry.erase_size)))
            || sector_size < MIN_ATES as usize * ate_size
            || !sector_size.is_multiple_of(ate_size)
        {
            return Err(ZmsError::BadGeometry);
        }
        let sector_count = geometry.size / sector_size;
        if sector_count < 2 || sector_count > u32::MAX as usize {
            return Err(ZmsError::BadGeometry);
        }
        Ok(Self {
            flash,
            sector_size: sector_size as u32,
            sector_count: sector_count as u32,
            write_size,
            ate_size: ate_size as u32,
            needs_erase: options.needs_erase,
            ate_wra: 0,
            data_wra: 0,
            sector_cycle: 0,
            ready: false,
            torn_close: None,
        })
    }

    /// Gives the flash back.
    pub fn release(self) -> F {
        self.flash
    }

    /// The flash, for tests that need to look at it or damage it.
    pub fn flash_mut(&mut self) -> &mut F {
        &mut self.flash
    }

    pub fn sector_count(&self) -> usize {
        self.sector_count as usize
    }

    pub fn sector_size(&self) -> usize {
        self.sector_size as usize
    }

    // Addresses, sizes and plain flash access.

    fn al_size(&self, len: usize) -> u32 {
        len.next_multiple_of(self.write_size) as u32
    }

    fn flash_offset(&self, addr: u64) -> usize {
        sector_of(addr) as usize * self.sector_size as usize + offset_of(addr) as usize
    }

    fn empty_ate_addr(&self, addr: u64) -> u64 {
        base_of(addr) + u64::from(self.sector_size - self.ate_size)
    }

    fn close_ate_addr(&self, addr: u64) -> u64 {
        base_of(addr) + u64::from(self.sector_size - 2 * self.ate_size)
    }

    /// Writes `data`, the end of it padded to a whole write unit with what erased flash holds.
    fn al_write(&mut self, addr: u64, data: &[u8]) -> Result<(), ZmsError> {
        if data.is_empty() {
            return Ok(());
        }
        let offset = self.flash_offset(addr);
        let whole = data.len() / self.write_size * self.write_size;
        if whole > 0 {
            self.flash.write(offset, &data[..whole])?;
        }
        if whole < data.len() {
            let mut buffer = [ERASED; BLOCK];
            let rest = &data[whole..];
            buffer[..rest.len()].copy_from_slice(rest);
            self.flash.write(offset + whole, &buffer[..self.write_size])?;
        }
        Ok(())
    }

    fn read_at(&mut self, addr: u64, buffer: &mut [u8]) -> Result<(), ZmsError> {
        let offset = self.flash_offset(addr);
        self.flash.read(offset, buffer)?;
        Ok(())
    }

    fn read_ate(&mut self, addr: u64) -> Result<Ate, ZmsError> {
        let mut bytes = [0; ATE_BYTES];
        self.read_at(addr, &mut bytes)?;
        Ok(Ate::from_bytes(&bytes))
    }

    fn write_ate(&mut self, ate: &Ate) -> Result<(), ZmsError> {
        self.al_write(self.ate_wra, &ate.to_bytes())?;
        self.ate_wra -= u64::from(self.ate_size);
        Ok(())
    }

    fn write_data(&mut self, data: &[u8]) -> Result<(), ZmsError> {
        self.al_write(self.data_wra, data)?;
        self.data_wra += u64::from(self.al_size(data.len()));
        Ok(())
    }

    /// Whether flash at `addr` holds `data`.
    fn flash_equals(&mut self, mut addr: u64, data: &[u8]) -> Result<bool, ZmsError> {
        let mut buffer = [0; BLOCK];
        for piece in data.chunks(BLOCK) {
            self.read_at(addr, &mut buffer[..piece.len()])?;
            if buffer[..piece.len()] != *piece {
                return Ok(false);
            }
            addr += piece.len() as u64;
        }
        Ok(true)
    }

    fn flash_is(&mut self, mut addr: u64, value: u8, mut len: usize) -> Result<bool, ZmsError> {
        let mut buffer = [0; BLOCK];
        while len > 0 {
            let step = len.min(BLOCK);
            self.read_at(addr, &mut buffer[..step])?;
            if buffer[..step].iter().any(|byte| *byte != value) {
                return Ok(false);
            }
            len -= step;
            addr += step as u64;
        }
        Ok(true)
    }

    /// Copies data from elsewhere to where data's written next.
    fn move_block(&mut self, mut addr: u64, mut len: usize) -> Result<(), ZmsError> {
        let mut buffer = [0; BLOCK];
        while len > 0 {
            let step = len.min(BLOCK);
            self.read_at(addr, &mut buffer[..step])?;
            self.write_data(&buffer[..step])?;
            len -= step;
            addr += step as u64;
        }
        Ok(())
    }

    /// Erases a sector, if this kind of flash is ever erased, and checks that it took.
    fn erase_sector(&mut self, addr: u64) -> Result<(), ZmsError> {
        if !self.needs_erase {
            return Ok(());
        }
        let addr = base_of(addr);
        let offset = self.flash_offset(addr);
        self.flash.erase(offset, self.sector_size as usize)?;
        if !self.flash_is(addr, ERASED, self.sector_size as usize)? {
            return Err(ZmsError::Flash(StorageError::Device));
        }
        Ok(())
    }

    // What makes an ATE believable.

    fn ate_valid_in(&self, ate: &Ate, cycle: u8) -> bool {
        ate.cycle == cycle && ate.crc_ok()
    }

    fn ate_valid(&self, ate: &Ate) -> bool {
        self.ate_valid_in(ate, self.sector_cycle)
    }

    /// Whether an entry for a value at `at` is to be believed: a valid ATE, with nothing in the unused
    /// bytes of a value kept in it, and for a longer value, data that's in its sector below its ATE and
    /// matches its CRC-32. An ATE torn by losing power passes its CRC-8 one time in 256; what it
    /// describes is checked as well, so that it's taken as never written, and the value before it is
    /// found instead.
    fn entry_valid(&mut self, ate: &Ate, at: u64, cycle: u8) -> Result<bool, ZmsError> {
        if !self.ate_valid_in(ate, cycle) {
            return Ok(false);
        }
        let len = usize::from(ate.len);
        if ate.id == HEAD_ID {
            return Ok(true);
        }
        if len <= DATA_IN_ATE {
            return Ok(ate.data[len..].iter().all(|byte| *byte == 0));
        }
        let end = u64::from(ate.offset()) + u64::from(self.al_size(len));
        if end + u64::from(self.ate_size) > u64::from(offset_of(at)) {
            return Ok(false);
        }
        let mut buffer = [0; BLOCK];
        let mut crc = 0;
        let mut from = base_of(at) + u64::from(ate.offset());
        let mut left = len;
        while left > 0 {
            let step = left.min(BLOCK);
            self.read_at(from, &mut buffer[..step])?;
            crc = crc32_ieee_update(crc, &buffer[..step]);
            from += step as u64;
            left -= step;
        }
        Ok(crc == ate.data_crc())
    }

    fn close_ate_valid(&self, ate: &Ate) -> bool {
        self.ate_valid_in(ate, ate.cycle)
            && ate.len == 0
            && ate.id == HEAD_ID
            && ate.offset() <= self.sector_size - 2 * self.ate_size
            && (self.sector_size - ate.offset()).is_multiple_of(self.ate_size)
    }

    fn empty_ate_valid(&self, ate: &Ate) -> bool {
        self.ate_valid_in(ate, ate.cycle) && ate.len == 0xffff && ate.id == HEAD_ID
    }

    fn gc_done_ate_valid(&self, ate: &Ate) -> bool {
        self.ate_valid_in(ate, ate.cycle) && ate.len == 0 && ate.id == HEAD_ID
    }

    fn sector_closed(&self, empty: &Ate, close: &Ate) -> bool {
        self.empty_ate_valid(empty) && self.close_ate_valid(close) && empty.cycle == close.cycle
    }

    /// The empty and close ATEs of the sector `addr` is in.
    fn sector_header(&mut self, addr: u64) -> Result<(Ate, Ate), ZmsError> {
        let close_addr = self.close_ate_addr(addr);
        let close = self.read_ate(close_addr)?;
        let empty = self.read_ate(close_addr + u64::from(self.ate_size))?;
        Ok((empty, close))
    }

    /// Whether the sector `addr` is in is closed, with its header.
    ///
    /// On flash that's erased, a close ATE that's neither valid nor erased is one the power went in
    /// the middle of writing. It can't be written again, so the sector is taken as closed, with its last
    /// ATE found by looking, as mounting would, and what it says is remembered until it's erased.
    fn closed_sector(&mut self, addr: u64) -> Result<(bool, Ate, Ate), ZmsError> {
        let (empty, close) = self.sector_header(addr)?;
        if self.sector_closed(&empty, &close) {
            return Ok((true, empty, close));
        }
        if !self.needs_erase || !self.empty_ate_valid(&empty) || close.to_bytes().iter().all(|byte| *byte == ERASED) {
            return Ok((false, empty, close));
        }
        let key = (sector_of(addr), empty.cycle, empty.offset());
        let offset = match self.torn_close {
            Some((sector, cycle, erased, offset)) if (sector, cycle, erased) == key => offset,
            _ => {
                let (last, _) = self.last_ate_in(self.close_ate_addr(addr), empty.cycle)?;
                let offset = offset_of(last);
                self.torn_close = Some((key.0, key.1, key.2, offset));
                offset
            }
        };
        let mut derived = Ate::erased();
        derived.id = HEAD_ID;
        derived.len = 0;
        derived.cycle = empty.cycle;
        derived.set_word(0, offset);
        derived.seal();
        Ok((true, empty, derived))
    }

    /// The sector's cycle count, if it has a valid empty ATE.
    fn sector_cycle_of(&mut self, addr: u64) -> Result<Option<u8>, ZmsError> {
        let empty = self.read_ate(self.empty_ate_addr(addr))?;
        Ok(self.empty_ate_valid(&empty).then_some(empty.cycle))
    }

    /// How many times the sector's been erased, if it has a valid empty ATE.
    fn full_sector_cycle_of(&mut self, addr: u64) -> Result<Option<u32>, ZmsError> {
        let empty = self.read_ate(self.empty_ate_addr(addr))?;
        if !self.empty_ate_valid(&empty) {
            return Ok(None);
        }
        Ok(Some(if empty.offset() == 0 && empty.cycle > 0 {
            u32::from(empty.cycle)
        } else {
            empty.offset()
        }))
    }

    fn cycle_on_sector_change(
        &mut self,
        addr: u64,
        previous: &mut Option<u32>,
        cycle: &mut u8,
    ) -> Result<(), ZmsError> {
        if *previous != Some(sector_of(addr)) {
            *cycle = self.sector_cycle_of(addr)?.unwrap_or(0);
        }
        Ok(())
    }

    // Writing.

    fn write_entry(&mut self, id: Id, data: &[u8]) -> Result<(), ZmsError> {
        let mut ate = Ate::zeroed();
        ate.id = id;
        ate.len = data.len() as u16;
        ate.cycle = self.sector_cycle;
        if data.len() > DATA_IN_ATE {
            ate.set_word(1, crc32_ieee(data));
            ate.set_word(0, offset_of(self.data_wra));
        } else {
            ate.data[..data.len()].copy_from_slice(data);
        }
        ate.seal();
        if data.len() > DATA_IN_ATE {
            self.write_data(data)?;
        }
        self.write_ate(&ate)
    }

    /// The cycle count a sector gets next: one more, but never the same as what its close ATE has,
    /// or a sector interrupted on its way to being reused could pass for a closed one.
    fn next_cycle(&mut self, addr: u64, cycle: u8) -> Result<u8, ZmsError> {
        let close = self.read_ate(self.close_ate_addr(addr))?;
        let mut cycle = cycle.wrapping_add(1);
        if close.cycle == cycle {
            cycle = cycle.wrapping_add(1);
        }
        Ok(cycle)
    }

    fn add_empty_ate(&mut self, addr: u64, previous_full_cycle: u32) -> Result<(), ZmsError> {
        let addr = base_of(addr);
        let mut ate = Ate::zeroed();
        ate.id = HEAD_ID;
        ate.len = 0xffff;
        ate.set_word(1, VERSION | MAGIC << 8 | FORMAT_32BIT << 16);
        let cycle = self.sector_cycle_of(addr)?.unwrap_or(0);
        ate.cycle = self.next_cycle(addr, cycle)?;
        ate.set_word(0, previous_full_cycle.wrapping_add(1));
        ate.seal();
        let saved = self.ate_wra;
        self.ate_wra = self.empty_ate_addr(addr);
        let result = self.write_ate(&ate);
        self.ate_wra = saved;
        result
    }

    fn add_gc_done_ate(&mut self) -> Result<(), ZmsError> {
        let mut ate = Ate::erased();
        ate.id = HEAD_ID;
        ate.len = 0;
        ate.set_word(0, offset_of(self.data_wra));
        ate.cycle = self.sector_cycle;
        ate.seal();
        self.write_ate(&ate)
    }

    fn sector_advance(&self, addr: &mut u64) {
        *addr += sector_addr(1);
        if sector_of(*addr) == self.sector_count {
            *addr -= sector_addr(self.sector_count);
        }
    }

    /// Closes the sector being written, with the offset of its last ATE, and moves on to the next.
    fn sector_close(&mut self) -> Result<(), ZmsError> {
        let mut close = Ate::erased();
        close.id = HEAD_ID;
        close.len = 0;
        close.set_word(0, offset_of(self.ate_wra + u64::from(self.ate_size)));
        close.cycle = self.sector_cycle;
        if !self.needs_erase {
            // Whatever's left in the unused ATEs is from an earlier cycle, and would be believed again
            // 256 cycles from now: it's overwritten with what isn't an ATE at all.
            let junk = Ate::erased();
            while offset_of(self.ate_wra) != 0 && self.ate_wra >= self.data_wra {
                self.write_ate(&junk)?;
            }
        }
        self.ate_wra = self.close_ate_addr(self.ate_wra);
        close.seal();
        self.write_ate(&close)?;
        self.sector_advance_wra();
        self.sector_cycle = self.sector_cycle_of(self.ate_wra)?.unwrap_or(0);
        self.data_wra = base_of(self.ate_wra);
        Ok(())
    }

    fn sector_advance_wra(&mut self) {
        let mut addr = self.ate_wra;
        self.sector_advance(&mut addr);
        self.ate_wra = addr;
    }

    // Walking the log.

    /// Steps back from the ATE at `addr` to the one before it, which may be in the sector before.
    fn prev_addr(&mut self, addr: &mut u64) -> Result<(), ZmsError> {
        *addr += u64::from(self.ate_size);
        if offset_of(*addr) != self.sector_size - 2 * self.ate_size {
            return Ok(());
        }
        if sector_of(*addr) == 0 {
            *addr += sector_addr(self.sector_count - 1);
        } else {
            *addr -= sector_addr(1);
        }
        let (closed, _, close) = self.closed_sector(*addr)?;
        if !closed {
            // The beginning of the log.
            *addr = self.ate_wra;
            return Ok(());
        }
        *addr = base_of(*addr) + u64::from(close.offset());
        Ok(())
    }

    fn prev_ate(&mut self, addr: &mut u64) -> Result<Ate, ZmsError> {
        let ate = self.read_ate(*addr)?;
        self.prev_addr(addr)?;
        Ok(ate)
    }

    /// The newest valid ATE for `id`, walking back from `start` until `end`, and where it is.
    fn find_ate(&mut self, id: Id, start: u64, end: u64) -> Result<Option<(Ate, u64)>, ZmsError> {
        let mut walk = start;
        if walk == self.ate_wra {
            // That's where the next ATE goes, not one that's there.
            self.prev_addr(&mut walk)?;
            if walk == end {
                return Ok(None);
            }
        }
        let mut previous_sector = None;
        let mut cycle = 0;
        loop {
            let at = walk;
            let ate = self.prev_ate(&mut walk)?;
            if ate.id == id {
                self.cycle_on_sector_change(at, &mut previous_sector, &mut cycle)?;
                if self.entry_valid(&ate, at, cycle)? {
                    return Ok(Some((ate, at)));
                }
                previous_sector = Some(sector_of(at));
            }
            if walk == end {
                return Ok(None);
            }
        }
    }

    /// Finds the end of what's written in the sector whose close ATE is at `addr`: where the next ATE
    /// and the next data go.
    fn recover_last_ate(&mut self, addr: u64) -> Result<(u64, u64), ZmsError> {
        self.last_ate_in(addr, self.sector_cycle)
    }

    /// The lowest valid ATE of the sector whose close ATE is at `addr`, for ATEs of this cycle, and the
    /// end of the data the ATEs say is there.
    fn last_ate_in(&mut self, addr: u64, cycle: u8) -> Result<(u64, u64), ZmsError> {
        // Every ATE below the close ATE's place, the first one too: it may be the only one with data.
        let mut last = addr - u64::from(self.ate_size);
        let mut ate_end = last;
        let mut data_end = base_of(addr);
        let mut data_wra = data_end;
        while ate_end > data_end {
            let ate = self.read_ate(ate_end)?;
            if self.entry_valid(&ate, ate_end, cycle)? {
                last = ate_end;
                if usize::from(ate.len) > DATA_IN_ATE {
                    // Data grows up and ATEs down, and one that breaks either rule isn't believed.
                    let end_offset = u64::from(ate.offset()) + u64::from(self.al_size(usize::from(ate.len)));
                    if ate.offset() >= offset_of(data_end)
                        && end_offset <= u64::from(offset_of(ate_end)) - u64::from(self.ate_size)
                    {
                        data_end = base_of(data_end) + end_offset;
                        data_wra = data_end;
                    }
                }
            }
            ate_end -= u64::from(self.ate_size);
        }
        Ok((last, data_wra))
    }

    /// Collects the sector after the one just opened, the oldest, into it, and erases it.
    fn gc(&mut self) -> Result<(), ZmsError> {
        match self.sector_cycle_of(self.ate_wra)? {
            Some(cycle) => self.sector_cycle = cycle,
            None => {
                self.erase_sector(self.ate_wra)?;
                self.add_empty_ate(self.ate_wra, 0)?;
                self.sector_cycle = self
                    .sector_cycle_of(self.ate_wra)?
                    .ok_or(ZmsError::Flash(StorageError::Device))?;
            }
        }
        let previous_cycle = self.sector_cycle;
        let mut sector = base_of(self.ate_wra);
        self.sector_advance(&mut sector);
        let gc_end = sector + u64::from(self.sector_size - self.ate_size);
        let (closed, empty, close) = self.closed_sector(gc_end)?;
        if closed {
            self.sector_cycle = empty.cycle;
            let stop = gc_end - 2 * u64::from(self.ate_size);
            let mut gc_addr = sector + u64::from(close.offset());
            loop {
                let gc_prev = gc_addr;
                let mut ate = self.prev_ate(&mut gc_addr)?;
                if ate.len != 0 && self.entry_valid(&ate, gc_prev, self.sector_cycle)? {
                    // Copied only if it's the newest for its key, and not a deletion.
                    let newest = self.find_ate(ate.id, self.ate_wra, self.ate_wra)?;
                    if newest.is_none_or(|(_, at)| at == gc_prev) {
                        if usize::from(ate.len) > DATA_IN_ATE {
                            let data = base_of(gc_prev) + u64::from(ate.offset());
                            ate.set_word(0, offset_of(self.data_wra));
                            self.move_block(data, usize::from(ate.len))?;
                        }
                        ate.cycle = previous_cycle;
                        ate.seal();
                        self.write_ate(&ate)?;
                    }
                }
                if gc_prev == stop {
                    break;
                }
            }
        }
        self.sector_cycle = previous_cycle;
        self.add_gc_done_ate()?;
        let full_cycle = self.full_sector_cycle_of(sector)?.unwrap_or(0);
        self.erase_sector(sector)?;
        self.add_empty_ate(sector, full_cycle)
    }

    /// Erases every sector and gives each its empty ATE. The store has to be mounted again after.
    fn wipe(&mut self) -> Result<(), ZmsError> {
        for sector in 0..self.sector_count {
            let addr = sector_addr(sector);
            let full_cycle = self.full_sector_cycle_of(addr)?.unwrap_or(0);
            self.erase_sector(addr)?;
            self.add_empty_ate(addr, full_cycle)?;
        }
        Ok(())
    }

    /// Finds the sector being written, and finishes whatever losing power interrupted.
    fn init(&mut self) -> Result<(), ZmsError> {
        let mut addr = 0;
        let mut closed_sectors = 0;
        let mut magic_found = false;
        let mut index = 0;
        while index < self.sector_count {
            addr = self.close_ate_addr(sector_addr(index));
            let (closed, empty, _) = self.closed_sector(addr)?;
            self.sector_cycle = empty.cycle;
            if format_of(empty.metadata()) != FORMAT_32BIT {
                index += 1;
                continue;
            }
            if closed {
                closed_sectors += 1;
                if magic_of(empty.metadata()) == MAGIC {
                    magic_found = true;
                    if version_of(empty.metadata()) != VERSION {
                        return Err(ZmsError::UnsupportedVersion);
                    }
                }
                self.sector_advance(&mut addr);
                let (closed, empty, _) = self.closed_sector(addr)?;
                self.sector_cycle = empty.cycle;
                if !closed {
                    // An open sector after a closed one: this is where writing happens.
                    break;
                }
            }
            index += 1;
        }
        if closed_sectors == self.sector_count && !magic_found {
            return Err(ZmsError::NotFormatted);
        }
        if index == self.sector_count {
            // Nothing's closed, so it's the first sector in use, unless the last one has ATEs.
            let first = self.read_ate(addr - u64::from(self.ate_size))?;
            if !self.ate_valid(&first) {
                self.sector_advance(&mut addr);
            }
            let (empty, _) = self.sector_header(addr)?;
            if format_of(empty.metadata()) == FORMAT_32BIT && self.empty_ate_valid(&empty) {
                if magic_of(empty.metadata()) == MAGIC && version_of(empty.metadata()) != VERSION {
                    return Err(ZmsError::UnsupportedVersion);
                }
            } else {
                self.erase_sector(addr)?;
                self.add_empty_ate(addr, 0)?;
            }
            self.sector_cycle = self.sector_cycle_of(addr)?.unwrap_or(0);
        } else if self.sector_cycle_of(addr)?.is_none() {
            // The sector opened last never got all of its empty ATE: the power went while it was being
            // erased or given one, before anything else could go in it. That's done again.
            self.erase_sector(addr)?;
            self.add_empty_ate(addr, 0)?;
            self.sector_cycle = self.sector_cycle_of(addr)?.unwrap_or(0);
        }
        let (ate_wra, data_wra) = self.recover_last_ate(addr)?;
        self.ate_wra = ate_wra;
        self.data_wra = data_wra;
        // The next ATE goes in the first place below the last valid one that's free.
        while self.ate_wra >= self.data_wra {
            let ate = self.read_ate(self.ate_wra)?;
            let free = if self.needs_erase {
                ate.to_bytes().iter().all(|byte| *byte == ERASED)
            } else {
                !self.ate_valid(&ate)
            };
            if free {
                break;
            }
            // The last place in a sector is only ever for a deletion.
            if self.ate_wra == self.data_wra && ate.len != 0 {
                return Err(ZmsError::Damaged);
            }
            self.ate_wra -= u64::from(self.ate_size);
        }
        if self.needs_erase {
            self.skip_dirty_data()?;
        }
        let result = self.finish_gc();
        if result.is_ok() && offset_of(self.ate_wra) == self.sector_size - 3 * self.ate_size {
            // A sector with nothing in it yet gets its GC done, so that collecting into it later has room.
            self.add_gc_done_ate()?;
        }
        result
    }

    /// Data whose ATE never got written leaves bytes programmed past the last ATE's data, and on flash
    /// that has to be erased they can't be written again. The next data goes after them.
    fn skip_dirty_data(&mut self) -> Result<(), ZmsError> {
        let mut buffer = [0; BLOCK];
        let mut at = self.data_wra;
        let mut clean_from = self.data_wra;
        while at < self.ate_wra {
            let step = ((self.ate_wra - at) as usize).min(BLOCK);
            self.read_at(at, &mut buffer[..step])?;
            if let Some(last) = buffer[..step].iter().rposition(|byte| *byte != ERASED) {
                clean_from = at + last as u64 + 1;
            }
            at += step as u64;
        }
        let unit = self.write_size as u64;
        self.data_wra = clean_from.div_ceil(unit) * unit;
        Ok(())
    }

    /// The sector after the one being written is normally empty. If it's closed, collecting it was
    /// interrupted: either it got as far as the GC done ATE, and only erasing is left, or not, and
    /// it all starts again.
    fn finish_gc(&mut self) -> Result<(), ZmsError> {
        let mut addr = self.close_ate_addr(self.ate_wra);
        self.sector_advance(&mut addr);
        let (closed, empty, _) = self.closed_sector(addr)?;
        if !closed {
            return Ok(());
        }
        self.sector_cycle = empty.cycle;
        let mut look = self.ate_wra + u64::from(self.ate_size);
        let mut done = false;
        while offset_of(look) < self.sector_size - 2 * self.ate_size {
            let ate = self.read_ate(look)?;
            if self.gc_done_ate_valid(&ate) {
                done = true;
                break;
            }
            look += u64::from(self.ate_size);
        }
        if done {
            let mut next = base_of(self.ate_wra);
            self.sector_advance(&mut next);
            let full_cycle = self.full_sector_cycle_of(next)?.unwrap_or(0);
            self.erase_sector(next)?;
            return self.add_empty_ate(next, full_cycle);
        }
        let full_cycle = self.full_sector_cycle_of(self.ate_wra)?.unwrap_or(0);
        self.erase_sector(self.ate_wra)?;
        self.add_empty_ate(self.ate_wra, full_cycle)?;
        self.ate_wra = base_of(self.ate_wra) + u64::from(self.sector_size - 3 * self.ate_size);
        self.data_wra = base_of(self.ate_wra);
        self.gc()
    }

    // The interface.

    /// Mounts what's on the flash, finishing whatever losing power interrupted. Flash with nothing
    /// recognisable on it, all erased or all zeroes, is started afresh; only flash in which every sector
    /// is closed and none is ZMS's is refused, with [`ZmsError::NotFormatted`].
    pub fn mount(&mut self) -> Result<(), ZmsError> {
        self.ready = false;
        self.init()?;
        self.ready = true;
        Ok(())
    }

    /// As [`Zms::mount`], but if that fails, the flash is wiped and mounted again.
    pub fn mount_force(&mut self) -> Result<(), ZmsError> {
        self.ready = false;
        if self.init().is_err() {
            self.wipe()?;
            self.init()?;
        }
        self.ready = true;
        Ok(())
    }

    /// Erases everything. The store has to be mounted again after.
    pub fn clear(&mut self) -> Result<(), ZmsError> {
        self.ready = false;
        self.wipe()
    }

    fn check_ready(&self) -> Result<(), ZmsError> {
        if self.ready { Ok(()) } else { Err(ZmsError::NotMounted) }
    }

    /// Writes a value, replacing any there was. Once this returns it's kept, and if the power goes
    /// first, the old value or the new one is found after, and nothing else. Writing what's there
    /// already writes nothing. An empty value is a deletion.
    pub fn write(&mut self, id: Id, data: &[u8]) -> Result<usize, ZmsError> {
        self.check_ready()?;
        if id == HEAD_ID {
            return Err(ZmsError::TooBig);
        }
        if data.len() > (self.sector_size - 5 * self.ate_size) as usize || data.len() > usize::from(u16::MAX) {
            return Err(ZmsError::TooBig);
        }
        let len = data.len();
        match self.find_ate(id, self.ate_wra, self.ate_wra)? {
            Some((ate, at)) => {
                if len == 0 {
                    if ate.len == 0 {
                        return Ok(0);
                    }
                } else if len == usize::from(ate.len) {
                    let same = if len <= DATA_IN_ATE {
                        ate.data[..len] == *data
                    } else {
                        self.flash_equals(base_of(at) + u64::from(ate.offset()), data)?
                    };
                    if same {
                        return Ok(len);
                    }
                }
            }
            None if len == 0 => return Ok(0),
            None => {}
        }
        let required = if len == 0 {
            0
        } else if len > DATA_IN_ATE {
            u64::from(self.al_size(len) + self.ate_size)
        } else {
            u64::from(self.ate_size)
        };
        for _ in 0..self.sector_count {
            // The first place in a sector is never for an ATE, and the second only for a deletion,
            // so that a full store can always have something deleted.
            if offset_of(self.ate_wra) != 0
                && self.ate_wra >= self.data_wra + required
                && (offset_of(self.ate_wra - u64::from(self.ate_size)) != 0 || len == 0)
            {
                self.write_entry(id, data)?;
                return Ok(len);
            }
            self.sector_close()?;
            self.gc()?;
        }
        Err(ZmsError::NoSpace)
    }

    /// Deletes a value. Not there to start with is fine.
    pub fn delete(&mut self, id: Id) -> Result<(), ZmsError> {
        self.write(id, &[]).map(drop)
    }

    /// Reads a value, the newest unless `back` says how many writes back to go, into `buffer` if
    /// there's one. Returns its whole length. Only when all of it is read is its CRC checked.
    pub fn read_hist(&mut self, id: Id, buffer: Option<&mut [u8]>, back: u32) -> Result<usize, ZmsError> {
        self.check_ready()?;
        let mut walk = self.ate_wra;
        let mut found = None;
        let mut count = 0;
        while count <= back {
            match self.find_ate(id, walk, self.ate_wra)? {
                Some((ate, at)) => {
                    count += 1;
                    found = Some((ate, at));
                    let mut before = at;
                    self.prev_addr(&mut before)?;
                    walk = before;
                    if walk == self.ate_wra {
                        break;
                    }
                }
                None => break,
            }
        }
        let Some((ate, at)) = found else {
            return Err(ZmsError::NotFound);
        };
        if ate.len == 0 || count <= back {
            return Err(ZmsError::NotFound);
        }
        let len = usize::from(ate.len);
        if len <= DATA_IN_ATE {
            if let Some(buffer) = buffer {
                let take = len.min(buffer.len());
                buffer[..take].copy_from_slice(&ate.data[..take]);
            }
            return Ok(len);
        }
        if let Some(buffer) = buffer {
            let take = len.min(buffer.len());
            self.read_at(base_of(at) + u64::from(ate.offset()), &mut buffer[..take])?;
            if take == len && crc32_ieee(&buffer[..len]) != ate.data_crc() {
                return Err(ZmsError::Corrupt);
            }
        }
        Ok(len)
    }

    /// Reads a value into `buffer`, and returns how much of it that is: all of it, or as much as fits.
    pub fn read(&mut self, id: Id, buffer: &mut [u8]) -> Result<usize, ZmsError> {
        let len = self.read_hist(id, Some(buffer), 0)?;
        Ok(len.min(buffer.len()))
    }

    /// How long a value is, without reading it.
    pub fn length(&mut self, id: Id) -> Result<usize, ZmsError> {
        self.read_hist(id, None, 0)
    }

    fn free_in(&self, data_wra: u32, ate_wra: u32) -> usize {
        if ate_wra < 2 * self.ate_size || ate_wra < data_wra + self.ate_size {
            return 0;
        }
        let free = (ate_wra - data_wra - self.ate_size) as usize;
        free.max(DATA_IN_ATE)
    }

    /// How many bytes could still be written, if every sector were collected: an estimate, as each
    /// value needs an ATE besides.
    pub fn calc_free_space(&mut self) -> Result<usize, ZmsError> {
        self.check_ready()?;
        let mut step = self.ate_wra;
        let mut cycle = self.sector_cycle;
        let mut free = 0;
        let mut remaining = self.sector_count - 1;
        loop {
            let mut data_wra = 0;
            let mut ate_wra = self.sector_size - 4 * self.ate_size;
            let close = self.close_ate_addr(step);
            while step < close {
                let ate = self.read_ate(step)?;
                if ate.id != HEAD_ID && ate.len != 0 && self.entry_valid(&ate, step, cycle)? {
                    let newer = self.find_ate(ate.id, self.ate_wra, step)?;
                    if newer.is_none() {
                        if usize::from(ate.len) > DATA_IN_ATE {
                            data_wra += self.al_size(usize::from(ate.len));
                        }
                        ate_wra = ate_wra.saturating_sub(self.ate_size);
                    }
                }
                step += u64::from(self.ate_size);
            }
            free += self.free_in(data_wra, ate_wra);
            remaining -= 1;
            if remaining == 0 {
                return Ok(free);
            }
            if sector_of(step) == 0 {
                step += sector_addr(self.sector_count - 1);
            } else {
                step -= sector_addr(1);
            }
            let (closed, _, close) = self.closed_sector(step)?;
            if closed {
                step = base_of(step) + u64::from(close.offset());
                cycle = close.cycle;
            }
        }
    }

    /// Room left in the sector being written.
    pub fn active_sector_free_space(&self) -> Result<usize, ZmsError> {
        self.check_ready()?;
        Ok(self.free_in(offset_of(self.data_wra), offset_of(self.ate_wra)))
    }

    /// Closes the sector being written and collects the next, as a full one would be.
    pub fn sector_use_next(&mut self) -> Result<(), ZmsError> {
        self.check_ready()?;
        self.sector_close()?;
        self.gc()
    }

    /// How many times a sector's been erased, as its empty ATE says, if it has one.
    pub fn sector_cycles(&mut self, sector: usize) -> Result<Option<u32>, ZmsError> {
        self.check_ready()?;
        if sector >= self.sector_count as usize {
            return Err(ZmsError::BadGeometry);
        }
        self.full_sector_cycle_of(sector_addr(sector as u32))
    }

    /// Starts a walk over every live value, newest first.
    pub fn live(&self) -> Result<LiveCursor, ZmsError> {
        self.check_ready()?;
        Ok(LiveCursor {
            walk: self.ate_wra,
            end: self.ate_wra,
            exhausted: false,
            sector: None,
            cycle: 0,
        })
    }

    /// The next live value of a walk: its key and length, once per key, and never a deleted one.
    /// The store mustn't be written in between.
    pub fn next_live(&mut self, cursor: &mut LiveCursor) -> Result<Option<(Id, usize)>, ZmsError> {
        self.check_ready()?;
        while !cursor.exhausted {
            if cursor.walk == cursor.end {
                self.prev_addr(&mut cursor.walk)?;
                if cursor.walk == cursor.end {
                    cursor.exhausted = true;
                    break;
                }
            }
            let at = cursor.walk;
            let ate = self.prev_ate(&mut cursor.walk)?;
            if cursor.walk == cursor.end {
                cursor.exhausted = true;
            }
            if ate.id == HEAD_ID {
                continue;
            }
            let mut sector = cursor.sector;
            self.cycle_on_sector_change(at, &mut sector, &mut cursor.cycle)?;
            cursor.sector = Some(sector_of(at));
            if ate.len == 0 || !self.entry_valid(&ate, at, cursor.cycle)? {
                continue;
            }
            if self.find_ate(ate.id, cursor.end, at)?.is_some() {
                // A newer one has been or will be seen.
                continue;
            }
            return Ok(Some((ate.id, usize::from(ate.len))));
        }
        Ok(None)
    }
}

#[cfg(test)]
#[path = "zms_tests.rs"]
pub(crate) mod tests;
