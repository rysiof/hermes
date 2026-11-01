//! RISC-V PLIC for external lines, plus the software and timer interrupts of the mode the kernel's in,
//! which come through `mcause` or `scause` rather than the PLIC.

use super::Controller;
use core::arch::asm;
#[cfg(not(CONFIG_RISCV_S_MODE))]
use hermes_dt::labels::clint;
use hermes_dt::labels::plic as node;

const PLIC: usize = node::REG_ADDR;
const PRIORITY: usize = PLIC;

/// The kernel's mode's own interrupts. Which context of the PLIC is its is the devicetree's to say.
#[cfg(not(CONFIG_RISCV_S_MODE))]
mod mode {
    pub const CAUSE_SOFT: usize = 3;
    pub const CAUSE_TIMER: usize = 7;
    pub const CAUSE_EXTERNAL: usize = 11;
}
#[cfg(CONFIG_RISCV_S_MODE)]
mod mode {
    pub const CAUSE_SOFT: usize = 1;
    pub const CAUSE_TIMER: usize = 5;
    pub const CAUSE_EXTERNAL: usize = 9;
}
use mode::{CAUSE_EXTERNAL, CAUSE_SOFT, CAUSE_TIMER};

const CONTEXT: usize = node::CONTEXT as usize;
const ENABLE: usize = PLIC + 0x2000 + CONTEXT * 0x80;
const THRESHOLD: usize = PLIC + 0x20_0000 + CONTEXT * 0x1000;
const CLAIM: usize = THRESHOLD + 4;
#[cfg(all(not(CONFIG_RISCV_S_MODE), not(CONFIG_SMP)))]
const MSIP: *mut u32 = (clint::REG_ADDR + clint::HART as usize * 4) as *mut u32;

const MIE_MSIE: usize = 1 << CAUSE_SOFT;
const MIE_MTIE: usize = 1 << CAUSE_TIMER;
const MIE_MEIE: usize = 1 << CAUSE_EXTERNAL;

/// PLIC source 0 doesn't exist, so it's free to name the software interrupt.
const SOFT_LINE: u32 = 0;
/// The first line past the PLIC's sources names the timer interrupt.
pub const TIMER_LINE: u32 = node::RISCV_NDEV + 1;

/// With several harts, the software interrupt has two jobs, so software says which it's doing. The
/// external and timer interrupts stay with the first hart, as this enables them only there.
#[cfg(CONFIG_SMP)]
mod soft {
    use super::clint;
    use core::sync::atomic::{AtomicBool, Ordering};
    use hermes_arch_api::Arch;

    const HARTS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;
    static SOFT_PENDING: [AtomicBool; HARTS] = [const { AtomicBool::new(false) }; HARTS];
    static IPI_PENDING: [AtomicBool; HARTS] = [const { AtomicBool::new(false) }; HARTS];

    fn raise(hart: usize, value: u32) {
        // SAFETY: CLINT register of a hart that exists; it only raises or clears its software interrupt.
        unsafe { ((clint::REG_ADDR + hart * 4) as *mut u32).write_volatile(value) };
    }

    pub fn raise_soft() {
        let hart = hermes_arch::Cpu::cpu_id();
        SOFT_PENDING[hart].store(true, Ordering::SeqCst);
        raise(hart, 1);
    }

    pub fn send_ipi(hart: usize) {
        IPI_PENDING[hart].store(true, Ordering::SeqCst);
        raise(hart, 1);
    }

    /// Clearing comes first, so whatever arrives after looking raises it again.
    pub fn claim() -> Option<u32> {
        let hart = hermes_arch::Cpu::cpu_id();
        raise(hart, 0);
        if IPI_PENDING[hart].swap(false, Ordering::SeqCst) {
            if SOFT_PENDING[hart].load(Ordering::SeqCst) {
                raise(hart, 1);
            }
            return Some(super::IPI);
        }
        SOFT_PENDING[hart]
            .swap(false, Ordering::SeqCst)
            .then_some(super::SOFT_LINE)
    }
}

/// The line past that names interrupts from another hart.
#[cfg(CONFIG_SMP)]
const IPI: u32 = TIMER_LINE + 1;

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

    #[cfg(CONFIG_SMP)]
    const IPI_LINE: u32 = IPI;

    #[cfg(CONFIG_SMP)]
    fn init_secondary() {
        set_mie(MIE_MSIE);
    }

    #[cfg(CONFIG_SMP)]
    fn send_ipi(cpu: usize) {
        soft::send_ipi(cpu);
    }

    fn init() {
        // SAFETY: PLIC register from the devicetree. Threshold 0 admits all priorities.
        unsafe { (THRESHOLD as *mut u32).write_volatile(0) };
        set_mie(MIE_MEIE);
    }

    fn enable(line: u32, priority: u8) {
        match line {
            #[cfg(CONFIG_SMP)]
            IPI => set_mie(MIE_MSIE),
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
            // That's also how other harts reach this one, so it stays on, and nothing calls it.
            #[cfg(CONFIG_SMP)]
            SOFT_LINE | IPI => {}
            #[cfg(not(CONFIG_SMP))]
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
            #[cfg(CONFIG_SMP)]
            CAUSE_SOFT => soft::claim(),
            #[cfg(not(CONFIG_SMP))]
            CAUSE_SOFT => {
                // SAFETY: CLINT register; clears the software interrupt.
                #[cfg(not(CONFIG_RISCV_S_MODE))]
                unsafe {
                    MSIP.write_volatile(0)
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
                let line = unsafe { (CLAIM as *mut u32).read_volatile() };
                (line != 0).then_some(line)
            }
            _ => None,
        }
    }

    fn complete(line: u32) {
        #[cfg(CONFIG_SMP)]
        if line == IPI {
            return;
        }
        if line != SOFT_LINE && line != TIMER_LINE {
            // SAFETY: PLIC register; writing the claimed source completes it.
            unsafe { (CLAIM as *mut u32).write_volatile(line) };
        }
    }

    #[cfg(CONFIG_SMP)]
    fn raise_soft() {
        soft::raise_soft();
    }

    #[cfg(not(CONFIG_SMP))]
    fn raise_soft() {
        // SAFETY: CLINT register; raises the software interrupt on this hart.
        #[cfg(not(CONFIG_RISCV_S_MODE))]
        unsafe {
            MSIP.write_volatile(1)
        };
        // SAFETY: only raises the software interrupt on this hart.
        #[cfg(CONFIG_RISCV_S_MODE)]
        unsafe {
            asm!("csrs sip, {}", in(reg) MIE_MSIE)
        };
    }
}
