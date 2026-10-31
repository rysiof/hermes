//! Hard float: all of a thread's FP state stays its own, though the unit is only ever on for it
//! once it's used, and the compiler can use it in the kernel, including in interrupt handlers.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};
use hermes::thread::{Thread, ThreadEnd, sleep, yield_now};
use hermes::{Arch, Cpu, irq, sync::Semaphore, user};
use hermes_arch::fp_traps;

/// What nobody should see but the code that wrote it.
const SECRET: u64 = 0x5ec2_e75e_c2e7_5ec2;

// Each register's value says which it is, so that being another's, or an old one, is noticed.
// Rust can't be run between these: it might use the registers, and it's in its rights.
macro_rules! fill {
    () => {
        r"
        .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        add x9, x11, #\n
        mov v\n\().d[0], x9
        mvn x9, x9
        mov v\n\().d[1], x9
        .endr
        msr fpcr, x12
        msr fpsr, x13
        "
    };
}

macro_rules! check {
    () => {
        r"
        .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        mov x9, v\n\().d[0]
        sub x9, x9, x11
        cmp x9, #\n
        b.ne 8f
        mov x9, v\n\().d[1]
        mvn x9, x9
        sub x9, x9, x11
        cmp x9, #\n
        b.ne 8f
        .endr
        mrs x9, fpcr
        cmp x9, x12
        b.ne 8f
        mrs x9, fpsr
        cmp x9, x13
        b.ne 8f
        "
    };
}

/// As the rest of the image doesn't expect odd rounding, and doesn't go in for flags.
macro_rules! tidy {
    () => {
        "msr fpcr, xzr\n msr fpsr, xzr"
    };
}

fn fpcr_of(seed: u64) -> u64 {
    // Rounding mode, flush to zero and default NaN.
    (seed >> 16 & 3) << 22 | 3 << 24
}

fn fpsr_of(seed: u64) -> u64 {
    // QC and NZCV.
    1 << 27 | (seed >> 16 & 0xf) << 28
}

/// Fills all of it, and checks it `iterations` times, over which anything may interrupt.
#[inline(never)]
fn spin_check(seed: u64, iterations: u64) -> bool {
    let ok: u64;
    // SAFETY: what's written is declared, and FP's control registers are left as they were found.
    unsafe {
        asm!(
            fill!(),
            "7:",
            check!(),
            "subs x10, x10, #1",
            "b.ne 7b",
            "mov x0, #1",
            "b 9f",
            "8:",
            "mov x0, #0",
            "9:",
            tidy!(),
            in("x11") seed, in("x12") fpcr_of(seed), in("x13") fpsr_of(seed),
            inout("x10") iterations => _,
            out("x0") ok, out("x9") _,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            out("v8") _, out("v9") _, out("v10") _, out("v11") _, out("v12") _, out("v13") _, out("v14") _, out("v15") _,
            out("v16") _, out("v17") _, out("v18") _, out("v19") _, out("v20") _, out("v21") _, out("v22") _, out("v23") _,
            out("v24") _, out("v25") _, out("v26") _, out("v27") _, out("v28") _, out("v29") _, out("v30") _, out("v31") _,
        );
    }
    ok != 0
}

/// Fills all of it, makes a system call straight from user mode, and checks all of it. A system
/// call isn't a function call to Rust's inline assembly: it mustn't lose anything at all.
#[inline(never)]
fn across_system_call(seed: u64, number: usize, a0: usize, a1: usize) -> bool {
    let ok: u64;
    // SAFETY: as for `spin_check`.
    unsafe {
        asm!(
            fill!(),
            "svc #0",
            check!(),
            "mov x0, #1",
            "b 9f",
            "8:",
            "mov x0, #0",
            "9:",
            tidy!(),
            in("x11") seed, in("x12") fpcr_of(seed), in("x13") fpsr_of(seed),
            in("x8") number, inlateout("x0") a0 => ok, in("x1") a1,
            lateout("x9") _,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            out("v8") _, out("v9") _, out("v10") _, out("v11") _, out("v12") _, out("v13") _, out("v14") _, out("v15") _,
            out("v16") _, out("v17") _, out("v18") _, out("v19") _, out("v20") _, out("v21") _, out("v22") _, out("v23") _,
            out("v24") _, out("v25") _, out("v26") _, out("v27") _, out("v28") _, out("v29") _, out("v30") _, out("v31") _,
        );
    }
    ok != 0
}

