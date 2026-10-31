//! Caches, by the instructions everything from a Cortex-A53 on has. Everything comes from what
//! the CPU says about itself: CTR_EL0, CLIDR_EL1 and CCSIDR_EL1. QEMU says something believable and
//! does nothing about it, so none of this shows a cache working. See `docs/DESIGN.md` §7.22.

use super::Cpu;
use core::arch::{asm, global_asm};
use hermes_arch_api::Arch;
use hermes_arch_api::cache::{Cache, Geometry, LineOp};
use hermes_kcore::cache::{Clidr, Ctr};

const SCTLR_C: u64 = 1 << 2;
const SCTLR_I: u64 = 1 << 12;

// Does a data cache operation to every line of every level as far as memory, from the inside out, with
// no load or store. That's all that makes it fit for boot, where nothing's been set up for Rust to run,
// and for turning a cache off, when anything that's in it is out of step with memory. FEAT_CCIDX
// changes where CCSIDR has its fields. x0 is 0 to invalidate, or anything else to clean and invalidate.
// Leaves CSSELR_EL1 as reset would, and everything finished. Clobbers x0-x14.
global_asm!(
    r#"
    .section .text.__dcache_by_set_way, "ax"
    .global __dcache_by_set_way
    .type __dcache_by_set_way, %function
__dcache_by_set_way:
    mrs x1, clidr_el1
    ubfx x2, x1, #24, #3        // levels as far as memory
    mov x3, xzr                 // this level
    b 6f
1:  add x4, x3, x3, lsl #1
    lsr x4, x1, x4
    and x4, x4, #7
    cmp x4, #2                  // nothing, or only for instructions
    b.lo 5f
    lsl x4, x3, #1
    msr csselr_el1, x4
    isb
    mrs x5, ccsidr_el1
    and x7, x5, #7
    add x7, x7, #4              // log2(bytes in a line)
    mrs x6, id_aa64mmfr2_el1
    ubfx x6, x6, #20, #4
    cbnz x6, 11f
    ubfx x8, x5, #3, #10        // ways - 1
    ubfx x9, x5, #13, #15       // sets - 1
    b 12f
11: ubfx x8, x5, #3, #21
    ubfx x9, x5, #32, #24
12: clz w10, w8                 // where the way goes. 32 for one way, where a shift takes it as 0
2:  mov x11, x8
3:  lsl w12, w11, w10
    lsl x13, x9, x7
    orr x12, x12, x13
    orr x12, x12, x4
    cbz x0, 13f
    dc cisw, x12
    b 14f
13: dc isw, x12
14: subs x11, x11, #1
    b.ge 3b
    subs x9, x9, #1
    b.ge 2b
    dsb sy
5:  add x3, x3, #1
6:  cmp x3, x2
    b.lo 1b
    msr csselr_el1, xzr
    dsb sy
    isb
    ret
    .size __dcache_by_set_way, . - __dcache_by_set_way
    "#
);

fn ctr() -> Ctr {
    let ctr: u64;
    // SAFETY: reads a read-only register.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
    Ctr(ctr)
}

fn clidr() -> Clidr {
    let clidr: u64;
    // SAFETY: as above.
    unsafe { asm!("mrs {}, clidr_el1", out(reg) clidr, options(nomem, nostack)) };
    Clidr(clidr)
}

fn sctlr() -> u64 {
    let sctlr: u64;
    // SAFETY: as above.
    unsafe { asm!("mrs {}, sctlr_el1", out(reg) sctlr, options(nomem, nostack)) };
    sctlr
}

/// What's selected by `selector`, which is the level above bit 0, and bit 0 for instructions.
fn geometry(selector: u64) -> Geometry {
    let (ccsidr, mmfr2): (u64, u64);
    // CSSELR is one register for everyone, and a thread switch doesn't keep it.
    let key = Cpu::irq_lock();
    // SAFETY: selects a cache to read about, and reads about it.
    unsafe {
        asm!(
            "msr csselr_el1, {selector}",
            "isb",
            "mrs {ccsidr}, ccsidr_el1",
            "mrs {mmfr2}, id_aa64mmfr2_el1",
            "msr csselr_el1, xzr",
            selector = in(reg) selector,
            ccsidr = out(reg) ccsidr,
            mmfr2 = out(reg) mmfr2,
            options(nomem, nostack),
        );
    }
    Cpu::irq_unlock(key);
    Geometry::from_ccsidr(ccsidr, mmfr2 >> 20 & 0xf != 0)
}

// SAFETY: as below, all of it by the architecture's own sequences.
unsafe impl Cache for Cpu {
    fn data_line_size() -> usize {
        ctr().data_line()
    }

    fn instr_line_size() -> usize {
        ctr().instr_line()
    }

    fn writeback_granule() -> usize {
        ctr().writeback_granule().unwrap_or(0)
    }

    fn data_level(level: u32) -> Option<Geometry> {
        clidr().has_data(level).then(|| geometry(u64::from(level) << 1))
    }

    fn instr_level() -> Option<Geometry> {
        clidr().has_instructions(0).then(|| geometry(1))
    }

    fn data_begin() {
        // SAFETY: only orders memory accesses.
        unsafe { asm!("dsb sy", options(nostack)) };
    }

