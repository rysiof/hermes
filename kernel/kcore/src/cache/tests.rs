use super::model::{Memory, WriteBackCache};
use super::*;
use std::vec::Vec;

const LINE: usize = 32;
const BASE: usize = 0x1000;
const RAM: usize = 4096;

struct Ram(Vec<u8>);

impl Memory for Ram {
    fn read(&mut self, address: usize, into: &mut [u8]) {
        let start = address - BASE;
        into.copy_from_slice(&self.0[start..start + into.len()]);
    }

    fn write(&mut self, address: usize, from: &[u8]) {
        let start = address - BASE;
        self.0[start..start + from.len()].copy_from_slice(from);
    }
}

/// A CPU with its cache, memory, and a device that goes straight to memory.
struct Rig {
    cache: WriteBackCache<8, 2, LINE>,
    ram: Ram,
}

impl Rig {
    fn new() -> Self {
        Self {
            cache: WriteBackCache::new(),
            ram: Ram(std::vec![0; RAM]),
        }
    }

    fn cpu_write(&mut self, start: usize, size: usize, byte: u8) {
        for at in start..start + size {
            self.cache.write(at, byte, &mut self.ram);
        }
    }

    fn cpu_read(&mut self, start: usize, size: usize) -> Vec<u8> {
        (start..start + size)
            .map(|at| self.cache.read(at, &mut self.ram))
            .collect()
    }

    fn device_write(&mut self, start: usize, size: usize, byte: u8) {
        self.ram.write(start, &std::vec![byte; size]);
    }

    fn device_read(&mut self, start: usize, size: usize) -> Vec<u8> {
        let mut bytes = std::vec![0; size];
        self.ram.read(start, &mut bytes);
        bytes
    }

    /// The real thing: exactly what `hermes::cache` does for a range.
    fn range(&mut self, op: LineOp, start: usize, size: usize) {
        for (at, line_op) in range_ops(op, start, size, LINE, LINE) {
            self.cache.line_op(line_op, at, &mut self.ram);
        }
    }

    fn before_device(&mut self, direction: DmaDirection, start: usize, size: usize) {
        self.range(dma_before_device(direction), start, size);
    }

    fn after_device(&mut self, direction: DmaDirection, start: usize, size: usize) {
        if let Some(op) = dma_after_device(direction) {
            self.range(op, start, size);
        }
    }

    fn speculate_range(&mut self, start: usize, size: usize) {
        for at in lines(start, size, LINE) {
            self.cache.speculate(at, &mut self.ram);
        }
    }
}

fn all(bytes: &[u8], byte: u8) -> bool {
    bytes.iter().all(|b| *b == byte)
}

#[test]
fn lines_touched_by_a_range() {
    let walk = |start, size, line| lines(start, size, line).collect::<Vec<_>>();
    assert_eq!(walk(0x100, 32, 32), [0x100]);
    assert_eq!(walk(0x100, 33, 32), [0x100, 0x120]);
    assert_eq!(walk(0x11f, 2, 32), [0x100, 0x120]);
    assert_eq!(walk(0x101, 1, 32), [0x100]);
    assert_eq!(walk(0x100, 0, 32), []);
    assert_eq!(walk(0x100, 32, 0), []);
    assert_eq!(walk(usize::MAX, 1, 64), [usize::MAX & !63]);
    // A range past the end of memory stops there, rather than wrapping to the bottom.
    assert_eq!(
        walk(usize::MAX - 70, 1000, 64),
        [(usize::MAX - 70) & !63, usize::MAX & !63]
    );
}

#[test]
fn walking_ends_at_the_top_of_memory() {
    let top = usize::MAX & !63;
    let ops: Vec<_> = range_ops(LineOp::Invalidate, top, 64, 64, 64).collect();
    assert_eq!(ops, [(top, LineOp::Invalidate)]);
}