/// What a function call has to keep of FP, around a call that's expected to switch threads.
#[inline(never)]
fn across_call(seed: u64, f: extern "C" fn()) -> bool {
    let ok: u64;
    // SAFETY: as for `spin_check`. `f` follows the C ABI, so it keeps these registers, and x19 and
    // x20 which remember what they're to be compared with. x19 is off limits to operands.
    unsafe {
        asm!(
            "stp x19, x30, [sp, #-16]!",
            "mov x19, x11",
            "mov x20, x12",
            ".irp n, 8,9,10,11,12,13,14,15",
            "add x9, x19, #\\n",
            "fmov d\\n, x9",
            ".endr",
            "msr fpcr, x20",
            "blr x10",
            "mov x0, #0",
            ".irp n, 8,9,10,11,12,13,14,15",
            "fmov x9, d\\n",
            "sub x9, x9, x19",
            "cmp x9, #\\n",
            "b.ne 9f",
            ".endr",
            "mrs x9, fpcr",
            "cmp x9, x20",
            "b.ne 9f",
            "mov x0, #1",
            "9:",
            "ldp x19, x30, [sp], #16",
            "msr fpcr, xzr",
            inout("x11") seed => _, inout("x12") fpcr_of(seed) => _, inout("x10") f => _,
            out("x0") ok, out("x9") _, out("x20") _,
            clobber_abi("C"),
        );
    }
    ok != 0
}

/// What an interrupt handler or kernel thread might have left, for the next code to find.
#[inline(never)]
fn write_secret() {
    // SAFETY: what's written is declared. Its FPCR is left for the same reason.
    unsafe {
        asm!(
            "fmov d0, {secret}",
            "mov v0.d[1], {secret}",
            ".irp n, 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "mov v\\n\\().16b, v0.16b",
            ".endr",
            "msr fpcr, {fpcr}",
            "msr fpsr, {fpsr}",
            secret = in(reg) SECRET,
            fpcr = in(reg) 3u64 << 22,
            fpsr = in(reg) 0xf800_0000u64,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _, out("v7") _,
            out("v8") _, out("v9") _, out("v10") _, out("v11") _, out("v12") _, out("v13") _, out("v14") _, out("v15") _,
            out("v16") _, out("v17") _, out("v18") _, out("v19") _, out("v20") _, out("v21") _, out("v22") _, out("v23") _,
            out("v24") _, out("v25") _, out("v26") _, out("v27") _, out("v28") _, out("v29") _, out("v30") _, out("v31") _,
        );
    }
}

/// Whether all of it's still zero, as it starts, and none of it's anyone else's.
#[inline(never)]
fn all_zero() -> bool {
    let bits: u64;
    // SAFETY: only reads them.
    unsafe {
        asm!(
            "mrs {bits}, fpcr",
            "mrs {tmp}, fpsr",
            "orr {bits}, {bits}, {tmp}",
            ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "mov {tmp}, v\\n\\().d[0]",
            "orr {bits}, {bits}, {tmp}",
            "mov {tmp}, v\\n\\().d[1]",
            "orr {bits}, {bits}, {tmp}",
            ".endr",
            bits = out(reg) bits,
            tmp = out(reg) _,
        );
    }
    bits == 0
}

static INTERRUPTS: AtomicU32 = AtomicU32::new(0);

fn interrupt_uses_fp() {
    INTERRUPTS.fetch_add(1, SeqCst);
    write_secret();
}

extern "C" fn yield_once() {
    yield_now();
}

static KERNEL_FAILED: AtomicU32 = AtomicU32::new(0);
static STOP: UserData<AtomicBool> = UserData::new(AtomicBool::new(false));
const ROUNDS: u32 = 30;

/// Takes the CPU from whatever's running, again and again, and leaves its registers full of other
/// things. Waking on the timer's interrupt, it's a switch from an interrupt, every time.
fn disturb() {
    for _ in 0..ROUNDS {
        write_secret();
        sleep(1);
    }
    STOP.store(true, SeqCst);
}

hermes::thread!(DISTURB, stack = 4096, priority = 5, disturb);

/// Until everything meant to get in the way has finished doing so, however long that takes.
fn spin_until_stopped(seed: u64) -> bool {
    while !STOP.load(SeqCst) {
        if !spin_check(seed, 2_000) {
            return false;
        }
    }
    true
}

fn spin_kernel(seed: u64) {
    if !spin_until_stopped(seed) {
        KERNEL_FAILED.fetch_add(1, SeqCst);
    }
}

