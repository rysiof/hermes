// The image of retention.rs and external.rs, which say whether EXTERNAL_ONLY.

use hermes::boot::{self, BootReason, retained_mem};
use hermes::hwinfo::{self, ResetCause};
use hermes::retention::{self, RetentionError, boot_mode};
use hermes::{ResetKind, test};

const CASES: usize = 8;
const STATE: &[u8] = b"what one boot leaves the next";

fn state() -> retention::Retention {
    retention::get("state").expect("the devicetree has it")
}

fn first_boot() {
    test::begin("retention", CASES);
    test::case("nothing_is_valid_after_power_on", || {
        assert_eq!(state().is_valid(), Ok(false));
        assert_eq!(boot_mode::check(boot_mode::BOOTLOADER), Ok(false));
        assert_eq!(boot_mode::check(boot_mode::NORMAL), Ok(false), "zeroes aren't a valid normal mode");
        let bare = retention::get("bare").unwrap();
        assert_eq!(bare.is_valid(), Err(RetentionError::NotSupported));
    });
    test::case("areas_keep_to_their_size", || {
        let state = state();
        assert_eq!(state.size(), 0x30 - 4 - 4);
        assert_eq!(state.write(state.size(), b"x"), Err(RetentionError::OutOfRange));
        assert!(retention::get("nowhere").is_none());
    });
    state().write(0, STATE).unwrap();
    boot_mode::set(boot_mode::BOOTLOADER).unwrap();
    if EXTERNAL_ONLY {
        reset_from_outside();
    }
    boot::sys_reboot(ResetKind::Warm);
}

fn after_asking() {
    test::resume();
    test::case("an_area_survives_a_warm_reset", || {
        let state = state();
        assert_eq!(state.is_valid(), Ok(true));
        let mut back = [0; STATE.len()];
        state.read(0, &mut back).unwrap();
        assert_eq!(&back, STATE);
    });
    test::case("so_does_the_boot_mode", || {
        assert_eq!(boot_mode::check(boot_mode::BOOTLOADER), Ok(true));
        assert_eq!(boot_mode::check(boot_mode::NORMAL), Ok(false));
        boot_mode::clear().unwrap();
        assert_eq!(boot_mode::check(boot_mode::BOOTLOADER), Ok(false));
        boot_mode::set(boot_mode::NORMAL).unwrap();
    });
    test::case("damage_is_noticed", || {
        let state = state();
        // A bit of its data, flipped behind its back. Retained RAM's own checksum is kept, so it's only
        // the area's that can tell.
        let mut byte = [0];
        retained_mem::read(0x10 + 4 + 3, &mut byte).unwrap();
        retained_mem::write(0x10 + 4 + 3, &[byte[0] ^ 0x20]).unwrap();
        assert_eq!(state.is_valid(), Ok(false));
        state.write(0, STATE).unwrap();
        assert_eq!(state.is_valid(), Ok(true));
    });
    reset_from_outside();
}

/// Has QEMU reset the machine, as its monitor's `system_reset` does: with no warning, and nothing
/// asked of the kernel.
fn reset_from_outside() -> ! {
    hermes::console::drain();
    test::bench("monitor", format_args!("system_reset"));
    panic!("still running after a reset");
}

fn after_the_outside() {
    test::resume();
    if EXTERNAL_ONLY {
        // The cases that a reset by the image would have had.
        test::case("an_area_survives_a_warm_reset", || {
            let mut back = [0; STATE.len()];
            state().read(0, &mut back).unwrap();
            assert_eq!(&back, STATE);
        });
        test::case("so_does_the_boot_mode", || {
            assert_eq!(boot_mode::check(boot_mode::BOOTLOADER), Ok(true));
            boot_mode::set(boot_mode::NORMAL).unwrap();
        });
        test::case("damage_is_noticed", || {});
    }
    test::case("a_reset_from_outside_is_nobodys_request", || {
        assert_eq!(boot::reason(), BootReason::Unexplained);
        assert_eq!(hwinfo::reset_cause(), ResetCause::Unknown);
    });
    test::case("areas_survive_it_too", || {
        assert_eq!(state().is_valid(), Ok(true));
        assert_eq!(boot_mode::check(boot_mode::NORMAL), Ok(true));
        assert_eq!(boot_mode::check(boot_mode::BOOTLOADER), Ok(false));
    });
    test::case("clearing_an_area_makes_it_invalid", || {
        state().clear();
        assert_eq!(state().is_valid(), Ok(false));
    });
    test::finish(CASES);
    hermes::exit(hermes::ExitCode::Success)
}

fn entry() {
    match boot::reason() {
        BootReason::PowerOn => first_boot(),
        BootReason::SoftwareWarm => after_asking(),
        BootReason::Unexplained => after_the_outside(),
        reason => panic!("unexpected boot: {:?}", reason),
    }
}

hermes::main!(entry);
