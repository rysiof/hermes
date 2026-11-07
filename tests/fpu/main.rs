//! Each thread's floating point registers stay its own, whatever happens around them. On a Cortex-M
//! with an FPU, which saves them only when something is about to change them: an M4F, an M33 or an
//! M55, the last of which also has MVE, whose VPR the hardware's frame keeps with FPSCR.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};
use hermes::sync::Semaphore;
use hermes::thread::{ThreadEnd, yield_now};
use hermes::time::Timeout;
use hermes::user;
use hermes::{Arch, Cpu, irq};

const FPCCR: *const u32 = 0xe000_ef34 as *const u32;
const FPCCR_LSPACT: u32 = 1;
const CONTROL_FPCA: u32 = 1 << 2;
const REGISTERS: usize = 32;
/// What FPSCR is in a new FP context: zero, but on Armv8.1-M, where LTPSIZE, bits 16 to 18, reads
/// as 4, for no tail predication, whatever was there before.
const FRESH_FPSCR: u32 = if cfg!(CONFIG_ARMV8_1_M_MAINLINE) { 4 << 16 } else { 0 };

/// An assembly block, declaring that it overwrites every floating point register.
macro_rules! fp_asm {
    ($($body:tt)*) => {
        asm!(
            $($body)*
            out("s0") _, out("s1") _, out("s2") _, out("s3") _, out("s4") _, out("s5") _, out("s6") _, out("s7") _,
            out("s8") _, out("s9") _, out("s10") _, out("s11") _, out("s12") _, out("s13") _, out("s14") _,
            out("s15") _, out("s16") _, out("s17") _, out("s18") _, out("s19") _, out("s20") _, out("s21") _,
            out("s22") _, out("s23") _, out("s24") _, out("s25") _, out("s26") _, out("s27") _, out("s28") _,
            out("s29") _, out("s30") _, out("s31") _,
        )
    };
}

/// What a seed puts in the registers, and in FPSCR, in bits that only change when told to:
/// the rounding mode, flush to zero, and default NaN.
fn pattern(seed: u32) -> ([u32; REGISTERS], u32) {
    let mut registers = [0; REGISTERS];
    for (index, register) in registers.iter_mut().enumerate() {
        *register = seed
            .wrapping_mul(2_654_435_761)
            .wrapping_add(index as u32 * 0x0101_0101)
            | 1;
    }
    (registers, (seed & 7) << 22)
}

/// Fills every register, then `iterations` times makes a system call, if asked for, and compares
/// them all. No registers of any kind go through anything but this block, so nothing in the
/// compiler's hands can spoil the result, or repair it.
fn registers_survive(seed: u32, iterations: u32, system_call: usize, argument: usize) -> bool {
    let (expected, fpscr) = pattern(seed);
    let mut seen = [0u32; REGISTERS];
    let failed: u32;
    // SAFETY: only touches the arrays, and declares what it changes.
    unsafe {
        fp_asm!(
            "vldmia {expected}, {{s0-s31}}",
            "vmsr fpscr, {fpscr}",
            "2:",
            "cmp {call}, #0",
            "beq 3f",
            "mov r12, {call}",
            "mov r0, {argument}",
            "svc #0",
            "3:",
            "vstmia {seen}, {{s0-s31}}",
            "movs r0, #1",
            "vmrs r1, fpscr",
            "cmp r1, {fpscr}",
            "bne 5f",
            "movs r2, #{registers}",
            "4:",
            "subs r2, r2, #1",
            "ldr r1, [{seen}, r2, lsl #2]",
            "ldr r3, [{expected}, r2, lsl #2]",
            "cmp r1, r3",
            "bne 5f",
            "cmp r2, #0",
            "bne 4b",
            "subs {iterations}, {iterations}, #1",
            "bne 2b",
            "movs r0, #0",
            "5:",
            expected = in(reg) expected.as_ptr(),
            seen = in(reg) seen.as_mut_ptr(),
            fpscr = in(reg) fpscr,
            iterations = inout(reg) iterations => _,
            call = in(reg) system_call,
            argument = in(reg) argument,
            registers = const REGISTERS,
            out("r0") failed,
            out("r1") _,
            out("r2") _,
            out("r3") _,
            out("r12") _,
            out("lr") _,
        );
    }
    failed == 0
}

