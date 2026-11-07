//! ARMv7-M SysTick, a 24-bit down counter that reloads itself, as the kernel's clock and its alarm.
//!
//! Tickless, as Zephyr's `cortex_m_systick` is: the counts are added up across reloads, and an alarm
//! sets the length of the next period, or starts the counter again if it's sooner than the coming
//! reload. With nothing due it reloads every 2^24 counts, about two thirds of a second at 25 MHz,
//! which is the most it can count. `hermes_kcore::clock::Reloading` has how, and its tests.
//!
//! Starting it again loses the counts the restart takes, a few on hardware. QEMU holds the counter at
//! zero for its shortest period, 10 microseconds, before it loads, which the clock falls behind by
//! each time, unless it's run with `-icount`.

use super::{Timer, cycles_to_ticks, ticks_to_cycles};
use crate::shared::IrqCell;
use hermes_dt::labels::systick as node;
use hermes_kcore::clock::{DownCounter, Reloading};

const CSR: *mut u32 = node::REG_ADDR as *mut u32;
const RVR: *mut u32 = (node::REG_ADDR + 4) as *mut u32;
const CVR: *mut u32 = (node::REG_ADDR + 8) as *mut u32;
const CSR_ENABLE_TICKINT_CLKCPU: u32 = 0b111;
const CSR_COUNTFLAG: u32 = 1 << 16;
const CVR_MASK: u32 = 0x00ff_ffff;
const SHPR3: *mut u32 = 0xe000_ed20 as *mut u32;
const SYSTICK_PRIORITY_SHIFT: u32 = 24;
/// What the NVIC's lines get for the kernel's priority 2: behind the devices' default of 1, ahead of
/// PendSV and of a line at the least urgent, and masked by irq_lock wherever that's BASEPRI.
fn systick_priority() -> u32 {
    if hermes_config::ARMV6_M_ARMV8_M_BASELINE {
        0x40
    } else {
        u32::from(crate::intc::nvic::hw_priority(2))
    }
}

const FREQUENCY: u64 = node::CLOCK_FREQUENCY as u64;
/// The most a period can be, which is all 24 bits.
const LONGEST: u32 = 1 << 24;
/// The least, as Zephyr has it: shorter, and setting it is a fair part of it.
const SHORTEST: u32 = 1024;

/// The registers, as the clock arithmetic wants them.
struct Registers;

impl DownCounter for Registers {
    fn value(&mut self) -> u32 {
        // SAFETY: a read of a system control register, which does nothing else.
        unsafe { CVR.read_volatile() & CVR_MASK }
    }

    fn take_wrapped(&mut self) -> bool {
        // SAFETY: reading the flag clears it, which is what's wanted.
        unsafe { CSR.read_volatile() & CSR_COUNTFLAG != 0 }
    }

    fn set_next(&mut self, period: u32) {
        // SAFETY: the reload value is only taken up at the next reload.
        unsafe { RVR.write_volatile(period - 1) };
    }

    fn restart(&mut self, period: u32) {
        // SAFETY: writing the current value clears it and the flag, and it loads on the next count.
        // Until then it reads as zero, which would look like the end of the period, so this waits.
        unsafe {
            RVR.write_volatile(period - 1);
            CVR.write_volatile(0);
            while CVR.read_volatile() & CVR_MASK == 0 {}
        }
    }
}

static CLOCK: IrqCell<Reloading> = IrqCell::new(Reloading::new(LONGEST));

pub struct SysTick;

impl Timer for SysTick {
    const LINE: u32 = crate::intc::nvic::TIMER_LINE;

    fn init() {
        // SAFETY: system control registers. SysTick must outrank PendSV, which stays at the lowest
        // priority. It starts with a zero count, then loads, which is when the clock starts.
        unsafe {
            SHPR3.write_volatile(SHPR3.read_volatile() & 0x00ff_ffff | systick_priority() << SYSTICK_PRIORITY_SHIFT);
            RVR.write_volatile(LONGEST - 1);
            CVR.write_volatile(0);
            CSR.write_volatile(CSR_ENABLE_TICKINT_CLKCPU);
            while CVR.read_volatile() & CVR_MASK == 0 {}
            CSR.read_volatile();
        }
    }

    fn now() -> u64 {
        cycles_to_ticks(Self::cycles(), FREQUENCY)
    }

    fn set_alarm(tick: u64) {
        let at = ticks_to_cycles(tick, FREQUENCY);
        CLOCK.with(|clock| clock.set_alarm(&mut Registers, at, SHORTEST, LONGEST));
    }

    fn on_interrupt() {
        CLOCK.with(|clock| clock.now(&mut Registers));
    }

    /// Masked for longer than a period, which is most of a second, it falls behind by whole periods.
    fn cycles() -> u64 {
        CLOCK.with(|clock| clock.now(&mut Registers))
    }

    fn frequency() -> u64 {
        FREQUENCY
    }
}