#[test]
fn invalidate_keeps_partial_lines_from_being_dropped() {
    let ops = |start, size| range_ops(LineOp::Invalidate, start, size, 32, 32).collect::<Vec<_>>();
    assert_eq!(
        ops(0x100, 64),
        [(0x100, LineOp::Invalidate), (0x120, LineOp::Invalidate)]
    );
    assert_eq!(
        ops(0x110, 64),
        [
            (0x100, LineOp::CleanInvalidate),
            (0x120, LineOp::Invalidate),
            (0x140, LineOp::CleanInvalidate)
        ],
    );
    assert_eq!(
        ops(0x100, 40),
        [(0x100, LineOp::Invalidate), (0x120, LineOp::CleanInvalidate)]
    );
    assert_eq!(
        ops(0x108, 56),
        [(0x100, LineOp::CleanInvalidate), (0x120, LineOp::Invalidate)]
    );
    assert_eq!(ops(0x108, 8), [(0x100, LineOp::CleanInvalidate)]);
}

#[test]
fn others_apply_to_each_line_as_they_lose_nothing() {
    for op in [LineOp::Clean, LineOp::CleanInvalidate] {
        let ops: Vec<_> = range_ops(op, 0x110, 64, 32, 32).collect();
        assert_eq!(ops, [(0x100, op), (0x120, op), (0x140, op)]);
    }
}

#[test]
fn a_longer_writeback_granule_decides_what_is_partial() {
    // Lines of 32 and a level beyond with 64: dropping a 32 byte line of a 64 byte block in the
    // range's end could take the neighbour's half with it, at the level beyond.
    let ops: Vec<_> = range_ops(LineOp::Invalidate, 0x120, 0x60, 32, 64).collect();
    assert_eq!(
        ops,
        [
            (0x120, LineOp::CleanInvalidate),
            (0x140, LineOp::Invalidate),
            (0x160, LineOp::Invalidate)
        ],
    );
    let ops: Vec<_> = range_ops(LineOp::Invalidate, 0x100, 0x60, 32, 64).collect();
    assert_eq!(
        ops,
        [
            (0x100, LineOp::Invalidate),
            (0x120, LineOp::Invalidate),
            (0x140, LineOp::CleanInvalidate)
        ],
    );
}

#[test]
fn exclusivity() {
    assert!(is_exclusive(0x100, 64, 64));
    assert!(is_exclusive(0x100, 0, 64));
    assert!(is_exclusive(0x101, 3, 0));
    assert!(!is_exclusive(0x108, 64, 64));
    assert!(!is_exclusive(0x100, 65, 64));
    assert!(!is_exclusive(0x100, 32, 64));
}

// Arm's own registers, as read from the CPUs QEMU has.

#[test]
fn geometry_of_a_cortex_a53() {
    let ctr = Ctr(0x8444_8004);
    assert_eq!(
        (ctr.data_line(), ctr.instr_line(), ctr.writeback_granule()),
        (64, 64, Some(64))
    );
    assert!(!ctr.idc() && !ctr.dic());
    let clidr = Clidr(0x0a20_0023);
    assert_eq!(clidr.level_of_coherence(), 2);
    assert!(clidr.has_data(0) && clidr.has_data(1) && !clidr.has_data(2));
    assert!(clidr.has_instructions(0) && clidr.has_instructions(1) && !clidr.has_instructions(2));
    let l1 = Geometry::from_ccsidr(0x700f_e01a, false);
    assert_eq!(
        l1,
        Geometry {
            line_size: 64,
            sets: 128,
            ways: 4
        }
    );
    assert_eq!(l1.size(), 32 * 1024);
    assert_eq!(Geometry::from_ccsidr(0x707f_e07a, false).size(), 1024 * 1024);
}

#[test]
fn geometry_with_ccidx() {
    // Sets above bit 32, ways of up to 21 bits.
    let raw: u64 = (0x3ff << 32) | (0x1f << 3) | 2;
    assert_eq!(
        Geometry::from_ccsidr(raw, true),
        Geometry {
            line_size: 64,
            sets: 1024,
            ways: 32
        }
    );
}

