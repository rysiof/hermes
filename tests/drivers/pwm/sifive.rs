//! QEMU's SiFive PWM, whose counter runs off the machine's clock, with compares of it that show in
//! its configuration register. Nothing here's timed: only what the counter was when something was
//! read, and that it's not gone round in between, so a host that stalls just takes more tries.
#![no_std]
#![no_main]

use hermes::pwm::{self, Polarity, PwmError};
use hermes_drivers::pwm::PwmRef;

const BASE: usize = 0x1002_0000;
const CONFIG: usize = 0x00;
const COUNT: usize = 0x08;
const COMPARE0: usize = 0x20;
const CONFIG_CMP1_IP: u32 = 1 << 29;
const CONFIG_SCALE_MASK: u32 = 0xf;
const CHANNEL_0_IP: u32 = CONFIG_CMP1_IP;
const TRIES: u32 = 1_000_000;

/// A long time, so that even a slow run can look at it a lot per period.
const PERIOD: u32 = 5_000_000;

fn read(offset: usize) -> u32 {
    // SAFETY: registers of a device on this machine, as the devicetree says.
    unsafe { ((BASE + offset) as *const u32).read_volatile() }
}

fn write(offset: usize, value: u32) {
    // SAFETY: as in `read`.
    unsafe { ((BASE + offset) as *mut u32).write_volatile(value) }
}

fn pwm() -> PwmRef {
    pwm::get("pwm0").expect("it should have started")
}

/// Waits for the counter to go back to zero, by seeing it get smaller, and says how far it got.
fn wait_for_wrap() -> u32 {
    let mut last = read(COUNT);
    for _ in 0..TRIES * 100 {
        let now = read(COUNT);
        if now < last {
            return last;
        }
        last = now;
    }
    panic!("the counter never went back to zero");
}

/// That its compare goes off once the counter's reached `high_from` and not before, however long it takes
/// to catch one with room to look.
fn compare_goes_off_at(high_from: u32) {
    // Exactly where it's asked to, as its going off late wouldn't be shown by anything that's stable.
    assert_eq!(read(COMPARE0 + 4), high_from >> 7);
    let mut seen_before = 0;
    for _ in 0..1000 {
        wait_for_wrap();
        let at_write = read(COUNT);
        write(CONFIG, read(CONFIG) & !CHANNEL_0_IP);
        let at_clear = read(COUNT);
        let config = read(CONFIG);
        let after = read(COUNT);
        if at_write <= at_clear && at_clear < after && after < high_from {
            assert_eq!(
                config & CHANNEL_0_IP,
                0,
                "it went off at {} before {}",
                after,
                high_from
            );
            seen_before += 1;
        }
        // Now let it go up, and catch it as soon as it says. Gone off by the count read after the flag,
        // with the count before it short of `high_from`, is early, but only if it's not gone round since
        // the clearing: a host that holds QEMU up between two reads can let it go off and go round.
        let mut last = after;
        for _ in 0..TRIES {
            let before = read(COUNT);
            let config = read(CONFIG);
            let count = read(COUNT);
            if before < last || count < before {
                break;
            }
            last = count;
            if config & CHANNEL_0_IP != 0 {
                assert!(count >= high_from, "it went off at {} before {}", count, high_from);
                if seen_before >= 3 {
                    return;
                }
                break;
            }
        }
    }
    panic!("never got a clean look at it");
}

hermes::ktest! {
    fn its_clock_is_the_devicetrees() {
        assert_eq!(pwm().cycles_per_second(0), Ok(500_000_000));
    }

    fn the_counter_runs_and_the_period_sets_it_back() {
        pwm().set_cycles(0, PERIOD, PERIOD / 4, Polarity::Normal).unwrap();
        assert_eq!(read(CONFIG) & CONFIG_SCALE_MASK, 7);
        assert_eq!(read(COMPARE0), (PERIOD - 1) >> 7);
        let first = read(COUNT);
        for _ in 0..TRIES {
            if read(COUNT) != first {
                break;
            }
        }
        assert_ne!(read(COUNT), first);
        // That it goes back at the period, and not when it reaches all that it can. Timers in QEMU are on
        // a thread that can be held up, so it only has to be seen once in a few.
        assert!((0..5).any(|_| wait_for_wrap() <= PERIOD * 2));
    }

    fn a_quarter_pulse_goes_high_three_quarters_through() {
        pwm().set_cycles(0, PERIOD, PERIOD / 4, Polarity::Normal).unwrap();
        compare_goes_off_at(PERIOD / 4 * 3);
    }

    fn inverted_goes_off_a_pulse_in() {
        pwm().set_cycles(0, PERIOD, PERIOD / 4, Polarity::Inverted).unwrap();
        compare_goes_off_at(PERIOD / 4);
    }

    fn channels_are_compares_one_up() {
        pwm().set_cycles(1, PERIOD, 1000, Polarity::Normal).unwrap();
        pwm().set_cycles(2, PERIOD, 2000, Polarity::Normal).unwrap();
        assert_eq!(read(COMPARE0 + 8), (PERIOD - 1000) >> 7);
        assert_eq!(read(COMPARE0 + 12), (PERIOD - 2000) >> 7);
    }

    fn a_period_nobody_can_do_is_refused() {
        assert_eq!(pwm().set_cycles(0, u32::MAX, 0, Polarity::Normal), Err(PwmError::InvalidCycles));
        assert_eq!(pwm().set_cycles(3, 100, 0, Polarity::Normal), Err(PwmError::InvalidChannel));
        // Something else is using this one, and they've only got the one period between them.
        assert_eq!(pwm().set_cycles(0, PERIOD / 2, 0, Polarity::Normal), Err(PwmError::NotSupported));
    }
}

hermes::ktest_main!("pwm_sifive");
