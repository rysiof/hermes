//! Nordic nRF's CLOCK peripheral, for the low-frequency clock that the RTCs count. It's off from reset, and an
//! RTC whose clock isn't running doesn't count: Zephyr's `clock_control_nrf` starts it, from the crystal or
//! the RC oscillator as `CLOCK_CONTROL_NRF_K32SRC_XTAL` says. Here only the system timer asks, as it starts.

use hermes_dt::labels::clock;

const TASKS_LFCLKSTART: usize = 0x008;
const EVENTS_LFCLKSTARTED: usize = 0x104;
const LFCLKSTAT: usize = 0x418;
const LFCLKSRC: usize = 0x518;

/// LFCLKSRC's sources.
const SOURCE_RC: u32 = 0;
const SOURCE_XTAL: u32 = 1;
/// LFCLKSTAT's bit saying the clock's running.
const STAT_RUNNING: u32 = 1 << 16;

pub const SOURCE: u32 = if cfg!(CONFIG_CLOCK_CONTROL_NRF_K32SRC_XTAL) {
    SOURCE_XTAL
} else {
    SOURCE_RC
};

fn read(offset: usize) -> u32 {
    // SAFETY: CLOCK's register block, from the devicetree.
    unsafe { ((clock::REG_ADDR + offset) as *const u32).read_volatile() }
}

fn write(offset: usize, value: u32) {
    // SAFETY: as above.
    unsafe { ((clock::REG_ADDR + offset) as *mut u32).write_volatile(value) };
}

/// Starts the 32768 Hz clock from `SOURCE`, and waits for it, unless it's already running from that.
pub fn lfclk_start() {
    let stat = read(LFCLKSTAT);
    if stat & STAT_RUNNING != 0 && stat & 0b11 == SOURCE {
        return;
    }
    write(LFCLKSRC, SOURCE);
    write(EVENTS_LFCLKSTARTED, 0);
    write(TASKS_LFCLKSTART, 1);
    while read(EVENTS_LFCLKSTARTED) == 0 {}
    write(EVENTS_LFCLKSTARTED, 0);
}