fn spin_a() {
    spin_kernel(0x10_0000);
}
fn spin_b() {
    spin_kernel(0x21_0000);
}
fn spin_c() {
    spin_kernel(0x32_0000);
}

hermes::thread!(SPIN_A, stack = 4096, priority = 20, spin_a);
hermes::thread!(SPIN_B, stack = 4096, priority = 20, spin_b);
hermes::thread!(SPIN_C, stack = 4096, priority = 20, spin_c);

fn yield_a() {
    for _ in 0..50 {
        if !across_call(0x40_0000, yield_once) {
            KERNEL_FAILED.fetch_add(1, SeqCst);
        }
    }
}
fn yield_b() {
    for _ in 0..50 {
        if !across_call(0x51_0000, yield_once) {
            KERNEL_FAILED.fetch_add(1, SeqCst);
        }
    }
}

hermes::thread!(YIELD_A, stack = 4096, priority = 20, yield_a);
hermes::thread!(YIELD_B, stack = 4096, priority = 20, yield_b);

static FRESH_FOUND_ZEROS: AtomicU32 = AtomicU32::new(0);

fn fresh() {
    if all_zero() {
        FRESH_FOUND_ZEROS.fetch_add(1, SeqCst);
    }
    // For the same thread, started again on the same stack.
    write_secret();
    yield_now();
}

hermes::thread!(FRESH, stack = 4096, priority = 2, fresh);

// User mode: the same, in several domains, with the kernel doing what it likes in between.
static USER_A: MemDomain = MemDomain::new();
static USER_B: MemDomain = MemDomain::new();
static USER_C: MemDomain = MemDomain::new();
static TEXT: [u8; 2] = *b".\n";

fn user_spin(seed: u64) {
    if !spin_until_stopped(seed) {
        user::exit(0xbad);
    }
}

fn user_spin_a() {
    user_spin(0x61_0000);
}
fn user_spin_b() {
    user_spin(0x72_0000);
}

hermes::user_thread!(U_SPIN_A, stack = 4096, domain = &USER_A, priority = 20, user_spin_a);
hermes::user_thread!(U_SPIN_B, stack = 4096, domain = &USER_B, priority = 20, user_spin_b);

/// What the kernel might do on a system call, which is its right, and has registers to do it with:
/// they're preempted too, and all the user's are still there afterwards.
fn system_call_uses_fp() {
    if !spin_check(0xb6_0000, 500) {
        KERNEL_FAILED.fetch_add(1, SeqCst);
    }
    write_secret();
}

fn user_system_calls() {
    let text = TEXT.as_ptr() as usize;
    for round in 0..200u64 {
        // Copies memory about, which is where the compiler goes for the vector registers.
        let write = across_system_call(0x83_0000 + (round << 16), user::sys::CONSOLE_WRITE, text, 2);
        let give_way = across_system_call(0x94_0000 + (round << 16), user::sys::YIELD, 0, 0);
        if !write || !give_way {
            user::exit(0xbad);
        }
    }
}

hermes::user_thread!(
    U_CALLS,
    stack = 4096,
    domain = &USER_A,
    priority = 20,
    user_system_calls
);

static WAKE: Semaphore = Semaphore::new(0, 1);
static WAKE_HANDLE: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

fn user_blocked() {
    let handle = WAKE_HANDLE.load(SeqCst);
    for round in 0..20u64 {
        if !across_system_call(
            0xa5_0000 + (round << 16),
            user::sys::SEM_TAKE,
            handle,
            user::WAIT_FOREVER,
        ) {
            user::exit(0xbad);
        }
    }
}

hermes::user_thread!(U_BLOCKED, stack = 4096, domain = &USER_C, priority = 2, user_blocked);

// First thing it does: no secrets. After a system call: none either, though the kernel's run.
fn user_fresh() {
    if !all_zero() {
        user::exit(1);
    }
    let _ = user::write(b"fresh\n");
    if !all_zero() {
        user::exit(2);
    }
    user::yield_now();
    if !all_zero() {
        user::exit(3);
    }
    let ticks = user::uptime_ticks();
    while user::uptime_ticks() < ticks + 3 {}
    if !all_zero() {
        user::exit(4);
    }
}

hermes::user_thread!(U_FRESH, stack = 4096, domain = &USER_B, priority = 20, user_fresh);

fn join(thread: &'static Thread) -> ThreadEnd {
    thread.join();
    thread.end().expect("the thread finished")
}

