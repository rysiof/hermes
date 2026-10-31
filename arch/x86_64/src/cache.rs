//! Caches on x86-64, by CR0, CPUID and `clflush`. Hardware keeps caches coherent with each other and
//! with devices, so hardly anything needs this, and instructions look after themselves: nothing says
//! there's an instruction cache to do anything to, which is what those functions then do. See
//! `docs/DESIGN.md` §7.22.
//!
//! There's no way to invalidate a range by itself: `clflush` always writes back too. The only way to do
//! it to everything without that is `invd`, which would lose the kernel's stack, so this never uses it.

use super::Cpu;
use core::arch::asm;
use core::arch::x86_64::{__cpuid, __cpuid_count};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use hermes_arch_api::cache::{Cache, Geometry, LineOp};
use hermes_kcore::cache::CacheKind;

const CR0_NW: u64 = 1 << 29;
const CR0_CD: u64 = 1 << 30;

/// CPUID is slow, and a line at a time would be a lot of it: 0 until asked, then the line size,
/// and the top bit if `clflushopt` is there. Nothing's in here until something uses it.
static FLUSH: AtomicU32 = AtomicU32::new(0);
const FLUSH_ASKED: u32 = 1 << 30;
const FLUSH_OPT: u32 = 1 << 31;
const FLUSH_LINE: u32 = 0xffff;

fn flush_info() -> u32 {
    let mut flush = FLUSH.load(Relaxed);
    if flush == 0 {
        let one = __cpuid(1);
        let line = if one.edx >> 19 & 1 != 0 {
            (one.ebx >> 8 & 0xff) * 8
        } else {
            0
        };
        let opt = __cpuid(0).eax >= 7 && __cpuid_count(7, 0).ebx >> 23 & 1 != 0;
        flush = line | FLUSH_ASKED | if opt { FLUSH_OPT } else { 0 };
        FLUSH.store(flush, Relaxed);
    }
    flush
}

/// Whether `clflushopt` is what's used here.
pub fn has_clflushopt() -> bool {
    flush_info() & FLUSH_OPT != 0
}

/// The `index`th level of cache that holds data, or holds instructions, as the CPU says, by Intel's
/// leaf if it has that, or AMD's otherwise. It may have neither, as QEMU's default CPU doesn't.
fn level(index: u32, wanted: fn(CacheKind) -> bool) -> Option<Geometry> {
    let leaf = if __cpuid(0).eax >= 4 && __cpuid_count(4, 0).eax & 0x1f != 0 {
        4
    } else if __cpuid(0x8000_0000).eax >= 0x8000_001d {
        0x8000_001d
    } else {
        return None;
    };
    let mut seen = 0;
    for subleaf in 0.. {
        let id = __cpuid_count(leaf, subleaf);
        let (kind, _, geometry) = Geometry::from_cpuid(id.eax, id.ebx, id.ecx)?;
        if wanted(kind) {
            if seen == index {
                return Some(geometry);
            }
            seen += 1;
        }
    }
    None
}

fn cr0() -> u64 {
    let cr0: u64;
    // SAFETY: reads a register.
    unsafe { asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack)) };
    cr0
}

// SAFETY: as below. Stale data never comes of any of this, as these all write back.
unsafe impl Cache for Cpu {
    fn data_line_size() -> usize {
        (flush_info() & FLUSH_LINE) as usize
    }

    fn data_level(index: u32) -> Option<Geometry> {
        level(index, |kind| kind != CacheKind::Instruction)
    }

    fn instr_level() -> Option<Geometry> {
        level(0, |kind| kind != CacheKind::Data)
    }

    fn data_begin() {
        // SAFETY: only orders memory accesses.
        unsafe { asm!("mfence", options(nostack)) };
    }

    /// Whatever's asked, the line's written back and dropped, which is all this CPU can do.
    fn data_line(_op: LineOp, address: usize) {
        // SAFETY: the line goes back to memory, with nothing lost, and any address is fine, or if not,
        // the caller has passed one of something that isn't mapped.
        unsafe {
            if has_clflushopt() {
                asm!("clflushopt [{}]", in(reg) address, options(nostack));
            } else {
                asm!("clflush [{}]", in(reg) address, options(nostack));
            }
        }
    }

    /// Writes all of it back, whatever's asked. See the top of this file.
    fn data_all(_op: LineOp) -> bool {
        // SAFETY: writes everything to memory, and forgets it.
        unsafe { asm!("wbinvd", options(nostack)) };
        true
    }

    fn data_finish() {
        // SAFETY: only orders memory accesses, and `clflushopt` needs that.
        unsafe { asm!("mfence", options(nostack)) };
    }

    fn data_is_enabled() -> Option<bool> {
        Some(cr0() & CR0_CD == 0)
    }

    fn data_enable() {
        // SAFETY: caches see the same memory either way, which they'd be coherent with.
        unsafe { asm!("mov cr0, {}", in(reg) cr0() & !(CR0_CD | CR0_NW), options(nostack)) };
    }

    fn data_disable() {
        // SAFETY: stops anything else coming into the caches, then empties them, as Intel says to.
        unsafe { asm!("mov cr0, {}", "wbinvd", in(reg) (cr0() | CR0_CD) & !CR0_NW, options(nostack)) };
    }

    /// There's one bit for all caches, which is data's to say. See [`Cache::data_enable`].
    fn instr_is_enabled() -> Option<bool> {
        Self::data_is_enabled()
    }
}
