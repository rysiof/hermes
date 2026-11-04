//! A channel with no callback that misses a feed resets the machine, for real: QEMU's own log of CPU
//! resets is what the runner counts. On the second boot there's nothing to do but say so.
//! verifies: HRM-WDT-004
#![no_std]
#![no_main]

use hermes::boot::{self, BootReason};
use hermes::thread::sleep;
use hermes::time::{millis_to_ticks, now};
use hermes::{Arch, Cpu, ExitCode, task_wdt, test};

const TIMEOUT_MS: u32 = 100;

fn entry() {
    match boot::reason() {
        BootReason::PowerOn => first_boot(),
        BootReason::SoftwareCold => after_reset(),
        reason => panic!("unexpected boot: {:?}", reason),
    }
}

fn first_boot() {
    test::begin("task_wdt_reset", 3);
    let channel = task_wdt::add(TIMEOUT_MS, None).unwrap();
    test::case("a_channel_fed_in_time_doesnt_reset", || {
        let start = now();
        while now() - start < millis_to_ticks(u64::from(TIMEOUT_MS) * 5) {
            task_wdt::feed(channel).unwrap();
            sleep(5);
        }
    });
    test::case("a_deleted_channel_doesnt_reset", || {
        let other = task_wdt::add(TIMEOUT_MS / 2, None).unwrap();
        task_wdt::delete(other).unwrap();
        let start = now();
        while now() - start < millis_to_ticks(u64::from(TIMEOUT_MS)) {
            task_wdt::feed(channel).unwrap();
            sleep(5);
        }
    });
    // Nothing feeds it from here on. If it doesn't reset, the run fails here.
    let start = now();
    while now() - start < millis_to_ticks(10_000) {
        sleep(10);
    }
    panic!("a missed feed didn't reset the machine");
}

fn after_reset() {
    test::resume();
    test::case("a_missed_feed_resets_the_machine", || {
        assert_eq!(boot::warm_boots(), 0);
    });
    test::finish(3);
    Cpu::exit(ExitCode::Success)
}

hermes::main!(entry);
