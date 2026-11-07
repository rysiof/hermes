//! Each thread's floating point registers stay its own, whatever happens around them, on RISC-V with
//! F and D: f0 to f31 and fcsr. The trap path keeps those a call may change only when FS says
//! they've been written since they were last kept, and always for user mode; a switch keeps fs0 to
//! fs11 and fcsr.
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

const REGISTERS: usize = 32;
/// fs0 to fs11, which a call keeps: f8, f9 and f18 to f27.
const CALLEE_SAVED: [usize; 12] = [8, 9, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27];
const FS_SHIFT: usize = 13;
const FS_DIRTY: usize = 3;

/// An assembly block, declaring that it overwrites every floating point register.
macro_rules! fp_asm {
    ($($body:tt)*) => {
        asm!(
            $($body)*
            out("f0") _, out("f1") _, out("f2") _, out("f3") _, out("f4") _, out("f5") _, out("f6") _,
            out("f7") _, out("f8") _, out("f9") _, out("f10") _, out("f11") _, out("f12") _,
            out("f13") _, out("f14") _, out("f15") _, out("f16") _, out("f17") _, out("f18") _,
            out("f19") _, out("f20") _, out("f21") _, out("f22") _, out("f23") _, out("f24") _,
            out("f25") _, out("f26") _, out("f27") _, out("f28") _, out("f29") _, out("f30") _,
            out("f31") _,
        )
    };
}

/// What a seed puts in the registers, and in fcsr: a rounding mode, and flags, neither of which
/// loads, stores and moves to integer registers change.
fn pattern(seed: u64) -> ([u64; REGISTERS], u64) {
    let mut registers = [0; REGISTERS];
    for (index, register) in registers.iter_mut().enumerate() {
        *register = seed
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(index as u64 * 0x0101_0101_0101_0101)
            | 1;
    }
    (registers, ((seed % 5) << 5) | (seed & 0x1f))
}

/// Fills every register and fcsr, then `iterations` times makes a system call, if asked for, and
/// compares them all. No registers of any kind go through anything but this block, so nothing in
/// the compiler's hands can spoil the result, or repair it. fcsr is put back as it was.
fn registers_survive(seed: u64, iterations: u64, system_call: usize, argument: usize) -> bool {
    let (expected, fcsr) = pattern(seed);
    let failed: usize;
    // SAFETY: only reads the array, and declares what it changes.
    unsafe {
        fp_asm!(
            "frcsr {saved}",
            ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "fld f\\n, \\n*8({expected})",
            ".endr",
            "fscsr {fcsr}",
            "2:",
            "beqz {call}, 3f",
            "mv a7, {call}",
            "mv a0, {argument}",
            "ecall",
            "3:",
            "li {failed}, 1",
            ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "fmv.x.d t0, f\\n",
            "ld t1, \\n*8({expected})",
            "bne t0, t1, 5f",
            ".endr",
            "frcsr t0",
            "bne t0, {fcsr}, 5f",
            "addi {iterations}, {iterations}, -1",
            "bnez {iterations}, 2b",
            "li {failed}, 0",
            "5:",
            "fscsr {saved}",
            expected = in(reg) expected.as_ptr(),
            fcsr = in(reg) fcsr,
            iterations = inout(reg) iterations => _,
            call = in(reg) system_call,
            argument = in(reg) argument,
            saved = out(reg) _,
            failed = out(reg) failed,
            out("a0") _,
            out("a7") _,
            out("t0") _,
            out("t1") _,
        );
    }
    failed == 0
}

/// Fills every register and fcsr, calls `f`, and compares those a call has to keep, fs0 to fs11,
/// and fcsr, which is the thread's. fcsr is put back as it was.
fn callee_saved_survive_call(seed: u64, f: extern "C" fn()) -> bool {
    let (expected, fcsr) = pattern(seed);
    let mut seen = [0u64; REGISTERS];
    let seen_fcsr: u64;
    // SAFETY: as above, and `f` follows the C ABI: every integer register it may change is declared.
    unsafe {
        fp_asm!(
            "frcsr s2",
            ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "fld f\\n, \\n*8(a0)",
            ".endr",
            "fscsr a2",
            "mv s3, a1",
            "jalr a3",
            ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "fsd f\\n, \\n*8(s3)",
            ".endr",
            "frcsr s4",
            "fscsr s2",
            in("a0") expected.as_ptr(),
            in("a1") seen.as_mut_ptr(),
            in("a2") fcsr,
            in("a3") f,
            out("s2") _,
            out("s3") _,
            out("s4") seen_fcsr,
            clobber_abi("C"),
        );
    }
    CALLEE_SAVED.iter().all(|&n| seen[n] == expected[n]) && seen_fcsr == fcsr
}

fn read_all_registers() -> ([u64; REGISTERS], u64) {
    let mut seen = [0u64; REGISTERS];
    let fcsr: u64;
    // SAFETY: only writes the array.
    unsafe {
        asm!(
            ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "fsd f\\n, \\n*8({seen})",
            ".endr",
            "frcsr {fcsr}",
            seen = in(reg) seen.as_mut_ptr(),
            fcsr = out(reg) fcsr,
        );
    }
    (seen, fcsr)
}

/// FS, as the kernel, which runs in machine mode, sees it.
fn fs() -> usize {
    let status: usize;
    // SAFETY: reads a register.
    unsafe { asm!("csrr {}, mstatus", out(reg) status, options(nomem, nostack)) };
    (status >> FS_SHIFT) & 3
}

// ---- What interrupts do.