#[test]
fn a_cpu_without_cwg_has_no_granule_to_say() {
    assert_eq!(Ctr(0x8003_8003).writeback_granule(), None);
    assert_eq!(Ctr(0x8003_8003).data_line(), 32);
}

#[test]
fn what_coherence_says_goes() {
    // Tells of a level with a cache, past which nothing's needed to reach memory.
    let clidr = Clidr(1 << 24 | 0o43);
    assert!(clidr.has_data(0));
    assert!(!clidr.has_data(1));
    assert_eq!(Clidr(0).level_of_coherence(), 0);
    assert!(!Clidr(0).has_data(0));
    // An instruction cache alone isn't for data maintenance.
    assert!(!Clidr(2 << 24 | 0o1).has_data(0));
}

#[test]
fn geometry_from_cpuid() {
    // Level 1 data: 8 ways, 1 partition, 64 byte lines, 64 sets.
    let (kind, level, geometry) = Geometry::from_cpuid(0x121, (7 << 22) | 63, 63).unwrap();
    assert_eq!((kind, level), (CacheKind::Data, 0));
    assert_eq!(
        geometry,
        Geometry {
            line_size: 64,
            sets: 64,
            ways: 8
        }
    );
    assert_eq!(geometry.size(), 32 * 1024);
    assert_eq!(Geometry::from_cpuid(0x142, 0, 0).unwrap().0, CacheKind::Instruction);
    assert_eq!(Geometry::from_cpuid(0x163, 0, 0).unwrap().0, CacheKind::Unified);
    assert_eq!(Geometry::from_cpuid(0, 0, 0), None);
}

#[test]
fn set_way_words_are_as_arm_lays_them_out() {
    let g = Geometry {
        line_size: 64,
        sets: 128,
        ways: 4,
    };
    // Way in the top two bits, set from bit 6, level from bit 1.
    assert_eq!(set_way_word(&g, 0, 0, 0), 0);
    assert_eq!(set_way_word(&g, 0, 1, 0), 1 << 6);
    assert_eq!(set_way_word(&g, 0, 127, 3), 3 << 30 | 127 << 6);
    assert_eq!(set_way_word(&g, 1, 0, 1), 1 << 30 | 1 << 1);
    // Eight ways needs three bits, and three ways needs two.
    let g8 = Geometry {
        line_size: 32,
        sets: 2,
        ways: 8,
    };
    assert_eq!(set_way_word(&g8, 0, 1, 7), 7 << 29 | 1 << 5);
    let g3 = Geometry {
        line_size: 32,
        sets: 2,
        ways: 3,
    };
    assert_eq!(set_way_word(&g3, 0, 1, 2), 2 << 30 | 1 << 5);
    // What QEMU's M7 reports: nothing, which decodes to one way, and no shift by 32.
    let none = Geometry::from_ccsidr(0, false);
    assert_eq!(
        none,
        Geometry {
            line_size: 16,
            sets: 1,
            ways: 1
        }
    );
    assert_eq!(set_way_word(&none, 0, 0, 0), 0);
}

#[test]
fn set_ways_covers_each_once() {
    for (sets, ways) in [(1, 1), (1, 4), (128, 4), (64, 8), (512, 16), (3, 3)] {
        let g = Geometry {
            line_size: 32,
            sets,
            ways,
        };
        let mut words: Vec<_> = set_ways(g, 1).collect();
        assert_eq!(words.len(), sets * ways);
        for word in &words {
            let (level, set, way) = set_way_from_word(&g, *word);
            assert_eq!(level, 1);
            assert!(set < sets.next_power_of_two() && way < ways.next_power_of_two());
        }
        words.sort_unstable();
        words.dedup();
        assert_eq!(words.len(), sets * ways);
    }
}

// The model itself: it had better be able to show the things below going wrong.

