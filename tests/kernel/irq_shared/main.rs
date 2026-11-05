//! One interrupt line serving several sources.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::irq::{self, ConnectError, IrqClaim};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const PRIORITY: u8 = 1;
const SOURCES: usize = 3;

/// One device on the shared pin: asserted until its driver services it.
struct Source {
    asserted: AtomicBool,
    serviced: AtomicU32,
    polled: AtomicU32,
}

impl Source {
    const fn new() -> Self {
        Self {
            asserted: AtomicBool::new(false),
            serviced: AtomicU32::new(0),
            polled: AtomicU32::new(0),
        }
    }
}

static DEVICES: [Source; SOURCES + 1] = [const { Source::new() }; SOURCES + 1];

fn on_device(index: usize) -> IrqClaim {
    let device = &DEVICES[index];
    device.polled.fetch_add(1, SeqCst);
    if device.asserted.swap(false, SeqCst) {
        device.serviced.fetch_add(1, SeqCst);
        IrqClaim::Handled
    } else {
        IrqClaim::NotMine
    }
}

// Connected during boot, like a driver described by the devicetree.
const BOOT_DEVICE: usize = SOURCES;
hermes::irq_connect_shared!(line = irq::SOFT_LINE, priority = PRIORITY, on_device, BOOT_DEVICE);

/// Lets a raised interrupt arrive. Taking the kernel lock is a preemption point on the
/// simulator, so this works there too.
fn settle() {
    for _ in 0..10_000 {
        let _ = irq::unclaimed_count(irq::SOFT_LINE);
        core::hint::spin_loop();
    }
}

fn assert_line(sources: &[usize]) {
    for &index in sources {
        DEVICES[index].asserted.store(true, SeqCst);
    }
    irq::raise_soft();
    settle();
}

fn with_runtime_clients(f: impl FnOnce()) {
    let handles = [
        irq::connect_shared(irq::SOFT_LINE, PRIORITY, on_device, 0).unwrap(),
        irq::connect_shared(irq::SOFT_LINE, PRIORITY, on_device, 1).unwrap(),
        irq::connect_shared(irq::SOFT_LINE, PRIORITY, on_device, 2).unwrap(),
    ];
    f();
    for handle in handles {
        irq::disconnect_handle(handle);
    }
}

fn counts() -> [u32; SOURCES + 1] {
    core::array::from_fn(|i| DEVICES[i].serviced.load(SeqCst))
}

fn polls() -> [u32; SOURCES + 1] {
    core::array::from_fn(|i| DEVICES[i].polled.load(SeqCst))
}

hermes::ktest! {
    // verifies: HRM-IRQ-005
    fn a_boot_record_serves_its_source() {
        let before = counts();
        assert_line(&[BOOT_DEVICE]);
        assert_eq!(counts()[BOOT_DEVICE], before[BOOT_DEVICE] + 1);
    }

    // verifies: HRM-IRQ-005
    fn only_the_asserting_source_is_serviced_but_all_are_asked() {
        with_runtime_clients(|| {
            let before = counts();
            let polled = polls();
            assert_line(&[1]);
            let after = counts();
            assert_eq!(after[0], before[0]);
            assert_eq!(after[1], before[1] + 1);
            assert_eq!(after[2], before[2]);
            let now = polls();
            for index in 0..=SOURCES {
                assert_eq!(now[index], polled[index] + 1);
            }
        });
    }

    // verifies: HRM-IRQ-005
    fn sources_asserting_together_are_all_serviced_by_one_interrupt() {
        with_runtime_clients(|| {
            let before = counts();
            let polled = polls();
            assert_line(&[0, 2, BOOT_DEVICE]);
            let after = counts();
            assert_eq!(after[0], before[0] + 1);
            assert_eq!(after[1], before[1]);
            assert_eq!(after[2], before[2] + 1);
            assert_eq!(after[BOOT_DEVICE], before[BOOT_DEVICE] + 1);
            assert_eq!(polls()[0], polled[0] + 1, "one interrupt should have been enough");
        });
    }

    fn an_interrupt_nobody_claims_is_counted() {
        let unclaimed = irq::unclaimed_count(irq::SOFT_LINE);
        assert_line(&[]);
        assert_eq!(irq::unclaimed_count(irq::SOFT_LINE), unclaimed + 1);
    }

    // verifies: HRM-IRQ-005
    fn a_disconnected_source_is_not_asked_again_and_the_rest_keep_working() {
        let first = irq::connect_shared(irq::SOFT_LINE, PRIORITY, on_device, 0).unwrap();
        let second = irq::connect_shared(irq::SOFT_LINE, PRIORITY, on_device, 1).unwrap();
        irq::disconnect_handle(first);
        let before = counts();
        let polled = polls();
        assert_line(&[1]);
        assert_eq!(polls()[0], polled[0]);
        assert_eq!(counts()[1], before[1] + 1);
        irq::disconnect_handle(second);
        // The boot client still holds the line, so it must not have been masked.
        let before = counts();
        assert_line(&[BOOT_DEVICE]);
        assert_eq!(counts()[BOOT_DEVICE], before[BOOT_DEVICE] + 1);
    }

    // verifies: HRM-IRQ-005
    fn a_shared_line_refuses_exclusive_clients_and_other_priorities() {
        fn exclusive() {}
        assert_eq!(irq::connect(irq::SOFT_LINE, PRIORITY, exclusive), Err(ConnectError::AlreadyConnected));
        assert_eq!(
            irq::connect_shared(irq::SOFT_LINE, PRIORITY + 1, on_device, 0),
            Err(ConnectError::PriorityMismatch)
        );
    }

    fn handler_slots_run_out_cleanly() {
        let mut held = [None; hermes_config::IRQ_MAX_HANDLERS as usize];
        let mut count = 0;
        let error = loop {
            match irq::connect_shared(irq::SOFT_LINE, PRIORITY, on_device, BOOT_DEVICE) {
                Ok(handle) => {
                    held[count] = Some(handle);
                    count += 1;
                }
                Err(error) => break error,
            }
        };
        assert_eq!(error, ConnectError::NoSlots);
        for handle in held.iter().flatten() {
            irq::disconnect_handle(*handle);
        }
        // All of them run on one interrupt, and none is left behind afterwards.
        let polled = polls();
        assert_line(&[]);
        assert_eq!(polls()[BOOT_DEVICE], polled[BOOT_DEVICE] + 1);
    }

    fn any_handler_in_finds_connected_code_only() {
        let code = on_device as *const () as usize;
        assert!(irq::any_handler_in(code, code + 1));
        assert!(!irq::any_handler_in(code + 1, code + 2));
    }
}

hermes::ktest_main!("irq_shared");
