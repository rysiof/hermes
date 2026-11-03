//! Gaisler's GPTIMER. It has no counter wider than 32 bits and only counts down, so one timer counts,
//! a microsecond at a time, and the other's the alarm, which is a one-shot. As it wraps in over an
//! hour, this keeps the rest of it, and always has an interrupt coming in time.

use super::{Timer, cycles_to_ticks, ticks_to_cycles};
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use hermes_arch::Cpu;
use hermes_arch_api::Arch;
use hermes_dt::chosen::timer as node;

const BASE: usize = node::REG_ADDR;
const SCALER_RELOAD: usize = 0x04;
const COUNTER: usize = 0x10;
const RELOAD: usize = 0x14;
const CONTROL: usize = 0x18;
/// How far apart each timer's registers are.
const TIMER: usize = 0x10;
const ALARM: usize = 0;
const COUNT: usize = TIMER;

const ENABLE: u32 = 1 << 0;
const RESTART: u32 = 1 << 1;
const LOAD: u32 = 1 << 2;
const INTERRUPT_ENABLE: u32 = 1 << 3;
const INTERRUPT_PENDING: u32 = 1 << 4;

const MICROSECONDS_PER_SECOND: u64 = 1_000_000;
const LONGEST_WAIT: u64 = 1 << 31;

const fn read(register: usize) -> *mut u32 {
    (BASE + register) as *mut u32
}

static LAST_COUNT: AtomicU32 = AtomicU32::new(0);
static WRAPS: AtomicU32 = AtomicU32::new(0);

fn microseconds() -> u64 {
    let key = Cpu::irq_lock();
    // SAFETY: a register of this device, from the devicetree. It counts down from the top.
    let count = !unsafe { read(COUNT + COUNTER).read_volatile() };
    if count < LAST_COUNT.load(Relaxed) {
        WRAPS.fetch_add(1, Relaxed);
    }
    LAST_COUNT.store(count, Relaxed);
    let wraps = WRAPS.load(Relaxed);
    Cpu::irq_unlock(key);
    (wraps as u64) << 32 | count as u64
}

fn start_alarm(wait: u64) {
    // SAFETY: registers of this device. A value of n interrupts after n + 1 of its counts.
    unsafe {
        read(ALARM + RELOAD).write_volatile(wait.clamp(1, LONGEST_WAIT) as u32 - 1);
        read(ALARM + CONTROL).write_volatile(ENABLE | LOAD | INTERRUPT_ENABLE);
    }
}

pub struct Gptimer;

impl Timer for Gptimer {
    const LINE: u32 = node::IRQ;

    fn init() {
        // SAFETY: registers of this device. Runs before any interrupts do.
        unsafe {
            read(SCALER_RELOAD).write_volatile((node::CLOCK_FREQUENCY as u64 / MICROSECONDS_PER_SECOND - 1) as u32);
            read(COUNT + RELOAD).write_volatile(u32::MAX);
            read(COUNT + CONTROL).write_volatile(ENABLE | RESTART | LOAD);
            read(ALARM + CONTROL).write_volatile(0);
        }
    }

    fn now() -> u64 {
        cycles_to_ticks(microseconds(), MICROSECONDS_PER_SECOND)
    }

    fn set_alarm(tick: u64) {
        // The first microsecond of that tick: the other way around would be early.
        let target = ticks_to_cycles(tick, MICROSECONDS_PER_SECOND);
        start_alarm(target.saturating_sub(microseconds()));
    }

    /// The kernel programs the next alarm, and if there's none, this one's only to see the count wrap.
    fn on_interrupt() {
        microseconds();
        // SAFETY: a register of this device: its pending bit is cleared by writing it as one.
        unsafe { read(ALARM + CONTROL).write_volatile(INTERRUPT_PENDING) };
        start_alarm(LONGEST_WAIT);
    }

    fn cycles() -> u64 {
        microseconds()
    }

    fn frequency() -> u64 {
        MICROSECONDS_PER_SECOND
    }
}