#[test]
fn model_writes_back_when_evicted_and_not_before() {
    let mut rig = Rig::new();
    rig.cpu_write(BASE, 4, 0xaa);
    assert!(rig.cache.is_dirty(BASE));
    assert!(all(&rig.device_read(BASE, 4), 0));
    // Same set, two ways: this takes two more lines to push the first out.
    let same_set = 8 * LINE;
    rig.cache.read(BASE + same_set, &mut rig.ram);
    assert!(all(&rig.device_read(BASE, 4), 0));
    rig.cache.read(BASE + 2 * same_set, &mut rig.ram);
    assert!(all(&rig.device_read(BASE, 4), 0xaa));
    assert!(!rig.cache.holds(BASE));
}

#[test]
fn model_invalidate_loses_dirty_data() {
    let mut rig = Rig::new();
    rig.cpu_write(BASE, 4, 0xaa);
    rig.cache.line_op(LineOp::Invalidate, BASE, &mut rig.ram);
    assert!(all(&rig.cpu_read(BASE, 4), 0));
}

#[test]
fn model_clean_keeps_the_line() {
    let mut rig = Rig::new();
    rig.cpu_write(BASE, 4, 0xaa);
    rig.cache.line_op(LineOp::Clean, BASE, &mut rig.ram);
    assert!(rig.cache.holds(BASE) && !rig.cache.is_dirty(BASE));
    assert!(all(&rig.device_read(BASE, 4), 0xaa));
}

#[test]
fn model_off_goes_straight_to_memory() {
    let mut rig = Rig::new();
    rig.cache.set_enabled(false);
    rig.cpu_write(BASE, 4, 0xaa);
    assert!(!rig.cache.holds(BASE));
    assert!(all(&rig.device_read(BASE, 4), 0xaa));
}

// Transfers done as `hermes::cache` does them, and what goes wrong without each part.

const BUFFER: usize = BASE + 4 * LINE;
const SIZE: usize = 3 * LINE;

#[test]
fn device_reads_what_the_cpu_wrote() {
    let mut rig = Rig::new();
    rig.cpu_write(BUFFER, SIZE, 0xaa);
    rig.before_device(DmaDirection::ToDevice, BUFFER, SIZE);
    assert!(all(&rig.device_read(BUFFER, SIZE), 0xaa));
    // Still there for the CPU, and nothing needed afterwards.
    rig.after_device(DmaDirection::ToDevice, BUFFER, SIZE);
    assert!(all(&rig.cpu_read(BUFFER, SIZE), 0xaa));
}

#[test]
fn wrong_no_flush_means_the_device_reads_stale_data() {
    let mut rig = Rig::new();
    rig.cpu_write(BUFFER, SIZE, 0xaa);
    assert!(all(&rig.device_read(BUFFER, SIZE), 0));
}

#[test]
fn cpu_reads_what_the_device_wrote() {
    let mut rig = Rig::new();
    rig.cpu_read(BUFFER, SIZE);
    rig.before_device(DmaDirection::FromDevice, BUFFER, SIZE);
    rig.device_write(BUFFER, SIZE, 0xbb);
    rig.after_device(DmaDirection::FromDevice, BUFFER, SIZE);
    assert!(all(&rig.cpu_read(BUFFER, SIZE), 0xbb));
}

#[test]
fn wrong_no_invalidate_means_the_cpu_reads_stale_data() {
    let mut rig = Rig::new();
    rig.cpu_read(BUFFER, SIZE);
    rig.device_write(BUFFER, SIZE, 0xbb);
    assert!(all(&rig.cpu_read(BUFFER, SIZE), 0));
}

#[test]
fn a_speculative_load_during_the_transfer_is_dealt_with() {
    let mut rig = Rig::new();
    rig.before_device(DmaDirection::FromDevice, BUFFER, SIZE);
    rig.device_write(BUFFER, LINE, 0xbb);
    rig.speculate_range(BUFFER, SIZE);
    rig.device_write(BUFFER, SIZE, 0xbb);
    rig.after_device(DmaDirection::FromDevice, BUFFER, SIZE);
    assert!(all(&rig.cpu_read(BUFFER, SIZE), 0xbb));
}

