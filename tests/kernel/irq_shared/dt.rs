//! Two devicetree nodes wired to one interrupt pin.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::irq::{self, IrqClaim};
use hermes_dt::labels::{shared_a, shared_b};

static SEEN: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

fn on_interrupt(value: usize) -> IrqClaim {
    SEEN[value].fetch_add(1, SeqCst);
    IrqClaim::Handled
}

hermes::irq_connect_shared!(hermes_dt::labels::shared_a, on_interrupt, shared_a::VALUE as usize);
hermes::irq_connect_shared!(hermes_dt::labels::shared_b, on_interrupt, shared_b::VALUE as usize);

hermes::ktest! {
    fn both_nodes_really_name_the_soft_line() {
        assert_eq!(shared_a::IRQ, irq::SOFT_LINE);
        assert_eq!(shared_b::IRQ, irq::SOFT_LINE);
    }

    fn one_interrupt_reaches_the_drivers_of_both_nodes() {
        irq::raise_soft();
        while SEEN[1].load(SeqCst) == 0 || SEEN[2].load(SeqCst) == 0 {
            let _ = irq::unclaimed_count(irq::SOFT_LINE);
        }
        assert_eq!(SEEN[1].load(SeqCst), 1);
        assert_eq!(SEEN[2].load(SeqCst), 1);
    }
}

hermes::ktest_main!("irq_shared_dt");
