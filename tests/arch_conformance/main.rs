//! What every architecture port must get right.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::thread::{sleep, yield_now};
use hermes::time::Timeout;
use hermes::{Arch, Cpu, irq};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

// Thumb-1 is dense, and a Cortex-M0 has 16 KiB of RAM for all of this.
const THREAD_STACK_2048: usize = if hermes_config::SMALL_RAM { 640 } else { 2048 };
const THREAD_STACK_4096: usize = if hermes_config::SMALL_RAM { 640 } else { 4096 };

const SOFT_PRIORITY: u8 = 1;

extern "C" fn yield_once() {
    yield_now();
}

fn switch_partner() {
    for _ in 0..50 {
        assert!(
            Cpu::probe_regs_survive_switch(0x4000, yield_once),
            "partner lost a register"
        );
    }
}

hermes::thread!(SWITCH_PARTNER, stack = THREAD_STACK_4096, priority = 16, switch_partner);

static PREEMPT_FAILED: AtomicBool = AtomicBool::new(false);
static PREEMPT_DONE: AtomicU32 = AtomicU32::new(0);

// Seeds are far apart, so one thread's pattern can't pass for another's.
fn spin_probe(seed: usize) {
    for _ in 0..20 {
        if !Cpu::probe_regs_survive_preemption(seed, 20_000) {
            PREEMPT_FAILED.store(true, SeqCst);
        }
    }
    PREEMPT_DONE.fetch_add(1, SeqCst);
}

fn preempted_a() {
    spin_probe(0x10000);
}

fn preempted_b() {
    spin_probe(0x20000);
}

fn preempted_c() {
    spin_probe(0x30000);
}

hermes::thread!(PREEMPTED_A, stack = THREAD_STACK_4096, priority = 20, preempted_a);
hermes::thread!(PREEMPTED_B, stack = THREAD_STACK_4096, priority = 20, preempted_b);
hermes::thread!(PREEMPTED_C, stack = THREAD_STACK_4096, priority = 20, preempted_c);

static SOFT_COUNT: AtomicU32 = AtomicU32::new(0);
static SOFT_STACK: AtomicUsize = AtomicUsize::new(0);
static WOKE: hermes::sync::Semaphore = hermes::sync::Semaphore::new(0, 1);

fn stack_pointer_probe() -> usize {
    let marker = 0u8;
    core::hint::black_box(&raw const marker) as usize
}

fn on_soft() {
    assert!(irq::in_isr());
    SOFT_COUNT.fetch_add(1, SeqCst);
    SOFT_STACK.store(stack_pointer_probe(), SeqCst);
}

fn on_soft_wakes() {
    WOKE.give();
}

static SPINNER_STOP: AtomicBool = AtomicBool::new(false);
static SPINNER_RAN: AtomicBool = AtomicBool::new(false);

fn spinner() {
    while !SPINNER_STOP.load(SeqCst) {
        SPINNER_RAN.store(true, SeqCst);
        core::hint::spin_loop();
    }
}

hermes::thread!(SPINNER, stack = THREAD_STACK_2048, priority = 20, spinner);

static PRIORITY_THREAD_RAN: AtomicBool = AtomicBool::new(false);

fn waits_for_irq() {
    WOKE.take(Timeout::Forever).unwrap();
    PRIORITY_THREAD_RAN.store(true, SeqCst);
}

hermes::thread!(WAITS_FOR_IRQ, stack = THREAD_STACK_2048, priority = 2, waits_for_irq);

fn alignment_probe() {
    let marker = 0u128;
    let address = &raw const marker as usize;
    assert_eq!(address % align_of::<u128>(), 0);
    ALIGN_OK.store(true, SeqCst);
}

static ALIGN_OK: AtomicBool = AtomicBool::new(false);

hermes::thread!(ALIGNMENT, stack = THREAD_STACK_2048, priority = 2, alignment_probe);