#[test]
fn wrong_invalidate_only_before_misses_a_speculative_load() {
    let mut rig = Rig::new();
    rig.before_device(DmaDirection::FromDevice, BUFFER, SIZE);
    rig.speculate_range(BUFFER, SIZE);
    rig.device_write(BUFFER, SIZE, 0xbb);
    assert!(all(&rig.cpu_read(BUFFER, SIZE), 0));
}

#[test]
fn dirty_lines_do_not_land_on_what_the_device_wrote() {
    let mut rig = Rig::new();
    rig.cpu_write(BUFFER, SIZE, 0xaa);
    rig.before_device(DmaDirection::FromDevice, BUFFER, SIZE);
    rig.device_write(BUFFER, SIZE, 0xbb);
    rig.cache.evict_all(&mut rig.ram);
    rig.after_device(DmaDirection::FromDevice, BUFFER, SIZE);
    assert!(all(&rig.cpu_read(BUFFER, SIZE), 0xbb));
}

#[test]
fn wrong_invalidate_only_after_lets_an_eviction_overwrite_the_device() {
    let mut rig = Rig::new();
    rig.cpu_write(BUFFER, SIZE, 0xaa);
    rig.device_write(BUFFER, SIZE, 0xbb);
    rig.cache.evict_all(&mut rig.ram);
    rig.after_device(DmaDirection::FromDevice, BUFFER, SIZE);
    assert!(all(&rig.cpu_read(BUFFER, SIZE), 0xaa));
}

#[test]
fn wrong_clean_after_the_device_overwrites_it() {
    let mut rig = Rig::new();
    rig.cpu_write(BUFFER, SIZE, 0xaa);
    rig.device_write(BUFFER, SIZE, 0xbb);
    rig.range(LineOp::CleanInvalidate, BUFFER, SIZE);
    assert!(all(&rig.cpu_read(BUFFER, SIZE), 0xaa));
}

#[test]
fn what_a_device_does_not_write_is_what_the_cpu_last_wrote() {
    let mut rig = Rig::new();
    rig.cpu_write(BUFFER, SIZE, 0xaa);
    rig.before_device(DmaDirection::FromDevice, BUFFER, SIZE);
    rig.device_write(BUFFER, LINE, 0xbb);
    rig.after_device(DmaDirection::FromDevice, BUFFER, SIZE);
    assert!(all(&rig.cpu_read(BUFFER, LINE), 0xbb));
    assert!(all(&rig.cpu_read(BUFFER + LINE, SIZE - LINE), 0xaa));
}

#[test]
fn both_ways() {
    let mut rig = Rig::new();
    rig.cpu_write(BUFFER, SIZE, 0xaa);
    rig.before_device(DmaDirection::Bidirectional, BUFFER, SIZE);
    assert!(all(&rig.device_read(BUFFER, SIZE), 0xaa));
    rig.speculate_range(BUFFER, SIZE);
    rig.device_write(BUFFER, SIZE, 0xbb);
    rig.after_device(DmaDirection::Bidirectional, BUFFER, SIZE);
    assert!(all(&rig.cpu_read(BUFFER, SIZE), 0xbb));
}

// Lines shared with something else.

#[test]
fn invalidating_a_range_keeps_dirty_neighbours_at_both_ends() {
    let mut rig = Rig::new();
    let start = BUFFER + 8;
    let size = 2 * LINE;
    rig.cpu_write(BUFFER, 8, 0x11);
    rig.cpu_write(start + size, 8, 0x22);
    rig.cpu_read(start, size);
    rig.range(LineOp::Invalidate, start, size);
    assert!(all(&rig.cpu_read(BUFFER, 8), 0x11));
    assert!(all(&rig.cpu_read(start + size, 8), 0x22));
}

/// What a port that hands an unaligned range to hardware does, as it looks to the hardware: every
/// line touched gets invalidated.
fn range_rounded_out(rig: &mut Rig, start: usize, size: usize) {
    for at in lines(start, size, LINE) {
        rig.cache.line_op(LineOp::Invalidate, at, &mut rig.ram);
    }
}

