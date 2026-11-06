//! Caches, by Zicbom and Zifencei, which is all that RISC-V defines. There's no way to ask what a
//! cache is like, or even if there is one, and none to turn one on or off, and those are for each
//! machine's own CSRs, if anything. Zicbom's block size comes from the board, as in a real devicetree
//! as `riscv,cbom-block-size`, and so from `CONFIG_DCACHE_LINE_SIZE`. Without `CONFIG_RISCV_ISA_EXT_ZICBOM`
//! data maintenance does nothing, and the board says it has no use for any: a core without the
//! extension takes an illegal instruction on these. See `docs/DESIGN.md` §7.22.
//!
//! QEMU runs these without modelling a cache, and takes them from `rv32` and `rv64` with no options.

use super::Cpu;
use core::arch::asm;
use hermes_arch_api::cache::Cache;
#[cfg(CONFIG_RISCV_ISA_EXT_ZICBOM)]
use hermes_arch_api::cache::LineOp;

/// `cbo.*`, by what the assembler can't be told about this target: `.insn`, as Rust has no way to
/// turn on an extension for one function.
#[cfg(CONFIG_RISCV_ISA_EXT_ZICBOM)]
macro_rules! cbo {
    ($operation:literal, $address:expr) => {
        asm!(concat!(".insn i 0x0f, 2, x0, {0}, ", $operation), in(reg) $address, options(nostack))
    };
}

// SAFETY: as below.
unsafe impl Cache for Cpu {
    #[cfg(CONFIG_RISCV_ISA_EXT_ZICBOM)]
    fn data_line_size() -> usize {
        hermes_config::DCACHE_LINE_SIZE as usize
    }

    #[cfg(CONFIG_RISCV_ISA_EXT_ZICBOM)]
    fn data_begin() {
        // SAFETY: only orders memory accesses.
        unsafe { asm!("fence iorw, iorw", options(nostack)) };
    }

    #[cfg(CONFIG_RISCV_ISA_EXT_ZICBOM)]
    fn data_line(op: LineOp, address: usize) {
        // SAFETY: the caller answers for what the line's contents mean. M mode can do these anywhere
        // memory is, and until `menvcfg` says otherwise, nothing else can.
        unsafe {
            match op {
                LineOp::Clean => cbo!("1", address),
                LineOp::Invalidate => cbo!("0", address),
                LineOp::CleanInvalidate => cbo!("2", address),
            }
        }
    }

    /// No instruction does all of a cache, and none uses sets and ways, so this goes through RAM by
    /// address. It takes a while for a big RAM, and it's only as good as the board's devicetree on
    /// what memory could be in a cache. It can't drop what's dirty, whatever it's asked.
    #[cfg(CONFIG_RISCV_ISA_EXT_ZICBOM)]
    fn data_all(op: LineOp) -> bool {
        use hermes_dt::chosen::sram;
        let op = if op == LineOp::Clean {
            LineOp::Clean
        } else {
            LineOp::CleanInvalidate
        };
        Self::data_begin();
        for line in hermes_kcore::cache::lines(sram::REG_ADDR, sram::REG_SIZE, Self::data_line_size()) {
            Self::data_line(op, line);
        }
        Self::data_finish();
        true
    }

    #[cfg(CONFIG_RISCV_ISA_EXT_ZICBOM)]
    fn data_finish() {
        // SAFETY: only orders memory accesses and maintenance.
        unsafe { asm!("fence iorw, iorw", options(nostack)) };
    }

    /// `fence.i` is all there is, and is for all of it, so there's no stride.
    fn instr_all() {
        // SAFETY: only makes later fetches see earlier writes.
        unsafe { asm!("fence.i", options(nostack)) };
    }
}
