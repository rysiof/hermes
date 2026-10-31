//! What writing a file comes to with no clock: the same as it ever was, 1980 and midnight. Run on a
//! board with no RTC, on one that has it turned off, and on the simulator, which has a clock
//! that hasn't been set, and on which setting it then does make a difference.
#![no_std]
#![no_main]

use hermes::fs;
use hermes::rtc::DateTime;
use hermes::storage;

const THE_BEGINNING: DateTime = DateTime::new(1980, 1, 1, 0, 0, 0);

fn with_files(body: impl FnOnce()) {
    let mut disk = storage::ram_disk(1024 * 1024);
    fs::format(&mut disk).unwrap();
    fs::mount("ram", disk).unwrap();
    body();
    fs::unmount("ram").unwrap();
}

hermes::ktest! {
    fn files_say_1980() {
        with_files(|| {
            fs::write("/ram/A.TXT", b"x").unwrap();
            let meta = fs::metadata("/ram/A.TXT").unwrap();
            assert_eq!(meta.modified, Some(THE_BEGINNING));
            assert_eq!(meta.created, Some(THE_BEGINNING));
        });
    }
}

#[cfg(CONFIG_RTC_SIM)]
hermes::ktest! {
    fn setting_the_clock_is_what_changes_that() {
        let clock = hermes::rtc::get("rtc0").unwrap();
        with_files(|| {
            // The tests of what comes before don't depend on this: each runs with its own disk,
            // and the clock goes back when this is done.
            let unset = clock.get_time().unwrap();
            let when = DateTime::new(2031, 5, 6, 7, 8, 10);
            clock.set_time(&when).unwrap();
            fs::write("/ram/B.TXT", b"x").unwrap();
            let modified = fs::metadata("/ram/B.TXT").unwrap().modified.unwrap();
            assert_eq!((modified.year, modified.month, modified.day), (2031, 5, 6));
            clock.set_time(&unset).unwrap();
        });
    }
}

hermes::ktest_main!("rtc_no_clock");
