//! RISC-V PLIC for external lines, plus the machine-mode software and timer
//! interrupts, which come through `mcause` rather than the PLIC.

use super::Controller;
use core::arch::asm;
use hermes_dt::labels::{clint, plic as node};

const PLIC: usize = node::REG_ADDR;
const PRIORITY: usize = PLIC;
const CONTEXT: usize = node::CONTEXT as usize;
const ENABLE: usize = PLIC + 0x2000 + CONTEXT * 0x80;
const THRESHOLD: usize = PLIC + 0x20_0000 + CONTEXT * 0x1000;
const CLAIM: usize = THRESHOLD + 4;
const MSIP: *mut u32 = (clint::REG_ADDR + clint::HART as usize * 4) as *mut u32;

const CAUSE_SOFT: usize = 3;
const CAUSE_TIMER: usize = 7;
const CAUSE_EXTERNAL: usize = 11;
const MIE_MSIE: usize = 1 << 3;
const MIE_MTIE: usize = 1 << 7;
const MIE_MEIE: usize = 1 << 11;

/// PLIC source 0 doesn't exist, so it's free to name the software interrupt.
const SOFT_LINE: u32 = 0;
/// The first line past the PLIC's sources names the timer interrupt.
pub const TIMER_LINE: u32 = node::RISCV_NDEV + 1;

fn set_mie(bits: usize) {
    // SAFETY: only sets interrupt enable bits.
    unsafe { asm!("csrs mie, {}", in(reg) bits) };
}

fn clear_mie(bits: usize) {
    // SAFETY: only clears interrupt enable bits.
    unsafe { asm!("csrc mie, {}", in(reg) bits) };
}

pub struct Plic;

impl Controller for Plic {
    const SOFT_LINE: u32 = SOFT_LINE;

    fn init() {
        // SAFETY: PLIC register from the devicetree. Threshold 0 admits all priorities.
        unsafe { (THRESHOLD as *mut u32).write_volatile(0) };
        set_mie(MIE_MEIE);
    }

    fn enable(line: u32, priority: u8) {
        match line {
            SOFT_LINE => set_mie(MIE_MSIE),
            TIMER_LINE => set_mie(MIE_MTIE),
            _ => {
                let word = (ENABLE + (line as usize / 32) * 4) as *mut u32;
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
                let word = (ENABLE + (line as usize / 32) * 4) as *mut u32;
                // SAFETY: PLIC register, and the kernel checks the line's range.
                unsafe { word.write_volatile(word.read_volatile() & !(1 << (line % 32))) };
            }
        }
    }

    fn claim(cause: usize) -> Option<u32> {
        match cause {
            CAUSE_SOFT => {
                // SAFETY: CLINT register; clears the software interrupt.
                unsafe { MSIP.write_volatile(0) };
                Some(SOFT_LINE)
            }
            CAUSE_TIMER => Some(TIMER_LINE),
            CAUSE_EXTERNAL => {
                // SAFETY: PLIC register; reading claims the highest pending source.
                let line = unsafe { (CLAIM as *mut u32).read_volatile() };
                (line != 0).then_some(line)
            }
            _ => None,
        }
    }

    fn complete(line: u32) {
        if line != SOFT_LINE && line != TIMER_LINE {
            // SAFETY: PLIC register; writing the claimed source completes it.
            unsafe { (CLAIM as *mut u32).write_volatile(line) };
        }
    }

    fn raise_soft() {
        // SAFETY: CLINT register; raises the software interrupt on this hart.
        unsafe { MSIP.write_volatile(1) };
    }
}
