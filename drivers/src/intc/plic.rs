//! RISC-V PLIC for external lines, plus the software and timer interrupts of the mode the kernel's in,
//! which come through `mcause` or `scause` rather than the PLIC. With `RISCV_AIA`, the external lines are
//! the APLIC's and the IMSIC's instead, in [`super::aia`], and the rest is as it is here: see §7.72.

use super::Controller;
use core::arch::asm;
#[cfg(CONFIG_NESTED_INTERRUPTS)]
use core::sync::atomic::AtomicUsize;
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(CONFIG_RISCV_S_MODE))]
use hermes_dt::labels::clint;

/// The external lines: the PLIC's, or the AIA's.
#[cfg(CONFIG_RISCV_AIA)]
use super::aia as ext;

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

/// The PLIC's registers for the external lines, for the context of the mode and hart the devicetree names.
#[cfg(not(CONFIG_RISCV_AIA))]
mod ext {
    use hermes_dt::labels::plic as node;

    const PLIC: usize = node::REG_ADDR;
    const PRIORITY: usize = PLIC;
    const CONTEXT: usize = node::CONTEXT as usize;
    const ENABLE: usize = PLIC + 0x2000 + CONTEXT * 0x80;
    const THRESHOLD: usize = PLIC + 0x20_0000 + CONTEXT * 0x1000;
    const CLAIM: usize = THRESHOLD + 4;
    pub const SOURCES: u32 = node::RISCV_NDEV;
    pub const MAX_PRIORITY: u32 = node::RISCV_MAX_PRIORITY;

    pub fn init() {
        // SAFETY: PLIC register from the devicetree. Threshold 0 admits all priorities.
        unsafe { (THRESHOLD as *mut u32).write_volatile(0) };
    }

    pub fn enable(line: u32, level: u32) {
        let word = (ENABLE + (line as usize / 32) * 4) as *mut u32;
        let priority_reg = (PRIORITY + line as usize * 4) as *mut u32;
        // SAFETY: PLIC registers, and the kernel checks the line's range.
        unsafe {
            priority_reg.write_volatile(level);
            word.write_volatile(word.read_volatile() | 1 << (line % 32));
        }
    }

    pub fn disable(line: u32) {
        let word = (ENABLE + (line as usize / 32) * 4) as *mut u32;
        // SAFETY: PLIC register, and the kernel checks the line's range.
        unsafe { word.write_volatile(word.read_volatile() & !(1 << (line % 32))) };
    }

    pub fn claim() -> Option<u32> {
        // SAFETY: PLIC register; reading claims the highest pending source.
        let line = unsafe { (CLAIM as *mut u32).read_volatile() };
        (line != 0).then_some(line)
    }

    pub fn complete(line: u32) {
        // SAFETY: PLIC register; writing the claimed source completes it.
        unsafe { (CLAIM as *mut u32).write_volatile(line) };
    }

    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    pub fn set_threshold(bar: u32) {
        // SAFETY: PLIC register from the devicetree: this context's threshold.
        unsafe { (THRESHOLD as *mut u32).write_volatile(bar) };
    }

    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    pub fn level_of(line: u32) -> u32 {
        // SAFETY: PLIC register of a line just claimed, which the kernel checked the range of.
        unsafe { ((PRIORITY + line as usize * 4) as *const u32).read_volatile() }
    }
}
#[cfg(all(not(CONFIG_RISCV_S_MODE), not(CONFIG_SMP)))]
const MSIP: *mut u32 = (clint::REG_ADDR + clint::HART as usize * 4) as *mut u32;

/// The PLIC's most urgent priority. 0 there means never.
const MAX_PRIORITY: u32 = ext::MAX_PRIORITY;

/// What the PLIC calls the kernel's `priority`. The kernel's 0 is the most urgent, as the NVIC's and the
/// GIC's are, and the PLIC's most urgent is its highest, so they go opposite ways, and everything from
/// one less than the PLIC's most urgent on is its least.
fn level(priority: u8) -> u32 {
    MAX_PRIORITY - u32::from(priority).min(MAX_PRIORITY - 1)
}

const MIE_MSIE: usize = 1 << CAUSE_SOFT;
const MIE_MTIE: usize = 1 << CAUSE_TIMER;
const MIE_MEIE: usize = 1 << CAUSE_EXTERNAL;

