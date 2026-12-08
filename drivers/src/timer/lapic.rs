//! x86 local APIC, as both interrupt controller and the kernel's alarm. A line is the vector minus
//! 32, the first vector free of CPU exceptions.
//!
//! Its timer only counts down, and each CPU has its own, so the clock is the time stamp counter, which
//! every CPU can read and which never stops, and the APIC's timer is a one-shot alarm, set in its own
//! counts from the time stamp counter's. How fast that counts is measured against the APIC's timer,
//! whose rate the devicetree gives, while booting. See `measure_tsc`.

use super::{Timer, cycles_to_ticks, ticks_to_cycles};
use crate::intc::Controller;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use hermes_arch::Cpu;
use hermes_arch_api::Arch;
use hermes_dt::labels::lapic as node;
use hermes_kcore::clock::scale_up;

const ID: usize = 0x20;
const EOI: usize = 0xb0;
const SVR: usize = 0xf0;
const ICR_LOW: usize = 0x300;
const LVT_TIMER: usize = 0x320;
const TIMER_INITIAL: usize = 0x380;
const TIMER_CURRENT: usize = 0x390;
const TIMER_DIVIDE: usize = 0x3e0;

const SVR_ENABLE: u32 = 1 << 8;
const SPURIOUS_VECTOR: u32 = 0xff;
const ICR_SELF: u32 = 1 << 18;
const LVT_MASKED: u32 = 1 << 16;
const DIVIDE_BY_1: u32 = 0b1011;
const APIC_HZ: u64 = node::CLOCK_FREQUENCY as u64;
/// The time stamp counter is measured over 2 ms of the APIC's timer.
const MEASURE_COUNTS: u32 = (APIC_HZ / 500) as u32;
/// From the best of the first readings of the APIC's count, and the best of the last.
const READINGS: usize = 32;

const FIRST_VECTOR: usize = 32;
const SOFT_LINE: u32 = 16;
/// How one CPU interrupts another: past the I/O APIC's pins, and next to the timer.
const IPI_LINE: u32 = 33;
const ICR_HIGH: usize = 0x310;
const DELIVERY_PENDING: u32 = 1 << 12;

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

/// This CPU's own number, as a device's message has to address it.
pub fn id() -> u32 {
    read(ID) >> 24
}

static TSC_HZ: AtomicU64 = AtomicU64::new(1);
static TSC_START: AtomicU64 = AtomicU64::new(0);
static SOFT_MASKED: AtomicBool = AtomicBool::new(true);

pub struct Lapic;

impl Controller for Lapic {
    const SOFT_LINE: u32 = SOFT_LINE;

    const IPI_LINE: u32 = IPI_LINE;

    /// The timer stays the first CPU's. All this one's APIC needs is to be on.
    fn init_secondary() {
        write(SVR, read(SVR) | SVR_ENABLE | SPURIOUS_VECTOR);
    }

