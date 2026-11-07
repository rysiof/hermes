//! Zero-latency interrupts, `ZERO_LATENCY_IRQS`: a line above irq_lock runs while the kernel holds the
//! lock, where an ordinary line waits for it to be let go. Each line is pended by software, through the
//! NVIC's STIR, with nothing attached to it.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::{Arch, Cpu, irq};

/// The Software Trigger Interrupt Register: writing a line's number makes it pending.
const STIR: *mut u32 = 0xe000_ef00 as *mut u32;
/// The NVIC's priority registers, a byte a line.
const IPR: *const u8 = 0xe000_e400 as *const u8;
/// System handler priorities: the SVC's in the top byte of SHPR2, the SysTick's in SHPR3's.
const SHPR2: *const u32 = 0xe000_ed1c as *const u32;
const SHPR3: *const u32 = 0xe000_ed20 as *const u32;

/// Lines that no device on any of these boards has.
const ZERO_LATENCY_LINE: u32 = 29;
const ORDINARY_LINE: u32 = 30;

static ZERO_LATENCY_RAN: AtomicU32 = AtomicU32::new(0);
static ORDINARY_RAN: AtomicU32 = AtomicU32::new(0);
/// What the ordinary handler saw of the zero-latency one, while it held the lock.
static SEEN_INSIDE: AtomicU32 = AtomicU32::new(u32::MAX);

fn pend(line: u32) {
    // SAFETY: only makes a line pending that has a handler connected; the barriers have it taken, if it
    // can be, before the next instruction.
    unsafe {
        STIR.write_volatile(line);
        asm!("dsb", "isb", options(nostack, preserves_flags));
    }
}

/// Nothing of the kernel's, as a zero-latency handler runs in the middle of it.
fn zero_latency() {
    ZERO_LATENCY_RAN.fetch_add(1, SeqCst);
}

fn ordinary() {
    ORDINARY_RAN.fetch_add(1, SeqCst);
}

/// Takes the lock, and pends the zero-latency line inside it.
fn ordinary_that_locks() {
    let key = Cpu::irq_lock();
    let before = ZERO_LATENCY_RAN.load(SeqCst);
    pend(ZERO_LATENCY_LINE);
    SEEN_INSIDE.store(ZERO_LATENCY_RAN.load(SeqCst) - before, SeqCst);
    Cpu::irq_unlock(key);
    ORDINARY_RAN.fetch_add(1, SeqCst);
}

extern "C" fn direct_zero_latency() {
    ZERO_LATENCY_RAN.fetch_add(1, SeqCst);
}

fn reset() {
    ZERO_LATENCY_RAN.store(0, SeqCst);
    ORDINARY_RAN.store(0, SeqCst);
    SEEN_INSIDE.store(u32::MAX, SeqCst);
}

fn wait_for(counter: &AtomicU32, value: u32, what: &str) {
    let deadline = hermes::time::now() + hermes::time::millis_to_ticks(5_000);
    while counter.load(SeqCst) < value {
        assert!(hermes::time::now() < deadline, "{what} never ran");
    }
}

/// Pends both lines under `depth` nested locks, and says how many times each had run before the
/// outermost was let go.
fn both_under_lock(depth: usize) -> (u32, u32, u32) {
    let mut keys = [0u32; 4];
    for key in keys.iter_mut().take(depth) {
        *key = Cpu::irq_lock();
    }
    pend(ZERO_LATENCY_LINE);
    pend(ORDINARY_LINE);
    let inside = (ZERO_LATENCY_RAN.load(SeqCst), ORDINARY_RAN.load(SeqCst));
    // Every lock but the outermost: still locked, so the ordinary line still waits.
    for key in keys.iter().take(depth).skip(1).rev() {
        Cpu::irq_unlock(*key);
    }
    let after_inner = ORDINARY_RAN.load(SeqCst);
    Cpu::irq_unlock(keys[0]);
    (inside.0, inside.1, after_inner)
}