/// PLIC source 0 doesn't exist, so it's free to name the software interrupt.
const SOFT_LINE: u32 = 0;
/// The first line past the PLIC's sources names the timer interrupt.
pub const TIMER_LINE: u32 = ext::SOURCES + 1;

/// With several harts, the software interrupt has two jobs, so software says which it's doing. The
/// external and timer interrupts stay with the first hart, as this enables them only there.
#[cfg(CONFIG_SMP)]
mod soft {
    use core::sync::atomic::{AtomicBool, Ordering};
    use hermes_arch_api::Arch;

    const HARTS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;
    static SOFT_PENDING: [AtomicBool; HARTS] = [const { AtomicBool::new(false) }; HARTS];
    static IPI_PENDING: [AtomicBool; HARTS] = [const { AtomicBool::new(false) }; HARTS];

    #[cfg(not(CONFIG_RISCV_S_MODE))]
    fn raise(hart: usize, value: u32) {
        // SAFETY: CLINT register of a hart that exists; it only raises or clears its software interrupt.
        unsafe { ((super::clint::REG_ADDR + hart * 4) as *mut u32).write_volatile(value) };
    }

    /// Under the firmware, which keeps the CLINT: sip.SSIP is this hart's to set and clear, and
    /// another's is set by SBI's IPI extension.
    #[cfg(CONFIG_RISCV_S_MODE)]
    fn raise(hart: usize, value: u32) {
        if value == 0 {
            // SAFETY: only clears this hart's software interrupt.
            unsafe { core::arch::asm!("csrc sip, {}", in(reg) super::MIE_MSIE) };
        } else if hart == hermes_arch::Cpu::cpu_id() {
            // SAFETY: only raises this hart's software interrupt.
            unsafe { core::arch::asm!("csrs sip, {}", in(reg) super::MIE_MSIE) };
        } else {
            hermes_arch::sbi::send_ipi(1 << hart, 0);
        }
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

/// A local line on, at the kernel's `priority`, unless that's [`nest::UNCHANGED`].
fn local_on(bit: usize, level_of: &AtomicU32, priority: u8) {
    if priority != nest::UNCHANGED {
        level_of.store(level(priority), Ordering::Relaxed);
    }
    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    {
        let hart = nest::hart();
        nest::ENABLED[hart].store(nest::ENABLED[hart].load(Ordering::Relaxed) | bit, Ordering::Relaxed);
        nest::raise_bar(nest::BAR[hart].load(Ordering::Relaxed));
    }
    #[cfg(not(CONFIG_NESTED_INTERRUPTS))]
    set_mie(bit);
}

fn local_off(bit: usize) {
    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    {
        let hart = nest::hart();
        nest::ENABLED[hart].store(nest::ENABLED[hart].load(Ordering::Relaxed) & !bit, Ordering::Relaxed);
    }
    clear_mie(bit);
}

/// What holds off lines while a handler runs with interrupts on: Zephyr's RISCV_NESTED_INTERRUPTS. Each
/// hart has a bar, the PLIC priority of the handler it's running, or 0 outside them, and nothing gets
/// in that isn't above it. For the PLIC's own sources that's its threshold. The mode's software and
/// timer interrupts have no priority in hardware, so they keep the one they were enabled with here, and
/// each is masked in mie, or sie, while it isn't above the bar. Zephyr ranks those by number instead,
/// external over software over timer, which would keep the timer out of a software interrupt's handler.
mod nest {
    use super::*;

    /// For [`local_on`](super::local_on): keep the line's priority as it was.
    pub const UNCHANGED: u8 = u8::MAX;
    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    const HARTS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;

    /// Each local line's PLIC-equivalent priority. The most urgent until it's enabled, so that a line
    /// that isn't, sharing a bit with one that is, holds nothing back.
    pub static SOFT_LEVEL: AtomicU32 = AtomicU32::new(MAX_PRIORITY);
    pub static TIMER_LEVEL: AtomicU32 = AtomicU32::new(MAX_PRIORITY);
    #[cfg(CONFIG_SMP)]
    pub static IPI_LEVEL: AtomicU32 = AtomicU32::new(MAX_PRIORITY);
    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    pub static BAR: [AtomicU32; HARTS] = [const { AtomicU32::new(0) }; HARTS];
    /// The local lines each hart has enabled, of mie's or sie's bits.
    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    pub static ENABLED: [AtomicUsize; HARTS] = [const { AtomicUsize::new(0) }; HARTS];

    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    pub fn hart() -> usize {
        #[cfg(CONFIG_SMP)]
        return <hermes_arch::Cpu as hermes_arch_api::Arch>::cpu_id();
        #[cfg(not(CONFIG_SMP))]
        0
    }

    /// The software interrupt's bit carries the line between harts too, with several. It's held off for
    /// whichever of the two is less urgent, so that neither gets in where it shouldn't.
    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    fn soft_level() -> u32 {
        let level = SOFT_LEVEL.load(Ordering::Relaxed);
        #[cfg(CONFIG_SMP)]
        let level = level.min(IPI_LEVEL.load(Ordering::Relaxed));
        level
    }

    /// Lets in only what's above `bar` on this hart, from now on, of all that it has enabled.
    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    pub fn raise_bar(bar: u32) {
        let hart = hart();
        BAR[hart].store(bar, Ordering::Relaxed);
        let enabled = ENABLED[hart].load(Ordering::Relaxed);
        let mut open = 0;
        if soft_level() > bar {
            open |= MIE_MSIE;
        }
        if TIMER_LEVEL.load(Ordering::Relaxed) > bar {
            open |= MIE_MTIE;
        }
        clear_mie((MIE_MSIE | MIE_MTIE) & !open);
        set_mie(open & enabled);
        // Only the first hart has the PLIC's sources, with several, and its context is the
        // devicetree's.
        if hart == 0 {
            ext::set_threshold(bar);
        }
    }
}

pub struct Plic;

impl Controller for Plic {
    const SOFT_LINE: u32 = SOFT_LINE;

    #[cfg(CONFIG_SMP)]
    const IPI_LINE: u32 = IPI;

    #[cfg(CONFIG_SMP)]
    fn init_secondary() {
        local_on(MIE_MSIE, &nest::IPI_LEVEL, nest::UNCHANGED);
    }

    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    fn nest_enter(line: u32) -> usize {
        let bar = match line {
            #[cfg(CONFIG_SMP)]
            IPI => nest::IPI_LEVEL.load(Ordering::Relaxed),
            SOFT_LINE => nest::SOFT_LEVEL.load(Ordering::Relaxed),
            TIMER_LINE => nest::TIMER_LEVEL.load(Ordering::Relaxed),
            _ => ext::level_of(line),
        };
        let outer = nest::BAR[nest::hart()].load(Ordering::Relaxed);
        nest::raise_bar(bar.max(outer));
        outer as usize
    }

    #[cfg(CONFIG_NESTED_INTERRUPTS)]
    fn nest_exit(outer: usize) {
        nest::raise_bar(outer as u32);
    }

    #[cfg(CONFIG_SMP)]
    fn send_ipi(cpu: usize) {
        soft::send_ipi(cpu);
    }

    fn init() {
        ext::init();
        set_mie(MIE_MEIE);
    }

    fn enable(line: u32, priority: u8) {
        match line {
            #[cfg(CONFIG_SMP)]
            IPI => local_on(MIE_MSIE, &nest::IPI_LEVEL, priority),
            SOFT_LINE => local_on(MIE_MSIE, &nest::SOFT_LEVEL, priority),
            TIMER_LINE => local_on(MIE_MTIE, &nest::TIMER_LEVEL, priority),
            _ => ext::enable(line, level(priority)),
        }
    }

    fn disable(line: u32) {
        match line {
            // That's also how other harts reach this one, so it stays on, and nothing calls it.
            #[cfg(CONFIG_SMP)]
            SOFT_LINE | IPI => {}
            #[cfg(not(CONFIG_SMP))]
            SOFT_LINE => local_off(MIE_MSIE),
            TIMER_LINE => local_off(MIE_MTIE),
            _ => ext::disable(line),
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
            CAUSE_EXTERNAL => ext::claim(),
            _ => None,
        }
    }

    fn complete(line: u32) {
        #[cfg(CONFIG_SMP)]
        if line == IPI {
            return;
        }
        if line != SOFT_LINE && line != TIMER_LINE {
            ext::complete(line);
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
