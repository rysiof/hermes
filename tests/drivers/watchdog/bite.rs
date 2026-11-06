//! Lets a watchdog really reset the machine, and checks it had to. QEMU's log of CPU resets, which
//! the runner counts, is the witness that nothing here faked it: the runner would fail this test if
//! there were one reset too few or too many.
//!
//! It goes off twice. The first is timed, by running code that sees how long it took. On the QEMU
//! boards the second follows masking interrupts and spinning, which is what a hung machine does, and
//! what a watchdog is for. Nothing in software can get out of that. On the simulator, time moves only
//! with kernel activity, so there it sleeps instead.
//! verifies: HRM-WDT-001
#![no_std]
#![no_main]

use hermes::boot::{self, BootKind, BootReason, retained_mem};
use hermes::hwinfo::{self, ResetCause};
use hermes::test;
use hermes::watchdog::{self, Action, Watchdog, WatchdogError, Window};
use hermes::{Arch, Cpu, ResetKind, time};

/// The PCI one, where a test has asked for it. Otherwise whatever's built into the board.
#[cfg(CONFIG_WATCHDOG_I6300ESB)]
const LABEL: &str = "esb";
#[cfg(not(CONFIG_WATCHDOG_I6300ESB))]
const LABEL: &str = "watchdog0";

// Long enough to outlast a machine that's stalled for a moment, as feeding it is all done here by
// a process that the host can hold up. A TCO timer can't do less than 2.4 s.
const TIMEOUT_MS: u64 = 3000;
const FEED_EVERY_MS: u64 = 100;
const WINDOW: Window = Window::up_to(TIMEOUT_MS as u32);
const CASES: usize = 11;

const STAGE_OFFSET: usize = 16;
const PROGRESS_OFFSET: usize = 20;

fn device() -> &'static dyn Watchdog {
    watchdog::get(LABEL).expect("the watchdog should be there, and started")
}

