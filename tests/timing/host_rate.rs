//! The kernel's clock goes at the rate of QEMU's, read by semihosting's SYS_ELAPSED, which is the host's own
//! monotonic clock in nanoseconds. Every other test measures time with the clock it's testing, so a SysTick whose
//! rate in the devicetree is wrong, or a PLL that wasn't moved onto, would pass them all. Without `-icount`, QEMU's
//! virtual clock, which its SysTick counts by at the rate its model of the board's clock tree gives, is the host's
//! while the machine runs: so a kernel that keeps the host's time keeps the board's, as far as QEMU goes. See
//! docs/DESIGN.md §7.62. It's tests/timing/emulator_rate.rs for QEMU's real boards.
//!
//! Each reading of the kernel's clock is bracketed by two of the host's, as the host can stall between any two
//! reads, and a pair whose bracket is wide is read again.
#![no_std]
#![no_main]

use hermes::semihost::{Instr, exec};
use hermes::{println, time};

const MILLIS: u64 = 2_000;
/// How far apart the host's two readings around one of the kernel's may be, in microseconds.
const BRACKET_MICROS: u64 = 2_000;

/// The host's clock, in microseconds since QEMU started.
fn host_micros() -> u64 {
    let mut words = [0usize; 2];
    // SAFETY: SYS_ELAPSED writes its 64-bit count into the two words its block is.
    let status = unsafe { exec(Instr::Elapsed, words.as_mut_ptr()) };
    assert_eq!(status, 0, "SYS_ELAPSED failed");
    // SAFETY: SYS_TICKFREQ reads nothing.
    let frequency = unsafe { exec(Instr::TickFreq, core::ptr::null_mut()) };
    assert!(frequency > 0, "SYS_TICKFREQ answered {frequency}");
    let ticks = (words[0] as u32 as u64) | ((words[1] as u32 as u64) << 32);
    (u128::from(ticks) * 1_000_000 / frequency as u128) as u64
}

/// The kernel's uptime and the host's at the same moment, give or take half the bracket.
fn both() -> (u64, u64) {
    for _ in 0..20 {
        let before = host_micros();
        let kernel = time::uptime_micros();
        let after = host_micros();
        if after - before <= BRACKET_MICROS {
            return (kernel, before + (after - before) / 2);
        }
    }
    panic!("the host never let three reads be within {BRACKET_MICROS} us");
}

hermes::ktest! {
    fn the_kernel_clock_keeps_the_hosts_time() {
        let (kernel_start, host_start) = both();
        hermes::thread::sleep(MILLIS);
        let (kernel_end, host_end) = both();
        let host = host_end - host_start;
        let kernel = kernel_end - kernel_start;
        println!("{MILLIS} ms asleep: {kernel} us by the kernel's clock, {host} us by the host's");
        assert!(host > 0, "the host's clock doesn't move");
        // Both brackets either way, and a rate out by more than 1% is a bug.
        assert!(kernel.abs_diff(host) <= host / 100 + 2 * BRACKET_MICROS, "{kernel} us for {host}");
    }
}

hermes::ktest_main!("host_rate");
