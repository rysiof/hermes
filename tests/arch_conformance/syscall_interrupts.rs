//! A system call runs with interrupts enabled, as any other kernel code does, or a long one would
//! hold everything up. So an interrupt raised during one has to arrive during it.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::domain::MemDomain;
use hermes::irq;
use hermes::thread::ThreadEnd;
use hermes::user;

static HANDLED: AtomicU32 = AtomicU32::new(0);
static ARRIVED_DURING_THE_CALL: AtomicBool = AtomicBool::new(false);
static CALLS_SEEN: AtomicU32 = AtomicU32::new(0);

fn on_soft() {
    HANDLED.fetch_add(1, SeqCst);
}

/// In the system call. How long an interrupt takes to arrive is a matter of instructions, not time,
/// so this can be sure of it however the host is doing.
fn during_a_call() {
    let before = HANDLED.load(SeqCst);
    irq::raise_soft();
    for _ in 0..1_000_000 {
        if HANDLED.load(SeqCst) != before {
            ARRIVED_DURING_THE_CALL.store(true, SeqCst);
            break;
        }
        core::hint::spin_loop();
    }
    CALLS_SEEN.fetch_add(1, SeqCst);
}

fn makes_a_call() {
    let _ = user::uptime_ticks();
}

static DOMAIN: MemDomain = MemDomain::new();
hermes::user_thread!(CALLER, stack = 8192, domain = &DOMAIN, priority = 5, makes_a_call);

hermes::ktest! {
    fn an_interrupt_arrives_during_a_system_call() {
        irq::connect(irq::SOFT_LINE, 1, on_soft).unwrap();
        irq::set_syscall_test_hook(Some(during_a_call));
        CALLER.start();
        CALLER.join();
        irq::set_syscall_test_hook(None);
        irq::disconnect(irq::SOFT_LINE);
        assert!(matches!(CALLER.end(), Some(ThreadEnd::Exited(_))));
        assert!(CALLS_SEEN.load(SeqCst) > 0, "the hook never ran");
        assert!(ARRIVED_DURING_THE_CALL.load(SeqCst));
    }
}

hermes::ktest_main!("syscall_interrupts");
