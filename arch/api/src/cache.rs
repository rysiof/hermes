//! What a port has to say about its CPU's caches. Nothing here decides anything: walking ranges, what
//! happens to partial lines and the order of it all is in `hermes_kcore::cache`, and put together by
//! `hermes::cache`, which is what to call. See `docs/DESIGN.md` §7.22.
//!
//! The defaults are a CPU with no caches, so a port that really has none, such as a Cortex-M3, says
//! nothing, and all of this does nothing.

pub use hermes_kcore::cache::{Geometry, LineOp};

/// # Safety
/// The kernel relies on each of these doing what it says, and on the hardware's say on line sizes:
/// walking a range by too long a stride leaves lines unmaintained, with no way of noticing.
pub unsafe trait Cache {
    /// The stride to walk data caches at by address, in bytes, from hardware where it has a way to
    /// say. Zero for nothing to walk.
    fn data_line_size() -> usize {
        0
    }

    /// The same for instruction caches. Zero if there's nothing to walk, whether from having no cache
    /// or from not doing that by address, in which case [`Cache::instr_all`] is what to use.
    fn instr_line_size() -> usize {
        0
    }

    /// The most bytes one write-back can rewrite, if more than a line and hardware says. Otherwise 0.
    fn writeback_granule() -> usize {
        0
    }

    /// The `level`th level, from 0, of cache that holds data, if hardware says there is one.
    fn data_level(_level: u32) -> Option<Geometry> {
        None
    }

    /// The first level of instruction cache, if hardware says there is one.
    fn instr_level() -> Option<Geometry> {
        None
    }

    /// Orders earlier loads and stores before the maintenance to come.
    fn data_begin() {}

    /// Does `op` to the line holding `address`. Isn't finished until [`Cache::data_finish`].
    fn data_line(_op: LineOp, _address: usize) {}

    /// Does `op` to what the word from `hermes_kcore::cache::set_way_word` names. As above.
    fn data_set_way(_op: LineOp, _word: u32) {}

    /// Does `op` to all of the data caches, if this CPU has a better way to than by naming each line,
    /// and if so returns true. Doesn't need [`Cache::data_finish`].
    fn data_all(_op: LineOp) -> bool {
        false
    }

    /// Finishes all maintenance so far, as far as any other observer of memory can tell.
    fn data_finish() {}

    /// As hardware says, or `None` where there's no such thing to ask, as on RISC-V.
    fn data_is_enabled() -> Option<bool> {
        None
    }

    /// Invalidates the data caches and turns them on. Does nothing if they're on already, as that would
    /// lose dirty data.
    fn data_enable() {}

    /// Cleans and invalidates the data caches and turns them off, with no load or store in between,
    /// from before the first until after the last. To be called with interrupts masked.
    fn data_disable() {}

    /// Invalidates the line of instruction cache holding `address`. As for [`Cache::data_line`].
    fn instr_line(_address: usize) {}

    /// Invalidates all of the instruction caches, and whatever predicts branches from them.
    fn instr_all() {}

    /// Finishes instruction cache maintenance so far, for what's fetched next on this CPU.
    fn instr_finish() {}

    /// As for [`Cache::data_is_enabled`].
    fn instr_is_enabled() -> Option<bool> {
        None
    }

    /// Invalidates the instruction caches and turns them on. Does nothing if they're on already.
    fn instr_enable() {}

    /// Turns the instruction caches off.
    fn instr_disable() {}
}
