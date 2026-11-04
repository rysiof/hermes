//! littlefs, in its own on-disk format, version 2.1: a filesystem for flash that survives losing power
//! at any moment, and that the host's littlefs (the C library, through littlefs-python) reads and
//! writes too.
//!
//! **The layout.** Everything about files and directories is in metadata pairs: two erase blocks, each
//! a log of commits, of which the one with the newer revision count is current. A commit is tags and
//! their data, ended by a CRC, and appending one is how anything changes. When a block fills, what's
//! live in it is compacted into the other block of the pair, which is erased first; the old block
//! stays readable until the new one's commit is whole. Blocks 0 and 1 are the superblock's pair, which
//! is also the root directory. A directory too big for one pair goes on in another, by a tail pointer,
//! and every pair in the filesystem is on one list of tails. Files of up to [`Lfs::inline_max`] bytes
//! live in their directory's pair; bigger ones are skip lists of blocks, written copy-on-write, so a
//! file's new contents only become its contents in the commit that points to them.
//!
//! **What makes it safe.** Nothing is ever changed in place. A commit only counts once its CRC reads
//! back right, and a block is only appended to if a forward CRC, written with the last commit, says
//! what follows is still as it was when erased. What spans two pairs is made safe by global state, a
//! few bits that every commit can change: a rename between directories notes the entry to delete from
//! the old one in the same commit that adds it to the new one, and anything that changes the list of
//! pairs notes that it may leave an orphan. Mounting, or the first write after it, finishes either.
//!
//! **Wear.** A pair whose revision count reaches a multiple of `block_cycles` moves to fresh blocks,
//! and data blocks are allocated in a sweep across the whole device from a random start, so wear
//! spreads over all of it.
//!
//! **What's left out.** User attributes can't be set or read here, though those that the C library
//! wrote are kept through compactions and renames. Bad blocks aren't relocated: a program that reads
//! back wrong is an error. littlefs 1's format isn't read. There's no `lfs_fs_grow` or `lfs_fs_gc`.
//!
//! There's no allocation: open files have slots of their own, `FILES` of them, each with a cache of
//! `CACHE` bytes, and allocation looks ahead `8 * LOOKAHEAD` blocks at a time.

mod disk;
#[cfg(test)]
mod tests;

use crate::storage::{Flash, StorageError};
use disk::*;

/// Why an operation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Io(StorageError),
    /// What's on the flash makes no sense, or isn't littlefs.
    Corrupt,
    NoEntry,
    Exists,
    NotDir,
    IsDir,
    NotEmpty,
    /// A path or an argument this can't make sense of.
    Invalid,
    NoSpace,
    /// Bigger than a file can be.
    TooBig,
    NameTooLong,
    /// Every slot for an open file is taken.
    TooManyOpen,
    /// A file handle that's closed, or opened without this access.
    BadHandle,
    /// A version of littlefs, or a geometry, that this can't use.
    Unsupported,
}

/// How a filesystem is laid out on its flash, and how it's used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// A multiple of the flash's erase size.
    pub block_size: u32,
    pub block_count: u32,
    /// A multiple of the flash's write size, and a factor of `CACHE`.
    pub prog_size: u32,
    /// Erases of a metadata pair before it moves, or -1 for never.
    pub block_cycles: i32,
}

impl Config {
    /// Blocks the flash's erase size, all of the flash, programmed in its write size.
    pub fn for_flash(flash: &impl Flash, block_cycles: i32) -> Self {
        let geometry = flash.geometry();
        Self {
            block_size: geometry.erase_size as u32,
            block_count: (geometry.size / geometry.erase_size) as u32,
            prog_size: geometry.write_size.max(1) as u32,
            block_cycles,
        }
    }
}

/// What's known of a file or directory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Info {
    pub is_dir: bool,
    pub size: u32,
    pub name: [u8; NAME_MAX as usize],
    pub name_len: usize,
}

impl Info {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }

    fn new() -> Self {
        Self {
            is_dir: false,
            size: 0,
            name: [0; NAME_MAX as usize],
            name_len: 0,
        }
    }
}

/// How a file is opened, as littlefs's flags.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct OpenFlags {
    pub read: bool,
    pub write: bool,
    pub create: bool,
    pub exclusive: bool,
    pub truncate: bool,
    pub append: bool,
}

