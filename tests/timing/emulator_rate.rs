//! The kernel's clock goes at the rate of the emulator's own time, read from a register that isn't the board's.
//! Every other test measures time with the clock it's testing, so a timer whose rate in the devicetree is wrong,
//! or whose prescaler is, would pass them all. Renode's time is virtual, but it's what the board's peripherals
//! count by, so a kernel that keeps time with it keeps time with the board's crystal.
//!
//! The register is a Python peripheral in each Renode board's platform, at `hermes,emulator-clock` in this test's
//! overlay: Renode's elapsed time in microseconds, its low 32 bits. Nothing on the boards themselves is there.
#![no_std]
#![no_main]

use hermes::{println, time};

const MILLIS: u64 = 2_000;

fn emulator_micros() -> u32 {
    // SAFETY: the harness's clock, from the overlay; reading it does nothing else.
    unsafe { (hermes_dt::labels::emulator_clock::REG_ADDR as *const u32).read_volatile() }
}

hermes::ktest! {
    fn the_kernel_clock_keeps_the_emulators_time() {
        let (emulator_start, kernel_start) = (emulator_micros(), time::uptime_micros());
        hermes::thread::sleep(MILLIS);
        let (emulator_end, kernel_end) = (emulator_micros(), time::uptime_micros());
        let emulator = u64::from(emulator_end.wrapping_sub(emulator_start));
        let kernel = kernel_end - kernel_start;
        println!("{MILLIS} ms asleep: {kernel} us by the kernel's clock, {emulator} us by the emulator's");
        assert!(emulator > 0, "the emulator's clock doesn't move");
        // A tick and Renode's quantum either way, and a rate out by more than 1% is a bug.
        assert!(kernel.abs_diff(emulator) <= emulator / 100 + 2_000, "{kernel} us for {emulator}");
    }
}

hermes::ktest_main!("emulator_rate");
