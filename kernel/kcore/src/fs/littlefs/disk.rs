//! What littlefs's metadata looks like on the flash, and the operations on one metadata pair: reading
//! its blocks through a cache, finding its newest commit, looking up a tag, walking its tags with
//! duplicates left out, and appending a commit. The rules are littlefs 2.1's, from its SPEC.md and
//! its `lfs.c`, so that both read the same flash the same way.

use super::Error;
use crate::storage::{Flash, StorageError};

pub const BLOCK_NULL: u32 = 0xffff_ffff;
/// Where an inline file's data is, as a cache's block.
pub const BLOCK_INLINE: u32 = 0xffff_fffe;

pub const TYPE_NAME: u32 = 0x000;
pub const TYPE_REG: u32 = 0x001;
pub const TYPE_DIR: u32 = 0x002;
pub const TYPE_SUPERBLOCK: u32 = 0x0ff;
pub const TYPE_STRUCT: u32 = 0x200;
pub const TYPE_DIRSTRUCT: u32 = 0x200;
pub const TYPE_INLINESTRUCT: u32 = 0x201;
pub const TYPE_CTZSTRUCT: u32 = 0x202;
pub const TYPE_SPLICE: u32 = 0x400;
pub const TYPE_CREATE: u32 = 0x401;
pub const TYPE_DELETE: u32 = 0x4ff;
pub const TYPE_CCRC: u32 = 0x500;
pub const TYPE_FCRC: u32 = 0x5ff;
pub const TYPE_TAIL: u32 = 0x600;
pub const TYPE_SOFTTAIL: u32 = 0x600;
pub const TYPE_MOVESTATE: u32 = 0x7ff;
/// Not on the flash: an attribute that does nothing.
pub const FROM_NOOP: u32 = 0x000;
/// Not on the flash: an attribute standing for another pair's attributes of one id.
pub const FROM_MOVE: u32 = 0x101;

pub const fn mktag(kind: u32, id: u32, size: u32) -> u32 {
    (kind << 20) | (id << 10) | size
}

pub fn is_valid(tag: u32) -> bool {
    tag & 0x8000_0000 == 0
}

pub fn is_delete(tag: u32) -> bool {
    ((tag << 22) as i32 >> 22) == -1
}

pub fn type1(tag: u32) -> u32 {
    (tag & 0x7000_0000) >> 20
}

pub fn type2(tag: u32) -> u32 {
    (tag & 0x7800_0000) >> 20
}

pub fn type3(tag: u32) -> u32 {
    (tag & 0x7ff0_0000) >> 20
}

pub fn chunk(tag: u32) -> u32 {
    (tag & 0x0ff0_0000) >> 20
}

pub fn splice(tag: u32) -> i32 {
    i32::from(chunk(tag) as u8 as i8)
}

pub fn tag_id(tag: u32) -> u32 {
    (tag & 0x000f_fc00) >> 10
}

pub fn tag_size(tag: u32) -> u32 {
    tag & 0x3ff
}

/// How much of the flash a tag takes, with its data. A deleted tag has none.
pub fn dsize(tag: u32) -> u32 {
    4 + tag_size(tag.wrapping_add(u32::from(is_delete(tag))))
}

/// A tag moved by `ids` ids, as splices do to those after them.
pub fn shift(tag: u32, ids: i32) -> u32 {
    tag.wrapping_add((ids as u32) << 10)
}

/// littlefs's CRC: CRC-32's polynomial, reflected, with no final inversion.
pub fn crc(crc: u32, data: &[u8]) -> u32 {
    !crate::crc::crc32_ieee_update(!crc, data)
}

pub fn pair_is_null(pair: [u32; 2]) -> bool {
    pair[0] == BLOCK_NULL || pair[1] == BLOCK_NULL
}

/// Whether two pairs share a block, which is what littlefs takes for the same pair.
pub fn pair_overlaps(a: [u32; 2], b: [u32; 2]) -> bool {
    a[0] == b[0] || a[1] == b[1] || a[0] == b[1] || a[1] == b[0]
}

pub fn pair_in_sync(a: [u32; 2], b: [u32; 2]) -> bool {
    (a[0] == b[0] && a[1] == b[1]) || (a[0] == b[1] && a[1] == b[0])
}

pub fn le32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