impl OpenFlags {
    pub const READ: Self = Self {
        read: true,
        write: false,
        create: false,
        exclusive: false,
        truncate: false,
        append: false,
    };
    pub const CREATE: Self = Self {
        read: true,
        write: true,
        create: true,
        exclusive: false,
        truncate: true,
        append: false,
    };
    pub const APPEND: Self = Self {
        read: true,
        write: true,
        create: true,
        exclusive: false,
        truncate: false,
        append: true,
    };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SeekFrom {
    Start(u32),
    Current(i64),
    End(i64),
}

/// An open file: which slot it has, and which opening of that slot it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct File {
    slot: usize,
    generation: u32,
}

pub const NAME_MAX: u32 = 255;
pub const FILE_MAX: u32 = 2_147_483_647;
pub const ATTR_MAX: u32 = 1022;
/// The version written, 2.1.
pub const DISK_VERSION: u32 = 0x0002_0001;

const F_DIRTY: u32 = 0x01_0000;
const F_WRITING: u32 = 0x02_0000;
const F_READING: u32 = 0x04_0000;
const F_ERRED: u32 = 0x08_0000;
const F_INLINE: u32 = 0x10_0000;

/// What a commit did besides committing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Done,
    /// The pair moved to other blocks.
    Relocated,
    /// The pair emptied, and was taken off the list.
    Dropped,
    /// Moving left an orphan, to be found.
    Orphaned,
}

/// Something holding on to a pair, which a commit has to keep up to date: an open file, or what an
/// operation in progress has to see changed beneath it.
struct Tracked {
    used: bool,
    /// [`TYPE_REG`] for a file; 0 for an operation's own.
    kind: u32,
    m: MDir,
    id: u16,
}

impl Tracked {
    const NONE: Self = Self {
        used: false,
        kind: 0,
        m: MDir::NULL,
        id: 0,
    };
}

/// An open file's state.
struct Slot<const C: usize> {
    track: Tracked,
    generation: u32,
    flags: u32,
    pos: u32,
    off: u32,
    block: u32,
    head: u32,
    size: u32,
    cache: Cache<C>,
}

impl<const C: usize> Slot<C> {
    const fn new() -> Self {
        Self {
            track: Tracked::NONE,
            generation: 0,
            flags: 0,
            pos: 0,
            off: 0,
            block: BLOCK_NULL,
            head: BLOCK_NULL,
            size: 0,
            cache: Cache::new(),
        }
    }
}

/// Which tracked pair is the one committing, so that its ids aren't adjusted twice.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Owner {
    None,
    Slot(usize),
    Temp,
}

/// A mounted littlefs.
pub struct Lfs<F: Flash, const CACHE: usize = 256, const LOOKAHEAD: usize = 32, const FILES: usize = 4> {
    bd: Bd<F, CACHE>,
    block_cycles: i32,
    inline_max: u32,
    name_max: u32,
    file_max: u32,
    attr_max: u32,
    root: [u32; 2],
    seed: u32,
    gstate: GState,
    gdisk: GState,
    gdelta: GState,
    look_start: u32,
    look_size: u32,
    look_next: u32,
    look_ckpoint: u32,
    lookahead: [u8; LOOKAHEAD],
    slots: [Slot<CACHE>; FILES],
    temp: Tracked,
    relocations: u32,
}

impl<F: Flash, const CACHE: usize, const LOOKAHEAD: usize, const FILES: usize> Lfs<F, CACHE, LOOKAHEAD, FILES> {
    fn new(flash: F, config: &Config) -> Result<Self, (F, Error)> {
        let geometry = flash.geometry();
        let fits = config.block_size >= 128
            && config.prog_size > 0
            && (config.block_size as usize).is_multiple_of(geometry.erase_size.max(1))
            && (config.prog_size as usize).is_multiple_of(geometry.write_size.max(1))
            && (CACHE as u32).is_multiple_of(config.prog_size)
            && config.block_size.is_multiple_of(CACHE as u32)
            && LOOKAHEAD > 0
            && LOOKAHEAD.is_multiple_of(8)
            && config.block_cycles != 0
            && config.block_count >= 2
            && (config.block_count as usize) * (config.block_size as usize) <= geometry.size;
        if !fits {
            return Err((flash, Error::Unsupported));
        }
        let inline_max = (CACHE as u32).min(ATTR_MAX).min(config.block_size / 8);
        Ok(Self {
            bd: Bd {
                flash,
                block_size: config.block_size,
                block_count: config.block_count,
                prog_size: config.prog_size,
                rcache: Cache::new(),
                pcache: Cache::new(),
            },
            block_cycles: config.block_cycles,
            inline_max,
            name_max: NAME_MAX,
            file_max: FILE_MAX,
            attr_max: ATTR_MAX,
            root: [BLOCK_NULL; 2],
            seed: 0,
            gstate: GState::default(),
            gdisk: GState::default(),
            gdelta: GState::default(),
            look_start: 0,
            look_size: 0,
            look_next: 0,
            look_ckpoint: 0,
            lookahead: [0; LOOKAHEAD],
            slots: [const { Slot::new() }; FILES],
            temp: Tracked::NONE,
            relocations: 0,
        })
    }