fn wait_until(mut condition: impl FnMut() -> bool, what: &str) {
    let deadline = hermes::time::now() + hermes::time::millis_to_ticks(10_000);
    while !condition() {
        assert!(hermes::time::now() < deadline, "timed out waiting: {}", what);
        core::hint::spin_loop();
    }
}

static INTERRUPTS_SEEN: AtomicU32 = AtomicU32::new(0);

fn clobber_during_interrupts() {
    INTERRUPTS_SEEN.fetch_add(1, SeqCst);
    Cpu::probe_clobber_caller_saved();
}

/// The Arm ABI wants 8 bytes at a call, but a thread can be interrupted with only 4, which the way
/// out of an interrupt has to allow for before it calls anything.
#[cfg(any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R))]
static MISALIGNED_ON_EXIT: AtomicBool = AtomicBool::new(false);
#[cfg(any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R))]
static EXITS_SEEN: AtomicU32 = AtomicU32::new(0);

#[cfg(any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R))]
fn check_stack_on_exit() {
    let sp: usize;
    // SAFETY: only reads the stack pointer.
    unsafe { core::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack)) };
    if sp % 8 != 0 {
        MISALIGNED_ON_EXIT.store(true, SeqCst);
    }
    EXITS_SEEN.fetch_add(1, SeqCst);
}

#[cfg(any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R))]
fn check_alignment_as_interrupts_end() {
    // The probe spins with an odd number of words pushed, so it's interrupted 4-aligned.
    irq::set_exit_test_hook(Some(check_stack_on_exit));
    EXITS_SEEN.store(0, SeqCst);
    let deadline = hermes::time::now() + hermes::time::millis_to_ticks(10_000);
    while EXITS_SEEN.load(SeqCst) < 20 {
        assert!(Cpu::probe_regs_survive_preemption(0x50000, 10_000));
        assert!(hermes::time::now() < deadline, "too few interrupts arrived");
    }
    irq::set_exit_test_hook(None);
    assert!(!MISALIGNED_ON_EXIT.load(SeqCst));
}

// Other ports' hardware or trap paths don't leave them a choice about this.
#[cfg(not(any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R)))]
fn check_alignment_as_interrupts_end() {}

/// Cortex-M's exception entry code is straight after the vector table, or after the null pointer's page with
/// NULL_POINTER_EXCEPTION_DETECTION_MPU, as the linker script puts it: left among the rest of the code, it once
/// made QEMU run the M7's loader test ten times slower (docs/DESIGN.md §7.70, afterwards).
#[cfg(CONFIG_CPU_CORTEX_M)]
fn check_entry_code_follows_the_vectors() {
    unsafe extern "C" {
        // Only the addresses matter.
        static __vectors_end: u8;
        // An address, as the linker script takes it: 0 without the null pointer's page.
        static __null_guard_end: u8;
        fn _start();
    }
    let floor = (&raw const __vectors_end as usize).max(&raw const __null_guard_end as usize);
    // The NMI's few instructions come first.
    let entry = _start as *const () as usize & !1;
    assert!(
        (floor..floor + 64).contains(&entry),
        "the entry code is at {entry:#x}, not straight after the vectors at {floor:#x}"
    );
}

#[cfg(not(CONFIG_CPU_CORTEX_M))]
fn check_entry_code_follows_the_vectors() {}