static INTERRUPTS: AtomicU32 = AtomicU32::new(0);
static HANDLER_FOUND_DIRTY: AtomicU32 = AtomicU32::new(0);

/// Using the registers a call may change in a handler, as compiled code may, and fcsr. It's what
/// a trap has to have kept the thread's from.
fn interrupt_uses_fp() {
    INTERRUPTS.fetch_add(1, SeqCst);
    let (junk, fcsr) = pattern(0xdead);
    // SAFETY: as above.
    unsafe {
        fp_asm!(
            ".irp n, 0,1,2,3,4,5,6,7,10,11,12,13,14,15,16,17,28,29,30,31",
            "fld f\\n, \\n*8({junk})",
            ".endr",
            "fscsr {fcsr}",
            junk = in(reg) junk.as_ptr(),
            fcsr = in(reg) fcsr,
        );
    }
}

/// Whether the trap left FS saying the registers had been written since they were kept, which,
/// having just kept them, it mustn't: the next trap would keep them again for nothing.
fn interrupt_notes_fs() {
    INTERRUPTS.fetch_add(1, SeqCst);
    if fs() == FS_DIRTY {
        HANDLER_FOUND_DIRTY.fetch_add(1, SeqCst);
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

fn spin_checking(seed: u64) {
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

/// Has all of the registers full when it blocks, for the next thread to start with.
fn holds_fp_context() {
    let ok = callee_saved_survive_call(0x8004, wait_for_fresh_thread);
    HOLDER_KEPT_ITS_OWN.store(ok, SeqCst);
}
hermes::thread!(HOLDER, stack = 4096, priority = 8, holds_fp_context);

fn fresh_thread() {
    let (registers, fcsr) = read_all_registers();
    assert_eq!(registers, [0; REGISTERS], "another thread's registers can be read");
    assert_eq!(fcsr, 0, "another thread's fcsr can be read");
    HOLDER_MAY_GO.give();
}
hermes::thread!(FRESH, stack = 4096, priority = 9, fresh_thread);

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
/// Starts with nothing of anyone's, then, having used none, still sees nothing of anyone's after
/// being away in the kernel, while other threads had theirs in the registers.
fn user_finds_nothing() {
    let clear = |(registers, fcsr): ([u64; REGISTERS], u64)| registers == [0; REGISTERS] && fcsr == 0;
    if !clear(read_all_registers()) {
        user::exit(LOST);
    }
    for _ in 0..20 {
        user::yield_now();
        if !clear(read_all_registers()) {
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
hermes::user_thread!(
    T_NOTHING,
    stack = 8192,
    domain = &USER,
    priority = 16,
    user_finds_nothing
);

static USER_COMPETITOR_STOP: AtomicBool = AtomicBool::new(false);
static USER_COMPETITOR_FAILED: AtomicBool = AtomicBool::new(false);

fn kernel_competitor() {
    while !USER_COMPETITOR_STOP.load(SeqCst) {
        USER_DATA.fetch_add(1, SeqCst);
        if !registers_survive(0xc008, 500, 0, 0) {
            USER_COMPETITOR_FAILED.store(true, SeqCst);
        }
        // Leaves every register full of its own, for whoever comes next.
        // SAFETY: only reads the array, and declares what it changes.
        unsafe {
            let (junk, _) = pattern(0xc009);
            fp_asm!(
                ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
                "fld f\\n, \\n*8({junk})",
                ".endr",
                junk = in(reg) junk.as_ptr(),
            );
        }
        yield_now();
    }
}
hermes::thread!(COMPETITOR, stack = 4096, priority = 16, kernel_competitor);

fn domain_ready() {
    let _ = USER.add_data(&USER_DATA);
}

fn run_to_end(thread: &'static hermes::thread::Thread) -> ThreadEnd {
    domain_ready();
    thread.start();
    thread.join();
    thread.end().expect("the thread finished")
}

fn with_competitor(body: impl FnOnce()) {
    USER_COMPETITOR_STOP.store(false, SeqCst);
    COMPETITOR.start();
    body();
    USER_COMPETITOR_STOP.store(true, SeqCst);
    COMPETITOR.join();
    assert!(!USER_COMPETITOR_FAILED.load(SeqCst));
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

    fn a_trap_that_kept_them_says_so() {
        irq::set_test_hook(Some(interrupt_notes_fs));
        HANDLER_FOUND_DIRTY.store(0, SeqCst);
        run_for_interrupts(50, || {
            assert!(registers_survive(0x500b, 2_000, 0, 0), "a register was corrupted");
        });
        irq::set_test_hook(None);
        assert_eq!(HANDLER_FOUND_DIRTY.load(SeqCst), 0, "FS still dirty in a handler");
    }

    fn user_mode_keeps_its_registers_across_system_calls() {
        with_competitor(|| {
            assert_eq!(run_to_end(&T_YIELDS), ThreadEnd::Exited(SURVIVED));
            assert_eq!(run_to_end(&T_SLEEPS), ThreadEnd::Exited(SURVIVED));
        });
    }

    fn user_mode_keeps_its_registers_when_preempted() {
        irq::set_test_hook(Some(interrupt_uses_fp));
        with_competitor(|| assert_eq!(run_to_end(&T_PREEMPTED), ThreadEnd::Exited(SURVIVED)));
        irq::set_test_hook(None);
    }

    fn user_mode_sees_nothing_of_anyone_elses() {
        irq::set_test_hook(Some(interrupt_uses_fp));
        with_competitor(|| assert_eq!(run_to_end(&T_NOTHING), ThreadEnd::Exited(SURVIVED)));
        irq::set_test_hook(None);
    }
}

hermes::ktest_main!("fpu");