    /// Gives the flash back.
    pub fn into_flash(self) -> F {
        self.bd.flash
    }

    /// The flash, for tests that look at it, or damage it.
    pub fn flash_mut(&mut self) -> &mut F {
        &mut self.bd.flash
    }

    /// The most a file can hold in its directory's pair.
    pub fn inline_max(&self) -> u32 {
        self.inline_max
    }

    pub fn block_size(&self) -> u32 {
        self.bd.block_size
    }

    pub fn block_count(&self) -> u32 {
        self.bd.block_count
    }

    /// How many times a metadata pair has moved to new blocks since mounting, for having been erased
    /// `block_cycles` times.
    pub fn relocations(&self) -> u32 {
        self.relocations
    }

    // Allocation.

    fn alloc_ckpoint(&mut self) {
        self.look_ckpoint = self.bd.block_count;
    }

    fn alloc_drop(&mut self) {
        self.look_size = 0;
        self.look_next = 0;
        self.alloc_ckpoint();
    }

    fn alloc_scan(&mut self) -> Result<(), Error> {
        self.look_start = (self.look_start + self.look_next) % self.bd.block_count;
        self.look_next = 0;
        self.look_size = (8 * LOOKAHEAD as u32).min(self.look_ckpoint);
        self.lookahead.fill(0);
        let start = self.look_start;
        let size = self.look_size;
        let count = self.bd.block_count;
        let mut marks = [0u8; LOOKAHEAD];
        let result = self.traverse_blocks(true, &mut |block| {
            let off = (block.wrapping_sub(start).wrapping_add(count)) % count;
            if off < size {
                marks[(off / 8) as usize] |= 1 << (off % 8);
            }
        });
        if let Err(error) = result {
            self.alloc_drop();
            return Err(error);
        }
        self.lookahead = marks;
        Ok(())
    }

    fn in_use(&self, next: u32) -> bool {
        self.lookahead[(next / 8) as usize] & (1 << (next % 8)) != 0
    }

    fn alloc(&mut self) -> Result<u32, Error> {
        loop {
            while self.look_next < self.look_size {
                if !self.in_use(self.look_next) {
                    let block = (self.look_start + self.look_next) % self.bd.block_count;
                    loop {
                        self.look_next += 1;
                        self.look_ckpoint = self.look_ckpoint.saturating_sub(1);
                        if self.look_next >= self.look_size || !self.in_use(self.look_next) {
                            return Ok(block);
                        }
                    }
                }
                self.look_next += 1;
                self.look_ckpoint = self.look_ckpoint.saturating_sub(1);
            }
            if self.look_ckpoint == 0 {
                return Err(Error::NoSpace);
            }
            self.alloc_scan()?;
        }
    }

    // Walking everything.

