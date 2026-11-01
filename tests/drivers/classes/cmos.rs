//! The RAM in QEMU's CMOS clock on q35, across a real reset of the machine, as the runner counts in QEMU's log.
#![no_std]
#![no_main]

use hermes::bbram::{self, BbramError};
use hermes::boot::{self, BootReason};
use hermes::test;
use hermes::{Arch, Cpu, ResetKind};

const CASES: usize = 3;
const PATTERN: [u8; 8] = [0xde, 0xad, 0xbe, 0xef, 0x01, 0x23, 0x45, 0x67];

fn entry() {
    let ram = bbram::get("bbram0").expect("it should have started");
    match boot::reason() {
        BootReason::PowerOn => {
            test::begin("classes_cmos", CASES);
            test::case("it_keeps_what_it_is_told", || {
                ram.write(8, &PATTERN).unwrap();
                let mut back = [0; 8];
                ram.read(8, &mut back).unwrap();
                assert_eq!(back, PATTERN);
                // A byte beside it hasn't changed for it.
                let mut before = [0];
                ram.read(7, &mut before).unwrap();
                ram.write(7, &[before[0] ^ 0xff]).unwrap();
                ram.read(8, &mut back).unwrap();
                assert_eq!(back, PATTERN);
                assert!(!ram.check_invalid());
            });
            test::case("it_stops_at_its_own_end", || {
                assert_eq!(ram.size(), 0x40);
                assert_eq!(ram.write(0x3f, &[0, 0]), Err(BbramError::OutOfRange));
                assert_eq!(ram.read(0x40, &mut [0]), Err(BbramError::OutOfRange));
                ram.write(0x3f, &[0x5a]).unwrap();
            });
            boot::sys_reboot(ResetKind::Warm);
        }
        BootReason::SoftwareWarm => {
            test::resume();
            test::case("it_is_all_there_after_a_reset_of_the_machine", || {
                let mut back = [0; 8];
                ram.read(8, &mut back).unwrap();
                assert_eq!(back, PATTERN);
            });
            test::finish(CASES);
            hermes::console::drain();
            Cpu::exit(hermes::ExitCode::Success)
        }
        reason => panic!("unexpected boot: {:?}", reason),
    }
}

hermes::main!(entry);
