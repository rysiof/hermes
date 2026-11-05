//! Each reason for a reset that can be had without a watchdog, by really resetting, as told apart
//! by the runner counting QEMU's own log. `tests/drivers/watchdog/bite.rs` is the one with a watchdog.
#![no_std]
#![no_main]

use hermes::boot::{self, BootReason};
use hermes::hwinfo::{self, ResetCause};
use hermes::test;
use hermes::{Arch, Cpu, ResetKind};

const CASES: usize = 3;

fn entry() {
    match boot::reason() {
        BootReason::PowerOn => {
            test::begin("hwinfo_reset_cause", CASES);
            test::case("the_power_coming_on", || {
                assert_eq!(hwinfo::reset_cause(), ResetCause::PowerOn);
            });
            boot::sys_reboot(ResetKind::Warm);
        }
        BootReason::SoftwareWarm => {
            test::resume();
            test::case("asking_for_it", || {
                assert_eq!(hwinfo::reset_cause(), ResetCause::Software);
            });
            // Straight to the hardware, with no word to the kernel.
            Cpu::reset(ResetKind::Warm);
        }
        BootReason::Unexplained => {
            test::resume();
            test::case("nobody_asking", || {
                assert_eq!(hwinfo::reset_cause(), ResetCause::Unknown);
            });
            test::finish(CASES);
            hermes::exit(hermes::ExitCode::Success)
        }
        reason => panic!("unexpected boot: {:?}", reason),
    }
}

hermes::main!(entry);