    fn data_line(op: LineOp, address: usize) {
        // SAFETY: the caller answers for what the line's contents mean. Any address is otherwise fine:
        // these act on a line if it's there.
        unsafe {
            match op {
                LineOp::Clean => asm!("dc cvac, {}", in(reg) address, options(nostack)),
                LineOp::Invalidate => asm!("dc ivac, {}", in(reg) address, options(nostack)),
                LineOp::CleanInvalidate => asm!("dc civac, {}", in(reg) address, options(nostack)),
            }
        }
    }

    fn data_set_way(op: LineOp, word: u32) {
        let word = u64::from(word);
        // SAFETY: as above.
        unsafe {
            match op {
                LineOp::Clean => asm!("dc csw, {}", in(reg) word, options(nostack)),
                LineOp::Invalidate => asm!("dc isw, {}", in(reg) word, options(nostack)),
                LineOp::CleanInvalidate => asm!("dc cisw, {}", in(reg) word, options(nostack)),
            }
        }
    }

    fn data_finish() {
        // SAFETY: only orders memory accesses and maintenance. A device's an observer, hence `sy`.
        unsafe { asm!("dsb sy", "isb", options(nostack)) };
    }

    fn data_is_enabled() -> Option<bool> {
        Some(sctlr() & SCTLR_C != 0)
    }

    fn data_enable() {
        if sctlr() & SCTLR_C != 0 {
            return;
        }
        // SAFETY: with the cache off, nothing of anyone's is only in it, so invalidating loses nothing.
        // The routine touches no memory and only the registers it says.
        unsafe {
            asm!(
                "bl __dcache_by_set_way",
                "mrs x0, sctlr_el1",
                "orr x0, x0, {c}",
                "msr sctlr_el1, x0",
                "isb",
                c = const SCTLR_C,
                inlateout("x0") 0u64 => _,
                clobber_abi("C"),
            );
        }
    }

    fn data_disable() {
        // Anything in the cache and dirty is the only true copy, so from clearing the bit until it's all
        // written back, a load would read something old and a store would be overwritten. That includes
        // this function's stack, so it's all in one go, using nothing but registers. Once off, nothing can
        // make any more of that, so the routine gets everything.
        // SAFETY: as that says.
        unsafe {
            asm!(
                "mrs x0, sctlr_el1",
                "bic x0, x0, {c}",
                "msr sctlr_el1, x0",
                "isb",
                "mov x0, #1",
                "bl __dcache_by_set_way",
                c = const SCTLR_C,
                out("x0") _,
                clobber_abi("C"),
            );
        }
    }

    fn instr_line(address: usize) {
        // SAFETY: only makes the CPU fetch this line again.
        unsafe { asm!("ic ivau, {}", in(reg) address, options(nostack)) };
    }

    fn instr_all() {
        // SAFETY: only makes the CPU fetch everything again. This CPU's own, as the kernel uses one.
        unsafe { asm!("ic iallu", options(nostack)) };
    }

    fn instr_finish() {
        // SAFETY: only orders maintenance and fetches.
        unsafe { asm!("dsb nsh", "isb", options(nostack)) };
    }

    fn instr_is_enabled() -> Option<bool> {
        Some(sctlr() & SCTLR_I != 0)
    }

    fn instr_enable() {
        if sctlr() & SCTLR_I != 0 {
            return;
        }
        // SAFETY: throws away what it holds, if anything, while it isn't in use, then uses it.
        unsafe {
            asm!(
                "ic iallu",
                "dsb nsh",
                "isb",
                "mrs {t}, sctlr_el1",
                "orr {t}, {t}, {i}",
                "msr sctlr_el1, {t}",
                "isb",
                t = out(reg) _,
                i = const SCTLR_I,
                options(nostack),
            );
        }
    }

    fn instr_disable() {
        // SAFETY: fetches go to memory, which is always right, from here on.
        unsafe {
            asm!(
                "mrs {t}, sctlr_el1",
                "bic {t}, {t}, {i}",
                "msr sctlr_el1, {t}",
                "isb",
                t = out(reg) _,
                i = const SCTLR_I,
                options(nostack),
            );
        }
    }
}

/// Makes instructions just written to memory executable, by the architecture's own sequence. Lines of
/// data and of instructions needn't be the same length, or 64 bytes. Data has to have reached where
/// instruction fetches can see it before the invalidate: a dirty line could otherwise be fetched from
/// memory in between, and be there to stay. A CPU may say either step isn't needed.
pub(crate) fn sync_icache(start: usize, size: usize) {
    let ctr = ctr();
    if !ctr.idc() {
        for line in hermes_kcore::cache::lines(start, size, ctr.data_line()) {
            // SAFETY: cleaning loses nothing.
            unsafe { asm!("dc cvau, {}", in(reg) line, options(nostack)) };
        }
    }
    // SAFETY: only orders the above.
    unsafe { asm!("dsb ish", options(nostack)) };
    if !ctr.dic() {
        for line in hermes_kcore::cache::lines(start, size, ctr.instr_line()) {
            // SAFETY: only makes the CPU fetch this line again.
            unsafe { asm!("ic ivau, {}", in(reg) line, options(nostack)) };
        }
    }
    // SAFETY: only orders the above, and what's fetched next.
    unsafe { asm!("dsb ish", "isb", options(nostack)) };
}
