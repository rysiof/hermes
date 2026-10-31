//! A thread's floating point registers are its own: through preemption, through switching, through
//! system calls, and through interrupts that use them, and none of them reach a new user thread.
#![no_std]
#![no_main]

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};
use hermes::thread::{ThreadEnd, sleep, yield_now};
use hermes::user;
use hermes::{Arch, Cpu, irq};

/// The bits of FPSCR that are a thread's to set and that stay as they are: rounding mode and the
/// flags from comparing, which hold whatever the thread last put there.
const FPSCR_KEPT: u32 = 0xf0c0_0000;

extern "C" fn yield_once() {
    yield_now();
}

extern "C" fn do_nothing() {}

/// Fills every double register and FPSCR from `seed`, calls `between` however many times, and checks
/// what's meant to be left after each one. With `all`, every register, for what the caller is sure
/// doesn't touch them; otherwise only d8-d15, which are all a function has to preserve.
#[inline(never)]
fn registers_keep(seed: u32, iterations: u32, between: extern "C" fn(), all: bool) -> bool {
    let ok: u32;
    let fpscr = seed & FPSCR_KEPT;
    // SAFETY: only uses the FPU's registers, which are declared. d16-d31 can't be, as the target
    // doesn't have them, but nor does Rust's code use them. r4 keeps `all` and r5 the count, as
    // they're preserved by `between`, and r8 and r9 hold what's needed afterwards.
    unsafe {
        asm!(
            ".fpu neon",
            ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "add r0, r8, #\\n",
            "eor r1, r8, #\\n",
            "vmov d\\n, r0, r1",
            ".endr",
            "vmsr fpscr, {fpscr}",
            "2:",
            "blx {between}",
            "cmp r4, #0",
            "beq 3f",
            ".irp n, 0,1,2,3,4,5,6,7,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "vmov r0, r1, d\\n",
            "add r2, r8, #\\n",
            "cmp r0, r2",
            "bne 8f",
            "eor r2, r8, #\\n",
            "cmp r1, r2",
            "bne 8f",
            ".endr",
            "3:",
            ".irp n, 8,9,10,11,12,13,14,15",
            "vmov r0, r1, d\\n",
            "add r2, r8, #\\n",
            "cmp r0, r2",
            "bne 8f",
            "eor r2, r8, #\\n",
            "cmp r1, r2",
            "bne 8f",
            ".endr",
            "vmrs r0, fpscr",
            "and r0, r0, r9",
            "cmp r0, {fpscr}",
            "bne 8f",
            "subs r5, r5, #1",
            "bne 2b",
            "mov r0, #1",
            "b 9f",
            "8:",
            "mov r0, #0",
            "9:",
            fpscr = in(reg) fpscr,
            between = in(reg) between,
            in("r8") seed,
            in("r9") FPSCR_KEPT,
            inout("r4") u32::from(all) => _,
            inout("r5") iterations => _,
            out("r0") ok,
            out("r1") _, out("r2") _, out("r3") _, out("r12") _, out("lr") _,
            out("d0") _, out("d1") _, out("d2") _, out("d3") _, out("d4") _, out("d5") _, out("d6") _, out("d7") _,
            out("d8") _, out("d9") _, out("d10") _, out("d11") _, out("d12") _, out("d13") _, out("d14") _, out("d15") _,
        );
    }
    ok != 0
}

/// Fills every double register and FPSCR from `seed`, then spins checking them, with nothing but
/// being interrupted to disturb them.
#[inline(never)]
fn registers_survive_spinning(seed: u32, iterations: u32) -> bool {
    let ok: u32;
    let fpscr = seed & FPSCR_KEPT;
    // SAFETY: as in `registers_keep`.
    unsafe {
        asm!(
            ".fpu neon",
            ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "add r0, {seed}, #\\n",
            "eor r1, {seed}, #\\n",
            "vmov d\\n, r0, r1",
            ".endr",
            "vmsr fpscr, {fpscr}",
            "2:",
            ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "vmov r0, r1, d\\n",
            "add r2, {seed}, #\\n",
            "cmp r0, r2",
            "bne 8f",
            "eor r2, {seed}, #\\n",
            "cmp r1, r2",
            "bne 8f",
            ".endr",
            "vmrs r0, fpscr",
            "and r0, r0, {kept}",
            "cmp r0, {fpscr}",
            "bne 8f",
            "subs {count}, {count}, #1",
            "bne 2b",
            "mov r0, #1",
            "b 9f",
            "8:",
            "mov r0, #0",
            "9:",
            seed = in(reg) seed,
            fpscr = in(reg) fpscr,
            kept = in(reg) FPSCR_KEPT,
            count = inout(reg) iterations => _,
            out("r0") ok,
            out("r1") _, out("r2") _,
            out("d0") _, out("d1") _, out("d2") _, out("d3") _, out("d4") _, out("d5") _, out("d6") _, out("d7") _,
            out("d8") _, out("d9") _, out("d10") _, out("d11") _, out("d12") _, out("d13") _, out("d14") _, out("d15") _,
        );
    }
    ok != 0
}

/// Whether every double register and FPSCR's bits are zero.
#[inline(never)]
fn registers_are_clear() -> bool {
    let bits: u32;
    // SAFETY: only reads them.
    unsafe {
        asm!(
            ".fpu neon",
            "mov {bits}, #0",
            ".irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31",
            "vmov {low}, {high}, d\\n",
            "orr {bits}, {bits}, {low}",
            "orr {bits}, {bits}, {high}",
            ".endr",
            "vmrs {low}, fpscr",
            "and {low}, {low}, {kept}",
            "orr {bits}, {bits}, {low}",
            bits = out(reg) bits,
            low = out(reg) _,
            high = out(reg) _,
            kept = in(reg) FPSCR_KEPT,
        );
    }
    bits == 0
}