pub fn pair_bytes(pair: [u32; 2]) -> [u8; 8] {
    let mut out = [0; 8];
    out[..4].copy_from_slice(&pair[0].to_le_bytes());
    out[4..].copy_from_slice(&pair[1].to_le_bytes());
    out
}

pub fn pair_from(bytes: &[u8]) -> [u32; 2] {
    [le32(&bytes[..4]), le32(&bytes[4..8])]
}

/// The state every commit adds to by exclusive-or: a move under way, and whether there may be orphans.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct GState {
    pub tag: u32,
    pub pair: [u32; 2],
}

impl GState {
    pub fn xor(&mut self, other: &GState) {
        self.tag ^= other.tag;
        self.pair[0] ^= other.pair[0];
        self.pair[1] ^= other.pair[1];
    }

    pub fn is_zero(&self) -> bool {
        self.tag == 0 && self.pair == [0, 0]
    }

    pub fn orphans(&self) -> u32 {
        tag_size(self.tag) & 0x1ff
    }

    pub fn has_orphans(&self) -> bool {
        self.orphans() != 0
    }

    pub fn has_move(&self) -> bool {
        type1(self.tag) != 0
    }

    pub fn needs_superblock(&self) -> bool {
        tag_size(self.tag) >> 9 != 0
    }

    pub fn has_move_here(&self, pair: [u32; 2]) -> bool {
        type1(self.tag) != 0 && pair_overlaps(self.pair, pair)
    }

    pub fn bytes(&self) -> [u8; 12] {
        let mut out = [0; 12];
        out[..4].copy_from_slice(&self.tag.to_le_bytes());
        out[4..].copy_from_slice(&pair_bytes(self.pair));
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            tag: le32(bytes),
            pair: pair_from(&bytes[4..]),
        }
    }
}

/// One metadata pair, as last fetched or committed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MDir {
    /// The newest block first.
    pub pair: [u32; 2],
    pub rev: u32,
    /// Where the next commit goes.
    pub off: u32,
    /// The last tag, to which the next is exclusive-ored.
    pub etag: u32,
    pub count: u16,
    /// Whether what's after `off` is known to be erased, so that a commit can go there.
    pub erased: bool,
    /// Whether the tail is more of this directory.
    pub split: bool,
    pub tail: [u32; 2],
}

impl MDir {
    pub const NULL: Self = Self {
        pair: [BLOCK_NULL; 2],
        rev: 0,
        off: 0,
        etag: 0,
        count: 0,
        erased: false,
        split: false,
        tail: [BLOCK_NULL; 2],
    };

    /// Where a walk of every pair starts, before fetching the superblock's.
    pub fn start() -> Self {
        Self {
            tail: [0, 1],
            split: true,
            ..Self::NULL
        }
    }
}

/// Where an attribute's data comes from.
#[derive(Clone, Copy)]
pub enum Src<'a> {
    None,
    Mem(&'a [u8]),
    Disk {
        block: u32,
        off: u32,
    },
    /// The struct and user attributes of an id in another pair.
    Move(&'a MDir),
}

#[derive(Clone, Copy)]
pub struct Attr<'a> {
    pub tag: u32,
    pub src: Src<'a>,
}

impl<'a> Attr<'a> {
    pub fn new(tag: u32, src: Src<'a>) -> Self {
        Self { tag, src }
    }

    pub fn mem(tag: u32, data: &'a [u8]) -> Self {
        Self {
            tag,
            src: Src::Mem(data),
        }
    }

    pub fn bare(tag: u32) -> Self {
        Self { tag, src: Src::None }
    }

    pub fn noop() -> Self {
        Self::bare(mktag(FROM_NOOP, 0, 0))
    }
}

/// What a fetch asks of each tag that might be the one it's looking for: the tag, and the block and
/// offset of its data.
pub type Matcher<'m, F, const C: usize> = dyn FnMut(&mut Bd<F, C>, u32, u32, u32) -> Result<Cmp, Error> + 'm;

/// What a fetch's callback says of a tag's data.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmp {
    Lt,
    Eq,
    Gt,
}

/// Some of a block, held in RAM.
pub struct Cache<const C: usize> {
    pub block: u32,
    pub off: u32,
    pub size: u32,
    pub buffer: [u8; C],
}

impl<const C: usize> Cache<C> {
    pub const fn new() -> Self {
        Self {
            block: BLOCK_NULL,
            off: 0,
            size: 0,
            buffer: [0xff; C],
        }
    }