/// Fills the registers a function has to preserve, calls `f`, and compares them.
fn callee_saved_survive_call(seed: u32, f: extern "C" fn()) -> bool {
    let (expected, _) = pattern(seed);
    let mut seen = [0u32; REGISTERS / 2];
    // SAFETY: as above, and `f` follows the C ABI.
    unsafe {
        fp_asm!(
            "add r0, {expected}, #64",
            "vldmia r0, {{s16-s31}}",
            "blx {f}",
            "vstmia {seen}, {{s16-s31}}",
            expected = in(reg) expected.as_ptr(),
            seen = in(reg) seen.as_mut_ptr(),
            f = in(reg) f,
            out("r0") _,
            out("r1") _,
            out("r2") _,
            out("r3") _,
            out("r12") _,
            out("lr") _,
        );
    }
    seen == expected[REGISTERS / 2..]
}

fn read_all_registers() -> ([u32; REGISTERS], u32) {
    let mut seen = [0u32; REGISTERS];
    let fpscr: u32;
    // SAFETY: only writes the array.
    unsafe {
        asm!(
            "vstmia {seen}, {{s0-s31}}",
            "vmrs {fpscr}, fpscr",
            seen = in(reg) seen.as_mut_ptr(),
            fpscr = out(reg) fpscr,
        );
    }
    (seen, fpscr)
}

fn thread_has_fp_context() -> bool {
    let control: u32;
    // SAFETY: reads a register.
    unsafe { asm!("mrs {}, control", out(reg) control, options(nomem, nostack)) };
    control & CONTROL_FPCA != 0
}

// ---- What interrupts do.

static INTERRUPTS: AtomicU32 = AtomicU32::new(0);
static STATE_LEFT_LAZY: AtomicU32 = AtomicU32::new(0);

/// Using the caller-saved registers in a handler, as compiled code may, is what makes the hardware
/// save the thread's. FPSCR's the same.
fn interrupt_uses_fp() {
    INTERRUPTS.fetch_add(1, SeqCst);
    let (junk, fpscr) = pattern(0xdead);
    // SAFETY: as above.
    unsafe {
        fp_asm!(
            "vldmia {junk}, {{s0-s15}}",
            "vmsr fpscr, {fpscr}",
            junk = in(reg) junk.as_ptr(),
            fpscr = in(reg) fpscr,
        );
    }
}

fn interrupt_notes_lazy_state() {
    INTERRUPTS.fetch_add(1, SeqCst);
    // SAFETY: reads a register.
    if unsafe { FPCCR.read_volatile() } & FPCCR_LSPACT != 0 {
        STATE_LEFT_LAZY.fetch_add(1, SeqCst);
    }
}

fn run_for_interrupts(count: u32, mut body: impl FnMut()) {
    let target = INTERRUPTS.load(SeqCst) + count;
    while INTERRUPTS.load(SeqCst) < target {
        body();
    }
}

// ---- Among threads in the kernel.

static PREEMPTION_FAILED: AtomicBool = AtomicBool::new(false);
static PREEMPTED_DONE: AtomicU32 = AtomicU32::new(0);

fn spin_checking(seed: u32) {
    run_for_interrupts(100, || {
        if !registers_survive(seed, 2_000, 0, 0) {
            PREEMPTION_FAILED.store(true, SeqCst);
        }
    });
    PREEMPTED_DONE.fetch_add(1, SeqCst);
}

fn preempted_a() {
    spin_checking(0x1000);
}
fn preempted_b() {
    spin_checking(0x2001);
}
fn preempted_c() {
    spin_checking(0x3002);
}
fn no_fp_alongside() {
    while PREEMPTED_DONE.load(SeqCst) < 3 {
        assert!(!thread_has_fp_context(), "another thread's FP context is this one's");
        assert!(Cpu::probe_regs_survive_preemption(0x50000, 2_000));
    }
}

