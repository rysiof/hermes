//! Really resets the machine, several times, and checks what survives each.
//!
//! The image goes through its stages by what retained RAM says, so a retention bug shows up as the
//! wrong stage, or as going round for ever until the runner's timeout. QEMU's own log of CPU resets,
//! which the runner counts, is the witness that nothing here faked the resets. The very first boot
//! in a fresh QEMU process is a true cold start, with RAM as QEMU made it.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::boot::{self, BootKind, BootReason, retained_mem};
use hermes::test;
use hermes::{Arch, Cpu, ResetKind, println};

// Four resets: warm by request, one nobody asked for, cold by request, and one with RAM damaged.
const CASES: usize = 11;

const MESSAGE: &[u8] = b"kept across reset";
const STAGE_OFFSET: usize = 32;
const MESSAGE_OFFSET: usize = 40;

// On .data and .bss: a reset must really have reloaded and cleared these.
static DATA: AtomicU32 = AtomicU32::new(0x1234_5678);
static BSS: AtomicU32 = AtomicU32::new(0);

fn stage() -> u32 {
    let mut bytes = [0; 4];
    retained_mem::read(STAGE_OFFSET, &mut bytes).unwrap();
    u32::from_le_bytes(bytes)
}

fn set_stage(stage: u32) {
    retained_mem::write(STAGE_OFFSET, &stage.to_le_bytes()).unwrap();
}

fn assert_message_kept(expected: bool) {
    let mut bytes = [0; MESSAGE.len()];
    retained_mem::read(MESSAGE_OFFSET, &mut bytes).unwrap();
    if expected {
        assert_eq!(&bytes, MESSAGE);
    } else {
        assert_eq!(bytes, [0; MESSAGE.len()]);
    }
}

fn assert_memory_was_reset() {
    assert_eq!(DATA.load(SeqCst), 0x1234_5678, ".data wasn't reloaded");
    assert_eq!(BSS.load(SeqCst), 0, ".bss wasn't cleared");
    // For the next reset to undo.
    DATA.store(0xdead_beef, SeqCst);
    BSS.store(0xdead_beef, SeqCst);
}

fn entry() {
    println!("boot: {:?} {:?} {}", boot::kind(), boot::reason(), boot::warm_boots());
    match (boot::reason(), stage()) {
        (BootReason::PowerOn, 0) => first_boot(),
        (BootReason::SoftwareWarm, 1) => after_warm_request(),
        (BootReason::Unexplained, 2) => after_unexplained_reset(),
        (BootReason::SoftwareCold, 0) => after_cold_request(),
        (BootReason::Damaged, 0) => after_damage(),
        (reason, stage) => panic!("unexpected boot: {:?} at stage {}", reason, stage),
    }
}

/// Writes to the last of what the heap can hand out. If that were retained memory, the next boot
/// would find it damaged. The rest doesn't matter, and filling it would take a while.
fn fill_the_end_of_the_heap() {
    #[cfg(CONFIG_HEAP)]
    {
        // A Cortex-M0 only has 16 KiB of RAM altogether.
        const TAIL: usize = if hermes_config::SMALL_RAM { 512 } else { 8192 };
        let largest = hermes::mem::stats().largest_free;
        assert!(largest > TAIL);
        let memory = hermes::mem::alloc(largest, 8).unwrap();
        // SAFETY: just allocated, at least this long, and nothing else has it.
        unsafe {
            memory.as_ptr().add(largest - TAIL).write_bytes(0xa5, TAIL);
            hermes::mem::free(memory);
        }
    }
}

fn first_boot() {
    test::begin("reboot", CASES);
    test::case("a_cold_start_is_cold", || {
        assert_eq!(boot::kind(), BootKind::Cold);
        assert_eq!(boot::reason(), BootReason::PowerOn);
        assert_eq!(boot::warm_boots(), 0);
    });
    test::case("retained_memory_starts_empty", || {
        assert_message_kept(false);
        assert_memory_was_reset();
    });
    test::case("retained_memory_refuses_out_of_range", || {
        let room = retained_mem::capacity();
        assert!(room > MESSAGE_OFFSET + MESSAGE.len());
        assert!(retained_mem::write(room, b"x").is_err());
        assert!(retained_mem::read(room, &mut [0]).is_err());
    });
    test::case("the_heap_stays_out_of_retained_memory", fill_the_end_of_the_heap);
    retained_mem::write(MESSAGE_OFFSET, MESSAGE).unwrap();
    set_stage(1);
    boot::sys_reboot(ResetKind::Warm);
}

fn after_warm_request() {
    test::resume();
    test::case("a_warm_reboot_is_warm_and_says_why", || {
        assert_eq!(boot::kind(), BootKind::Warm);
        assert_eq!(boot::reason(), BootReason::SoftwareWarm);
        assert_eq!(boot::warm_boots(), 1);
    });
    test::case("retained_memory_survives_a_warm_reset", || assert_message_kept(true));
    test::case("the_rest_of_memory_doesnt", assert_memory_was_reset);
    set_stage(2);
    // Straight to the hardware, as a watchdog or reset button would be, with no word to the kernel.
    hermes::console::drain();
    Cpu::reset(ResetKind::Warm);
}

fn after_unexplained_reset() {
    test::resume();
    test::case("a_reset_nobody_asked_for_is_noticed", || {
        assert_eq!(boot::kind(), BootKind::Warm);
        assert_eq!(boot::reason(), BootReason::Unexplained);
        assert_eq!(boot::warm_boots(), 2, "the count goes on");
        assert_message_kept(true);
    });
    boot::sys_reboot(ResetKind::Cold);
}

fn after_cold_request() {
    test::resume();
    test::case("a_cold_reboot_forgets_everything", || {
        assert_eq!(boot::kind(), BootKind::Cold);
        assert_eq!(boot::reason(), BootReason::SoftwareCold);
        assert_eq!(boot::warm_boots(), 0);
        assert_message_kept(false);
        assert_eq!(stage(), 0);
    });
    test::case("the_block_works_again_after_a_cold_reboot", || {
        retained_mem::write(MESSAGE_OFFSET, MESSAGE).unwrap();
        assert_message_kept(true);
    });
    retained_mem::damage();
    hermes::console::drain();
    Cpu::reset(ResetKind::Warm);
}

fn after_damage() {
    test::resume();
    test::case("damaged_ram_is_not_believed", || {
        assert_eq!(boot::kind(), BootKind::Cold);
        assert_eq!(boot::reason(), BootReason::Damaged);
        assert_eq!(boot::warm_boots(), 0);
        assert_message_kept(false);
    });
    test::finish(CASES);
    hermes::console::drain();
    hermes::exit(hermes::ExitCode::Success)
}

hermes::main!(entry);