/// And what one does that rounds the other way, so as to do no harm: only whole lines.
fn range_rounded_in(rig: &mut Rig, start: usize, size: usize) {
    for at in lines(start, size, LINE) {
        if at >= start && at + LINE <= start + size {
            rig.cache.line_op(LineOp::Invalidate, at, &mut rig.ram);
        }
    }
}

#[test]
fn wrong_rounding_out_loses_neighbours() {
    let mut rig = Rig::new();
    let start = BUFFER + 8;
    let size = 2 * LINE;
    rig.cpu_write(BUFFER, 8, 0x11);
    rig.cpu_write(start + size, 8, 0x22);
    rig.cpu_read(start, size);
    range_rounded_out(&mut rig, start, size);
    assert!(all(&rig.cpu_read(BUFFER, 8), 0));
    assert!(all(&rig.cpu_read(start + size, 8), 0));
}

#[test]
fn wrong_rounding_in_leaves_the_ends_stale() {
    let mut rig = Rig::new();
    let start = BUFFER + 8;
    let size = 2 * LINE;
    rig.cpu_read(start, size);
    rig.device_write(start, size, 0xbb);
    range_rounded_in(&mut rig, start, size);
    assert!(all(&rig.cpu_read(start, LINE - 8), 0));
    assert!(all(&rig.cpu_read(start + LINE - 8, LINE), 0xbb));
}

#[test]
fn a_partial_line_is_right_if_nothing_touches_its_neighbour_during_the_transfer() {
    let mut rig = Rig::new();
    let start = BUFFER + 8;
    let size = 2 * LINE;
    rig.cpu_write(BUFFER, 8, 0x11);
    rig.before_device(DmaDirection::FromDevice, start, size);
    rig.device_write(start, size, 0xbb);
    rig.after_device(DmaDirection::FromDevice, start, size);
    assert!(all(&rig.cpu_read(start, size), 0xbb));
    assert!(all(&rig.cpu_read(BUFFER, 8), 0x11));
}

#[test]
fn a_neighbour_written_during_the_transfer_can_not_come_out_right() {
    let mut rig = Rig::new();
    let start = BUFFER + 8;
    let size = 2 * LINE;
    rig.before_device(DmaDirection::FromDevice, start, size);
    // Its line comes back, and is dirty, with the old contents of the buffer's part of it too.
    rig.cpu_write(BUFFER, 8, 0x11);
    rig.device_write(start, size, 0xbb);
    rig.after_device(DmaDirection::FromDevice, start, size);
    // The neighbour's kept, and that's at the cost of what the device wrote. If dropped instead, it's
    // the neighbour that's lost. That's what `is_exclusive` is for.
    assert!(all(&rig.cpu_read(BUFFER, 8), 0x11));
    assert!(all(&rig.cpu_read(start, LINE - 8), 0));
    assert!(!is_exclusive(start, size, LINE));
}

#[test]
fn an_exclusive_buffer_is_right_whatever_its_neighbours_do() {
    let mut rig = Rig::new();
    assert!(is_exclusive(BUFFER, SIZE, LINE));
    rig.before_device(DmaDirection::FromDevice, BUFFER, SIZE);
    rig.device_write(BUFFER, SIZE, 0xbb);
    rig.cpu_write(BUFFER - 8, 8, 0x11);
    rig.cpu_write(BUFFER + SIZE, 8, 0x22);
    rig.after_device(DmaDirection::FromDevice, BUFFER, SIZE);
    assert!(all(&rig.cpu_read(BUFFER, SIZE), 0xbb));
    assert!(all(&rig.cpu_read(BUFFER - 8, 8), 0x11));
    assert!(all(&rig.cpu_read(BUFFER + SIZE, 8), 0x22));
}

// By set and way.

