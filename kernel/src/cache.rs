//! Keeping caches and memory in step: for devices that don't look in the caches, and for code that's
//! just been written. There's a `sys_cache_*` of Zephyr's for each of these, by the same words but
//! "invalidate" for "invd". On a CPU with no caches, or with `CONFIG_DCACHE` or `CONFIG_ICACHE` off, it's
//! all free, and does nothing.
//!
//! ```ignore
//! if cache::dma_needs_maintenance() {
//!     cache::dma_sync_for_device(buffer, size, DmaDirection::FromDevice)?;
//!     // Tell the device about it, and wait for it. Don't look at the buffer until after this:
//!     // SAFETY: the buffer's the driver's, and the device is done.
//!     unsafe { cache::dma_sync_for_cpu(buffer, size, DmaDirection::FromDevice) }?;
//! }
//! ```
//!
//! This is the kernel's own, with no system calls: they would fault in user mode. See `docs/DESIGN.md`
//! §7.22 for what each of these does on each CPU, what's been run on what, and that QEMU can't show any
//! of it working, as it doesn't model a cache's contents. [`hermes_kcore::cache`] is tested on a model.

use crate::{Arch, Cpu};
use hermes_arch_api::cache::Cache;
pub use hermes_kcore::cache::{DmaDirection, Geometry};
use hermes_kcore::cache::{LineOp, dma_after_device, dma_before_device, is_exclusive, range_ops, set_ways};

const DATA: bool = cfg!(CONFIG_DCACHE);
const INSTRUCTIONS: bool = cfg!(CONFIG_ICACHE);

fn data_range(op: LineOp, address: usize, size: usize) {
    let stride = data_line_size();
    if stride == 0 || size == 0 {
        return;
    }
    Cpu::data_begin();
    for (line, line_op) in range_ops(op, address, size, stride, data_granule()) {
        Cpu::data_line(line_op, line);
    }
    Cpu::data_finish();
}

/// Does `op` to every line of every level, from the first out, as what's written back from one level
/// lands in the next. On some CPUs, the only way there is. Not all at once: an interrupt can come in
/// between, and anything it leaves in the cache afterwards is its own business, as it would be if it
/// came just after this.
fn data_all(op: LineOp) {
    if !DATA {
        return;
    }
    Cpu::data_begin();
    if !Cpu::data_all(op) {
        let mut level = 0;
        while let Some(geometry) = Cpu::data_level(level) {
            for word in set_ways(geometry, level) {
                Cpu::data_set_way(op, word);
            }
            level += 1;
        }
        Cpu::data_finish();
    }
}

/// The stride data maintenance walks at, as hardware says if it can: `sys_cache_data_line_size_get`.
/// It's 0 if there's nothing to maintain, whatever the reason.
pub fn data_line_size() -> usize {
    if DATA { Cpu::data_line_size() } else { 0 }
}

/// The stride instruction maintenance walks at. It's 0 if there's no such thing, or there's no way to
/// do that by address, and then what's for a range does all of it.
pub fn instr_line_size() -> usize {
    if INSTRUCTIONS { Cpu::instr_line_size() } else { 0 }
}

/// How the `level`th level of data or unified cache is arranged, from 0, if the CPU says.
pub fn data_geometry(level: u32) -> Option<Geometry> {
    if DATA { Cpu::data_level(level) } else { None }
}

/// How the first level of instruction cache is arranged, if the CPU says.
pub fn instr_geometry() -> Option<Geometry> {
    if INSTRUCTIONS { Cpu::instr_level() } else { None }
}

/// The unit in which a write-back of a data cache can rewrite memory: at least a line, more if another
/// level has more, and `CONFIG_DCACHE_LINE_SIZE` if the CPU doesn't say. It's what decides what shares a line.
pub fn data_granule() -> usize {
    match (data_line_size(), Cpu::writeback_granule()) {
        (0, _) => 0,
        (line, 0) => line.max(hermes_config::DCACHE_LINE_SIZE as usize),
        (line, granule) => line.max(granule),
    }
}

/// Whether data caches are on, as hardware says, or `None` where there's no way to ask.
pub fn data_is_enabled() -> Option<bool> {
    Cpu::data_is_enabled()
}

/// Invalidates data caches and turns them on, or does nothing if they're on.
pub fn data_enable() {
    if DATA {
        let key = Cpu::irq_lock();
        Cpu::data_enable();
        Cpu::irq_unlock(key);
    }
}

