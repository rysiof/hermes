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
        assert_eq!(SOFT_COUNT.load(SeqCst), 1);
        irq::disconnect(irq::SOFT_LINE);
    }

    fn the_timer_reaches_el1() {
        let before = hermes::time::now();
        hermes::thread::sleep(5);
        assert!(hermes::time::now() - before >= hermes::time::millis_to_ticks(5));
    }

    // What the levels above leave to it are only readable from them.
    fn the_timer_counts() {
        let before = hermes::time::now();
        let mut now = before;
        for _ in 0..50_000_000 {
            now = hermes::time::now();
            if now > before {
                break;
            }
        }
        assert!(now > before);
    }
}

hermes::ktest_main!("boot_el");
