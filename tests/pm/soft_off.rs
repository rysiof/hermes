//! Really turns the machine off. The end of the test is reported only from the notifier that runs on
//! the way there, and from the device being suspended, and the runner checks the machine's exit: on
//! the x86 board a failure to reach ACPI would look like `isa-debug-exit`, with a different status.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, Ordering::SeqCst};
use hermes::device::Device;
use hermes::pm::system::{self, Change, Phase};
use hermes::pm::{PmAction, SystemState};
use hermes::test;

static SUSPENDED: AtomicBool = AtomicBool::new(false);

fn action(_device: &'static Device, action: PmAction) -> Result<(), i32> {
    assert_eq!(action, PmAction::Suspend);
    assert_eq!(system::state(), SystemState::SoftOff);
    SUSPENDED.store(true, SeqCst);
    // Notifiers came first, so this is the last that can report.
    test::case("devices_are_suspended_on_the_way", || {});
    test::finish(3);
    Ok(())
}

hermes::device_define!(DEVICE, node = hermes_dt::labels::solo, level = PostKernel, pm = action);

fn notifier(change: Change) {
    assert_eq!(change.state, SystemState::SoftOff);
    assert_eq!(change.phase, Phase::Entering);
    test::case("notifiers_are_told", || {});
}

fn entry() {
    test::begin("soft_off", 3);
    test::case("the_machine_is_running", || {
        assert!(DEVICE.is_ready());
        assert!(!SUSPENDED.load(SeqCst));
    });
    system::on_change(notifier).unwrap();
    system::soft_off().unwrap();
}

hermes::main!(entry);