/// Every level in order, as `hermes::cache` does.
fn set_way_all(rig: &mut Rig, op: LineOp) {
    for word in set_ways(rig.cache.geometry(), 0) {
        rig.cache.set_way_op(op, 0, word, &mut rig.ram);
    }
}

#[test]
fn set_way_clean_reaches_everything() {
    let mut rig = Rig::new();
    // More than one way of each set.
    rig.cpu_write(BASE, 16 * LINE, 0xaa);
    set_way_all(&mut rig, LineOp::Clean);
    assert!(all(&rig.device_read(BASE, 16 * LINE), 0xaa));
    for at in lines(BASE, 16 * LINE, LINE) {
        assert!(!rig.cache.is_dirty(at));
    }
}

#[test]
fn set_way_clean_invalidate_empties_it() {
    let mut rig = Rig::new();
    rig.cpu_write(BASE, 16 * LINE, 0xaa);
    set_way_all(&mut rig, LineOp::CleanInvalidate);
    assert!(all(&rig.device_read(BASE, 16 * LINE), 0xaa));
    for at in lines(BASE, 16 * LINE, LINE) {
        assert!(!rig.cache.holds(at));
    }
}

#[test]
fn wrong_a_word_laid_out_for_other_geometry_misses_lines() {
    let mut rig = Rig::new();
    rig.cpu_write(BASE, 16 * LINE, 0xaa);
    // By a line length of 64 where it's 32, half the sets get done twice, and half not at all.
    let wrong = Geometry {
        line_size: 64,
        ..rig.cache.geometry()
    };
    for word in set_ways(wrong, 0) {
        rig.cache.set_way_op(LineOp::Clean, 0, word, &mut rig.ram);
    }
    assert!(!all(&rig.device_read(BASE, 16 * LINE), 0xaa));
}

#[test]
fn wrong_a_word_for_another_level_does_nothing_here() {
    let mut rig = Rig::new();
    rig.cpu_write(BASE, LINE, 0xaa);
    for word in set_ways(rig.cache.geometry(), 1) {
        rig.cache.set_way_op(LineOp::Clean, 0, word, &mut rig.ram);
    }
    assert!(all(&rig.device_read(BASE, LINE), 0));
}

/// Memory as seen through an outer cache, for two levels.
struct Outer<'a> {
    cache: &'a mut WriteBackCache<16, 4, LINE>,
    ram: &'a mut Ram,
}

impl Memory for Outer<'_> {
    fn read(&mut self, address: usize, into: &mut [u8]) {
        for (index, byte) in into.iter_mut().enumerate() {
            *byte = self.cache.read(address + index, self.ram);
        }
    }

    fn write(&mut self, address: usize, from: &[u8]) {
        for (index, byte) in from.iter().enumerate() {
            self.cache.write(address + index, *byte, self.ram);
        }
    }
}

#[test]
fn levels_are_cleaned_from_the_inside_out() {
    let mut l1 = WriteBackCache::<8, 2, LINE>::new();
    let mut l2 = WriteBackCache::<16, 4, LINE>::new();
    let mut ram = Ram(std::vec![0; RAM]);
    let (g1, g2) = (l1.geometry(), l2.geometry());

    let mut outer = Outer {
        cache: &mut l2,
        ram: &mut ram,
    };
    for at in BASE..BASE + LINE {
        l1.write(at, 0xaa, &mut outer);
    }
    // The wrong way round first: the data's still dirty in the first level, and stays out of memory.
    for word in set_ways(g2, 1) {
        l2.set_way_op(LineOp::Clean, 1, word, &mut ram);
    }
    let mut outer = Outer {
        cache: &mut l2,
        ram: &mut ram,
    };
    for word in set_ways(g1, 0) {
        l1.set_way_op(LineOp::Clean, 0, word, &mut outer);
    }
    assert_eq!(ram.0[0], 0, "cleaning the outer level first left this short of memory");

    // As it's done: level 0, then 1.
    for word in set_ways(g2, 1) {
        l2.set_way_op(LineOp::Clean, 1, word, &mut ram);
    }
    assert_eq!(ram.0[0], 0xaa);
}

