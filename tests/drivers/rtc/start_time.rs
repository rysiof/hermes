//! That the driver reads what's really in the hardware, and not just what it wrote itself: QEMU starts
//! the clock at a time this test's command line says, and the image is told nothing else.
#![no_std]
#![no_main]

use hermes::rtc::{self, DateTime};

// In `BUILD.bazel`. A Tuesday, past midday, in BCD with no digit that's the same as another's.
const STARTED_AT: DateTime = DateTime::new(2031, 5, 6, 17, 28, 9);

hermes::ktest! {
    fn the_time_is_the_one_on_the_emulators_command_line() {
        let now = rtc::get("rtc0").unwrap().get_time().unwrap();
        let gone = now.to_unix().unwrap() - STARTED_AT.to_unix().unwrap();
        // However long the machine took to boot, with this one here being a bit of a stretch.
        assert!(gone < 60, "started at {:?}, and it's {:?}", STARTED_AT, now);
    }
}

hermes::ktest_main!("rtc_start_time");
