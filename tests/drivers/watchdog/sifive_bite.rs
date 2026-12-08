//! SiFive's watchdog on QEMU's `sifive_e`, which has no other way to reset: fed, it keeps the machine going past
//! its timeout; stopped, too; let go, it resets it, not before its time. QEMU's log of resets, which the runner
//! counts, is the witness that the one reset is real and that no other came.
//! verifies: HRM-WDT-001
#![no_std]
#![no_main]

use hermes::boot::{self, BootKind, BootReason, retained_mem};
use hermes::test;
use hermes::time;
use hermes::watchdog::{self, Action, Watchdog, WatchdogError, Window};

const TIMEOUT_MS: u64 = 2000;
const FEED_EVERY_MS: u64 = 100;
const WINDOW: Window = Window::up_to(TIMEOUT_MS as u32);
const CASES: usize = 8;

const STAGE_OFFSET: usize = 16;
const PROGRESS_OFFSET: usize = 20;

fn device() -> &'static dyn Watchdog {
    watchdog::get("watchdog0").expect("the watchdog should be there, and started")
}

fn word(offset: usize) -> u32 {
    let mut bytes = [0; 4];
    retained_mem::read(offset, &mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}

fn set_word(offset: usize, value: u32) {
    retained_mem::write(offset, &value.to_le_bytes()).unwrap();
}

fn wait_ms(ms: u64) {
    let end = time::uptime_millis() + ms;
    while time::uptime_millis() < end {
        core::hint::spin_loop();
    }
}

fn entry() {
    match (boot::reason(), word(STAGE_OFFSET)) {
        (BootReason::PowerOn, 0) => first_boot(),
        (BootReason::Unexplained, 1) => after_the_bite(),
        (reason, stage) => panic!("unexpected boot: {:?} at stage {}", reason, stage),
    }
}

fn first_boot() {
    test::begin("sifive_wdt", CASES);
    test::case("it_is_registered_by_the_device_model", || {
        let device = hermes::device::get("watchdog0").unwrap();
        assert!(device.is_ready());
        assert!(!self::device().caused_reset());
    });
    test::case("it_has_to_be_used_in_order", || {
        let d = device();
        assert_eq!(d.setup(), Err(WatchdogError::NotInstalled));
        assert_eq!(d.feed(0), Err(WatchdogError::NotRunning));
        assert_eq!(
            d.install_timeout(Window::up_to(0), Action::Reset).err(),
            Some(WatchdogError::InvalidTimeout)
        );
        assert_eq!(
            d.install_timeout(WINDOW, Action::Callback(|_| {}, 0)).err(),
            Some(WatchdogError::NotSupported)
        );
    });
    let channel = device().install_timeout(WINDOW, Action::Reset).unwrap();
    test::case("a_second_timeout_is_refused", || {
        assert_eq!(
            device().install_timeout(WINDOW, Action::Reset).err(),
            Some(WatchdogError::Busy)
        );
        assert_eq!(device().feed(channel + 1), Err(WatchdogError::InvalidChannel));
    });
    device().setup().unwrap();
    test::case("feeding_it_keeps_the_machine_going", || {
        let end = time::uptime_millis() + TIMEOUT_MS * 2;
        while time::uptime_millis() < end {
            device().feed(channel).unwrap();
            wait_ms(FEED_EVERY_MS);
        }
    });
    test::case("disabling_it_keeps_the_machine_going", || {
        device().disable().unwrap();
        wait_ms(TIMEOUT_MS * 3 / 2);
        assert_eq!(device().feed(channel), Err(WatchdogError::NotRunning));
    });
    let channel = device().install_timeout(WINDOW, Action::Reset).unwrap();
    device().setup().unwrap();
    device().feed(channel).unwrap();
    set_word(STAGE_OFFSET, 1);
    let start = time::uptime_millis();
    // Going off as soon as it isn't fed gets found out by this not being written, well before the bite's due.
    wait_ms(TIMEOUT_MS / 3);
    set_word(PROGRESS_OFFSET, (time::uptime_millis() - start) as u32);
    while time::uptime_millis() - start < TIMEOUT_MS * 3 {
        core::hint::spin_loop();
    }
    panic!("not fed for {} ms, and it hasn't gone off", TIMEOUT_MS * 3);
}

fn after_the_bite() {
    test::resume();
    test::case("the_reset_was_nobody_asking", || {
        assert_eq!(boot::kind(), BootKind::Warm);
        assert_eq!(boot::warm_boots(), 1);
    });
    test::case("it_took_its_time", || {
        assert!(
            u64::from(word(PROGRESS_OFFSET)) >= TIMEOUT_MS / 3,
            "it went off too soon"
        );
    });
    test::case("it_doesnt_start_again_by_itself", || {
        assert_eq!(device().feed(0), Err(WatchdogError::NotRunning));
        wait_ms(TIMEOUT_MS * 3 / 2);
    });
    test::finish(CASES);
    hermes::exit(hermes::ExitCode::Success)
}

hermes::main!(entry);
