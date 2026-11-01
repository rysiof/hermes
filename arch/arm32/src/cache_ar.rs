//! Caches on the A and R profiles, by CP15. Everything comes from what the CPU says about itself: CTR,
//! CLIDR and CCSIDR. QEMU says something believable and does nothing about it, so none of this shows a
//! cache working. See `docs/DESIGN.md` §7.22.

use super::cortex_ar::Cpu;
use core::arch::{asm, global_asm};
use hermes_arch_api::Arch;
use hermes_arch_api::cache::{Cache, Geometry, LineOp};
use hermes_kcore::cache::{Clidr, Ctr};

const SCTLR_C: u32 = 1 << 2;
const SCTLR_I: u32 = 1 << 12;

// Does a data cache operation to every line of every level as far as memory, from the inside out, with
// no load or store. That's all that makes it fit for boot, where nothing's been set up for Rust to run,
// and for turning a cache off, when anything that's in it is out of step with memory. r0 is 0 to
// invalidate, or anything else to clean and invalidate. Leaves CSSELR as reset would, and everything
// finished. Clobbers r0-r5, r8-r10 and r12.
global_asm!(
    r#"
    .section .text.__dcache_by_set_way, "ax"
    .arm
    .balign 4
    .global __dcache_by_set_way
    .type __dcache_by_set_way, %function
__dcache_by_set_way:
    mrc p15, 1, r1, c0, c0, 1   // CLIDR
    mov r2, #0                  // this level, above bit 0
    b 6f
1:  add r12, r2, r2, lsr #1
    lsr r12, r1, r12
    and r12, r12, #7
    cmp r12, #2                 // nothing, or only for instructions
    blo 5f
    mcr p15, 2, r2, c0, c0, 0   // CSSELR
    isb
    mrc p15, 1, r3, c0, c0, 0   // CCSIDR
    and r8, r3, #7
    add r8, r8, #4              // log2(bytes in a line)
    ubfx r4, r3, #3, #10        // ways - 1
    ubfx r3, r3, #13, #15       // sets - 1
    clz r5, r4                  // where the way goes. 32 for one way, where a shift gives 0
2:  mov r9, r4
3:  lsl r10, r9, r5
    orr r10, r10, r3, lsl r8
    orr r10, r10, r2
    cmp r0, #0
    mcreq p15, 0, r10, c7, c6, 2    // DCISW
    mcrne p15, 0, r10, c7, c14, 2   // DCCISW
    subs r9, r9, #1
    bge 3b
    subs r3, r3, #1
    bge 2b
    dsb
5:  add r2, r2, #2
6:  ubfx r12, r1, #24, #3       // levels as far as memory
    cmp r2, r12, lsl #1
    blo 1b
    mov r2, #0
    mcr p15, 2, r2, c0, c0, 0
    dsb
    isb
    bx lr
    .size __dcache_by_set_way, . - __dcache_by_set_way
    "#
);

fn ctr() -> Ctr {
    let ctr: u32;
    // SAFETY: reads a read-only register.
    unsafe { asm!("mrc p15, 0, {}, c0, c0, 1", out(reg) ctr, options(nomem, nostack)) };
    Ctr(u64::from(ctr))
}

fn clidr() -> Clidr {
    let clidr: u32;
    // SAFETY: as above.
    unsafe { asm!("mrc p15, 1, {}, c0, c0, 1", out(reg) clidr, options(nomem, nostack)) };
    Clidr(u64::from(clidr))
}

fn sctlr() -> u32 {
    let sctlr: u32;
    // SAFETY: as above.
    unsafe { asm!("mrc p15, 0, {}, c1, c0, 0", out(reg) sctlr, options(nomem, nostack)) };
    sctlr
}

