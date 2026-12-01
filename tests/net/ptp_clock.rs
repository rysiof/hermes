//! An Ethernet controller's PTP hardware clock as Zephyr's `ptp_clock` class has it, on QEMU's 82574L and 82576:
//! set, stepped, and slewed by `adjust_rate` in scaled parts per million and by the older ratio, held up against
//! the system timer. QEMU's SYSTIM is worked out from its virtual clock, and the guest's timer counts the same
//! host's time, so a rate set is a rate seen.
#![no_std]
#![no_main]

use hermes::ptp_clock;
use hermes::time;
use hermes_drivers::ptp_clock::{PtpClock, PtpClockError, SCALED_PPM_ONE};

fn clock() -> &'static dyn PtpClock {
    ptp_clock::hardware().expect("no Ethernet device with a clock")
}

fn system_nanos() -> i64 {
    time::cycles_to_nanos(time::cycles()) as i64
}

/// A reading of the clock, and of the system timer at the same moment: halfway between two readings either
/// side of it, of the closest pair of twenty, so that the host holding QEMU up between reads doesn't count.
fn reading() -> (i64, i64) {
    let mut best = (0, 0, i64::MAX);
    for _ in 0..20 {
        let before = system_nanos();
        let clock = clock().get();
        let after = system_nanos();
        if after - before < best.2 {
            best = (clock, before + (after - before) / 2, after - before);
        }
    }
    (best.0, best.1)
}

/// The clock's rate against the system timer's over `millis`, in parts per million, as the median of five.
fn measured_ppm(millis: u64) -> f64 {
    let mut samples = [0.0; 5];
    for sample in &mut samples {
        let (clock_before, system_before) = reading();
        time::sleep(millis);
        let (clock_after, system_after) = reading();
        *sample = ((clock_after - clock_before) as f64 / (system_after - system_before) as f64 - 1.0) * 1e6;
    }
    samples.sort_unstable_by(f64::total_cmp);
    samples[2]
}

hermes::ktest! {
    fn the_clock_is_the_controllers() {
        assert!(ptp_clock::is_hardware());
        // And the global functions are it. Another clock would be seconds off at least; the bound is wide enough that a host
        // stalling the emulator between the two reads under load (1.08 ms was seen once) doesn't count.
        let before = clock().get();
        let through = ptp_clock::now();
        assert!((through - before).abs() < 50_000_000, "{}", through - before);
    }

    fn it_is_set_and_read_back_and_counts_on() {
        clock().set(1_700_000_000_000_000_000);
        let read = clock().get();
        assert!((0..10_000_000).contains(&(read - 1_700_000_000_000_000_000)), "{read}");
        time::sleep(100);
        let later = clock().get() - read;
        assert!((90_000_000..200_000_000).contains(&later), "{later}");
    }

    fn a_step_moves_the_time_and_not_the_counter_under_it() {
        let local = clock().local();
        let time = clock().time_at(local);
        clock().adjust(-250_000_000);
        assert_eq!(clock().time_at(local), time - 250_000_000);
        // The counter went on as it was.
        let after = clock().local();
        assert!(after >= local, "{local} then {after}");
        clock().adjust(250_000_000);
        assert_eq!(clock().time_at(local), time);
    }

    fn its_rate_is_set_in_scaled_ppm_and_is_what_it_then_runs_at() {
        clock().adjust_rate(0).unwrap();
        let nominal = measured_ppm(500);
        // Against the system timer, which on x86 is the TSC as measured at boot: tens of ppm out, either way,
        // from one boot to the next. What a rate set does is measured from there.
        clock().adjust_rate(200 * SCALED_PPM_ONE).unwrap();
        assert_eq!(clock().rate(), 200 * SCALED_PPM_ONE);
        let fast = measured_ppm(500) - nominal;
        assert!((fast - 200.0).abs() < 20.0, "{fast}");
        clock().adjust_rate(-300 * SCALED_PPM_ONE).unwrap();
        let slow = measured_ppm(500) - nominal;
        assert!((slow + 300.0).abs() < 20.0, "{slow}");
        hermes::println!("nominal {nominal:+.1} ppm, +200 as {fast:+.1}, -300 as {slow:+.1}");
        clock().adjust_rate(0).unwrap();
    }

    fn the_older_ratio_does_the_same() {
        clock().rate_adjust(1.0 + 100e-6).unwrap();
        assert_eq!(clock().rate(), 100 * SCALED_PPM_ONE);
        clock().rate_adjust(1.0).unwrap();
        assert_eq!(clock().rate(), 0);
    }

    fn a_rate_past_its_range_is_refused_and_leaves_it_as_it_was() {
        clock().adjust_rate(50 * SCALED_PPM_ONE).unwrap();
        assert_eq!(clock().adjust_rate(1001 * SCALED_PPM_ONE), Err(PtpClockError::OutOfRange));
        assert_eq!(clock().adjust_rate(-1001 * SCALED_PPM_ONE), Err(PtpClockError::OutOfRange));
        assert_eq!(clock().rate(), 50 * SCALED_PPM_ONE);
        clock().adjust_rate(0).unwrap();
    }

    // QEMU's model moves SYSTIM when TIMINCA's written; the counter mustn't, or nothing measured across a
    // change of rate means anything.
    fn changing_the_rate_does_not_move_the_counter() {
        let mut worst = 0;
        for ppm in [400, -400, 10, -10, 0] {
            let before = clock().local();
            clock().adjust_rate(ppm * SCALED_PPM_ONE).unwrap();
            let after = clock().local();
            worst = worst.max((after - before).abs());
        }
        assert!(worst < 2_000_000, "the counter moved {worst} ns");
    }
}

hermes::ktest_main!("net_ptp_clock");