/// Writes data caches back and turns them off. Exclusive accesses, and so atomics and locks, then go
/// to memory that many A-profile systems can't do them on: see `CONFIG_DCACHE`.
pub fn data_disable() {
    if DATA {
        let key = Cpu::irq_lock();
        Cpu::data_disable();
        Cpu::irq_unlock(key);
    }
}

/// Writes all of the data caches back to memory, keeping what's in them: `sys_cache_data_flush_all`.
pub fn data_flush_all() {
    data_all(LineOp::Clean);
}

/// Empties the data caches: `sys_cache_data_invd_all`. With them on, that can't really mean losing
/// what's in them, which includes this thread's stack and every other's, so it means
/// writing them back first, the same as [`data_flush_and_invalidate_all`]. With them off, it's
/// real, and whatever they hold is gone.
pub fn data_invalidate_all() {
    if Cpu::data_is_enabled() == Some(false) {
        data_all(LineOp::Invalidate);
    } else {
        data_all(LineOp::CleanInvalidate);
    }
}

/// Writes all of the data caches back and empties them: `sys_cache_data_flush_and_invd_all`.
pub fn data_flush_and_invalidate_all() {
    data_all(LineOp::CleanInvalidate);
}

/// Writes whatever's dirty of the lines holding this range back to memory: `sys_cache_data_flush_range`.
/// It needn't be line-aligned, and nothing's lost by that.
pub fn data_flush_range(address: *const u8, size: usize) {
    data_range(LineOp::Clean, address as usize, size);
}

/// Forgets what caches hold for this range, so that the next read goes to memory:
/// `sys_cache_data_invd_range`. It needn't be line-aligned: a line at either end that's only partly
/// the range's is written back first, so that its other bytes aren't lost. Then, if the rest of that line
/// is in use, what's written back can land on those of this range, and that's why a buffer that
/// a device writes wants [`dma_sync_for_device`] and not this.
///
/// # Safety
/// Dirty data in the range is lost. On x86, none is, as it has no way to do that. All of the range is
/// the caller's own, and anything else with a reference to it can't be counting on what it's written.
pub unsafe fn data_invalidate_range(address: *mut u8, size: usize) {
    data_range(LineOp::Invalidate, address as usize, size);
}

/// Writes back what's dirty of the lines holding this range, and forgets them:
/// `sys_cache_data_flush_and_invd_range`.
pub fn data_flush_and_invalidate_range(address: *const u8, size: usize) {
    data_range(LineOp::CleanInvalidate, address as usize, size);
}

/// Whether instruction caches are on, as hardware says, or `None` where there's no way to ask.
pub fn instr_is_enabled() -> Option<bool> {
    Cpu::instr_is_enabled()
}

/// Invalidates instruction caches and turns them on, or does nothing if they're on.
pub fn instr_enable() {
    if INSTRUCTIONS {
        Cpu::instr_enable();
    }
}

/// Turns instruction caches off.
pub fn instr_disable() {
    if INSTRUCTIONS {
        Cpu::instr_disable();
    }
}

/// `sys_cache_instr_flush_all`, for what it's worth: there's nothing dirty in an instruction cache.
pub fn instr_flush_all() {}

/// Makes every instruction be fetched again: `sys_cache_instr_invd_all`.
pub fn instr_invalidate_all() {
    if INSTRUCTIONS {
        Cpu::instr_all();
        Cpu::instr_finish();
    }
}

/// `sys_cache_instr_flush_and_invd_all`: as [`instr_invalidate_all`].
pub fn instr_flush_and_invalidate_all() {
    instr_invalidate_all();
}

/// `sys_cache_instr_flush_range`, for what it's worth: there's nothing dirty in an instruction cache.
pub fn instr_flush_range(_address: *const u8, _size: usize) {}

/// Makes the instructions in this range be fetched again, and maybe others: `sys_cache_instr_invd_range`.
/// For code that's been written, use [`sync_icache`], as this doesn't get it out of a data cache.
pub fn instr_invalidate_range(address: *const u8, size: usize) {
    if !INSTRUCTIONS {
        return;
    }
    match instr_line_size() {
        0 => Cpu::instr_all(),
        stride => {
            for line in hermes_kcore::cache::lines(address as usize, size, stride) {
                Cpu::instr_line(line);
            }
        }
    }
    Cpu::instr_finish();
}

/// `sys_cache_instr_flush_and_invd_range`: as [`instr_invalidate_range`].
pub fn instr_flush_and_invalidate_range(address: *const u8, size: usize) {
    instr_invalidate_range(address, size);
}