// Reset.

#[test]
fn wrong_turning_a_cache_on_without_invalidating_uses_what_reset_left() {
    let mut rig = Rig::new();
    rig.cache.set_enabled(false);
    rig.cpu_write(BUFFER, LINE, 0x33);
    rig.cache.fill_with_garbage(&[BUFFER], 0xee);
    rig.cache.set_enabled(true);
    assert!(all(&rig.cpu_read(BUFFER, LINE), 0xee));
}

#[test]
fn invalidating_before_turning_a_cache_on_is_what_gets_memory_back() {
    let mut rig = Rig::new();
    rig.cache.set_enabled(false);
    rig.cpu_write(BUFFER, LINE, 0x33);
    rig.cache.fill_with_garbage(&[BUFFER], 0xee);
    set_way_all(&mut rig, LineOp::Invalidate);
    rig.cache.set_enabled(true);
    assert!(all(&rig.cpu_read(BUFFER, LINE), 0x33));
    assert!(all(&rig.device_read(BUFFER, LINE), 0x33));
}

// Everything at once: any amount of CPU work on memory it owns, evictions and speculation at any
// moment, and transfers on a line-aligned buffer, against what each byte should be.

#[test]
fn random_workload_never_loses_a_byte() {
    use crate::testutil::Rng;
    const ARENA: usize = BASE + 32 * LINE;
    const ARENA_SIZE: usize = 64 * LINE;
    for seed in 1..200 {
        let mut rng = Rng::new(seed);
        let mut rig = Rig::new();
        let mut expected = std::vec![0u8; RAM];
        let index = |at: usize| at - BASE;
        for _ in 0..400 {
            match rng.below(6) {
                0 => {
                    let (at, byte) = (ARENA + rng.below(ARENA_SIZE as u64) as usize, rng.below(256) as u8);
                    rig.cache.write(at, byte, &mut rig.ram);
                    expected[index(at)] = byte;
                }
                1 => {
                    let at = ARENA + rng.below(ARENA_SIZE as u64) as usize;
                    assert_eq!(rig.cache.read(at, &mut rig.ram), expected[index(at)]);
                }
                2 => {
                    let at = BASE + rng.below(RAM as u64) as usize;
                    rig.cache.evict(at, &mut rig.ram);
                }
                3 => {
                    let at = ARENA + rng.below(ARENA_SIZE as u64) as usize;
                    rig.cache.speculate(at, &mut rig.ram);
                }
                _ => {
                    // A transfer, in whole lines, with a noisy CPU next door all through it.
                    let first = ARENA + LINE * rng.below(62) as usize;
                    let size = LINE * (1 + rng.below(2) as usize);
                    let direction = [
                        DmaDirection::ToDevice,
                        DmaDirection::FromDevice,
                        DmaDirection::Bidirectional,
                    ][rng.below(3) as usize];
                    rig.before_device(direction, first, size);
                    if direction != DmaDirection::FromDevice {
                        assert_eq!(
                            rig.device_read(first, size),
                            expected[index(first)..index(first + size)]
                        );
                    }
                    for _ in 0..rng.below(4) {
                        let near = ARENA + rng.below(ARENA_SIZE as u64) as usize;
                        if near >= first && near < first + size {
                            rig.cache.speculate(near, &mut rig.ram);
                        } else {
                            let byte = rng.below(256) as u8;
                            rig.cache.write(near, byte, &mut rig.ram);
                            expected[index(near)] = byte;
                        }
                    }
                    if direction != DmaDirection::ToDevice {
                        let byte = rng.below(256) as u8;
                        rig.device_write(first, size, byte);
                        expected[index(first)..index(first + size)].fill(byte);
                    }
                    rig.after_device(direction, first, size);
                }
            }
        }
        for at in (ARENA..ARENA + ARENA_SIZE).step_by(7) {
            assert_eq!(rig.cache.read(at, &mut rig.ram), expected[index(at)], "seed {seed}");
        }
    }
}
