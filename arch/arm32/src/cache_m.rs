//! Caches on a Cortex-M7 or M55, by the registers in the System Control Block, with the barriers that
//! the architecture asks for around each.
//!
//! QEMU has these registers but no cache behind them. Its CLIDR and CCSIDR read as zero, its CCR ignores
//! the enable bits, and the operations do nothing: only CTR says anything, and on its M7, it says
//! lines of one word. So nothing here shows a cache working, or that turning one on did. See
//! `docs/DESIGN.md` §7.22.

use super::cortex_m::Cpu;
use core::arch::asm;
use hermes_arch_api::Arch;
use hermes_arch_api::cache::{Cache, Geometry, LineOp};
use hermes_kcore::cache::{Ctr, set_ways};

const SCB: usize = 0xe000_ed00;
const CCR: usize = SCB + 0x14;
const CTR: usize = SCB + 0x7c;
const CCSIDR: usize = SCB + 0x80;
const CSSELR: usize = SCB + 0x84;
const ICIALLU: usize = SCB + 0x250;
const ICIMVAU: usize = SCB + 0x258;
const DCIMVAC: usize = SCB + 0x25c;
const DCISW: usize = SCB + 0x260;
const DCCMVAU: usize = SCB + 0x264;
const DCCMVAC: usize = SCB + 0x268;
const DCCSW: usize = SCB + 0x26c;
const DCCIMVAC: usize = SCB + 0x270;
const DCCISW: usize = SCB + 0x274;
const BPIALL: usize = SCB + 0x278;

const CCR_DC: u32 = 1 << 16;
const CCR_IC: u32 = 1 << 17;

fn read(register: usize) -> u32 {
    // SAFETY: one of the registers above, of which reads do nothing else. Kernel only, by the hardware.
    unsafe { (register as *const u32).read_volatile() }
}

fn write(register: usize, value: u32) {
    // SAFETY: one of the registers above, with the caller's reasons for what that does.
    unsafe { (register as *mut u32).write_volatile(value) }
}

fn barriers() {
    // SAFETY: only orders memory accesses and maintenance.
    unsafe { asm!("dsb", "isb", options(nostack)) };
}

fn ctr() -> Ctr {
    Ctr(u64::from(read(CTR)))
}

/// What's selected by `selector`: 0 for the data cache, and 1 for instructions.
fn geometry(selector: u32) -> Geometry {
    // CSSELR is one register for everyone, and a thread switch doesn't keep it.
    let key = Cpu::irq_lock();
    write(CSSELR, selector);
    barriers();
    let ccsidr = read(CCSIDR);
    write(CSSELR, 0);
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

    /// Reads CCSIDR whatever CLIDR says, as there's only ever this one level to ask about, and
    /// something has to reach the set and way registers. QEMU's zero means one line, which is harmless.
    fn data_level(level: u32) -> Option<Geometry> {
        (level == 0).then(|| geometry(0))
    }

    fn instr_level() -> Option<Geometry> {
        Some(geometry(1))
    }

    fn data_begin() {
        // SAFETY: only orders memory accesses.
        unsafe { asm!("dsb", options(nostack)) };
    }

    fn data_line(op: LineOp, address: usize) {
        let register = match op {
            LineOp::Clean => DCCMVAC,
            LineOp::Invalidate => DCIMVAC,
            LineOp::CleanInvalidate => DCCIMVAC,
        };
        write(register, address as u32);
    }

    fn data_set_way(op: LineOp, word: u32) {
        let register = match op {
            LineOp::Clean => DCCSW,
            LineOp::Invalidate => DCISW,
            LineOp::CleanInvalidate => DCCISW,
        };
        write(register, word);
    }

    fn data_finish() {
        barriers();
    }

    fn data_is_enabled() -> Option<bool> {
        Some(read(CCR) & CCR_DC != 0)
    }

    fn data_enable() {
        if read(CCR) & CCR_DC != 0 {
            return;
        }
        // With the cache off, nothing of anyone's is only in it, so invalidating loses nothing, and
        // this can use its stack all it likes. It's not defined what's in it after reset.
        let geometry = geometry(0);
        write(CSSELR, 0);
        barriers();
        for word in set_ways(geometry, 0) {
            write(DCISW, word);
        }
        barriers();
        write(CCR, read(CCR) | CCR_DC);
        barriers();
    }

    fn data_disable() {
        // Anything in the cache and dirty is the only true copy, so from clearing the bit until it's all
        // written back, a load would read something old and a store would be overwritten. That includes
        // this function's stack, so it's all in one go, using nothing but registers: DC off, select
        // the data cache, and clean and invalidate each line of it. Once off, nothing can make any more.
        // SAFETY: as that says.
        unsafe {
            asm!(
                "ldr {t}, [{scb}, #0x14]",
                "bic {t}, {t}, #{dc}",
                "str {t}, [{scb}, #0x14]",
                "dsb",
                "isb",
                "movs {t}, #0",
                "str {t}, [{scb}, #0x84]",
                "dsb",
                "isb",
                "ldr {sets}, [{scb}, #0x80]",
                "and {line}, {sets}, #7",
                "adds {line}, {line}, #4",
                "ubfx {ways}, {sets}, #3, #10",
                "ubfx {sets}, {sets}, #13, #15",
                "clz {shift}, {ways}",
                "2:",
                "mov {way}, {ways}",
                "3:",
                "lsl {t}, {way}, {shift}",
                "lsl {word}, {sets}, {line}",
                "orrs {t}, {t}, {word}",
                "str {t}, [{scb}, #0x274]",
                "subs {way}, {way}, #1",
                "bge 3b",
                "subs {sets}, {sets}, #1",
                "bge 2b",
                "dsb",
                "isb",
                scb = in(reg) SCB,
                dc = const CCR_DC,
                t = out(reg) _,
                sets = out(reg) _,
                ways = out(reg) _,
                line = out(reg) _,
                shift = out(reg) _,
                way = out(reg) _,
                word = out(reg) _,
                options(nostack),
            );
        }
    }

    fn instr_line(address: usize) {
        write(ICIMVAU, address as u32);
    }

    fn instr_all() {
        write(ICIALLU, 0);
        write(BPIALL, 0);
    }

    fn instr_finish() {
        barriers();
    }

    fn instr_is_enabled() -> Option<bool> {
        Some(read(CCR) & CCR_IC != 0)
    }

    fn instr_enable() {
        if read(CCR) & CCR_IC != 0 {
            return;
        }
        barriers();
        Self::instr_all();
        barriers();
        write(CCR, read(CCR) | CCR_IC);
        barriers();
    }

    fn instr_disable() {
        barriers();
        write(CCR, read(CCR) & !CCR_IC);
        write(ICIALLU, 0);
        barriers();
    }
}

/// Makes instructions just written to memory executable. Data has to have reached where instruction
/// fetches can see it before the invalidate: a dirty line could otherwise be fetched from memory in
/// between, and be there to stay.
pub(crate) fn sync_icache(start: usize, size: usize) {
    let ctr = ctr();
    Cpu::data_begin();
    for line in hermes_kcore::cache::lines(start, size, ctr.data_line()) {
        write(DCCMVAU, line as u32);
    }
    barriers();
    for line in hermes_kcore::cache::lines(start, size, ctr.instr_line()) {
        write(ICIMVAU, line as u32);
    }
    write(BPIALL, 0);
    barriers();
}