    fn send_ipi(cpu: usize) {
        write(ICR_HIGH, (cpu as u32) << 24);
        write(ICR_LOW, IPI_LINE + FIRST_VECTOR as u32);
        while read(ICR_LOW) & DELIVERY_PENDING != 0 {
            core::hint::spin_loop();
        }
    }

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
        if line == IPI_LINE {
            return;
        }
        if line == SOFT_LINE {
            SOFT_MASKED.store(false, Ordering::Relaxed);
            return;
        }
        #[cfg(CONFIG_INTC_IOAPIC)]
        crate::intc::ioapic::unmask(line, line + FIRST_VECTOR as u32, read(ID) >> 24);
    }

    fn disable(line: u32) {
        if line == IPI_LINE {
            return;
        }
        if line == SOFT_LINE {
            SOFT_MASKED.store(true, Ordering::Relaxed);
            return;
        }
        #[cfg(CONFIG_INTC_IOAPIC)]
        crate::intc::ioapic::mask(line);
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

/// A reading of the APIC's count, and the time stamp counter either side of it.
#[derive(Clone, Copy)]
struct Reading {
    before: u64,
    count: u32,
    after: u64,
}

impl Reading {
    fn take() -> Self {
        let before = Cpu::cycle_count();
        let count = read(TIMER_CURRENT);
        Self {
            before,
            count,
            after: Cpu::cycle_count(),
        }
    }

    /// How sure it is of when the count was what it was: anything that holds it up widens this.
    fn width(&self) -> u64 {
        self.after - self.before
    }

    fn middle(&self) -> u64 {
        self.before + self.width() / 2
    }
}

/// How fast the time stamp counter goes, from how far it goes while the APIC's timer counts down from
/// a known count with its interrupt masked. Each reading of the count is bracketed by two of the time
/// stamp counter, and anything that holds one up, such as the host putting QEMU's thread aside, only
/// widens its bracket, so the narrowest near the start and near the end are what it's measured between.
///
/// A hold-up can be longer than the whole countdown, too: under QEMU's TCG one at the start of the loop
/// has left a single reading before the count ran out, which measured nothing and made the counter 1 Hz.
/// So a countdown with no second reading is done again, over twice as long.
///
/// And a host busy enough can still make one countdown say something far out: one has said 668 GHz, with
/// every alarm then hundreds of times late. So it's measured twice, and only two that agree to within 1/64
/// are believed; otherwise again, over twice as long.
fn measure_tsc() -> u64 {
    let mut counts = MEASURE_COUNTS;
    loop {
        if let (Some(one), Some(two)) = (measure_tsc_over(counts), measure_tsc_over(counts))
            && one.abs_diff(two) <= one.min(two) / 64
        {
            return one.min(two);
        }
        counts = counts.saturating_mul(2);
    }
}

/// One countdown from `counts`, or `None` if no reading came after the first before it ran out.
fn measure_tsc_over(counts: u32) -> Option<u64> {
    write(LVT_TIMER, LVT_MASKED | (node::IRQ + FIRST_VECTOR as u32));
    write(TIMER_INITIAL, counts);
    let mut first = Reading::take();
    let mut recent = [first; READINGS];
    let mut taken = 0;
    loop {
        let reading = Reading::take();
        if reading.count == 0 {
            break;
        }
        if taken < READINGS && reading.width() < first.width() {
            first = reading;
        }
        recent[taken % READINGS] = reading;
        taken += 1;
    }
    let last = recent
        .iter()
        .filter(|reading| reading.count < first.count)
        .min_by_key(|reading| reading.width())
        .copied()?;
    let counted = u64::from(first.count - last.count);
    let hz = hermes_kcore::clock::scale_down(last.middle() - first.middle(), counted, APIC_HZ);
    (hz > 0).then_some(hz)
}

impl Timer for Lapic {
    const LINE: u32 = node::IRQ;

    fn init() {
        write(TIMER_DIVIDE, DIVIDE_BY_1);
        TSC_HZ.store(measure_tsc(), Ordering::Relaxed);
        TSC_START.store(Cpu::cycle_count(), Ordering::Relaxed);
        // One-shot, and stopped until there's an alarm.
        write(TIMER_INITIAL, 0);
        write(LVT_TIMER, node::IRQ + FIRST_VECTOR as u32);
    }

    fn now() -> u64 {
        cycles_to_ticks(Self::cycles(), Self::frequency())
    }

    /// Writing the initial count starts the countdown. Nothing comes of a count of zero, so the least is
    /// one, and the most, all 32 bits, a little over four seconds at QEMU's rate. It's a 65,536th later
    /// than it need be, more than the measurement is out by, as early would cost another interrupt.
    fn set_alarm(tick: u64) {
        let tsc_hz = Self::frequency();
        let wait = ticks_to_cycles(tick, tsc_hz).saturating_sub(Self::cycles());
        let counts = scale_up(wait, tsc_hz, APIC_HZ);
        let counts = (counts + counts / 65_536 + 1).clamp(1, u64::from(u32::MAX));
        write(TIMER_INITIAL, counts as u32);
    }

    /// A one-shot needs nothing doing to it. The controller's end of interrupt is in `complete`.
    fn on_interrupt() {}

    fn cycles() -> u64 {
        Cpu::cycle_count().wrapping_sub(TSC_START.load(Ordering::Relaxed))
    }

    fn frequency() -> u64 {
        TSC_HZ.load(Ordering::Relaxed)
    }
}