fn stage() -> u32 {
    let mut bytes = [0; 4];
    retained_mem::read(STAGE_OFFSET, &mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}

fn set_stage(stage: u32) {
    retained_mem::write(STAGE_OFFSET, &stage.to_le_bytes()).unwrap();
}

fn progress() -> u32 {
    let mut bytes = [0; 4];
    retained_mem::read(PROGRESS_OFFSET, &mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}

fn set_progress(ms: u64) {
    retained_mem::write(PROGRESS_OFFSET, &(ms as u32).to_le_bytes()).unwrap();
}

fn wait_ms(ms: u64) {
    let end = time::uptime_millis() + ms;
    while time::uptime_millis() < end {
        core::hint::spin_loop();
    }
}

fn entry() {
    match (boot::reason(), stage()) {
        (BootReason::PowerOn, 0) => first_boot(),
        (BootReason::Unexplained, 1) => after_the_timed_bite(),
        (BootReason::Unexplained, 2) => after_the_hung_machine_bite(),
        (BootReason::SoftwareWarm, 3) => after_asking_for_a_reset(),
        (reason, stage) => panic!("unexpected boot: {:?} at stage {}", reason, stage),
    }
}

fn first_boot() {
    test::begin("watchdog_bite", CASES);
    test::case("it_is_registered_by_the_device_model", || {
        let device = hermes::device::get(LABEL).unwrap();
        assert!(device.is_ready());
        assert!(device.api::<&'static dyn Watchdog>().is_some());
        assert!(!self::device().caused_reset());
    });
    test::case("it_has_to_be_used_in_order", || {
        let d = device();
        assert_eq!(d.setup(), Err(WatchdogError::NotInstalled));
        assert_eq!(d.feed(0), Err(WatchdogError::NotRunning));
        assert_eq!(d.disable(), Err(WatchdogError::NotRunning));
        assert_eq!(
            d.install_timeout(Window::up_to(0), Action::Reset).err(),
            Some(WatchdogError::InvalidTimeout)
        );
        // What it can do is in `callback.rs`. These two have no way to call anyone.
        if cfg!(any(CONFIG_WATCHDOG_I6300ESB, CONFIG_WATCHDOG_TCO)) {
            assert_eq!(
                d.install_timeout(WINDOW, Action::Callback(|_| {}, 0)).err(),
                Some(WatchdogError::NotSupported)
            );
        }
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
        let end = time::uptime_millis() + TIMEOUT_MS * 3 / 2;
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
    start_it();
    set_stage(1);
    let start = time::uptime_millis();
    // Going off as soon as it isn't fed gets found out by this not being written. It's only written
    // well before the bite is due: a reset in the middle of a write would leave retained RAM damaged.
    wait_ms(TIMEOUT_MS / 3);
    set_progress(time::uptime_millis() - start);
    // The kernel's clock can run slow on a busy machine, but it can't run fast, so if it gets this far
    // the watchdog really is late.
    while time::uptime_millis() - start < TIMEOUT_MS * 3 / 2 {
        core::hint::spin_loop();
    }
    panic!("not fed for {} ms, and it hasn't gone off", TIMEOUT_MS * 3 / 2);
}

fn start_it() {
    let channel = device().install_timeout(WINDOW, Action::Reset).unwrap();
    device().setup().unwrap();
    device().feed(channel).unwrap();
}

#[cfg(not(CONFIG_ARCH_POSIX))]
fn hang() -> ! {
    let _ = Cpu::irq_lock();
    loop {
        core::hint::spin_loop();
    }
}

/// Nothing runs but the clock, which jumps to the next event, and the only one left is the bite.
#[cfg(CONFIG_ARCH_POSIX)]
fn hang() -> ! {
    let end = time::uptime_millis() + TIMEOUT_MS * 100;
    while time::uptime_millis() < end {
        sleep_ms(TIMEOUT_MS * 10);
    }
    panic!("the watchdog never went off");
}

#[cfg(all(CONFIG_ARCH_POSIX, CONFIG_MULTITHREADING))]
fn sleep_ms(ms: u64) {
    hermes::thread::sleep(ms);
}

#[cfg(all(CONFIG_ARCH_POSIX, not(CONFIG_MULTITHREADING)))]
fn sleep_ms(ms: u64) {
    time::sleep_until(time::now() + time::millis_to_ticks(ms));
}

fn assert_the_watchdog_is_blamed() {
    // The CMSDK's status doesn't survive its own reset, so there it's only "nobody asked".
    if cfg!(CONFIG_WATCHDOG_CMSDK) {
        assert!(!device().caused_reset());
        assert_eq!(hwinfo::reset_cause(), ResetCause::Unknown);
    } else {
        assert!(device().caused_reset());
        assert_eq!(hwinfo::reset_cause(), ResetCause::Watchdog);
    }
}

fn after_the_timed_bite() {
    test::resume();
    test::case("the_reset_was_nobody_asking", || {
        assert_eq!(boot::kind(), BootKind::Warm);
        assert_eq!(boot::reason(), BootReason::Unexplained);
        assert_eq!(boot::warm_boots(), 1);
    });
    test::case("it_took_its_time", || {
        assert!(u64::from(progress()) >= TIMEOUT_MS / 3, "it went off too soon");
    });
    test::case("the_hardware_knows_it_was_the_watchdog", assert_the_watchdog_is_blamed);
    test::case("it_doesnt_start_again_by_itself", || {
        assert_eq!(device().feed(0), Err(WatchdogError::NotRunning));
        wait_ms(TIMEOUT_MS * 3 / 2);
    });
    start_it();
    set_stage(2);
    hang();
}

fn after_the_hung_machine_bite() {
    test::resume();
    test::case("a_hung_machine_comes_back", || {
        assert_eq!(boot::warm_boots(), 2);
        assert_the_watchdog_is_blamed();
    });
    set_stage(3);
    boot::sys_reboot(ResetKind::Warm);
}

fn after_asking_for_a_reset() {
    test::resume();
    test::case("it_doesnt_get_blamed_for_the_next_reset_too", || {
        assert!(!device().caused_reset());
        assert_eq!(hwinfo::reset_cause(), ResetCause::Software);
    });
    test::finish(CASES);
    hermes::exit(hermes::ExitCode::Success)
}

hermes::main!(entry);
