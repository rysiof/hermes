//! The arithmetic of cache maintenance: which lines a range touches, what may be done to each, and
//! how a cache's geometry says what to name to reach all of it. It's all pure, so that it can be
//! tested against [`model`], which is the only place a cache's contents can be seen: QEMU doesn't
//! model them. See `docs/DESIGN.md` §7.22.

pub mod model;

#[cfg(test)]
mod tests;

/// What to do to a line of a data cache. Named as hardware does: Zephyr's "flush" is [`LineOp::Clean`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineOp {
    /// If dirty, write it to memory. It stays in the cache.
    Clean,
    /// Drop it. Anything dirty in it is lost.
    Invalidate,
    /// Write it to memory if dirty, and drop it.
    CleanInvalidate,
}

/// Which way data is going in a transfer by a device that doesn't see into the CPU's caches.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DmaDirection {
    /// The device reads the buffer.
    ToDevice,
    /// The device writes the buffer.
    FromDevice,
    /// Both.
    Bidirectional,
}

/// What to do to a buffer before giving it to a device. Dirty lines have to reach memory: the device
/// wouldn't see them otherwise, and if it writes, a later eviction would land on what it wrote. A
/// device that writes needs the lines gone too, so as not to be evicted at all. That's a clean as well
/// as an invalidate, rather than just dropping them, so that what a device doesn't get round to writing
/// holds what the CPU last put there, not something older.
pub const fn dma_before_device(direction: DmaDirection) -> LineOp {
    match direction {
        DmaDirection::ToDevice => LineOp::Clean,
        DmaDirection::FromDevice | DmaDirection::Bidirectional => LineOp::CleanInvalidate,
    }
}

/// What to do to a buffer on getting it back from a device. A device that wrote it needs another
/// invalidate, however clean the cache was left: a CPU may speculatively load any Normal memory at any
/// moment, so that lines holding the old contents can have come back during the transfer.
pub const fn dma_after_device(direction: DmaDirection) -> Option<LineOp> {
    match direction {
        DmaDirection::ToDevice => None,
        DmaDirection::FromDevice | DmaDirection::Bidirectional => Some(LineOp::Invalidate),
    }
}

/// The start of each line a range touches. Nothing at all if it's empty, or there's no line size, and
/// the last byte of the address space can be in a range.
#[derive(Clone, Debug)]
pub struct Lines {
    at: usize,
    stride: usize,
    left: usize,
}

/// `line` is a power of two, or zero for no cache.
pub const fn lines(start: usize, size: usize, line: usize) -> Lines {
    if size == 0 || line == 0 {
        return Lines {
            at: 0,
            stride: 0,
            left: 0,
        };
    }
    let first = start & !(line - 1);
    let last = start.saturating_add(size - 1) & !(line - 1);
    Lines {
        at: first,
        stride: line,
        left: (last - first) / line + 1,
    }
}

impl Iterator for Lines {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.left == 0 {
            return None;
        }
        let at = self.at;
        self.left -= 1;
        // Stepping past the last line would wrap, with nothing left to use it.
        self.at = at.wrapping_add(self.stride);
        Some(at)
    }
}

/// What to do to each line of a range: see [`range_ops`].
#[derive(Clone, Debug)]
pub struct RangeOps {
    lines: Lines,
    op: LineOp,
    start: usize,
    last: usize,
    granule: usize,
}

/// The operations that do `op` to a range, walking `stride` bytes at a time, in a cache where a write
/// back can rewrite `granule` bytes at a time: `stride` at least, and more if there's a level beyond
/// with longer lines.
///
/// `Clean` and `CleanInvalidate` lose nothing, so they apply to each line touched. `Invalidate` is what
/// needs care: a line at either end that the range only partly covers holds someone else's bytes as
/// well, maybe dirty, and dropping it would lose them. So those lines get `CleanInvalidate`, and only
/// those wholly in the range are dropped. Rounding the range in instead would leave stale data in the
/// range's own bytes. This keeps the neighbour's data, but can't make the range's bytes correct in
/// every case: see [`is_exclusive`].
pub const fn range_ops(op: LineOp, start: usize, size: usize, stride: usize, granule: usize) -> RangeOps {
    RangeOps {
        lines: lines(start, size, stride),
        op,
        start,
        last: if size == 0 {
            start
        } else {
            start.saturating_add(size - 1)
        },
        granule: if granule > stride { granule } else { stride },
    }
}

impl Iterator for RangeOps {
    type Item = (usize, LineOp);

    fn next(&mut self) -> Option<(usize, LineOp)> {
        let at = self.lines.next()?;
        let op = match self.op {
            LineOp::Invalidate => {
                let block = at & !(self.granule - 1);
                if block >= self.start && block + (self.granule - 1) <= self.last {
                    LineOp::Invalidate
                } else {
                    LineOp::CleanInvalidate
                }
            }
            other => other,
        };
        Some((at, op))
    }
}

/// Whether a range shares no line with anything else, the condition for a device to write it safely.
/// If it does share one and anything uses the neighbour during the transfer, the line is back in the
/// cache, and its whole length goes one way or the other: writing it back overwrites what the device
/// wrote, and dropping it loses what the CPU wrote. No sequence of operations gets around that.
pub const fn is_exclusive(start: usize, size: usize, granule: usize) -> bool {
    if size == 0 || granule <= 1 {
        return true;
    }
    start & (granule - 1) == 0 && size & (granule - 1) == 0
}

/// How a level of cache is arranged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Geometry {
    pub line_size: usize,
    pub sets: usize,
    pub ways: usize,
}

