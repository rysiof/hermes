//! The task watchdog on a real watchdog device: fed for as long as interrupts run, and resetting the
//! machine once they stop, which nothing in software could do. QEMU's own log has to show the reset.
#![no_std]
#![no_main]

use hermes::boot::{self, BootReason};
use hermes::thread::sleep;
use hermes::{Arch, Cpu, ExitCode, task_wdt, test, watchdog};

/// Twice what the hardware is given, so an unfed watchdog couldn't get through this.
const HEALTHY_MS: u64 = 2 * (hermes_config::TASK_WDT_MIN_TIMEOUT + hermes_config::TASK_WDT_HW_FALLBACK_DELAY) as u64;

fn entry() {
    match boot::reason() {
        BootReason::PowerOn => first_boot(),
        BootReason::Unexplained => after_reset(),
        reason => panic!("unexpected boot: {:?}", reason),
    }
}

fn first_boot() {
    test::begin("task_wdt_device", 2);
    test::case("the_device_starts_and_interrupts_keep_it_fed", || {
        task_wdt::init_with_device(watchdog::get("watchdog0").unwrap()).unwrap();
        sleep(HEALTHY_MS);
    });
    // Masked for good, so that the kernel's timer stops. Only the hardware can end this.
    let _ = Cpu::irq_lock();
    loop {
        core::hint::spin_loop();
    }
}

fn after_reset() {
    test::resume();
    test::case("the_device_resets_the_machine_once_interrupts_stop", || {});
    test::finish(2);
    hermes::exit(ExitCode::Success)
}

hermes::main!(entry);