    pub fn drop_contents(&mut self) {
        self.block = BLOCK_NULL;
    }

    /// Empties it, as littlefs does, so that what isn't written pads with ones.
    pub fn zero(&mut self) {
        self.buffer.fill(0xff);
        self.block = BLOCK_NULL;
    }
}

impl<const C: usize> Default for Cache<C> {
    fn default() -> Self {
        Self::new()
    }
}

/// Which cache a program goes through: the filesystem's own, or an open file's.
pub enum Through<'c, const C: usize> {
    Shared,
    File(&'c mut Cache<C>),
}

/// The flash, as blocks, through a read cache and a program cache.
pub struct Bd<F: Flash, const C: usize> {
    pub flash: F,
    pub block_size: u32,
    pub block_count: u32,
    pub prog_size: u32,
    pub rcache: Cache<C>,
    pub pcache: Cache<C>,
}

fn io(error: StorageError) -> Error {
    Error::Io(error)
}

impl<F: Flash, const C: usize> Bd<F, C> {
    /// Reads, preferring what's waiting in `extra` and the program cache to what's on the flash.
    pub fn read_with(&mut self, extra: Option<&Cache<C>>, block: u32, off: u32, out: &mut [u8]) -> Result<(), Error> {
        if block >= self.block_count || off as usize + out.len() > self.block_size as usize {
            return Err(Error::Corrupt);
        }
        let mut off = off;
        let mut done = 0;
        while done < out.len() {
            let mut diff = out.len() - done;
            let mut found = false;
            for cache in [extra, Some(&self.pcache)].into_iter().flatten() {
                if block == cache.block && off < cache.off + cache.size {
                    if off >= cache.off {
                        let at = (off - cache.off) as usize;
                        diff = diff.min(cache.size as usize - at);
                        out[done..done + diff].copy_from_slice(&cache.buffer[at..at + diff]);
                        found = true;
                        break;
                    }
                    diff = diff.min((cache.off - off) as usize);
                }
            }
            if !found {
                let cache = &self.rcache;
                if block == cache.block && off < cache.off + cache.size {
                    if off >= cache.off {
                        let at = (off - cache.off) as usize;
                        diff = diff.min(cache.size as usize - at);
                        out[done..done + diff].copy_from_slice(&cache.buffer[at..at + diff]);
                        found = true;
                    } else {
                        diff = diff.min((cache.off - off) as usize);
                    }
                }
            }
            if !found {
                if diff >= C {
                    // Big enough to go straight there.
                    self.flash
                        .read(self.address(block, off), &mut out[done..done + diff])
                        .map_err(io)?;
                } else {
                    let size = (C as u32).min(self.block_size - off);
                    self.flash
                        .read(self.address(block, off), &mut self.rcache.buffer[..size as usize])
                        .map_err(io)?;
                    self.rcache.block = block;
                    self.rcache.off = off;
                    self.rcache.size = size;
                    continue;
                }
            }
            done += diff;
            off += diff as u32;
        }
        Ok(())
    }

    pub fn read(&mut self, block: u32, off: u32, out: &mut [u8]) -> Result<(), Error> {
        self.read_with(None, block, off, out)
    }