hermes::thread!(PREEMPTED_A, stack = 4096, priority = 20, preempted_a);
hermes::thread!(PREEMPTED_B, stack = 4096, priority = 20, preempted_b);
hermes::thread!(PREEMPTED_C, stack = 4096, priority = 20, preempted_c);
hermes::thread!(NO_FP_ALONGSIDE, stack = 4096, priority = 20, no_fp_alongside);

extern "C" fn yield_once() {
    yield_now();
}

fn switch_partner() {
    for _ in 0..50 {
        assert!(callee_saved_survive_call(0x7003, yield_once), "partner lost a register");
    }
}
hermes::thread!(SWITCH_PARTNER, stack = 4096, priority = 16, switch_partner);

static HOLDER_MAY_GO: Semaphore = Semaphore::new(0, 1);
static HOLDER_KEPT_ITS_OWN: AtomicBool = AtomicBool::new(false);

extern "C" fn wait_for_fresh_thread() {
    HOLDER_MAY_GO.take(Timeout::Forever).unwrap();
}

fn holds_fp_context() {
    let ok = callee_saved_survive_call(0x8004, wait_for_fresh_thread);
    HOLDER_KEPT_ITS_OWN.store(ok, SeqCst);
}
hermes::thread!(HOLDER, stack = 4096, priority = 8, holds_fp_context);

fn fresh_thread() {
    assert!(!thread_has_fp_context(), "this thread hasn't used floating point yet");
    let (registers, fpscr) = read_all_registers();
    assert_eq!(registers, [0; REGISTERS], "another thread's registers can be read");
    assert_eq!(fpscr, FRESH_FPSCR, "another thread's FPSCR can be read");
    assert!(thread_has_fp_context(), "the hardware should be keeping count of this");
    HOLDER_MAY_GO.give();
}
hermes::thread!(FRESH, stack = 4096, priority = 9, fresh_thread);

// All done in the thread, which outranks main, so that only interrupts of this thread are counted:
// main does have an FP context.
fn no_fp_at_all() {
    irq::set_test_hook(Some(interrupt_notes_lazy_state));
    STATE_LEFT_LAZY.store(0, SeqCst);
    run_for_interrupts(20, || {
        assert!(Cpu::probe_regs_survive_preemption(0x60000, 1_000));
    });
    let left_lazy = STATE_LEFT_LAZY.load(SeqCst);
    irq::set_test_hook(None);
    assert_eq!(left_lazy, 0);
}
hermes::thread!(NO_FP, stack = 4096, priority = 8, no_fp_at_all);

// ---- User mode.

static USER: MemDomain = MemDomain::new();
static USER_DATA: UserData<AtomicU32> = UserData::new(AtomicU32::new(0));

const SURVIVED: usize = 0x600d;
const LOST: usize = 0xbad;

fn user_across_yields() {
    user::exit(if registers_survive(0x9005, 200, user::sys::YIELD, 0) {
        SURVIVED
    } else {
        LOST
    });
}
fn user_across_sleeps() {
    user::exit(if registers_survive(0xa006, 20, user::sys::SLEEP_MS, 1) {
        SURVIVED
    } else {
        LOST
    });
}
fn user_preempted() {
    let start = user::uptime_ticks();
    while user::uptime_ticks() < start + 30 {
        if !registers_survive(0xb007, 1_000, 0, 0) {
            user::exit(LOST);
        }
    }
    user::exit(SURVIVED);
}
hermes::user_thread!(
    T_YIELDS,
    stack = 8192,
    domain = &USER,
    priority = 16,
    user_across_yields
);
hermes::user_thread!(
    T_SLEEPS,
    stack = 8192,
    domain = &USER,
    priority = 16,
    user_across_sleeps
);
hermes::user_thread!(T_PREEMPTED, stack = 8192, domain = &USER, priority = 16, user_preempted);

