// Wherever the machine started this, the port has ended up at EL1 and all that needs is working.

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::irq;

fn current_el() -> u64 {
    let el: u64;
    // SAFETY: reads a read-only register.
    unsafe { core::arch::asm!("mrs {}, CurrentEL", out(reg) el) };
    el >> 2
}

static SOFT_COUNT: AtomicU32 = AtomicU32::new(0);

fn on_soft() {
    SOFT_COUNT.fetch_add(1, SeqCst);
}

/// A spare one, as the machine has nothing wired to it, marked pending by GICD_ISPENDR.
#[cfg(CONFIG_INTC_GICV3)]
fn pend_a_shared_line() -> Option<u32> {
    const LINE: u32 = 47;
    // SAFETY: only marks the line pending.
    unsafe {
        ((hermes_dt::labels::gic::REG_ADDR + 0x200 + (LINE as usize / 32) * 4) as *mut u32)
            .write_volatile(1 << (LINE % 32));
    }
    Some(LINE)
}

#[cfg(not(CONFIG_INTC_GICV3))]
fn pend_a_shared_line() -> Option<u32> {
    None
}

hermes::ktest! {
    fn started_where_the_machine_starts() {
        assert_eq!(hermes_arch::boot_el(), EXPECTED);
    }

    fn the_kernel_is_at_el1() {
        assert_eq!(current_el(), 1);
    }

    // A level still in the way would trap these, or never pass on an interrupt.
    fn interrupts_reach_el1() {
        irq::connect(irq::SOFT_LINE, 1, on_soft).unwrap();
        irq::raise_soft();
        let deadline = hermes::time::now() + hermes::time::millis_to_ticks(10_000);
        while SOFT_COUNT.load(SeqCst) == 0 {
            assert!(hermes::time::now() < deadline, "the interrupt never came");
        }
        irq::disconnect(irq::SOFT_LINE);
    }

    // Other lines than a CPU's own: leaving the secure world has to have given them up as well.
    fn lines_shared_by_the_cpus_reach_el1() {
        let Some(line) = pend_a_shared_line() else {
            return;
        };
        let before = SOFT_COUNT.load(SeqCst);
        irq::connect(line, 1, on_soft).unwrap();
        let deadline = hermes::time::now() + hermes::time::millis_to_ticks(10_000);
        while SOFT_COUNT.load(SeqCst) == before {
            assert!(hermes::time::now() < deadline, "the interrupt never came");
        }
        irq::disconnect(line);
    }

    fn the_timer_reaches_el1() {
        let before = hermes::time::now();
        hermes::thread::sleep(5);
        assert!(hermes::time::now() - before >= hermes::time::millis_to_ticks(5));
    }

}

hermes::ktest_main!("boot_el");