hermes::ktest! {
    // verifies: HRM-THREAD-002
    fn the_stack_is_aligned_for_calls_as_an_interrupt_ends() {
        check_alignment_as_interrupts_end();
    }

    fn the_exception_entry_code_is_where_the_linker_script_puts_it() {
        check_entry_code_follows_the_vectors();
    }

    // verifies: HRM-THREAD-001
    fn callee_saved_registers_survive_a_voluntary_switch() {
        SWITCH_PARTNER.start();
        for _ in 0..50 {
            assert!(Cpu::probe_regs_survive_switch(0x8000, yield_once));
        }
        SWITCH_PARTNER.join();
    }

    // verifies: HRM-THREAD-001
    fn all_registers_survive_asynchronous_preemption() {
        // Three threads below main's priority, sharing the CPU only through timer
        // preemption, each checking its registers continuously.
        irq::set_test_hook(Some(clobber_during_interrupts));
        PREEMPT_DONE.store(0, SeqCst);
        PREEMPTED_A.start();
        PREEMPTED_B.start();
        PREEMPTED_C.start();
        while PREEMPT_DONE.load(SeqCst) < 3 {
            sleep(5);
        }
        irq::set_test_hook(None);
        assert!(!PREEMPT_FAILED.load(SeqCst), "a register was corrupted by preemption");
    }

    // verifies: HRM-THREAD-001
    fn registers_survive_interrupts_that_dont_switch() {
        // Main stays the best thread throughout, so timer interrupts return straight
        // here without switching. Keeps going until enough of them have really hit.
        irq::set_test_hook(Some(clobber_during_interrupts));
        INTERRUPTS_SEEN.store(0, SeqCst);
        let deadline = hermes::time::now() + hermes::time::millis_to_ticks(10_000);
        while INTERRUPTS_SEEN.load(SeqCst) < 50 {
            assert!(Cpu::probe_regs_survive_preemption(0x40000, 10_000), "a register was corrupted");
            assert!(hermes::time::now() < deadline, "too few interrupts arrived");
        }
        irq::set_test_hook(None);
    }

    // verifies: HRM-IRQ-001
    fn irq_lock_nests_and_restores() {
        let outer = Cpu::irq_lock();
        let inner = Cpu::irq_lock();
        Cpu::irq_unlock(inner);
        // Still locked: a soft interrupt raised now must not run yet.
        irq::connect(irq::SOFT_LINE, SOFT_PRIORITY, on_soft).unwrap();
        SOFT_COUNT.store(0, SeqCst);
        irq::raise_soft();
        for _ in 0..10_000 {
            core::hint::spin_loop();
        }
        assert_eq!(SOFT_COUNT.load(SeqCst), 0, "ran while masked");
        Cpu::irq_unlock(outer);
        wait_until(|| SOFT_COUNT.load(SeqCst) == 1, "the masked interrupt to run on unlock");
        irq::disconnect(irq::SOFT_LINE);
    }

    // An interrupt that's arrived while masked can't be slept through: nothing else is coming to wake this.
    // verifies: HRM-IRQ-001
    fn idle_wait_returns_for_an_interrupt_already_pending() {
        irq::connect(irq::SOFT_LINE, SOFT_PRIORITY, on_soft).unwrap();
        SOFT_COUNT.store(0, SeqCst);
        let key = Cpu::irq_lock();
        // MIPS's `wait` only wakes for what it can take, and its timer always has something coming.
        // Without that, sleeping through this is hanging, rather than being a few seconds late.
        #[cfg(target_arch = "mips")]
        hermes_arch::set_line_enabled(7, false);
        irq::raise_soft();
        Cpu::idle_wait();
        #[cfg(target_arch = "mips")]
        hermes_arch::set_line_enabled(7, true);
        Cpu::irq_unlock(key);
        wait_until(|| SOFT_COUNT.load(SeqCst) == 1, "the interrupt idling was woken by");
        irq::disconnect(irq::SOFT_LINE);
    }

    // Which lines are enabled is the machine's, not a thread's, even on a CPU that keeps that in a
    // register with what is: a thread coming back from being preempted can't put it back as it was.
    // verifies: HRM-IRQ-001
    fn a_line_enabled_while_a_thread_is_preempted_stays_enabled() {
        SPINNER_STOP.store(false, SeqCst);
        SPINNER_RAN.store(false, SeqCst);
        SPINNER.start();
        // This wakes by the timer's interrupt, which by then has the spinner to preempt.
        wait_until(|| { sleep(1); SPINNER_RAN.load(SeqCst) }, "the spinner to run");
        sleep(5);
        irq::connect(irq::SOFT_LINE, SOFT_PRIORITY, on_soft).unwrap();
        SOFT_COUNT.store(0, SeqCst);
        // And the spinner comes back from there, past whatever saved its state.
        sleep(5);
        irq::raise_soft();
        wait_until(|| SOFT_COUNT.load(SeqCst) == 1, "the line enabled meanwhile");
        irq::disconnect(irq::SOFT_LINE);
        SPINNER_STOP.store(true, SeqCst);
        SPINNER.join();
    }

    // verifies: HRM-IRQ-002
    fn soft_interrupt_dispatches_to_its_handler_repeatedly() {
        irq::connect(irq::SOFT_LINE, SOFT_PRIORITY, on_soft).unwrap();
        SOFT_COUNT.store(0, SeqCst);
        for expected in 1..=100 {
            irq::raise_soft();
            wait_until(|| SOFT_COUNT.load(SeqCst) == expected, "the soft interrupt");
        }
        irq::disconnect(irq::SOFT_LINE);
    }

    // verifies: HRM-IRQ-002
    fn connecting_a_line_twice_is_refused() {
        irq::connect(irq::SOFT_LINE, SOFT_PRIORITY, on_soft).unwrap();
        assert_eq!(
            irq::connect(irq::SOFT_LINE, SOFT_PRIORITY, on_soft),
            Err(irq::ConnectError::AlreadyConnected)
        );
        irq::disconnect(irq::SOFT_LINE);
    }

    // verifies: HRM-IRQ-002
    fn out_of_range_lines_are_refused() {
        assert_eq!(irq::connect(u32::MAX, SOFT_PRIORITY, on_soft), Err(irq::ConnectError::OutOfRange));
    }

    // verifies: HRM-IRQ-003
    fn handlers_run_on_their_own_stack() {
        irq::connect(irq::SOFT_LINE, SOFT_PRIORITY, on_soft).unwrap();
        SOFT_COUNT.store(0, SeqCst);
        irq::raise_soft();
        wait_until(|| SOFT_COUNT.load(SeqCst) == 1, "the soft interrupt");
        irq::disconnect(irq::SOFT_LINE);
        let distance = SOFT_STACK.load(SeqCst).abs_diff(stack_pointer_probe());
        assert!(distance > 1024, "handler stack is only {} bytes from main's", distance);
    }

    // verifies: HRM-IRQ-004
    fn an_interrupt_waking_a_thread_switches_on_exit() {
        irq::connect(irq::SOFT_LINE, SOFT_PRIORITY, on_soft_wakes).unwrap();
        PRIORITY_THREAD_RAN.store(false, SeqCst);
        WAITS_FOR_IRQ.start();
        assert!(!PRIORITY_THREAD_RAN.load(SeqCst));
        irq::raise_soft();
        wait_until(|| PRIORITY_THREAD_RAN.load(SeqCst), "the woken thread");
        irq::disconnect(irq::SOFT_LINE);
    }

    // verifies: HRM-THREAD-002
    fn stacks_are_aligned_at_thread_entry() {
        ALIGN_OK.store(false, SeqCst);
        ALIGNMENT.start();
        assert!(ALIGN_OK.load(SeqCst));
    }

    // verifies: HRM-TIME-001
    fn time_never_goes_backwards_and_advances() {
        let start = hermes::time::now();
        let mut last = start;
        let deadline = start + hermes::time::millis_to_ticks(50);
        while last < deadline {
            let now = hermes::time::now();
            assert!(now >= last);
            last = now;
        }
    }

    // verifies: HRM-TIME-002
    fn timer_alarms_are_not_early() {
        for ms in [1, 2, 5, 10] {
            let before = hermes::time::now();
            sleep(ms);
            assert!(hermes::time::now() - before >= hermes::time::millis_to_ticks(ms));
        }
    }
}

hermes::ktest_main!("arch_conformance");
