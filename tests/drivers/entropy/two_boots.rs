//! Two boots of the same image on the same machine take different bytes from its entropy device: the first
//! keeps what it got in retained RAM and resets the machine, and the second compares. QEMU's log of resets,
//! which the runner counts, says the reset was real. A driver that gave a fixed pattern, or the clock, which
//! boots the same each time, would fail it.
#![no_std]
#![no_main]

use hermes::boot::{self, BootReason, retained_mem};
use hermes::{ResetKind, test};
use hermes_drivers::entropy;

const CASES: usize = 2;
const KEPT: usize = 16;

fn take() -> [u8; KEPT] {
    let device = hermes::device::get("entropy0").unwrap();
    assert!(device.is_ready());
    let mut bytes = [0; KEPT];
    entropy::of(device).unwrap().fill(&mut bytes).unwrap();
    bytes
}

fn entry() {
    match boot::reason() {
        BootReason::PowerOn => {
            test::begin("two_boots", CASES);
            test::case("the_first_boot_takes_some", || {
                let bytes = take();
                assert_ne!(bytes, [0; KEPT]);
                retained_mem::write(0, &bytes).unwrap();
            });
            boot::sys_reboot(ResetKind::Warm);
        }
        BootReason::SoftwareWarm => {
            test::resume();
            test::case("the_second_takes_others", || {
                let mut first = [0; KEPT];
                retained_mem::read(0, &mut first).unwrap();
                let second = take();
                assert_ne!(first, [0; KEPT], "nothing kept from the first boot");
                assert_ne!(first, second);
            });
            test::finish(CASES);
            hermes::exit(hermes::ExitCode::Success)
        }
        reason => panic!("unexpected boot: {reason:?}"),
    }
}

hermes::main!(entry);