/// What's selected by `selector`, which is the level above bit 0, and bit 0 for instructions.
fn geometry(selector: u32) -> Geometry {
    let ccsidr: u32;
    // CSSELR is one register for everyone, and a thread switch doesn't keep it.
    let key = Cpu::irq_lock();
    // SAFETY: selects a cache to read about, reads about it, and selects what reset does.
    unsafe {
        asm!(
            "mcr p15, 2, {selector}, c0, c0, 0",
            "isb",
            "mrc p15, 1, {ccsidr}, c0, c0, 0",
            "mov {selector}, #0",
            "mcr p15, 2, {selector}, c0, c0, 0",
            selector = inout(reg) selector => _,
            ccsidr = out(reg) ccsidr,
            options(nomem, nostack),
        );
    }
    Cpu::irq_unlock(key);
    Geometry::from_ccsidr(u64::from(ccsidr), false)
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
        clidr().has_data(level).then(|| geometry(level << 1))
    }

    fn instr_level() -> Option<Geometry> {
        clidr().has_instructions(0).then(|| geometry(1))
    }

    fn data_begin() {
        // SAFETY: only orders memory accesses.
        unsafe { asm!("dsb", options(nostack)) };
    }

    fn data_line(op: LineOp, address: usize) {
        // SAFETY: the caller answers for what the line's contents mean. Any address is otherwise fine:
        // these act on a line if it's there.
        unsafe {
            match op {
                LineOp::Clean => asm!("mcr p15, 0, {}, c7, c10, 1", in(reg) address, options(nostack)),
                LineOp::Invalidate => asm!("mcr p15, 0, {}, c7, c6, 1", in(reg) address, options(nostack)),
                LineOp::CleanInvalidate => asm!("mcr p15, 0, {}, c7, c14, 1", in(reg) address, options(nostack)),
            }
        }
    }

    fn data_set_way(op: LineOp, word: u32) {
        // SAFETY: as above.
        unsafe {
            match op {
                LineOp::Clean => asm!("mcr p15, 0, {}, c7, c10, 2", in(reg) word, options(nostack)),
                LineOp::Invalidate => asm!("mcr p15, 0, {}, c7, c6, 2", in(reg) word, options(nostack)),
                LineOp::CleanInvalidate => asm!("mcr p15, 0, {}, c7, c14, 2", in(reg) word, options(nostack)),
            }
        }
    }

    fn data_finish() {
        // SAFETY: only orders memory accesses and maintenance.
        unsafe { asm!("dsb", "isb", options(nostack)) };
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
                "mrc p15, 0, r0, c1, c0, 0",
                "orr r0, r0, #{c}",
                "mcr p15, 0, r0, c1, c0, 0",
                "isb",
                c = const SCTLR_C,
                inlateout("r0") 0u32 => _,
                out("r1") _, out("r2") _, out("r3") _, out("r4") _, out("r5") _,
                out("r8") _, out("r9") _, out("r10") _, out("r12") _, out("lr") _,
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
                "mrc p15, 0, r0, c1, c0, 0",
                "bic r0, r0, #{c}",
                "mcr p15, 0, r0, c1, c0, 0",
                "isb",
                "mov r0, #1",
                "bl __dcache_by_set_way",
                c = const SCTLR_C,
                out("r0") _,
                out("r1") _, out("r2") _, out("r3") _, out("r4") _, out("r5") _,
                out("r8") _, out("r9") _, out("r10") _, out("r12") _, out("lr") _,
            );
        }
    }

    fn instr_line(address: usize) {
        // SAFETY: only makes the CPU fetch this line again.
        unsafe { asm!("mcr p15, 0, {}, c7, c5, 1", in(reg) address, options(nostack)) };
    }

    fn instr_all() {
        // SAFETY: ICIALLU and BPIALL only make the CPU fetch everything again, and predict it anew.
        unsafe { asm!("mcr p15, 0, {0}, c7, c5, 0", "mcr p15, 0, {0}, c7, c5, 6", in(reg) 0u32, options(nostack)) };
    }

    fn instr_finish() {
        // SAFETY: BPIALL as above, as a range of instructions needs that as well, and these only order
        // maintenance and fetches.
        unsafe { asm!("mcr p15, 0, {}, c7, c5, 6", "dsb", "isb", in(reg) 0u32, options(nostack)) };
    }

    fn instr_is_enabled() -> Option<bool> {
        Some(sctlr() & SCTLR_I != 0)
    }

    fn instr_enable() {
        if sctlr() & SCTLR_I != 0 {
            return;
        }
        Self::instr_all();
        // SAFETY: throws away what it holds, if anything, while it isn't in use, then uses it.
        unsafe {
            asm!(
                "dsb",
                "isb",
                "mrc p15, 0, {t}, c1, c0, 0",
                "orr {t}, {t}, #{i}",
                "mcr p15, 0, {t}, c1, c0, 0",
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
                "mrc p15, 0, {t}, c1, c0, 0",
                "bic {t}, {t}, #{i}",
                "mcr p15, 0, {t}, c1, c0, 0",
                "isb",
                t = out(reg) _,
                i = const SCTLR_I,
                options(nostack),
            );
        }
    }
}

/// Makes instructions just written to memory executable. Data has to have reached where instruction
/// fetches can see it before the invalidate: a dirty line could otherwise be fetched from memory in
/// between, and be there to stay.
pub(crate) fn sync_icache(start: usize, size: usize) {
    let ctr = ctr();
    for line in hermes_kcore::cache::lines(start, size, ctr.data_line()) {
        // SAFETY: DCCMVAU, as cleaning loses nothing.
        unsafe { asm!("mcr p15, 0, {}, c7, c11, 1", in(reg) line, options(nostack)) };
    }
    // SAFETY: only orders the above.
    unsafe { asm!("dsb", options(nostack)) };
    for line in hermes_kcore::cache::lines(start, size, ctr.instr_line()) {
        // SAFETY: ICIMVAU only makes the CPU fetch this line again.
        unsafe { asm!("mcr p15, 0, {}, c7, c5, 1", in(reg) line, options(nostack)) };
    }
    Cpu::instr_finish();
}