static USER_COMPETITOR_STOP: AtomicBool = AtomicBool::new(false);
static USER_COMPETITOR_FAILED: AtomicBool = AtomicBool::new(false);

fn kernel_competitor() {
    while !USER_COMPETITOR_STOP.load(SeqCst) {
        USER_DATA.fetch_add(1, SeqCst);
        if !registers_survive(0xc008, 500, 0, 0) {
            USER_COMPETITOR_FAILED.store(true, SeqCst);
        }
        yield_now();
    }
}
hermes::thread!(COMPETITOR, stack = 4096, priority = 16, kernel_competitor);

/// A stack on which all of the frame the hardware makes for an exception fits in memory, but for
/// its floating point part, as if that were all this thread is allowed.
fn stack_ending_midway_through_frame() -> usize {
    let region = USER_DATA.region();
    region.start + region.size + 72
}

fn call_on_stack_too_short_for_fp() {
    // SAFETY: it's meant to fault. The first instruction starts an FP context.
    unsafe {
        asm!(
            "vmov s0, r0",
            "mov sp, {}",
            "svc #0",
            in(reg) stack_ending_midway_through_frame(),
            in("r12") user::sys::EXIT,
            in("r0") SURVIVED,
            options(noreturn),
        )
    }
}
fn interrupted_on_stack_too_short_for_fp() {
    // SAFETY: as above.
    unsafe {
        asm!(
            "vmov s0, r0",
            "mov sp, {}",
            "2:",
            "subs {n}, {n}, #1",
            "bne 2b",
            "svc #0",
            in(reg) stack_ending_midway_through_frame(),
            n = in(reg) 50_000_000usize,
            in("r12") user::sys::EXIT,
            in("r0") SURVIVED,
            options(noreturn),
        )
    }
}
fn sleeps_then_short_stack() {
    // Sleeping has it come back to user mode from having run in the kernel.
    user::sleep(1);
    interrupted_on_stack_too_short_for_fp();
}
fn preempted_then_short_stack() {
    // It has to come back from another thread, and with no system call since, which would hide
    // what this is about: an FP context, and the other thread counting is the proof it ran.
    assert!(registers_survive(0xd00c, 1, 0, 0));
    let start = USER_DATA.load(SeqCst);
    while USER_DATA.load(SeqCst) == start {}
    interrupted_on_stack_too_short_for_fp();
}
hermes::user_thread!(
    T_SHORT_AFTER_SLEEP,
    stack = 8192,
    domain = &USER,
    priority = 16,
    sleeps_then_short_stack
);
hermes::user_thread!(
    T_SHORT_AFTER_PREEMPTED,
    stack = 8192,
    domain = &USER,
    priority = 16,
    preempted_then_short_stack
);
hermes::user_thread!(
    T_SHORT_CALL,
    stack = 8192,
    domain = &USER,
    priority = 16,
    call_on_stack_too_short_for_fp
);
hermes::user_thread!(
    T_SHORT_IRQ,
    stack = 8192,
    domain = &USER,
    priority = 16,
    interrupted_on_stack_too_short_for_fp
);

fn domain_ready() {
    let _ = USER.add_data(&USER_DATA);
}

fn run_to_end(thread: &'static hermes::thread::Thread) -> ThreadEnd {
    domain_ready();
    thread.start();
    thread.join();
    thread.end().expect("the thread finished")
}

