//! RISC-V PLIC for external lines, plus the software and timer interrupts of the mode the kernel's in,
//! which come through `mcause` or `scause` rather than the PLIC.

use super::Controller;
use core::arch::asm;
#[cfg(not(CONFIG_RISCV_S_MODE))]
use hermes_dt::labels::clint;
use hermes_dt::labels::plic as node;

const PLIC: usize = node::REG_ADDR;
const PRIORITY: usize = PLIC;

/// Hart 0's first context on the PLIC is machine mode's, and its second supervisor mode's.
#[cfg(not(CONFIG_RISCV_S_MODE))]
mod mode {
    pub const CONTEXT: usize = 0;
    pub const CAUSE_SOFT: usize = 3;
    pub const CAUSE_TIMER: usize = 7;
    pub const CAUSE_EXTERNAL: usize = 11;
}
#[cfg(CONFIG_RISCV_S_MODE)]
mod mode {
    pub const CONTEXT: usize = 1;
    pub const CAUSE_SOFT: usize = 1;
    pub const CAUSE_TIMER: usize = 5;
    pub const CAUSE_EXTERNAL: usize = 9;
}
use mode::{CAUSE_EXTERNAL, CAUSE_SOFT, CAUSE_TIMER, CONTEXT};

const ENABLE_CONTEXT0: usize = PLIC + 0x2000 + CONTEXT * 0x80;
const THRESHOLD_CONTEXT0: usize = PLIC + 0x20_0000 + CONTEXT * 0x1000;
const CLAIM_CONTEXT0: usize = PLIC + 0x20_0004 + CONTEXT * 0x1000;
#[cfg(not(CONFIG_RISCV_S_MODE))]
const MSIP0: *mut u32 = clint::REG_ADDR as *mut u32;

const MIE_MSIE: usize = 1 << CAUSE_SOFT;
const MIE_MTIE: usize = 1 << CAUSE_TIMER;
const MIE_MEIE: usize = 1 << CAUSE_EXTERNAL;

/// PLIC source 0 doesn't exist, so it's free to name the software interrupt.
const SOFT_LINE: u32 = 0;
/// The first line past the PLIC's sources names the timer interrupt.
pub const TIMER_LINE: u32 = node::RISCV_NDEV + 1;

#[cfg(not(CONFIG_RISCV_S_MODE))]
fn set_mie(bits: usize) {
    // SAFETY: only sets interrupt enable bits.
    unsafe { asm!("csrs mie, {}", in(reg) bits) };
}

#[cfg(not(CONFIG_RISCV_S_MODE))]
fn clear_mie(bits: usize) {
    // SAFETY: only clears interrupt enable bits.
    unsafe { asm!("csrc mie, {}", in(reg) bits) };
}

#[cfg(CONFIG_RISCV_S_MODE)]
fn set_mie(bits: usize) {
    // SAFETY: only sets interrupt enable bits.
    unsafe { asm!("csrs sie, {}", in(reg) bits) };
}

#[cfg(CONFIG_RISCV_S_MODE)]
fn clear_mie(bits: usize) {
    // SAFETY: only clears interrupt enable bits.
    unsafe { asm!("csrc sie, {}", in(reg) bits) };
}

pub struct Plic;

impl Controller for Plic {
    const SOFT_LINE: u32 = SOFT_LINE;

    fn init() {
        // SAFETY: PLIC register from the devicetree. Threshold 0 admits all priorities.
        unsafe { (THRESHOLD_CONTEXT0 as *mut u32).write_volatile(0) };
        set_mie(MIE_MEIE);
    }

    fn enable(line: u32, priority: u8) {
        match line {
            SOFT_LINE => set_mie(MIE_MSIE),
            TIMER_LINE => set_mie(MIE_MTIE),
            _ => {
                let word = (ENABLE_CONTEXT0 + (line as usize / 32) * 4) as *mut u32;
                let priority_reg = (PRIORITY + line as usize * 4) as *mut u32;
                // SAFETY: PLIC registers, and the kernel checks the line's range.
                unsafe {
                    // A PLIC priority of 0 means never; higher values are more urgent.
                    priority_reg.write_volatile(u32::from(priority).max(1));
                    word.write_volatile(word.read_volatile() | 1 << (line % 32));
                }
            }
        }
    }

    fn disable(line: u32) {
        match line {
            SOFT_LINE => clear_mie(MIE_MSIE),
            TIMER_LINE => clear_mie(MIE_MTIE),
            _ => {
                let word = (ENABLE_CONTEXT0 + (line as usize / 32) * 4) as *mut u32;
                // SAFETY: PLIC register, and the kernel checks the line's range.
                unsafe { word.write_volatile(word.read_volatile() & !(1 << (line % 32))) };
            }
        }
    }

    fn claim(cause: usize) -> Option<u32> {
        match cause {
            CAUSE_SOFT => {
                // SAFETY: CLINT register; clears the software interrupt.
                #[cfg(not(CONFIG_RISCV_S_MODE))]
                unsafe {
                    MSIP0.write_volatile(0)
                };
                // SAFETY: only clears the software interrupt.
                #[cfg(CONFIG_RISCV_S_MODE)]
                unsafe {
                    asm!("csrc sip, {}", in(reg) MIE_MSIE)
                };
                Some(SOFT_LINE)
            }
            CAUSE_TIMER => Some(TIMER_LINE),
            CAUSE_EXTERNAL => {
                // SAFETY: PLIC register; reading claims the highest pending source.
                let line = unsafe { (CLAIM_CONTEXT0 as *mut u32).read_volatile() };
                (line != 0).then_some(line)
            }
            _ => None,
        }
    }

    fn complete(line: u32) {
        if line != SOFT_LINE && line != TIMER_LINE {
            // SAFETY: PLIC register; writing the claimed source completes it.
            unsafe { (CLAIM_CONTEXT0 as *mut u32).write_volatile(line) };
        }
    }

    fn raise_soft() {
        // SAFETY: CLINT register; raises the software interrupt on this hart.
        #[cfg(not(CONFIG_RISCV_S_MODE))]
        unsafe {
            MSIP0.write_volatile(1)
        };
        // SAFETY: only raises the software interrupt on this hart.
        #[cfg(CONFIG_RISCV_S_MODE)]
        unsafe {
            asm!("csrs sip, {}", in(reg) MIE_MSIE)
        };
    }
}