    /// Every block in use: each pair's, and each file's, open ones included.
    fn traverse_blocks(&mut self, include_orphans: bool, each: &mut dyn FnMut(u32)) -> Result<(), Error> {
        let mut dir = MDir::start();
        let mut tortoise = Tortoise::new();
        while !pair_is_null(dir.tail) {
            tortoise.check(&dir)?;
            each(dir.tail[0]);
            each(dir.tail[1]);
            let tail = dir.tail;
            self.bd.fetch(&self.gdisk, &mut self.seed, &mut dir, tail)?;
            for id in 0..dir.count {
                let mut bytes = [0; 8];
                let tag = match self.bd.get(
                    &self.gdisk,
                    &dir,
                    mktag(0x700, 0x3ff, 0),
                    mktag(TYPE_STRUCT, u32::from(id), 8),
                    &mut bytes,
                ) {
                    Ok(tag) => tag,
                    Err(Error::NoEntry) => continue,
                    Err(error) => return Err(error),
                };
                if type3(tag) == TYPE_CTZSTRUCT {
                    self.ctz_traverse(None, le32(&bytes), le32(&bytes[4..]), each)?;
                } else if include_orphans && type3(tag) == TYPE_DIRSTRUCT {
                    each(le32(&bytes));
                    each(le32(&bytes[4..]));
                }
            }
        }
        for index in 0..FILES {
            let slot = &self.slots[index];
            if !slot.track.used || slot.track.kind != TYPE_REG {
                continue;
            }
            let (flags, head, size, block, pos) = (slot.flags, slot.head, slot.size, slot.block, slot.pos);
            if flags & F_DIRTY != 0 && flags & F_INLINE == 0 {
                self.ctz_traverse(Some(index), head, size, each)?;
            }
            if flags & F_WRITING != 0 && flags & F_INLINE == 0 {
                self.ctz_traverse(Some(index), block, pos, each)?;
            }
        }
        Ok(())
    }

    fn read_through(&mut self, slot: Option<usize>, block: u32, off: u32, out: &mut [u8]) -> Result<(), Error> {
        match slot {
            Some(index) => self.bd.read_with(Some(&self.slots[index].cache), block, off, out),
            None => self.bd.read(block, off, out),
        }
    }

    // Skip lists.

    fn ctz_index(&self, off: &mut u32) -> u32 {
        let size = *off;
        let b = self.bd.block_size - 2 * 4;
        let i = size / b;
        if i == 0 {
            return 0;
        }
        let i = (size - 4 * ((i - 1).count_ones() + 2)) / b;
        *off = size - b * i - 4 * i.count_ones();
        i
    }

    fn ctz_find(&mut self, slot: Option<usize>, mut head: u32, size: u32, pos: u32) -> Result<(u32, u32), Error> {
        if size == 0 {
            return Ok((BLOCK_NULL, 0));
        }
        let mut last = size - 1;
        let mut current = self.ctz_index(&mut last);
        let mut pos = pos;
        let target = self.ctz_index(&mut pos);
        while current > target {
            // The longest jump back there is from this block that doesn't go past the target.
            let distance = current - target + 1;
            let skip = (32 - (distance - 1).leading_zeros() - 1).min(current.trailing_zeros());
            let mut bytes = [0; 4];
            self.read_through(slot, head, 4 * skip, &mut bytes)?;
            head = u32::from_le_bytes(bytes);
            if head >= self.bd.block_count {
                return Err(Error::Corrupt);
            }
            current -= 1 << skip;
        }
        Ok((head, pos))
    }

    fn ctz_traverse(
        &mut self,
        slot: Option<usize>,
        mut head: u32,
        size: u32,
        each: &mut dyn FnMut(u32),
    ) -> Result<(), Error> {
        if size == 0 {
            return Ok(());
        }
        let mut last = size - 1;
        let mut index = self.ctz_index(&mut last);
        loop {
            if head >= self.bd.block_count {
                return Err(Error::Corrupt);
            }
            each(head);
            if index == 0 {
                return Ok(());
            }
            let count = 2 - (index & 1);
            let mut bytes = [0; 8];
            self.read_through(slot, head, 0, &mut bytes[..4 * count as usize])?;
            let heads = [le32(&bytes), le32(&bytes[4..])];
            for &block in &heads[..count as usize - 1] {
                each(block);
            }
            head = heads[count as usize - 1];
            index -= count;
        }
    }
}

/// Brent's cycle detection over the list of tails, as damage could make it go round.
struct Tortoise {
    pair: [u32; 2],
    i: u32,
    period: u32,
}

impl Tortoise {
    fn new() -> Self {
        Self {
            pair: [BLOCK_NULL; 2],
            i: 1,
            period: 1,
        }
    }

    fn check(&mut self, dir: &MDir) -> Result<(), Error> {
        if pair_in_sync(dir.tail, self.pair) {
            return Err(Error::Corrupt);
        }
        if self.i == self.period {
            self.pair = dir.tail;
            self.i = 0;
            self.period *= 2;
        }
        self.i += 1;
        Ok(())
    }
}

mod commit;
mod file;
mod ops;
