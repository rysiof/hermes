//! The on-demand policy, by its timer, from the CPU's load: busy goes fast, idle goes slow, and half
//! of each goes between. On sifive_u the driver sets the core PLL's registers, read back here; elsewhere
//! the stub's. See section 7.48 of docs/DESIGN.md.
#![no_std]
#![no_main]

use hermes::cpu_freq::{PSTATES, current, frequency_hz, set_cap};
use hermes::time::{busy_wait_us, sleep};

const FAST: usize = 0;
const MEDIUM: usize = 1;
const SLOW: usize = 2;
/// Enough intervals of 20 ms for the policy to have run on nothing but what's being done.
const SETTLE_MS: u64 = 100;

/// What the driver says the clock is, which is the state's frequency or the nearest step below it.
fn assert_clock_is(state: usize) {
    let (wanted, got) = (PSTATES[state].frequency_hz, frequency_hz());
    assert!(
        got <= wanted && got > wanted - wanted / 100,
        "{} Hz for {} Hz",
        got,
        wanted
    );
}

fn busy_for(ms: u64) {
    busy_wait_us(ms * 1000);
}

/// Half busy and half asleep, a millisecond at a time.
fn half_busy_for(ms: u64) {
    for _ in 0..ms / 2 {
        busy_wait_us(1000);
        sleep(1);
    }
}

hermes::ktest! {
    fn a_busy_cpu_goes_to_the_fastest_state() {
        busy_for(SETTLE_MS);
        assert_eq!(current(), Some(FAST));
        assert_clock_is(FAST);
        // On sifive_u, the PRCI's own registers, as the FU540's manual lays them out: 33.33 MHz times
        // 2 * 60 is a 4 GHz VCO, over 2^2, and the CPUs back on the PLL.
        #[cfg(CONFIG_CPU_FREQ_PSTATE_SET_SOC)]
        {
            const PRCI: usize = 0x1000_0000;
            // SAFETY: the PRCI's registers, which only the driver writes, and it isn't now.
            let (pll, select) = unsafe { (((PRCI + 4) as *const u32).read_volatile(), ((PRCI + 0x24) as *const u32).read_volatile()) };
            assert_eq!((pll & 0x3f, pll >> 6 & 0x1ff, pll >> 15 & 7, pll >> 18 & 7), (0, 59, 2, 4), "COREPLLCFG0 {:#x}", pll);
            assert_eq!(select, 0, "the CPUs were left on the reference");
        }
    }

    fn an_idle_cpu_goes_to_the_slowest_state() {
        sleep(SETTLE_MS);
        assert_eq!(current(), Some(SLOW));
        assert_clock_is(SLOW);
    }

    fn half_the_load_is_the_middle_state() {
        busy_for(SETTLE_MS);
        assert_eq!(current(), Some(FAST));
        half_busy_for(2 * SETTLE_MS);
        assert_eq!(current(), Some(MEDIUM));
        assert_clock_is(MEDIUM);
    }

    fn a_cap_keeps_a_busy_cpu_below_the_fastest() {
        set_cap(MEDIUM);
        busy_for(SETTLE_MS);
        let capped = current();
        set_cap(FAST);
        assert_eq!(capped, Some(MEDIUM));
        busy_for(SETTLE_MS);
        assert_eq!(current(), Some(FAST));
    }
}

hermes::ktest_main!("cpu_freq_on_demand");