static FAILED: AtomicBool = AtomicBool::new(false);
static DONE: AtomicU32 = AtomicU32::new(0);

// Seeds are far apart, and their rounding modes differ.
fn spin_probe(seed: u32) {
    for _ in 0..10 {
        if !registers_survive_spinning(seed, 3_000) {
            FAILED.store(true, SeqCst);
        }
    }
    DONE.fetch_add(1, SeqCst);
}

fn preempted_a() {
    spin_probe(0x1000_0000);
}
fn preempted_b() {
    spin_probe(0x2040_0000);
}
fn preempted_c() {
    spin_probe(0x4080_0000);
}

hermes::thread!(PREEMPTED_A, stack = 4096, priority = 20, preempted_a);
hermes::thread!(PREEMPTED_B, stack = 4096, priority = 20, preempted_b);
hermes::thread!(PREEMPTED_C, stack = 4096, priority = 20, preempted_c);

fn switch_partner() {
    if !registers_keep(0x80c0_0000, 100, yield_once, false) {
        FAILED.store(true, SeqCst);
    }
}

hermes::thread!(SWITCH_PARTNER, stack = 4096, priority = 16, switch_partner);

static INTERRUPTS_SEEN: AtomicU32 = AtomicU32::new(0);

fn clobber_during_interrupts() {
    INTERRUPTS_SEEN.fetch_add(1, SeqCst);
    Cpu::probe_clobber_caller_saved();
}

static DOMAIN: MemDomain = MemDomain::new();
static USER_RESULT: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

/// A system call has to keep them all, as `hermes_arch_api::syscall` promises.
extern "C" fn system_call() {
    let _ = user::uptime_ticks();
}

fn user_keeps_registers() {
    let spun = registers_survive_spinning(0x1040_0000, 3_000);
    let called = registers_keep(0x2080_0000, 50, system_call, true);
    user::exit(usize::from(spun && called));
}

fn user_finds_registers_clear() {
    user::exit(usize::from(registers_are_clear()));
}

hermes::user_thread!(
    USER_KEEPS,
    stack = 8192,
    domain = &DOMAIN,
    priority = 12,
    user_keeps_registers
);
hermes::user_thread!(
    USER_CLEAR,
    stack = 8192,
    domain = &DOMAIN,
    priority = 5,
    user_finds_registers_clear
);

hermes::ktest! {
    fn floating_point_arithmetic_works_at_all() {
        let (a, b) = (core::hint::black_box(1.5f64), core::hint::black_box(2.25f64));
        assert_eq!(a * b + 1.0, 4.375);
    }

    fn registers_survive_a_voluntary_switch() {
        FAILED.store(false, SeqCst);
        SWITCH_PARTNER.start();
        assert!(registers_keep(0xc000_0000, 100, yield_once, false));
        SWITCH_PARTNER.join();
        assert!(!FAILED.load(SeqCst), "the partner lost some");
    }

    fn registers_survive_a_call_that_doesnt_switch() {
        assert!(registers_keep(0xd000_0000, 100, do_nothing, true));
    }

    fn registers_survive_preemption_by_each_other() {
        // Three threads below main's priority, sharing the CPU only through timer preemption, with
        // every interrupt trying to spoil them.
        irq::set_test_hook(Some(clobber_during_interrupts));
        FAILED.store(false, SeqCst);
        DONE.store(0, SeqCst);
        PREEMPTED_A.start();
        PREEMPTED_B.start();
        PREEMPTED_C.start();
        while DONE.load(SeqCst) < 3 {
            sleep(5);
        }
        irq::set_test_hook(None);
        assert!(!FAILED.load(SeqCst), "a register was corrupted by preemption");
    }

    fn registers_survive_interrupts_that_dont_switch() {
        irq::set_test_hook(Some(clobber_during_interrupts));
        INTERRUPTS_SEEN.store(0, SeqCst);
        let deadline = hermes::time::now() + hermes::time::millis_to_ticks(10_000);
        while INTERRUPTS_SEEN.load(SeqCst) < 50 {
            assert!(registers_survive_spinning(0x3000_0000, 1_000), "a register was corrupted");
            assert!(hermes::time::now() < deadline, "too few interrupts arrived");
        }
        irq::set_test_hook(None);
    }

    fn user_mode_has_its_own_through_preemption_and_system_calls() {
        irq::set_test_hook(Some(clobber_during_interrupts));
        let _ = DOMAIN.add_data(&USER_RESULT);
        USER_KEEPS.start();
        USER_KEEPS.join();
        irq::set_test_hook(None);
        assert_eq!(USER_KEEPS.end(), Some(ThreadEnd::Exited(1)));
    }

    fn a_new_user_thread_sees_nothing_of_anyone_elses() {
        // What's in the registers now is this thread's, and it's the last to use them.
        let _ = DOMAIN.add_data(&USER_RESULT);
        assert!(registers_keep(0xe000_0000, 1, do_nothing, true));
        USER_CLEAR.start();
        USER_CLEAR.join();
        assert_eq!(USER_CLEAR.end(), Some(ThreadEnd::Exited(1)));
    }
}

hermes::ktest_main!("fp");