hermes::ktest! {
    fn registers_survive_interrupts_that_use_floating_point() {
        irq::set_test_hook(Some(interrupt_uses_fp));
        run_for_interrupts(50, || {
            assert!(registers_survive(0x4009, 2_000, 0, 0), "a register was corrupted");
        });
        irq::set_test_hook(None);
    }

    fn registers_survive_preemption_by_threads_with_their_own() {
        for hook in [None, Some(interrupt_uses_fp as fn())] {
            PREEMPTED_DONE.store(0, SeqCst);
            // Without the hook nothing counts interrupts, which these threads go by.
            let counting: fn() = || { INTERRUPTS.fetch_add(1, SeqCst); };
            irq::set_test_hook(Some(hook.unwrap_or(counting)));
            PREEMPTED_A.start();
            PREEMPTED_B.start();
            PREEMPTED_C.start();
            NO_FP_ALONGSIDE.start();
            PREEMPTED_A.join();
            PREEMPTED_B.join();
            PREEMPTED_C.join();
            NO_FP_ALONGSIDE.join();
            irq::set_test_hook(None);
            assert!(!PREEMPTION_FAILED.load(SeqCst), "a register was corrupted by preemption");
        }
    }

    fn callee_saved_registers_survive_a_voluntary_switch() {
        SWITCH_PARTNER.start();
        for _ in 0..50 {
            assert!(callee_saved_survive_call(0x600a, yield_once));
        }
        SWITCH_PARTNER.join();
    }

    fn a_thread_starting_on_floating_point_finds_nothing_of_anothers() {
        HOLDER.start();
        FRESH.start();
        FRESH.join();
        HOLDER.join();
        assert!(HOLDER_KEPT_ITS_OWN.load(SeqCst), "the thread lost its registers");
    }

    fn stacking_is_left_until_something_needs_it_in_the_kernel() {
        irq::set_test_hook(Some(interrupt_notes_lazy_state));
        STATE_LEFT_LAZY.store(0, SeqCst);
        run_for_interrupts(50, || {
            assert!(registers_survive(0x500b, 2_000, 0, 0), "a register was corrupted");
        });
        irq::set_test_hook(None);
        assert!(STATE_LEFT_LAZY.load(SeqCst) > 0, "all of them were saved at once, every time");
    }

    fn a_thread_with_no_fp_context_has_nothing_stacked() {
        NO_FP.start();
        NO_FP.join();
        assert_eq!(NO_FP.end(), Some(ThreadEnd::Exited(0)));
    }

    fn user_mode_keeps_its_registers_across_system_calls() {
        USER_COMPETITOR_STOP.store(false, SeqCst);
        COMPETITOR.start();
        assert_eq!(run_to_end(&T_YIELDS), ThreadEnd::Exited(SURVIVED));
        assert_eq!(run_to_end(&T_SLEEPS), ThreadEnd::Exited(SURVIVED));
        USER_COMPETITOR_STOP.store(true, SeqCst);
        COMPETITOR.join();
        assert!(!USER_COMPETITOR_FAILED.load(SeqCst));
    }

    fn user_mode_keeps_its_registers_when_preempted() {
        irq::set_test_hook(Some(interrupt_uses_fp));
        USER_COMPETITOR_STOP.store(false, SeqCst);
        COMPETITOR.start();
        assert_eq!(run_to_end(&T_PREEMPTED), ThreadEnd::Exited(SURVIVED));
        USER_COMPETITOR_STOP.store(true, SeqCst);
        COMPETITOR.join();
        irq::set_test_hook(None);
        assert!(!USER_COMPETITOR_FAILED.load(SeqCst));
    }

    fn a_stack_too_short_for_a_floating_point_frame_harms_only_its_thread() {
        // These are the frames the hardware would otherwise only get to writing once it's in a
        // handler, where a fault can't be pinned on anyone, so an interrupt has to use floating
        // point as well for this to go wrong.
        irq::set_test_hook(Some(interrupt_uses_fp));
        USER_COMPETITOR_STOP.store(false, SeqCst);
        COMPETITOR.start();
        for thread in [&T_SHORT_CALL, &T_SHORT_IRQ, &T_SHORT_AFTER_SLEEP, &T_SHORT_AFTER_PREEMPTED] {
            let end = run_to_end(thread);
            assert!(matches!(end, ThreadEnd::Faulted { .. }), "{end:?}");
        }
        USER_COMPETITOR_STOP.store(true, SeqCst);
        COMPETITOR.join();
        irq::set_test_hook(None);
        let start = hermes::time::now();
        hermes::thread::sleep(2);
        assert!(hermes::time::now() > start);
    }
}

hermes::ktest_main!("fpu");