impl Geometry {
    pub const fn size(&self) -> usize {
        self.line_size * self.sets * self.ways
    }

    /// From an Arm CCSIDR. Which layout that has depends on whether the CPU has FEAT_CCIDX, as it
    /// says in ID_AA64MMFR2_EL1, which makes it 64 bits with wider fields on AArch64.
    pub const fn from_ccsidr(ccsidr: u64, ccidx: bool) -> Self {
        let line_size = 1 << ((ccsidr & 7) + 4);
        let (ways, sets) = if ccidx {
            ((ccsidr >> 3) & 0x1f_ffff, (ccsidr >> 32) & 0xff_ffff)
        } else {
            ((ccsidr >> 3) & 0x3ff, (ccsidr >> 13) & 0x7fff)
        };
        Self {
            line_size,
            sets: sets as usize + 1,
            ways: ways as usize + 1,
        }
    }

    /// From x86's CPUID leaf 4 or AMD's 0x8000001D, which agree on this. `None` if `eax` says there's
    /// no such cache. Otherwise its kind and level, where the first level is 0.
    pub const fn from_cpuid(eax: u32, ebx: u32, ecx: u32) -> Option<(CacheKind, u32, Self)> {
        let kind = match eax & 0x1f {
            1 => CacheKind::Data,
            2 => CacheKind::Instruction,
            3 => CacheKind::Unified,
            _ => return None,
        };
        let level = ((eax >> 5) & 7).saturating_sub(1);
        let geometry = Self {
            line_size: (ebx & 0xfff) as usize + 1,
            sets: ecx as usize + 1,
            ways: (ebx >> 22) as usize + 1,
        };
        Some((kind, level, geometry))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CacheKind {
    Data,
    Instruction,
    Unified,
}

/// What's in an Arm CTR or CTR_EL0, which all the profiles lay out alike.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ctr(pub u64);

impl Ctr {
    /// The shortest data cache line at any level, which is the stride to walk a range at.
    pub const fn data_line(self) -> usize {
        4 << ((self.0 >> 16) & 0xf)
    }

    /// The shortest instruction cache line at any level.
    pub const fn instr_line(self) -> usize {
        4 << (self.0 & 0xf)
    }

    /// The most a write-back can rewrite in one go, or `None` if the CPU doesn't say.
    pub const fn writeback_granule(self) -> Option<usize> {
        match (self.0 >> 24) & 0xf {
            0 => None,
            field => Some(4 << field),
        }
    }

    /// Whether cleaning to the point of unification isn't needed for instructions to see data.
    pub const fn idc(self) -> bool {
        self.0 >> 28 & 1 != 0
    }

    /// Whether invalidating instructions to the point of unification isn't needed either.
    pub const fn dic(self) -> bool {
        self.0 >> 29 & 1 != 0
    }
}

/// What's in an Arm CLIDR: which levels there are, as far as anyone can see through the cache.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Clidr(pub u64);

impl Clidr {
    /// How many levels a write has to go through to reach memory.
    pub const fn level_of_coherence(self) -> u32 {
        (self.0 >> 24 & 7) as u32
    }

    const fn cache_type(self, level: u32) -> u64 {
        self.0 >> (3 * level) & 7
    }

    /// Whether this level, from 0, has a cache that holds data, and is one to maintain.
    pub const fn has_data(self, level: u32) -> bool {
        level < self.level_of_coherence() && matches!(self.cache_type(level), 2..=4)
    }

    /// Whether this level has a separate cache for instructions, or one for both.
    pub const fn has_instructions(self, level: u32) -> bool {
        matches!(self.cache_type(level), 1 | 3 | 4)
    }
}

/// What set and way operations take to name a line, on all the Arm profiles: the way at the top of 32
/// bits, then the set from where a line's offset would end, and the level, from 0, above bit 0.
pub const fn set_way_word(geometry: &Geometry, level: u32, set: usize, way: usize) -> u32 {
    // By the number of bits ways take. With only one, nothing has to be there, and a shift by 32 isn't
    // what it should be: it would overflow.
    let way_bits = if geometry.ways > 1 {
        (way as u32) << (geometry.ways - 1).leading_zeros().saturating_sub(usize::BITS - 32)
    } else {
        0
    };
    way_bits | (set as u32) << geometry.line_size.trailing_zeros() | level << 1
}

/// Takes a word from [`set_way_word`] apart, as a cache's hardware does.
pub const fn set_way_from_word(geometry: &Geometry, word: u32) -> (u32, usize, usize) {
    let level = word >> 1 & 7;
    let set = (word >> geometry.line_size.trailing_zeros()) as usize & (geometry.sets.next_power_of_two() - 1);
    let way = if geometry.ways > 1 {
        (word >> (geometry.ways - 1).leading_zeros().saturating_sub(usize::BITS - 32)) as usize
    } else {
        0
    };
    (level, set, way)
}

/// Every set and way of a level, once each, as [`set_way_word`] names them.
#[derive(Clone, Debug)]
pub struct SetWays {
    geometry: Geometry,
    level: u32,
    set: usize,
    way: usize,
}

pub const fn set_ways(geometry: Geometry, level: u32) -> SetWays {
    SetWays {
        geometry,
        level,
        set: 0,
        way: 0,
    }
}

impl Iterator for SetWays {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        if self.set == self.geometry.sets {
            return None;
        }
        let word = set_way_word(&self.geometry, self.level, self.set, self.way);
        self.way += 1;
        if self.way == self.geometry.ways {
            self.way = 0;
            self.set += 1;
        }
        Some(word)
    }
}
