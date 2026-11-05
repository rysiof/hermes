//! A shared line that nobody claims gets masked, rather than hogging the CPU.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::irq::{self, IrqClaim};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const LIMIT: u32 = hermes_config::IRQ_STORM_LIMIT;

static CALLS: AtomicU32 = AtomicU32::new(0);

fn never_mine(_: usize) -> IrqClaim {
    CALLS.fetch_add(1, SeqCst);
    IrqClaim::NotMine
}

fn claims_everything(_: usize) -> IrqClaim {
    CALLS.fetch_add(1, SeqCst);
    IrqClaim::Handled
}

fn raise_and_settle() {
    irq::raise_soft();
    for _ in 0..10_000 {
        let _ = irq::unclaimed_count(irq::SOFT_LINE);
        core::hint::spin_loop();
    }
}

hermes::ktest! {
    // verifies: HRM-IRQ-006
    fn a_claim_resets_the_count() {
        CALLS.store(0, SeqCst);
        let handle = irq::connect_shared(irq::SOFT_LINE, 1, never_mine, 0).unwrap();
        for _ in 0..LIMIT - 1 {
            raise_and_settle();
        }
        irq::disconnect_handle(handle);
        let handle = irq::connect_shared(irq::SOFT_LINE, 1, claims_everything, 0).unwrap();
        raise_and_settle();
        irq::disconnect_handle(handle);
        let handle = irq::connect_shared(irq::SOFT_LINE, 1, never_mine, 0).unwrap();
        for _ in 0..LIMIT - 1 {
            raise_and_settle();
        }
        assert_eq!(CALLS.load(SeqCst), 2 * LIMIT - 1, "masked too early");
        irq::disconnect_handle(handle);
    }

    // verifies: HRM-IRQ-006
    fn an_unclaimed_line_is_masked_at_the_limit_and_recovers_on_reconnect() {
        CALLS.store(0, SeqCst);
        let handle = irq::connect_shared(irq::SOFT_LINE, 1, never_mine, 0).unwrap();
        for _ in 0..LIMIT * 3 {
            raise_and_settle();
        }
        assert_eq!(CALLS.load(SeqCst), LIMIT, "should stop at the limit");
        irq::disconnect_handle(handle);

        let handle = irq::connect_shared(irq::SOFT_LINE, 1, claims_everything, 0).unwrap();
        // Anything still pending from before arrives as soon as the line is unmasked.
        for _ in 0..2 {
            raise_and_settle();
        }
        assert!(CALLS.load(SeqCst) > LIMIT, "should work again after reconnecting");
        irq::disconnect_handle(handle);
    }
}

hermes::ktest_main!("irq_storm");
