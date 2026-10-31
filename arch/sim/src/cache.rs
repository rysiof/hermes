//! The simulator has no cache of its own to control, and it can't put a real one between the kernel
//! and its memory. So it has [`hermes_kcore::cache::model`], which does what a cache would to
//! whatever a test asks through [`test_bed`], and whatever `hermes::cache` asks through the same
//! trait as on hardware. That shows what those do, end to end, as nothing can on QEMU, which runs
//! these operations without having a cache for them to act on. See `docs/DESIGN.md` §7.22.
//!
//! Anything else is untouched: this all acts on the memory a test has attached. On anything
//! else, maintenance is counted and does nothing, and the kernel itself doesn't run on it.

use super::Cpu;
use core::cell::UnsafeCell;
use hermes_arch_api::Arch;
use hermes_arch_api::cache::{Cache, Geometry, LineOp};
use hermes_kcore::cache::model::{Memory, WriteBackCache};
use hermes_kcore::cache::set_ways;

/// One attached range of memory. A cache's view of anything outside it is an error in a test.
#[derive(Clone, Copy)]
struct Window {
    base: usize,
    size: usize,
}

impl Memory for Window {
    fn read(&mut self, address: usize, into: &mut [u8]) {
        assert!(
            address >= self.base && address + into.len() <= self.base + self.size,
            "sim cache: read outside"
        );
        // SAFETY: inside what `test_bed::attach` was given, which is the test's for as long as it's in use.
        unsafe { core::ptr::copy_nonoverlapping(address as *const u8, into.as_mut_ptr(), into.len()) };
    }

    fn write(&mut self, address: usize, from: &[u8]) {
        assert!(
            address >= self.base && address + from.len() <= self.base + self.size,
            "sim cache: write outside"
        );
        // SAFETY: as above.
        unsafe { core::ptr::copy_nonoverlapping(from.as_ptr(), address as *mut u8, from.len()) };
    }
}

/// What it's come to, for a test to look at.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Counts {
    pub clean: u32,
    pub invalidate: u32,
    pub clean_invalidate: u32,
    pub set_way: u32,
    pub data_finish: u32,
    pub instr_line: u32,
    pub instr_all: u32,
    pub instr_finish: u32,
}

const LINE: usize = 64;
const SETS: usize = 16;
const WAYS: usize = 2;

struct State {
    cache: WriteBackCache<SETS, WAYS, LINE>,
    window: Window,
    counts: Counts,
    instr_on: bool,
}

struct Shared(UnsafeCell<State>);
// SAFETY: only reached with interrupts masked, in `with`, and the simulator is one CPU.
unsafe impl Sync for Shared {}

static STATE: Shared = Shared(UnsafeCell::new(State {
    cache: WriteBackCache::new(),
    window: Window { base: 0, size: 0 },
    counts: Counts {
        clean: 0,
        invalidate: 0,
        clean_invalidate: 0,
        set_way: 0,
        data_finish: 0,
        instr_line: 0,
        instr_all: 0,
        instr_finish: 0,
    },
    instr_on: true,
}));

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let key = Cpu::irq_lock();
    // SAFETY: as for `Shared`, and nothing here calls out to anything that comes back.
    let result = f(unsafe { &mut *STATE.0.get() });
    Cpu::irq_unlock(key);
    result
}

fn set_way_all(state: &mut State, op: LineOp) {
    for word in set_ways(state.cache.geometry(), 0) {
        state.cache.set_way_op(op, 0, word, &mut state.window);
    }
}

// SAFETY: there's nothing to get wrong in the machine: this acts on the model.
unsafe impl Cache for Cpu {
    fn data_line_size() -> usize {
        LINE
    }

    fn instr_line_size() -> usize {
        LINE
    }

    fn data_level(level: u32) -> Option<Geometry> {
        (level == 0).then(|| with(|state| state.cache.geometry()))
    }

    fn instr_level() -> Option<Geometry> {
        Self::data_level(0)
    }

    fn data_line(op: LineOp, address: usize) {
        with(|state| {
            match op {
                LineOp::Clean => state.counts.clean += 1,
                LineOp::Invalidate => state.counts.invalidate += 1,
                LineOp::CleanInvalidate => state.counts.clean_invalidate += 1,
            }
            state.cache.line_op(op, address, &mut state.window);
        });
    }

    fn data_set_way(op: LineOp, word: u32) {
        with(|state| {
            state.counts.set_way += 1;
            state.cache.set_way_op(op, 0, word, &mut state.window);
        });
    }

    fn data_finish() {
        with(|state| state.counts.data_finish += 1);
    }

    fn data_is_enabled() -> Option<bool> {
        Some(with(|state| state.cache.is_enabled()))
    }

    fn data_enable() {
        with(|state| {
            if !state.cache.is_enabled() {
                set_way_all(state, LineOp::Invalidate);
                state.cache.set_enabled(true);
            }
        });
    }

    fn data_disable() {
        with(|state| {
            state.cache.set_enabled(false);
            set_way_all(state, LineOp::CleanInvalidate);
        });
    }

    fn instr_line(_address: usize) {
        with(|state| state.counts.instr_line += 1);
    }

    fn instr_all() {
        with(|state| state.counts.instr_all += 1);
    }

    fn instr_finish() {
        with(|state| state.counts.instr_finish += 1);
    }

    fn instr_is_enabled() -> Option<bool> {
        Some(with(|state| state.instr_on))
    }

    fn instr_enable() {
        with(|state| {
            if !state.instr_on {
                state.counts.instr_all += 1;
                state.instr_on = true;
            }
        });
    }

    fn instr_disable() {
        with(|state| state.instr_on = false);
    }
}

/// What a CPU and a device see, by way of the model, for tests on the simulator. The port's [`Cache`]
/// is what's being tested, and only that changes what this sees.
pub mod test_bed {
    pub use super::Counts;
    use super::*;

    /// Puts `size` bytes of memory behind the cache, which holds nothing on starting. They're the
    /// test's own, and to stay untouched by anything else until `detach`.
    pub fn attach(base: *mut u8, size: usize) {
        with(|state| {
            state.window = Window {
                base: base as usize,
                size,
            };
            state.cache = WriteBackCache::new();
            state.counts = Counts::default();
            state.instr_on = true;
        });
    }

    pub fn detach() {
        with(|state| {
            state.window = Window { base: 0, size: 0 };
            state.cache = WriteBackCache::new();
        });
    }

    pub fn counts() -> Counts {
        with(|state| state.counts)
    }

    pub fn cpu_read(address: usize) -> u8 {
        with(|state| state.cache.read(address, &mut state.window))
    }

    pub fn cpu_write(address: usize, byte: u8) {
        with(|state| state.cache.write(address, byte, &mut state.window));
    }

    pub fn speculate(address: usize) {
        with(|state| state.cache.speculate(address, &mut state.window));
    }

    pub fn evict_all() {
        with(|state| state.cache.evict_all(&mut state.window));
    }

    pub fn garbage(addresses: &[usize], byte: u8) {
        with(|state| state.cache.fill_with_garbage(addresses, byte));
    }

    pub fn is_dirty(address: usize) -> bool {
        with(|state| state.cache.is_dirty(address))
    }

    pub fn holds(address: usize) -> bool {
        with(|state| state.cache.holds(address))
    }

    pub fn device_read(address: usize) -> u8 {
        with(|state| {
            let mut byte = [0];
            state.window.read(address, &mut byte);
            byte[0]
        })
    }

    pub fn device_write(address: usize, byte: u8) {
        with(|state| state.window.write(address, &[byte]));
    }
}