hermes::ktest! {
    // verifies: HRM-IRQ-008
    fn a_zero_latency_line_runs_while_the_kernel_holds_the_lock() {
        reset();
        irq::connect_with_flags(ZERO_LATENCY_LINE, 0, zero_latency, irq::IRQ_ZERO_LATENCY).unwrap();
        irq::connect(ORDINARY_LINE, 0, ordinary).unwrap();
        let (zero_latency_ran, ordinary_ran, _) = both_under_lock(1);
        wait_for(&ORDINARY_RAN, 1, "the ordinary line");
        irq::disconnect(ZERO_LATENCY_LINE);
        irq::disconnect(ORDINARY_LINE);
        assert_eq!(zero_latency_ran, 1, "the zero-latency line was masked by irq_lock");
        assert_eq!(ordinary_ran, 0, "an ordinary line, even at the most urgent priority, ran under irq_lock");
    }

    // verifies: HRM-IRQ-008
    fn nested_locks_mask_the_ordinary_line_until_the_outermost_goes() {
        reset();
        irq::connect_with_flags(ZERO_LATENCY_LINE, 0, zero_latency, irq::IRQ_ZERO_LATENCY).unwrap();
        irq::connect(ORDINARY_LINE, 0, ordinary).unwrap();
        let (zero_latency_ran, ordinary_ran, after_inner) = both_under_lock(3);
        wait_for(&ORDINARY_RAN, 1, "the ordinary line");
        irq::disconnect(ZERO_LATENCY_LINE);
        irq::disconnect(ORDINARY_LINE);
        assert_eq!(zero_latency_ran, 1);
        assert_eq!(ordinary_ran, 0);
        assert_eq!(after_inner, 0, "letting an inner lock go unmasked the kernel's interrupts");
    }

    // verifies: HRM-IRQ-008
    fn a_zero_latency_line_preempts_a_handler_holding_the_lock() {
        reset();
        irq::connect_with_flags(ZERO_LATENCY_LINE, 0, zero_latency, irq::IRQ_ZERO_LATENCY).unwrap();
        irq::connect(ORDINARY_LINE, 0, ordinary_that_locks).unwrap();
        pend(ORDINARY_LINE);
        wait_for(&ORDINARY_RAN, 1, "the ordinary line");
        irq::disconnect(ZERO_LATENCY_LINE);
        irq::disconnect(ORDINARY_LINE);
        assert_eq!(SEEN_INSIDE.load(SeqCst), 1, "the zero-latency line waited for the handler's lock");
    }

    // verifies: HRM-IRQ-008
    fn its_priority_is_the_reserved_one_above_the_lock() {
        reset();
        irq::connect_with_flags(ZERO_LATENCY_LINE, 3, zero_latency, irq::IRQ_ZERO_LATENCY).unwrap();
        irq::connect(ORDINARY_LINE, 0, ordinary).unwrap();
        // SAFETY: reads two of the NVIC's priority registers.
        let (reserved, ordinary) = unsafe {
            (IPR.add(ZERO_LATENCY_LINE as usize).read_volatile(), IPR.add(ORDINARY_LINE as usize).read_volatile())
        };
        irq::disconnect(ZERO_LATENCY_LINE);
        irq::disconnect(ORDINARY_LINE);
        // With one level it's that one, whatever was asked; with more, the least urgent of them, as 3 is
        // beyond them all.
        let level = hermes_arch::EXC_ZERO_LATENCY_IRQS_PRIO + hermes_arch::ZERO_LATENCY_LEVELS - 1;
        assert_eq!(reserved, hermes_arch::exc_prio(level));
        assert!(reserved < hermes_arch::EXC_IRQ_DEFAULT_PRIO, "the reserved level is under the lock");
        assert_eq!(ordinary, hermes_arch::EXC_IRQ_DEFAULT_PRIO, "priority 0 is the most urgent the lock masks");
        // SAFETY: reads the SVC's and the SysTick's priorities, the top bytes of SHPR2 and SHPR3.
        let (svc, systick) = unsafe { (SHPR2.read_volatile() >> 24, SHPR3.read_volatile() >> 24) };
        assert!(
            u32::from(reserved) < svc && svc < u32::from(hermes_arch::EXC_IRQ_DEFAULT_PRIO),
            "the SVC, at {svc:#x}, isn't between the zero-latency lines and the lock"
        );
        assert!(
            systick > u32::from(hermes_arch::EXC_IRQ_DEFAULT_PRIO),
            "the SysTick, at {systick:#x}, isn't under the lock and behind the devices"
        );
    }

    // verifies: HRM-IRQ-008
    fn a_direct_zero_latency_line_runs_under_the_lock_too() {
        reset();
        irq::connect_direct(ZERO_LATENCY_LINE, 0, direct_zero_latency, irq::IRQ_ZERO_LATENCY).unwrap();
        irq::connect(ORDINARY_LINE, 0, ordinary).unwrap();
        let (zero_latency_ran, ordinary_ran, _) = both_under_lock(1);
        wait_for(&ORDINARY_RAN, 1, "the ordinary line");
        irq::disconnect(ZERO_LATENCY_LINE);
        irq::disconnect(ORDINARY_LINE);
        assert_eq!(zero_latency_ran, 1, "the direct zero-latency line was masked by irq_lock");
        assert_eq!(ordinary_ran, 0);
    }

    // verifies: HRM-IRQ-008
    fn disconnected_the_line_is_an_ordinary_one_again() {
        reset();
        irq::connect_with_flags(ZERO_LATENCY_LINE, 0, zero_latency, irq::IRQ_ZERO_LATENCY).unwrap();
        irq::disconnect(ZERO_LATENCY_LINE);
        irq::connect(ZERO_LATENCY_LINE, 0, ordinary).unwrap();
        let key = Cpu::irq_lock();
        pend(ZERO_LATENCY_LINE);
        let inside = ORDINARY_RAN.load(SeqCst);
        Cpu::irq_unlock(key);
        wait_for(&ORDINARY_RAN, 1, "the line");
        irq::disconnect(ZERO_LATENCY_LINE);
        assert_eq!(inside, 0, "the line kept the zero-latency priority");
        assert_eq!(ZERO_LATENCY_RAN.load(SeqCst), 0, "the line kept the zero-latency handler");
    }
}

hermes::ktest_main!("zero_latency");