/// Makes instructions just written to this range executable.
pub fn sync_icache(address: *const u8, size: usize) {
    Cpu::sync_icache(address as usize, size);
}

/// Whether devices on this board can see into the CPU's caches, or there are none to see into, as the
/// board says by `CONFIG_DMA_COHERENT`. If so, nothing needs doing to a buffer.
pub const fn dma_is_coherent() -> bool {
    cfg!(CONFIG_DMA_COHERENT)
}

/// Whether a transfer here needs [`dma_sync_for_device`] and [`dma_sync_for_cpu`] to do anything.
/// They're fine to call regardless.
pub fn dma_needs_maintenance() -> bool {
    !dma_is_coherent() && data_line_size() != 0
}

/// The alignment and multiple of size at which a buffer shares no line with anything else on this
/// CPU, as it says at run time. [`DmaAligned`] gives this at compile time.
pub fn dma_align() -> usize {
    data_granule()
}

/// Whether a buffer here shares a line with anything else. If so, and a device writes it, there's
/// no right way to do the maintenance: see [`dma_sync_for_device`].
pub fn dma_range_is_exclusive(address: *const u8, size: usize) -> bool {
    !dma_needs_maintenance() || is_exclusive(address as usize, size, dma_align())
}

/// A buffer that a device writes shares a line with something else.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SharedCacheLine;

fn check_shared(address: *const u8, size: usize, direction: DmaDirection) -> Result<(), SharedCacheLine> {
    if direction == DmaDirection::ToDevice || dma_range_is_exclusive(address, size) {
        Ok(())
    } else {
        Err(SharedCacheLine)
    }
}

/// Gets a buffer ready for a device, before telling it about the buffer. It's the device's, not the
/// CPU's, until [`dma_sync_for_cpu`].
///
/// A device that writes it can't share a line with anything else, and if it does, this does nothing
/// and returns [`SharedCacheLine`], rather than make it the caller's problem later and by chance: if
/// anything touches the rest of the line during the transfer, the line's back in the cache, and when
/// it next leaves, it overwrites what the device wrote, or if it's dropped, loses what the CPU wrote.
/// [`DmaAligned`] is how not to have that. A device that only reads can have any buffer.
pub fn dma_sync_for_device(address: *const u8, size: usize, direction: DmaDirection) -> Result<(), SharedCacheLine> {
    check_shared(address, size, direction)?;
    if !dma_is_coherent() {
        data_range(dma_before_device(direction), address as usize, size);
    }
    Ok(())
}

/// Gets a buffer back from a device, once it's finished with it, and before the CPU looks at it, even
/// if the CPU didn't touch it during the transfer: it can load whatever it likes whenever it likes.
///
/// # Safety
/// The buffer was given to the device by [`dma_sync_for_device`], and since then, nothing has written it
/// but the device: what's in a cache for this range is forgotten.
pub unsafe fn dma_sync_for_cpu(address: *mut u8, size: usize, direction: DmaDirection) -> Result<(), SharedCacheLine> {
    check_shared(address, size, direction)?;
    if !dma_is_coherent()
        && let Some(op) = dma_after_device(direction)
    {
        data_range(op, address as usize, size);
    }
    Ok(())
}

#[doc(hidden)]
pub struct LineMarker<const SIZE: usize>;
#[doc(hidden)]
pub trait AlignmentOf {
    type Type;
}

macro_rules! alignment_of {
    ($($size:literal $name:ident),*) => {
        $(
            #[doc(hidden)]
            #[derive(Clone, Copy)]
            #[repr(align($size))]
            pub struct $name;
            impl AlignmentOf for LineMarker<$size> {
                type Type = $name;
            }
        )*
    };
}
alignment_of!(16 Align16, 32 Align32, 64 Align64, 128 Align128);
impl AlignmentOf for LineMarker<0> {
    type Type = u8;
}

/// `T`, with `CONFIG_DCACHE_LINE_SIZE`'s alignment, and so size, so that a device can write it without
/// sharing a line with anything. It costs nothing where there's no cache, and the kernel's tests see
/// that hardware doesn't say otherwise, on each board that has it to ask.
#[repr(C)]
pub struct DmaAligned<T> {
    _alignment: [<LineMarker<{ hermes_config::DCACHE_LINE_SIZE as usize }> as AlignmentOf>::Type; 0],
    pub value: T,
}

impl<T> DmaAligned<T> {
    pub const fn new(value: T) -> Self {
        Self { _alignment: [], value }
    }
}
