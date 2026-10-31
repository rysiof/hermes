//! x86 local APIC, as both interrupt controller and periodic tick timer. A line is
//! the vector minus 32, the first vector free of CPU exceptions.

use super::{TICK_HZ, Timer};
use crate::intc::Controller;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use hermes_dt::labels::ioapic;
use hermes_dt::labels::lapic as node;

const ID: usize = 0x20;
const EOI: usize = 0xb0;
const SVR: usize = 0xf0;
const ICR_LOW: usize = 0x300;
const LVT_TIMER: usize = 0x320;
const TIMER_INITIAL: usize = 0x380;
const TIMER_DIVIDE: usize = 0x3e0;

const SVR_ENABLE: u32 = 1 << 8;
const SPURIOUS_VECTOR: u32 = 0xff;
const ICR_SELF: u32 = 1 << 18;
const LVT_PERIODIC: u32 = 1 << 17;
const DIVIDE_BY_1: u32 = 0b1011;

const FIRST_VECTOR: usize = 32;
const SOFT_LINE: u32 = 16;

const IOAPIC_INDEX: usize = 0x00;
const IOAPIC_DATA: usize = 0x10;
const IOAPIC_REDIRECTION: u32 = 0x10;
const IOAPIC_PINS: u32 = 24;
const IOAPIC_MASKED: u32 = 1 << 16;

const PIC1_DATA: u16 = 0x21;
const PIC2_DATA: u16 = 0xa1;

fn read(offset: usize) -> u32 {
    // SAFETY: LAPIC register, at the base given by the devicetree.
    unsafe { ((node::REG_ADDR + offset) as *const u32).read_volatile() }
}

fn write(offset: usize, value: u32) {
    // SAFETY: LAPIC register, at the base given by the devicetree.
    unsafe { ((node::REG_ADDR + offset) as *mut u32).write_volatile(value) }
}

fn ioapic_write(register: u32, value: u32) {
    // SAFETY: the IOAPIC's window of two registers, at the base given by the devicetree. Interrupts
    // are masked by `Controller`'s contract, so nothing comes between the two steps.
    unsafe {
        ((ioapic::REG_ADDR + IOAPIC_INDEX) as *mut u32).write_volatile(register);
        ((ioapic::REG_ADDR + IOAPIC_DATA) as *mut u32).write_volatile(value);
    }
}

/// A line below the IOAPIC's count of pins is that pin, and comes in at that line's vector, on the
/// one CPU. Edge-triggered and active high, as the ISA lines are, and as the HPET can be.
fn ioapic_route(line: u32, masked: bool) {
    let entry = IOAPIC_REDIRECTION + 2 * line;
    ioapic_write(entry + 1, 0);
    ioapic_write(
        entry,
        (line + FIRST_VECTOR as u32) | if masked { IOAPIC_MASKED } else { 0 },
    );
}

const fn is_ioapic_line(line: u32) -> bool {
    line < IOAPIC_PINS && line != SOFT_LINE
}

static TICKS: AtomicU64 = AtomicU64::new(0);
static SOFT_MASKED: AtomicBool = AtomicBool::new(true);

pub struct Lapic;

impl Controller for Lapic {
    const SOFT_LINE: u32 = SOFT_LINE;

    fn init() {
        // SAFETY: masks every line of the legacy 8259s, which the APIC replaces.
        unsafe {
            asm!("out dx, al", in("dx") PIC1_DATA, in("al") 0xffu8, options(nomem, nostack));
            asm!("out dx, al", in("dx") PIC2_DATA, in("al") 0xffu8, options(nomem, nostack));
        }
        write(SVR, read(SVR) | SVR_ENABLE | SPURIOUS_VECTOR);
        #[cfg(CONFIG_INTC_IOAPIC)]
        crate::intc::ioapic::init();
    }

    /// The APIC has no per-vector mask for local sources, so they're always on. Only software raises
    /// the soft line, so that one can be masked at its source, and lines below it are the I/O APIC's
    /// pins, which it can mask for itself. The timer's is the only one left.
    fn enable(line: u32, _priority: u8) {
        if line == SOFT_LINE {
            SOFT_MASKED.store(false, Ordering::Relaxed);
        } else if is_ioapic_line(line) {
            ioapic_route(line, false);
        }
        #[cfg(CONFIG_INTC_IOAPIC)]
        if line < SOFT_LINE {
            crate::intc::ioapic::unmask(line, line + FIRST_VECTOR as u32, read(ID) >> 24);
        }
    }

    fn disable(line: u32) {
        if line == SOFT_LINE {
            SOFT_MASKED.store(true, Ordering::Relaxed);
        } else if is_ioapic_line(line) {
            ioapic_route(line, true);
        }
        #[cfg(CONFIG_INTC_IOAPIC)]
        if line < SOFT_LINE {
            crate::intc::ioapic::mask(line);
        }
    }

    fn claim(cause: usize) -> Option<u32> {
        (cause >= FIRST_VECTOR && cause != SPURIOUS_VECTOR as usize).then(|| (cause - FIRST_VECTOR) as u32)
    }

    fn complete(_line: u32) {
        write(EOI, 0);
    }

    fn raise_soft() {
        if SOFT_MASKED.load(Ordering::Relaxed) {
            return;
        }
        write(ICR_LOW, ICR_SELF | (SOFT_LINE + FIRST_VECTOR as u32));
    }
}

impl Timer for Lapic {
    const LINE: u32 = node::IRQ;

    fn init() {
        write(TIMER_DIVIDE, DIVIDE_BY_1);
        write(LVT_TIMER, LVT_PERIODIC | (node::IRQ + FIRST_VECTOR as u32));
        write(TIMER_INITIAL, (node::CLOCK_FREQUENCY as u64 / TICK_HZ) as u32);
    }

    fn now() -> u64 {
        TICKS.load(Ordering::Relaxed)
    }

    fn set_alarm(_tick: u64) {}

    fn on_interrupt() {
        TICKS.fetch_add(1, Ordering::Relaxed);
    }
}