hermes::ktest! {
    fn state_survives_preemption_by_threads_and_interrupts_that_use_it() {
        irq::set_test_hook(Some(interrupt_uses_fp));
        INTERRUPTS.store(0, SeqCst);
        KERNEL_FAILED.store(0, SeqCst);
        STOP.store(false, SeqCst);
        DISTURB.start();
        SPIN_A.start();
        SPIN_B.start();
        SPIN_C.start();
        SPIN_A.join();
        SPIN_B.join();
        SPIN_C.join();
        DISTURB.join();
        irq::set_test_hook(None);
        assert_eq!(KERNEL_FAILED.load(SeqCst), 0);
        assert!(INTERRUPTS.load(SeqCst) > 0, "nothing interrupted the threads");
    }

    fn what_a_call_keeps_survives_switches() {
        KERNEL_FAILED.store(0, SeqCst);
        YIELD_A.start();
        YIELD_B.start();
        YIELD_A.join();
        YIELD_B.join();
        assert_eq!(KERNEL_FAILED.load(SeqCst), 0);
    }

    fn the_unit_is_only_on_for_who_used_it_last() {
        // Each of these has to get the unit back from the other, on every round.
        let before = fp_traps();
        KERNEL_FAILED.store(0, SeqCst);
        YIELD_A.start();
        YIELD_B.start();
        YIELD_A.join();
        YIELD_B.join();
        assert_eq!(KERNEL_FAILED.load(SeqCst), 0);
        assert!(fp_traps() - before >= 50, "only {} traps", fp_traps() - before);

        // And with no-one to get it back from, it isn't taken back.
        let key = Cpu::irq_lock();
        let _ = spin_check(1 << 16, 1);
        let before = fp_traps();
        for _ in 0..100 {
            let _ = spin_check(1 << 16, 1);
        }
        let traps = fp_traps() - before;
        Cpu::irq_unlock(key);
        assert_eq!(traps, 0);
    }

    fn a_new_thread_starts_with_nothing_in_it() {
        write_secret();
        FRESH_FOUND_ZEROS.store(0, SeqCst);
        FRESH.start();
        FRESH.join();
        FRESH.start();
        FRESH.join();
        assert_eq!(FRESH_FOUND_ZEROS.load(SeqCst), 2);
    }

    fn user_state_survives_preemption_by_threads_and_interrupts_that_use_it() {
        USER_A.add_data(&STOP).unwrap();
        USER_B.add_data(&STOP).unwrap();
        irq::set_test_hook(Some(interrupt_uses_fp));
        INTERRUPTS.store(0, SeqCst);
        STOP.store(false, SeqCst);
        DISTURB.start();
        U_SPIN_A.start();
        U_SPIN_B.start();
        let ends = [join(&U_SPIN_A), join(&U_SPIN_B)];
        DISTURB.join();
        irq::set_test_hook(None);
        assert_eq!(ends, [ThreadEnd::Exited(0), ThreadEnd::Exited(0)]);
        assert!(INTERRUPTS.load(SeqCst) > 0, "nothing interrupted the threads");
    }

    fn user_state_survives_every_system_call() {
        KERNEL_FAILED.store(0, SeqCst);
        irq::set_syscall_test_hook(Some(system_call_uses_fp));
        irq::set_test_hook(Some(interrupt_uses_fp));
        U_CALLS.start();
        let end = join(&U_CALLS);
        irq::set_test_hook(None);
        irq::set_syscall_test_hook(None);
        assert_eq!(end, ThreadEnd::Exited(0));
        assert_eq!(KERNEL_FAILED.load(SeqCst), 0);
    }

    fn user_state_survives_blocking_while_others_use_it() {
        USER_C.add_data(&WAKE_HANDLE).unwrap();
        WAKE_HANDLE.store(USER_C.grant_semaphore(&WAKE).unwrap(), SeqCst);
        U_BLOCKED.start();
        for _ in 0..20 {
            write_secret();
            sleep(1);
            write_secret();
            WAKE.give();
        }
        assert_eq!(join(&U_BLOCKED), ThreadEnd::Exited(0));
    }

    fn user_mode_sees_nothing_of_the_kernel_or_other_threads() {
        irq::set_test_hook(Some(interrupt_uses_fp));
        write_secret();
        irq::set_syscall_test_hook(Some(system_call_uses_fp));
        U_FRESH.start();
        let end = join(&U_FRESH);
        irq::set_syscall_test_hook(None);
        irq::set_test_hook(None);
        assert_eq!(end, ThreadEnd::Exited(0));
    }
}

hermes::ktest_main!("arm64_fp");
