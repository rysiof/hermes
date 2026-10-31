//! A write-back cache with its contents in it: dirty lines, evictions, and memory behind it. Nothing
//! else shows what a sequence of maintenance operations does to data, as QEMU has no cache to run them
//! on. It isn't only for tests here: the simulator's port runs on this, so that `hermes::cache` as
//! a whole can be shown to work, or not, on `native_sim`.

use super::{Geometry, LineOp, set_way_from_word};

/// What's behind a cache: main memory, or another cache in front of that.
pub trait Memory {
    fn read(&mut self, address: usize, into: &mut [u8]);
    fn write(&mut self, address: usize, from: &[u8]);
}

#[derive(Clone, Copy)]
struct Line<const LINE: usize> {
    valid: bool,
    dirty: bool,
    start: usize,
    bytes: [u8; LINE],
}

/// `SETS` and `LINE` are powers of two. Reads and writes by the CPU go through it if it's on, and
/// straight past it if not, as they do on hardware, whatever it's holding.
pub struct WriteBackCache<const SETS: usize, const WAYS: usize, const LINE: usize> {
    lines: [[Line<LINE>; WAYS]; SETS],
    /// Round-robin replacement: which way is next to go.
    next_way: [usize; SETS],
    enabled: bool,
}

impl<const SETS: usize, const WAYS: usize, const LINE: usize> Default for WriteBackCache<SETS, WAYS, LINE> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const SETS: usize, const WAYS: usize, const LINE: usize> WriteBackCache<SETS, WAYS, LINE> {
    /// On, and empty. See [`Self::fill_with_garbage`] for what reset really leaves in one.
    pub const fn new() -> Self {
        const fn empty<const LINE: usize>() -> Line<LINE> {
            Line {
                valid: false,
                dirty: false,
                start: 0,
                bytes: [0; LINE],
            }
        }
        Self {
            lines: [[empty(); WAYS]; SETS],
            next_way: [0; SETS],
            enabled: true,
        }
    }

    pub const fn geometry(&self) -> Geometry {
        Geometry {
            line_size: LINE,
            sets: SETS,
            ways: WAYS,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// What a CPU can find after reset without an invalidate: lines that look valid and dirty, at the
    /// addresses given, holding this byte. On real hardware they can say anything at all.
    pub fn fill_with_garbage(&mut self, addresses: &[usize], byte: u8) {
        for address in addresses {
            let start = self.line_of(*address);
            let way = self.next_way[Self::set_of(start)];
            self.next_way[Self::set_of(start)] = (way + 1) % WAYS;
            self.lines[Self::set_of(start)][way] = Line {
                valid: true,
                dirty: true,
                start,
                bytes: [byte; LINE],
            };
        }
    }

    const fn line_of(&self, address: usize) -> usize {
        address & !(LINE - 1)
    }

    const fn set_of(start: usize) -> usize {
        (start / LINE) & (SETS - 1)
    }

    fn find(&self, start: usize) -> Option<usize> {
        self.lines[Self::set_of(start)]
            .iter()
            .position(|line| line.valid && line.start == start)
    }

    fn write_back<M: Memory>(line: &mut Line<LINE>, memory: &mut M) {
        if line.valid && line.dirty {
            memory.write(line.start, &line.bytes);
            line.dirty = false;
        }
    }

    /// The way holding this line, after loading it if need be, which can evict another.
    fn fill<M: Memory>(&mut self, start: usize, memory: &mut M) -> usize {
        if let Some(way) = self.find(start) {
            return way;
        }
        let set = Self::set_of(start);
        let way = self.next_way[set];
        self.next_way[set] = (way + 1) % WAYS;
        Self::write_back(&mut self.lines[set][way], memory);
        let mut bytes = [0; LINE];
        memory.read(start, &mut bytes);
        self.lines[set][way] = Line {
            valid: true,
            dirty: false,
            start,
            bytes,
        };
        way
    }

    /// A load by the CPU.
    pub fn read<M: Memory>(&mut self, address: usize, memory: &mut M) -> u8 {
        if !self.enabled {
            let mut byte = [0];
            memory.read(address, &mut byte);
            return byte[0];
        }
        let start = self.line_of(address);
        let way = self.fill(start, memory);
        self.lines[Self::set_of(start)][way].bytes[address - start]
    }

    /// A store by the CPU.
    pub fn write<M: Memory>(&mut self, address: usize, byte: u8, memory: &mut M) {
        if !self.enabled {
            memory.write(address, &[byte]);
            return;
        }
        let start = self.line_of(address);
        let way = self.fill(start, memory);
        let line = &mut self.lines[Self::set_of(start)][way];
        line.bytes[address - start] = byte;
        line.dirty = true;
    }

    /// What a CPU may do to Normal memory whenever it likes: load a line, without having been asked.
    pub fn speculate<M: Memory>(&mut self, address: usize, memory: &mut M) {
        if self.enabled {
            self.fill(self.line_of(address), memory);
        }
    }

    /// What a cache may do whenever it likes, or to make room: write a line back, and forget it.
    pub fn evict<M: Memory>(&mut self, address: usize, memory: &mut M) {
        self.line_op(LineOp::CleanInvalidate, address, memory);
    }

    /// Every line, as [`Self::evict`].
    pub fn evict_all<M: Memory>(&mut self, memory: &mut M) {
        for set in &mut self.lines {
            for line in set {
                Self::write_back(line, memory);
                line.valid = false;
            }
        }
    }

    pub fn holds(&self, address: usize) -> bool {
        self.find(self.line_of(address)).is_some()
    }

    pub fn is_dirty(&self, address: usize) -> bool {
        let start = self.line_of(address);
        self.find(start)
            .is_some_and(|way| self.lines[Self::set_of(start)][way].dirty)
    }

    fn apply<M: Memory>(op: LineOp, line: &mut Line<LINE>, memory: &mut M) {
        if op != LineOp::Invalidate {
            Self::write_back(line, memory);
        }
        if op != LineOp::Clean {
            line.valid = false;
            line.dirty = false;
        }
    }

    /// A maintenance operation by address. It applies whether or not the cache is on.
    pub fn line_op<M: Memory>(&mut self, op: LineOp, address: usize, memory: &mut M) {
        let start = self.line_of(address);
        if let Some(way) = self.find(start) {
            Self::apply(op, &mut self.lines[Self::set_of(start)][way], memory);
        }
    }

    /// A maintenance operation by set and way, as its operand names them. It isn't for this cache if
    /// that's another level.
    pub fn set_way_op<M: Memory>(&mut self, op: LineOp, level: u32, word: u32, memory: &mut M) {
        let (word_level, set, way) = set_way_from_word(&self.geometry(), word);
        if word_level == level && way < WAYS {
            Self::apply(op, &mut self.lines[set][way], memory);
        }
    }
}