    pub fn read_u32(&mut self, block: u32, off: u32) -> Result<u32, Error> {
        let mut bytes = [0; 4];
        self.read(block, off, &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    /// Carries on `crc` over some of a block.
    pub fn crc(&mut self, block: u32, off: u32, size: u32, mut crc: u32) -> Result<u32, Error> {
        let mut chunk = [0; 16];
        let mut done = 0;
        while done < size {
            let diff = (size - done).min(16);
            self.read(block, off + done, &mut chunk[..diff as usize])?;
            crc = self::crc(crc, &chunk[..diff as usize]);
            done += diff;
        }
        Ok(crc)
    }

    /// Compares what's on the flash with `data`.
    pub fn cmp(&mut self, block: u32, off: u32, data: &[u8]) -> Result<Cmp, Error> {
        let mut chunk = [0; 16];
        for (index, piece) in data.chunks(16).enumerate() {
            let here = &mut chunk[..piece.len()];
            self.read(block, off + (index * 16) as u32, here)?;
            match (*here).cmp(piece) {
                core::cmp::Ordering::Less => return Ok(Cmp::Lt),
                core::cmp::Ordering::Greater => return Ok(Cmp::Gt),
                core::cmp::Ordering::Equal => {}
            }
        }
        Ok(Cmp::Eq)
    }

    fn address(&self, block: u32, off: u32) -> usize {
        block as usize * self.block_size as usize + off as usize
    }

    /// Writes out what a cache holds, padded with ones to whole program units, and empties it.
    pub fn flush(&mut self, through: Through<'_, C>) -> Result<(), Error> {
        let cache = match through {
            Through::Shared => &mut self.pcache,
            Through::File(cache) => cache,
        };
        if cache.block != BLOCK_NULL && cache.block != BLOCK_INLINE {
            let size = cache.size.next_multiple_of(self.prog_size) as usize;
            let at = cache.block as usize * self.block_size as usize + cache.off as usize;
            if self.rcache.block == cache.block {
                self.rcache.drop_contents();
            }
            let result = self.flash.write(at, &cache.buffer[..size]);
            cache.zero();
            result.map_err(io)?;
        }
        Ok(())
    }

    /// Programs through a cache, which writes itself out whenever it fills.
    pub fn prog(&mut self, through: Through<'_, C>, block: u32, off: u32, data: &[u8]) -> Result<(), Error> {
        debug_assert!(
            (block < self.block_count || block == BLOCK_INLINE)
                && off as usize + data.len() <= self.block_size as usize
        );
        let mut file = match through {
            Through::Shared => None,
            Through::File(cache) => Some(cache),
        };
        let mut off = off;
        let mut done = 0;
        while done < data.len() {
            let cache = match file.as_deref_mut() {
                Some(cache) => cache,
                None => &mut self.pcache,
            };
            if block == cache.block && off >= cache.off && off < cache.off + C as u32 {
                let at = (off - cache.off) as usize;
                let diff = (data.len() - done).min(C - at);
                cache.buffer[at..at + diff].copy_from_slice(&data[done..done + diff]);
                done += diff;
                off += diff as u32;
                cache.size = cache.size.max(off - cache.off);
                if cache.size as usize == C {
                    match file.as_deref_mut() {
                        Some(cache) => self.flush(Through::File(cache))?,
                        None => self.flush(Through::Shared)?,
                    }
                }
                continue;
            }
            // A cache can only start again once it's been written out.
            if cache.block != BLOCK_NULL {
                return Err(Error::Corrupt);
            }
            cache.block = block;
            cache.off = off - off % self.prog_size;
            cache.size = 0;
        }
        Ok(())
    }

    pub fn erase(&mut self, block: u32) -> Result<(), Error> {
        if self.rcache.block == block {
            self.rcache.drop_contents();
        }
        let size = self.block_size as usize;
        self.flash.erase(self.address(block, 0), size).map_err(io)
    }

    /// Looks up the newest tag in a pair that matches `gtag` under `gmask`, copying its data from `goff`
    /// on into `out`, and the rest of `out` with zeros. The ids of what's created and deleted after it
    /// are allowed for, as is a move that's under way. littlefs's `lfs_dir_getslice`.
    pub fn get_slice(
        &mut self,
        gdisk: &GState,
        dir: &MDir,
        gmask: u32,
        gtag: u32,
        goff: u32,
        out: &mut [u8],
    ) -> Result<u32, Error> {
        let mut off = dir.off;
        let mut ntag = dir.etag;
        let mut gdiff: u32 = 0;
        // While a move between pairs is under way, the entry it moved is gone from here, and what came
        // after it is an id lower, as `fetch_match` numbers them. littlefs 2.11 instead takes the id
        // the entry had for a hole, which hides the entry after it until the move is finished.
        if gdisk.has_move_here(dir.pair) && tag_id(gmask) != 0 && tag_id(gdisk.tag) <= tag_id(gtag) {
            gdiff = gdiff.wrapping_sub(mktag(0, 1, 0));
        }
        while off >= 4 + dsize(ntag) {
            off -= dsize(ntag);
            let tag = ntag;
            let mut raw = [0; 4];
            self.read(dir.pair[0], off, &mut raw)?;
            ntag = (u32::from_be_bytes(raw) ^ tag) & 0x7fff_ffff;
            let wanted = gtag.wrapping_sub(gdiff);
            if tag_id(gmask) != 0 && type1(tag) == TYPE_SPLICE && tag_id(tag) <= tag_id(wanted) {
                if tag == (mktag(TYPE_CREATE, 0, 0) | (mktag(0, 0x3ff, 0) & wanted)) {
                    // Where it was created: before that it didn't exist.
                    return Err(Error::NoEntry);
                }
                gdiff = shift(gdiff, splice(tag));
            }
            if (gmask & tag) == (gmask & gtag.wrapping_sub(gdiff)) {
                if is_delete(tag) {
                    return Err(Error::NoEntry);
                }
                let diff = (tag_size(tag) as usize).min(out.len());
                self.read(dir.pair[0], off + 4 + goff, &mut out[..diff])?;
                out[diff..].fill(0);
                return Ok(tag.wrapping_add(gdiff));
            }
        }
        Err(Error::NoEntry)
    }

    pub fn get(&mut self, gdisk: &GState, dir: &MDir, gmask: u32, gtag: u32, out: &mut [u8]) -> Result<u32, Error> {
        let size = (tag_size(gtag) as usize).min(out.len());
        self.get_slice(gdisk, dir, gmask, gtag, 0, &mut out[..size])
    }

    /// Adds a pair's share of the global state to `gstate`.
    pub fn get_gstate(&mut self, dir: &MDir, gstate: &mut GState) -> Result<(), Error> {
        let mut bytes = [0; 12];
        match self.get(
            &GState::default(),
            dir,
            mktag(0x7ff, 0, 0),
            mktag(TYPE_MOVESTATE, 0, 12),
            &mut bytes,
        ) {
            Ok(_) => {
                gstate.xor(&GState::from_bytes(&bytes));
                Ok(())
            }
            Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Reads a pair, finding the block with the newest valid commit, and the tag that best matches
    /// `ftag` under `fmask` by `matcher`, which compares its data with what's sought. littlefs's
    /// `lfs_dir_fetchmatch`, which says the same with its return value: `Ok(tag)` for a match, `Ok(0)`
    /// for none, with the id where it would go past the end, and [`Error::NoEntry`] for none, with that
    /// id among the existing ones.
    #[allow(clippy::too_many_arguments)]
    pub fn fetch_match(
        &mut self,
        gdisk: &GState,
        seed: &mut u32,
        dir: &mut MDir,
        pair: [u32; 2],
        fmask: u32,
        ftag: u32,
        id: Option<&mut u16>,
        matcher: &mut Matcher<'_, F, C>,
    ) -> Result<u32, Error> {
        let mut besttag: u32 = 0xffff_ffff;
        if pair[0] >= self.block_count || pair[1] >= self.block_count {
            return Err(Error::Corrupt);
        }
        let mut revs = [0u32; 2];
        let mut r = 0;
        for i in 0..2 {
            let mut bytes = [0; 4];
            let read = self.read(pair[i], 0, &mut bytes);
            match read {
                Ok(()) => revs[i] = u32::from_le_bytes(bytes),
                Err(Error::Corrupt) => {}
                Err(error) => return Err(error),
            }
            if read.is_ok() && (revs[i].wrapping_sub(revs[(i + 1) % 2]) as i32) > 0 {
                r = i;
            }
        }
        dir.pair = [pair[r % 2], pair[(r + 1) % 2]];
        dir.rev = revs[r % 2];
        dir.off = 0;
        for _ in 0..2 {
            let mut off: u32 = 0;
            let mut ptag: u32 = 0xffff_ffff;
            let mut tempcount: u16 = 0;
            let mut temptail = [BLOCK_NULL; 2];
            let mut tempsplit = false;
            let mut tempbesttag = besttag;
            let mut maybe_erased = false;
            let mut fcrc: Option<(u32, u32)> = None;
            let mut crc = self::crc(0xffff_ffff, &dir.rev.to_le_bytes());
            loop {
                off += dsize(ptag);
                let mut raw = [0; 4];
                match self.read(dir.pair[0], off, &mut raw) {
                    Ok(()) => {}
                    Err(Error::Corrupt) => break,
                    Err(error) => return Err(error),
                }
                crc = self::crc(crc, &raw);
                let tag = u32::from_be_bytes(raw) ^ ptag;
                if !is_valid(tag) {
                    // Only right after a CRC can what follows be erased.
                    maybe_erased = type2(ptag) == TYPE_CCRC;
                    break;
                } else if off + dsize(tag) > self.block_size {
                    break;
                }
                ptag = tag;
                if type2(tag) == TYPE_CCRC {
                    let stored = match self.read_u32(dir.pair[0], off + 4) {
                        Ok(value) => value,
                        Err(Error::Corrupt) => break,
                        Err(error) => return Err(error),
                    };
                    if crc != stored {
                        break;
                    }
                    // The next commit's tags are expected with this valid bit.
                    ptag ^= (chunk(tag) & 1) << 31;
                    *seed = self::crc(*seed, &crc.to_le_bytes());
                    besttag = tempbesttag;
                    dir.off = off + dsize(tag);
                    dir.etag = ptag;
                    dir.count = tempcount;
                    dir.tail = temptail;
                    dir.split = tempsplit;
                    crc = 0xffff_ffff;
                    continue;
                }
                match self.crc(dir.pair[0], off + 4, dsize(tag) - 4, crc) {
                    Ok(value) => crc = value,
                    Err(Error::Corrupt) => break,
                    Err(error) => return Err(error),
                }
                if type1(tag) == TYPE_NAME {
                    if tag_id(tag) >= u32::from(tempcount) {
                        tempcount = tag_id(tag) as u16 + 1;
                    }
                } else if type1(tag) == TYPE_SPLICE {
                    tempcount = (i32::from(tempcount) + splice(tag)) as u16;
                    if tag == (mktag(TYPE_DELETE, 0, 0) | (mktag(0, 0x3ff, 0) & tempbesttag)) {
                        tempbesttag |= 0x8000_0000;
                    } else if tempbesttag != 0xffff_ffff && tag_id(tag) <= tag_id(tempbesttag) {
                        tempbesttag = shift(tempbesttag, splice(tag));
                    }
                } else if type1(tag) == TYPE_TAIL {
                    tempsplit = chunk(tag) & 1 != 0;
                    let mut bytes = [0; 8];
                    match self.read(dir.pair[0], off + 4, &mut bytes) {
                        Ok(()) => temptail = pair_from(&bytes),
                        Err(Error::Corrupt) => break,
                        Err(error) => return Err(error),
                    }
                } else if type3(tag) == TYPE_FCRC {
                    let mut bytes = [0; 8];
                    match self.read(dir.pair[0], off + 4, &mut bytes) {
                        Ok(()) => fcrc = Some((le32(&bytes), le32(&bytes[4..]))),
                        Err(Error::Corrupt) => break,
                        Err(error) => return Err(error),
                    }
                }
                if (fmask & tag) == (fmask & ftag) {
                    let result = match matcher(self, tag, dir.pair[0], off + 4) {
                        Ok(result) => result,
                        Err(Error::Corrupt) => break,
                        Err(error) => return Err(error),
                    };
                    if result == Cmp::Eq {
                        tempbesttag = tag;
                    } else if (mktag(0x7ff, 0x3ff, 0) & tag) == (mktag(0x7ff, 0x3ff, 0) & tempbesttag) {
                        // The same tag again, which doesn't match: the one that did is out of date.
                        tempbesttag = 0xffff_ffff;
                    } else if result == Cmp::Gt && tag_id(tag) <= tag_id(tempbesttag) {
                        tempbesttag = tag | 0x8000_0000;
                    }
                }
            }
            if dir.off == 0 {
                // No valid commit in this block: the other one, then.
                dir.pair.swap(0, 1);
                dir.rev = revs[(r + 1) % 2];
                continue;
            }
            dir.erased = false;
            if maybe_erased
                && dir.off.is_multiple_of(self.prog_size)
                && let Some((size, expected)) = fcrc
            {
                // Erased only if it still reads as it did when the last commit checked it.
                match self.crc(dir.pair[0], dir.off, size, 0xffff_ffff) {
                    Ok(found) => dir.erased = found == expected,
                    Err(Error::Corrupt) => {}
                    Err(error) => return Err(error),
                }
            }
            if gdisk.has_move_here(dir.pair) {
                if tag_id(gdisk.tag) == tag_id(besttag) {
                    besttag |= 0x8000_0000;
                } else if besttag != 0xffff_ffff && tag_id(gdisk.tag) < tag_id(besttag) {
                    besttag = besttag.wrapping_sub(mktag(0, 1, 0));
                }
            }
            if let Some(id) = id {
                *id = (tag_id(besttag) as u16).min(dir.count);
            }
            return if is_valid(besttag) {
                Ok(besttag)
            } else if tag_id(besttag) < u32::from(dir.count) {
                Err(Error::NoEntry)
            } else {
                Ok(0)
            };
        }
        Err(Error::Corrupt)
    }

    pub fn fetch(&mut self, gdisk: &GState, seed: &mut u32, dir: &mut MDir, pair: [u32; 2]) -> Result<(), Error> {
        self.fetch_match(
            gdisk,
            seed,
            dir,
            pair,
            0xffff_ffff,
            0xffff_ffff,
            None,
            &mut |_, _, _, _| Ok(Cmp::Lt),
        )?;
        Ok(())
    }

    /// Goes through a pair's tags from `off`, and then `attrs`, handing `each` those that `tmask` and
    /// `ttag` pick out. With an id in `tmask`, those that something later supersedes or deletes are left
    /// out, those outside `begin..end` too, and the rest have their ids as they end up, moved by `diff`.
    /// Returns whether `each` asked to stop. littlefs's `lfs_dir_traverse`.
    #[allow(clippy::too_many_arguments)]
    pub fn traverse(
        &mut self,
        dir: &MDir,
        mut off: u32,
        mut ptag: u32,
        attrs: &[Attr<'_>],
        tmask: u32,
        ttag: u32,
        begin: u32,
        end: u32,
        diff: i32,
        filtering: bool,
        each: &mut dyn FnMut(&mut Self, u32, &Src<'_>) -> Result<bool, Error>,
    ) -> Result<bool, Error> {
        let mut next_attr = 0;
        loop {
            let (mut tag, src) = if off + dsize(ptag) < dir.off {
                off += dsize(ptag);
                let mut raw = [0; 4];
                self.read(dir.pair[0], off, &mut raw)?;
                let tag = (u32::from_be_bytes(raw) ^ ptag) & 0x7fff_ffff;
                ptag = tag;
                (
                    tag,
                    Src::Disk {
                        block: dir.pair[0],
                        off: off + 4,
                    },
                )
            } else if next_attr < attrs.len() {
                next_attr += 1;
                (attrs[next_attr - 1].tag, attrs[next_attr - 1].src)
            } else {
                return Ok(false);
            };
            let mask = mktag(0x7ff, 0, 0);
            if (mask & tmask & tag) != (mask & tmask & ttag) {
                continue;
            }
            if tag_id(tmask) != 0 {
                // Is anything later the same, or a deletion of it? Those it passes may change its id.
                let mut filtered = tag;
                self.traverse(
                    dir,
                    off,
                    ptag,
                    &attrs[next_attr..],
                    0,
                    0,
                    0,
                    0,
                    0,
                    true,
                    &mut |_, later, _| Ok(filter(&mut filtered, later)),
                )?;
                tag = filtered;
                if !(tag_id(tag) >= begin && tag_id(tag) < end) {
                    continue;
                }
            }
            match type3(tag) {
                FROM_NOOP => {}
                FROM_MOVE => {
                    if filtering {
                        continue;
                    }
                    let Src::Move(source) = src else {
                        return Err(Error::Corrupt);
                    };
                    let from = tag_size(tag);
                    let to = tag_id(tag);
                    self.traverse(
                        source,
                        0,
                        0xffff_ffff,
                        &[],
                        mktag(0x600, 0x3ff, 0),
                        mktag(TYPE_STRUCT, 0, 0),
                        from,
                        from + 1,
                        to as i32 - from as i32 + diff,
                        false,
                        each,
                    )?;
                }
                _ => {
                    if each(self, shift(tag, diff), &src)? {
                        return Ok(true);
                    }
                }
            }
        }
    }
}

/// Whether `tag`, seen after `filtered`, makes it redundant; and if not, what it does to its id.
fn filter(filtered: &mut u32, tag: u32) -> bool {
    let mask = if tag & mktag(0x100, 0, 0) != 0 {
        mktag(0x7ff, 0x3ff, 0)
    } else {
        mktag(0x700, 0x3ff, 0)
    };
    if (mask & tag) == (mask & *filtered)
        || is_delete(*filtered)
        || (mktag(0x7ff, 0x3ff, 0) & tag) == (mktag(TYPE_DELETE, 0, 0) | (mktag(0, 0x3ff, 0) & *filtered))
    {
        *filtered = mktag(FROM_NOOP, 0, 0);
        return true;
    }
    if type1(tag) == TYPE_SPLICE && tag_id(tag) <= tag_id(*filtered) {
        *filtered = shift(*filtered, splice(tag));
    }
    false
}

/// A commit being written to one block.
pub struct Commit {
    pub block: u32,
    pub off: u32,
    pub ptag: u32,
    pub crc: u32,
    pub begin: u32,
    pub end: u32,
}

impl<F: Flash, const C: usize> Bd<F, C> {
    pub fn commit_prog(&mut self, commit: &mut Commit, data: &[u8]) -> Result<(), Error> {
        self.prog(Through::Shared, commit.block, commit.off, data)?;
        commit.crc = crc(commit.crc, data);
        commit.off += data.len() as u32;
        Ok(())
    }

    pub fn commit_attr(&mut self, commit: &mut Commit, tag: u32, src: &Src<'_>) -> Result<(), Error> {
        let size = dsize(tag);
        if commit.off + size > commit.end {
            return Err(Error::NoSpace);
        }
        let ntag = ((tag & 0x7fff_ffff) ^ commit.ptag).to_be_bytes();
        self.commit_prog(commit, &ntag)?;
        let length = size - 4;
        match *src {
            Src::Mem(data) => self.commit_prog(commit, &data[..length as usize])?,
            Src::Disk { block, off } => {
                let mut chunk = [0; 16];
                let mut done = 0;
                while done < length {
                    let diff = (length - done).min(16);
                    self.read(block, off + done, &mut chunk[..diff as usize])?;
                    self.commit_prog(commit, &chunk[..diff as usize])?;
                    done += diff;
                }
            }
            Src::None | Src::Move(_) => {
                if length != 0 {
                    return Err(Error::Corrupt);
                }
            }
        }
        commit.ptag = tag & 0x7fff_ffff;
        Ok(())
    }

    /// Ends a commit with its CRC, and an FCRC of what's after it while that's still erased, then reads
    /// it back to make sure. littlefs's `lfs_dir_commitcrc`.
    pub fn commit_crc(&mut self, commit: &mut Commit) -> Result<(), Error> {
        let end = (commit.off + 20).min(self.block_size).next_multiple_of(self.prog_size);
        let mut off1 = 0;
        let mut crc1 = 0;
        while commit.off < end {
            let mut noff = (end - (commit.off + 4)).min(0x3fe) + (commit.off + 4);
            if noff < end {
                noff = noff.min(end - 20);
            }
            let mut eperturb: u8 = 0xff;
            if noff >= end && noff <= self.block_size - self.prog_size {
                let mut byte = [0xff; 1];
                match self.read(commit.block, noff, &mut byte) {
                    Ok(()) | Err(Error::Corrupt) => {}
                    Err(error) => return Err(error),
                }
                eperturb = byte[0];
                let fcrc = match self.crc(commit.block, noff, self.prog_size, 0xffff_ffff) {
                    Ok(value) => value,
                    Err(Error::Corrupt) => 0xffff_ffff,
                    Err(error) => return Err(error),
                };
                let mut data = [0; 8];
                data[..4].copy_from_slice(&self.prog_size.to_le_bytes());
                data[4..].copy_from_slice(&fcrc.to_le_bytes());
                self.commit_attr(commit, mktag(TYPE_FCRC, 0x3ff, 8), &Src::Mem(&data))?;
            }
            let ntag = mktag(TYPE_CCRC + u32::from((!eperturb) >> 7), 0x3ff, noff - (commit.off + 4));
            let raw = (ntag ^ commit.ptag).to_be_bytes();
            commit.crc = crc(commit.crc, &raw);
            let mut footer = [0; 8];
            footer[..4].copy_from_slice(&raw);
            footer[4..].copy_from_slice(&commit.crc.to_le_bytes());
            self.prog(Through::Shared, commit.block, commit.off, &footer)?;
            if off1 == 0 {
                off1 = commit.off + 4;
                crc1 = commit.crc;
            }
            commit.off = noff;
            commit.ptag = ntag ^ ((0x80 & u32::from(!eperturb)) << 24);
            commit.crc = 0xffff_ffff;
            if noff >= end || noff >= self.pcache.off + C as u32 {
                self.rcache.drop_contents();
                self.flush(Through::Shared)?;
            }
        }
        // It's only done once it reads back as it was meant to.
        let crc = self.crc(commit.block, commit.begin, off1 - commit.begin, 0xffff_ffff)?;
        if crc != crc1 {
            return Err(Error::Corrupt);
        }
        if self.crc(commit.block, off1, 4, crc)? != 0 {
            return Err(Error::Corrupt);
        }
        Ok(())
    }
}
