//! Reset and off are different requests with different results, which a run that ends either way
//! can't tell: here off is what's expected on the second boot, and only that can end the test.
#![no_std]
#![no_main]

use hermes::boot::retained_mem;
use hermes::{Arch, Cpu, ResetKind, test};

const STAGE_OFFSET: usize = 32;

fn stage() -> u32 {
    let mut bytes = [0; 4];
    retained_mem::read(STAGE_OFFSET, &mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}

fn entry() {
    match stage() {
        0 => {
            test::begin("reset_then_off", 2);
            test::case("first_boot_resets", || {});
            retained_mem::write(STAGE_OFFSET, &1u32.to_le_bytes()).unwrap();
            Cpu::reset(ResetKind::Warm);
        }
        1 => {
            test::case("second_boot_turns_off", || {});
            retained_mem::write(STAGE_OFFSET, &2u32.to_le_bytes()).unwrap();
            test::finish(2);
            Cpu::power_off();
        }
        stage => panic!("off was asked for, and it booted again, at stage {stage}"),
    }
}

hermes::main!(entry);
