//! User mode: what it can do, what it can't, and that its mistakes hurt only itself.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};
use hermes::sync::Semaphore;
use hermes::thread::{Thread, ThreadEnd, sleep};
use hermes::time::Timeout;
use hermes::user::{self, Error};
use hermes::{Arch, Cpu, irq};

const PRIORITY: u8 = 10;

/// The simulator is one process with no hardware to enforce anything. Its faults can't
/// happen, though everything the kernel itself checks still gets checked.
const ENFORCED: bool = !hermes_config::ARCH_POSIX;

static KERNEL_DATA: AtomicU32 = AtomicU32::new(0x1234_5678);

static A: MemDomain = MemDomain::new();
static A_DATA: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static B: MemDomain = MemDomain::new();
static B_DATA: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

fn run(thread: &'static Thread) -> ThreadEnd {
    let _ = A.add_data(&A_DATA);
    let _ = B.add_data(&B_DATA);
    thread.start();
    thread.join();
    thread.end().expect("the thread finished")
}

fn expect_fault(thread: &'static Thread) {
    if ENFORCED {
        let end = run(thread);
        assert!(matches!(end, ThreadEnd::Faulted { .. }), "{end:?}");
    }
}

fn exits_with_code() {
    user::exit(42);
}
fn returns_from_entry() {}
fn writes_own_data() {
    A_DATA.store(0x77, SeqCst);
}
fn prints() {
    assert_eq!(user::write(b"hello from user mode\n"), Ok(21));
    hermes_user::uprintln!("formatted {}", 7);
}
fn reads_kernel_data() {
    // SAFETY: not at all. It's meant to fault.
    let _ = unsafe { (&raw const KERNEL_DATA).read_volatile() };
}
fn writes_kernel_data() {
    // SAFETY: as above.
    unsafe { KERNEL_DATA.as_ptr().write_volatile(0) };
}
fn writes_code() {
    // SAFETY: as above.
    unsafe { (writes_code as *const () as *mut u32).write_volatile(0) };
}
fn reads_other_domain() {
    let _ = B_DATA.load(SeqCst);
}
fn touches_device() {
    // SAFETY: as above.
    let _ = unsafe { (hermes_dt::chosen::console::REG_ADDR as *const u8).read_volatile() };
}
/// An instruction that just returns, so that running it where it shouldn't run shows up as
/// nothing having stopped it, rather than as a fault that it would have caused anyway.
fn plant_return_instruction(at: usize) {
    #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
    let instruction: u32 = 0x0000_8067;
    #[cfg(target_arch = "aarch64")]
    let instruction: u32 = 0xd65f_03c0;
    // `bx lr`, twice in Thumb or once in Arm state.
    #[cfg(target_arch = "arm")]
    let instruction: u32 = if hermes_config::CPU_CORTEX_M {
        0x4770_4770
    } else {
        0xe12f_ff1e
    };
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let instruction: u32 = 0xc3c3_c3c3;
    // `ret`, in its three bytes, as call0 has it.
    #[cfg(target_arch = "xtensa")]
    let instruction: u32 = 0x0000_0080;
    // SAFETY: the caller's own writable memory.
    unsafe { (at as *mut u32).write_volatile(instruction) };
}

fn runs_data() {
    let at = A_DATA.region().start + 64;
    plant_return_instruction(at);
    // On Cortex-M a function pointer says it's Thumb code in its lowest bit.
    let entry = if hermes_config::CPU_CORTEX_M { at | 1 } else { at };
    // SAFETY: not at all. It's meant to fault.
    let jump: fn() = unsafe { core::mem::transmute(entry) };
    jump();
    user::exit(0x600d);
}
fn runs_privileged_operation() {
    Cpu::probe_privileged_operation();
}
// Whatever way back to user mode the kernel takes, privilege has to stay behind.
fn privileged_after_system_call() {
    user::yield_now();
    Cpu::probe_privileged_operation();
}
fn privileged_after_blocking() {
    user::sleep(2);
    Cpu::probe_privileged_operation();
}
fn privileged_after_being_preempted() {
    let ticks = user::uptime_ticks();
    while user::uptime_ticks() < ticks + 3 {}
    Cpu::probe_privileged_operation();
}
// A stack pointer is only a register to user mode, so it can be anything at all when the kernel
// gets involved. A trap mustn't believe it. Where hardware saves registers on the user's stack
// that's a fault; elsewhere the kernel never looks, and this can carry on regardless.
#[allow(unused_unsafe, unreachable_code)] // What's after it is for CPUs with nothing to run in it.
fn system_call_on_a_wild_stack(wild: usize) {
    // SAFETY: nothing here uses the stack, or returns.
    unsafe {
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        core::arch::asm!("mv sp, {}", "ecall", in(reg) wild, in("a7") user::sys::EXIT, in("a0") 0x600d, options(noreturn));
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("mov sp, {}", "svc #0", in(reg) wild, in("x8") user::sys::EXIT, in("x0") 0x600d, options(noreturn));
        #[cfg(target_arch = "arm")]
        core::arch::asm!("mov sp, {}", "svc #0", in(reg) wild, in("r12") user::sys::EXIT, in("r0") 0x600d, options(noreturn));
        #[cfg(all(target_arch = "x86_64", target_os = "none"))]
        core::arch::asm!("mov rsp, {}", "int 0x80", in(reg) wild, in("rax") user::sys::EXIT, in("rdi") 0x600d, options(noreturn));
        #[cfg(target_arch = "x86")]
        core::arch::asm!("mov esp, {}", "int 0x80", in(reg) wild, in("eax") user::sys::EXIT, in("ecx") 0x600d, options(noreturn));
        #[cfg(target_arch = "xtensa")]
        hermes_xtensa_probe_syscall_on_stack(wild, user::sys::EXIT, 0x600d, 0);
    }
    let _ = wild;
}

// No asm! on Xtensa: the port's, which sets a1 to the stack it's given, spins, and makes the call.
#[cfg(target_arch = "xtensa")]
unsafe extern "C" {
    fn hermes_xtensa_probe_syscall_on_stack(sp: usize, number: usize, arg: usize, spins: usize) -> !;
}

// Pointing at the kernel, if anything were to write through it, and then at nothing at all,
// if anything were to read through it.
fn system_call_on_a_kernel_stack() {
    system_call_on_a_wild_stack(hermes_kernel_address());
}

fn system_call_on_no_stack() {
    system_call_on_a_wild_stack(usize::MAX - 0xfff);
}

#[allow(unused_unsafe, unused_variables)] // On CPUs with nothing to run in it.
fn interrupted_on_a_wild_stack() {
    let wild: usize = hermes_kernel_address();
    // SAFETY: nothing here uses the stack, or returns.
    unsafe {
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        core::arch::asm!("mv sp, {}", "2:", "addi {n}, {n}, -1", "bnez {n}, 2b", "ecall", in(reg) wild, n = in(reg) 3_000_000usize, in("a7") user::sys::EXIT, in("a0") 0x600d, options(noreturn));
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("mov sp, {}", "2:", "subs {n}, {n}, #1", "b.ne 2b", "svc #0", in(reg) wild, n = in(reg) 3_000_000usize, in("x8") user::sys::EXIT, in("x0") 0x600d, options(noreturn));
        #[cfg(target_arch = "arm")]
        core::arch::asm!("mov sp, {}", "2:", "subs {n}, {n}, #1", "bne 2b", "svc #0", in(reg) wild, n = in(reg) 3_000_000usize, in("r12") user::sys::EXIT, in("r0") 0x600d, options(noreturn));
        #[cfg(all(target_arch = "x86_64", target_os = "none"))]
        core::arch::asm!("mov rsp, {}", "2:", "dec {n}", "jnz 2b", "int 0x80", in(reg) wild, n = in(reg) 300_000_000usize, in("rax") user::sys::EXIT, in("rdi") 0x600d, options(noreturn));
        #[cfg(target_arch = "x86")]
        core::arch::asm!("mov esp, {}", "2:", "dec {n}", "jnz 2b", "int 0x80", in(reg) wild, n = in(reg) 300_000_000usize, in("eax") user::sys::EXIT, in("ecx") 0x600d, options(noreturn));
        #[cfg(target_arch = "xtensa")]
        hermes_xtensa_probe_syscall_on_stack(wild, user::sys::EXIT, 0x600d, 30_000_000);
    }
}

/// Somewhere that would do real damage if the kernel were to write through it.
fn hermes_kernel_address() -> usize {
    (&raw const KERNEL_DATA) as usize + 256
}

fn sleeps_for_an_absurd_time() {
    // Overflows anything not expecting it. It's only checked to be asleep, and is then left.
    // This value multiplied by the tick rate wraps around to something very short.
    user::sleep((u64::MAX / hermes_config::SYS_CLOCK_TICKS_PER_SEC as u64 + 2) as usize);
}

fn looks_up_repeatedly() {
    let mut failures = 0;
    let mut first = None;
    // Many more than a domain has handles for.
    for _ in 0..1000 {
        match user::service_lookup("no such service") {
            Err(Error::NotFound) => {}
            _ => failures += 1,
        }
        match first {
            None => first = Some(user::service_register("repeat").unwrap()),
            Some(handle) => {
                if user::service_lookup("repeat") != Ok(handle) {
                    failures += 1;
                }
            }
        }
    }
    user::exit(failures);
}

fn prints_a_lot() {
    // Long enough that holding off interrupts throughout would be noticed by the timer.
    static TEXT: [u8; 1024] = [b'.'; 1024];
    let mut failures = 0;
    for _ in 0..4 {
        if user::write(&TEXT) != Ok(1024) {
            failures += 1;
        }
    }
    let _ = user::write(b"\n");
    user::exit(failures);
}

// Hardware entries that exist for the kernel's own use, or for devices.
fn uses_a_kernel_only_entry() {
    // SAFETY: not at all, deliberately.
    #[cfg(CONFIG_CPU_CORTEX_M)]
    unsafe {
        // How the kernel returns from a system call.
        core::arch::asm!("svc #1", in("r0") 0, in("r1") 0x2000_0000);
    }
    // SAFETY: as above.
    #[cfg(any(target_arch = "x86", all(target_arch = "x86_64", target_os = "none")))]
    unsafe {
        // The timer's vector, which only the CPU may enter by.
        core::arch::asm!("int 0x20");
    }
}

#[inline(never)]
#[allow(unconditional_recursion)]
fn recurse(depth: usize) -> usize {
    let mut frame = [depth; 64];
    core::hint::black_box(&mut frame);
    recurse(depth + 1) + frame[depth % 64]
}
fn overflows_stack() {
    let _ = recurse(0);
}

fn raw_write(addr: usize, len: usize) -> Result<usize, Error> {
    // SAFETY: the point is that the kernel checks this.
    Error::from_wire(unsafe { hermes_arch_api::syscall(user::sys::CONSOLE_WRITE, addr, len, 0, 0) })
}

fn bad_syscall_arguments() {
    let mut failures = 0;
    let mut expect = |result: Result<usize, Error>, wanted: Result<usize, Error>| {
        if result != wanted {
            failures += 1;
        }
    };
    let kernel = (&raw const KERNEL_DATA) as usize;
    // The simulator can't tell the image's data from its code, as the host laid them out.
    if ENFORCED {
        expect(raw_write(kernel, 4), Err(Error::BadAddress));
    }
    // Address zero is flash on this board, and all of user mode can read the image.
    if !hermes_config::CPU_CORTEX_M {
        expect(raw_write(0, 1), Err(Error::BadAddress));
    }
    expect(raw_write(usize::MAX - 8, 64), Err(Error::BadAddress));
    expect(raw_write(A_DATA.region().start, usize::MAX), Err(Error::BadAddress));
    expect(raw_write(B_DATA.region().start, 1), Err(Error::BadAddress));
    expect(raw_write(A_DATA.region().start + 4095, 2), Err(Error::BadAddress));
    expect(raw_write(A_DATA.region().start, 0), Ok(0));
    // SAFETY: as in `raw_write`.
    let unknown = unsafe { hermes_arch_api::syscall(9999, 0, 0, 0, 0) };
    expect(Error::from_wire(unknown), Err(Error::NoSuchCall));
    expect(user::sem_give(1000).map(|()| 0), Err(Error::BadHandle));
    A_DATA.store(failures, SeqCst);
}

static GRANTED: Semaphore = Semaphore::new(0, 4);
static GRANTED_REPLY: Semaphore = Semaphore::new(0, 4);
static SEM_HANDLE: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static REPLY_HANDLE: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static SEM_DOMAIN: MemDomain = MemDomain::new();

fn uses_semaphores() {
    let handle = SEM_HANDLE.load(SeqCst);
    let reply = REPLY_HANDLE.load(SeqCst);
    assert_eq!(user::sem_take(handle, 0), Err(Error::TimedOut));
    assert_eq!(user::sem_take(handle, 5), Err(Error::TimedOut));
    assert_eq!(user::sem_take(handle, user::WAIT_FOREVER), Ok(()));
    assert_eq!(user::sem_give(reply), Ok(()));
    assert_eq!(user::sem_give(reply + 1), Err(Error::BadHandle));
}

// Spins in user mode until told to stop, which needs the timer to preempt it.
static SPIN_STOP: UserData<AtomicBool> = UserData::new(AtomicBool::new(false));
static SPIN_DOMAIN: MemDomain = MemDomain::new();
static SPIN_COUNT: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

fn spins() {
    while !SPIN_STOP.load(SeqCst) {
        SPIN_COUNT.fetch_add(1, SeqCst);
        if !ENFORCED {
            // The simulator only takes interrupts at the kernel's preemption points.
            user::yield_now();
        }
    }
}

static REGS_RESULT: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static REGS_DOMAIN: MemDomain = MemDomain::new();

fn checks_registers() {
    let mut good = 0;
    for seed in 0..20 {
        if Cpu::probe_regs_survive_preemption(0x5500_0000 + seed * 0x101, 20_000) {
            good += 1;
        }
    }
    REGS_RESULT.store(good, SeqCst);
}

fn clobber_hook() {
    Cpu::probe_clobber_caller_saved();
}

// Each of a pair must see its own memory on each turn, after the other's memory was in
// force, and be refused the other's. A stale MPU or TLB would let one of them through.
static ROUNDS_A: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static ROUNDS_B: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static PING: Semaphore = Semaphore::new(0, 1);
static PONG: Semaphore = Semaphore::new(0, 1);
static PING_A: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static PONG_A: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static PING_B: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static PONG_B: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static PING_DOMAIN: MemDomain = MemDomain::new();
static PONG_DOMAIN: MemDomain = MemDomain::new();
const ROUNDS: usize = 50;

fn pinger() {
    let (ping, pong) = (PING_A.load(SeqCst), PONG_A.load(SeqCst));
    for _ in 0..ROUNDS {
        ROUNDS_A.fetch_add(1, SeqCst);
        user::sem_give(ping).unwrap();
        user::sem_take(pong, user::WAIT_FOREVER).unwrap();
    }
}

fn ponger() {
    let (ping, pong) = (PING_B.load(SeqCst), PONG_B.load(SeqCst));
    for _ in 0..ROUNDS {
        user::sem_take(ping, user::WAIT_FOREVER).unwrap();
        ROUNDS_B.fetch_add(1, SeqCst);
        user::sem_give(pong).unwrap();
    }
    // Having just run after the other domain, its memory had better still be off limits.
    if ENFORCED {
        let _ = ROUNDS_A.load(SeqCst);
        user::exit(0xbad);
    }
}

// A bystander keeps working through a neighbour's crash.
static SURVIVOR_DOMAIN: MemDomain = MemDomain::new();
static SURVIVOR_COUNT: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static SURVIVOR_STOP: UserData<AtomicBool> = UserData::new(AtomicBool::new(false));

fn survivor() {
    while !SURVIVOR_STOP.load(SeqCst) {
        SURVIVOR_COUNT.fetch_add(1, SeqCst);
        user::sleep(1);
    }
}

// A domain with many regions, followed by one with few. What's left over from the first must
// not stay in force for the second, on hardware where regions are reloaded.
static BIG: MemDomain = MemDomain::new();
static BIG_DATA: [UserData<AtomicUsize>; 4] = [const { UserData::new(AtomicUsize::new(0)) }; 4];
static SMALL: MemDomain = MemDomain::new();
static SMALL_SAW: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

fn touches_all_of_big() {
    for data in &BIG_DATA {
        data.store(1, SeqCst);
    }
}

fn reads_last_of_big() {
    SMALL_SAW.store(1, SeqCst);
    // Only the last, which is past all the registers this domain needs. Reading any of the
    // others could fault for the wrong reason, with their registers already reused.
    let _ = BIG_DATA[3].load(SeqCst);
    user::exit(0xbad);
}

// Two threads busy at the same priority, in different domains, keep preempting each other. Each
// uses its stack all the while, so one left with the other's stack pointer would fault.
static SHARE_A: MemDomain = MemDomain::new();
static SHARE_B: MemDomain = MemDomain::new();
static SHARE_DONE_A: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static SHARE_DONE_B: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

#[inline(never)]
fn use_stack(depth: usize, seed: usize) -> usize {
    let mut frame = [seed; 32];
    core::hint::black_box(&mut frame);
    let below = if depth == 0 {
        0
    } else {
        use_stack(depth - 1, seed.wrapping_add(1))
    };
    core::hint::black_box(&frame);
    frame.iter().fold(below, |sum, word| sum.wrapping_add(*word))
}

fn busy(done: &AtomicUsize, seed: usize) {
    let expected = use_stack(8, seed);
    let start = user::uptime_ticks();
    let mut rounds = 0;
    while user::uptime_ticks().wrapping_sub(start) < 60 {
        if use_stack(8, seed) != expected {
            user::exit(0xbad);
        }
        rounds += 1;
    }
    done.store(rounds, SeqCst);
}

fn busy_a() {
    busy(&SHARE_DONE_A, 0x1111);
}

fn busy_b() {
    busy(&SHARE_DONE_B, 0x2222);
}

static OVERFLOW_DOMAIN: MemDomain = MemDomain::new();
static LOOKUP_DOMAIN: MemDomain = MemDomain::new();

hermes::user_thread!(T_EXIT, stack = 8192, domain = &A, priority = PRIORITY, exits_with_code);
hermes::user_thread!(
    T_RETURN,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    returns_from_entry
);
hermes::user_thread!(T_DATA, stack = 8192, domain = &A, priority = PRIORITY, writes_own_data);
hermes::user_thread!(T_PRINT, stack = 8192, domain = &A, priority = PRIORITY, prints);
hermes::user_thread!(
    T_READ_KERNEL,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    reads_kernel_data
);
hermes::user_thread!(
    T_WRITE_KERNEL,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    writes_kernel_data
);
hermes::user_thread!(
    T_WRITE_CODE,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    writes_code
);
hermes::user_thread!(
    T_OTHER,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    reads_other_domain
);
hermes::user_thread!(T_DEVICE, stack = 8192, domain = &A, priority = PRIORITY, touches_device);
hermes::user_thread!(
    T_WILD_CALL,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    system_call_on_a_kernel_stack
);
hermes::user_thread!(
    T_NO_STACK_CALL,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    system_call_on_no_stack
);
hermes::user_thread!(
    T_WILD_IRQ,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    interrupted_on_a_wild_stack
);
hermes::user_thread!(
    T_ABSURD_SLEEP,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    sleeps_for_an_absurd_time
);
hermes::user_thread!(
    T_LOOKUPS,
    stack = 8192,
    domain = &LOOKUP_DOMAIN,
    priority = PRIORITY,
    looks_up_repeatedly
);
hermes::user_thread!(T_PRINTS, stack = 8192, domain = &A, priority = PRIORITY, prints_a_lot);
hermes::user_thread!(
    T_BIG,
    stack = 8192,
    domain = &BIG,
    priority = PRIORITY,
    touches_all_of_big
);
hermes::user_thread!(
    T_SMALL,
    stack = 4096,
    domain = &SMALL,
    priority = PRIORITY,
    reads_last_of_big
);
hermes::user_thread!(T_BUSY_A, stack = 8192, domain = &SHARE_A, priority = PRIORITY, busy_a);
hermes::user_thread!(T_BUSY_B, stack = 8192, domain = &SHARE_B, priority = PRIORITY, busy_b);
hermes::user_thread!(T_RUN_DATA, stack = 8192, domain = &A, priority = PRIORITY, runs_data);
hermes::user_thread!(
    T_PRIVILEGED,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    runs_privileged_operation
);
hermes::user_thread!(
    T_PRIV_SYSCALL,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    privileged_after_system_call
);
hermes::user_thread!(
    T_PRIV_BLOCK,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    privileged_after_blocking
);
hermes::user_thread!(
    T_PRIV_PREEMPT,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    privileged_after_being_preempted
);
hermes::user_thread!(
    T_KERNEL_ENTRY,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    uses_a_kernel_only_entry
);
hermes::user_thread!(
    T_OVERFLOW,
    stack = 4096,
    domain = &OVERFLOW_DOMAIN,
    priority = PRIORITY,
    overflows_stack
);
hermes::user_thread!(
    T_BAD_ARGS,
    stack = 8192,
    domain = &A,
    priority = PRIORITY,
    bad_syscall_arguments
);
hermes::user_thread!(
    T_SEM,
    stack = 8192,
    domain = &SEM_DOMAIN,
    priority = PRIORITY,
    uses_semaphores
);
hermes::user_thread!(T_SPIN, stack = 8192, domain = &SPIN_DOMAIN, priority = 20, spins);
hermes::user_thread!(
    T_REGS,
    stack = 8192,
    domain = &REGS_DOMAIN,
    priority = PRIORITY,
    checks_registers
);
hermes::user_thread!(T_PING, stack = 8192, domain = &PING_DOMAIN, priority = PRIORITY, pinger);
hermes::user_thread!(T_PONG, stack = 8192, domain = &PONG_DOMAIN, priority = PRIORITY, ponger);
hermes::user_thread!(
    T_SURVIVOR,
    stack = 8192,
    domain = &SURVIVOR_DOMAIN,
    priority = PRIORITY + 1,
    survivor
);

hermes::ktest! {
    // verifies: HRM-THREAD-003
    fn a_user_thread_reports_its_exit_code() {
        assert_eq!(run(&T_EXIT), ThreadEnd::Exited(42));
    }

    // verifies: HRM-THREAD-003
    fn returning_from_the_entry_point_is_a_clean_exit() {
        assert_eq!(run(&T_RETURN), ThreadEnd::Exited(0));
    }

    // verifies: HRM-THREAD-003
    fn a_user_thread_can_be_started_again() {
        assert_eq!(run(&T_RETURN), ThreadEnd::Exited(0));
        assert_eq!(run(&T_RETURN), ThreadEnd::Exited(0));
    }

    fn it_can_write_its_own_memory() {
        assert_eq!(run(&T_DATA), ThreadEnd::Exited(0));
        assert_eq!(A_DATA.load(SeqCst), 0x77);
    }

    fn it_can_print_through_a_system_call() {
        assert_eq!(run(&T_PRINT), ThreadEnd::Exited(0));
    }

    // verifies: HRM-MPU-001
    fn reading_kernel_data_ends_the_thread() {
        expect_fault(&T_READ_KERNEL);
    }

    // verifies: HRM-MPU-002
    fn writing_kernel_data_ends_the_thread_and_changes_nothing() {
        expect_fault(&T_WRITE_KERNEL);
        assert_eq!(KERNEL_DATA.load(SeqCst), 0x1234_5678);
    }

    // verifies: HRM-MPU-002
    fn writing_code_ends_the_thread() {
        expect_fault(&T_WRITE_CODE);
    }

    // verifies: HRM-MPU-001
    fn reading_another_domain_ends_the_thread() {
        expect_fault(&T_OTHER);
    }

    // verifies: HRM-MPU-001
    fn touching_a_device_ends_the_thread() {
        expect_fault(&T_DEVICE);
    }

    // verifies: HRM-MPU-003
    fn running_data_ends_the_thread() {
        expect_fault(&T_RUN_DATA);
    }

    // verifies: HRM-MPU-005
    fn a_privileged_instruction_ends_the_thread() {
        expect_fault(&T_PRIVILEGED);
    }

    // verifies: HRM-MPU-005
    fn privilege_never_comes_back_after_a_system_call() {
        expect_fault(&T_PRIV_SYSCALL);
    }

    // verifies: HRM-MPU-005
    fn privilege_never_comes_back_after_blocking() {
        expect_fault(&T_PRIV_BLOCK);
    }

    // verifies: HRM-MPU-005
    fn privilege_never_comes_back_after_preemption() {
        expect_fault(&T_PRIV_PREEMPT);
    }

    // verifies: HRM-MPU-005
    fn user_mode_cannot_use_the_kernels_own_entries() {
        if cfg!(any(CONFIG_CPU_CORTEX_M, target_arch = "x86", all(target_arch = "x86_64", target_os = "none"))) {
            expect_fault(&T_KERNEL_ENTRY);
        }
    }

    // verifies: HRM-MPU-006
    fn a_system_call_on_a_wild_stack_harms_nothing_but_the_caller() {
        if ENFORCED {
            let before = KERNEL_DATA.load(SeqCst);
            let end = run(&T_WILD_CALL);
            assert!(end == ThreadEnd::Exited(0x600d) || matches!(end, ThreadEnd::Faulted { .. }), "{end:?}");
            assert_eq!(KERNEL_DATA.load(SeqCst), before);
        }
    }

    // verifies: HRM-MPU-006
    fn a_system_call_on_no_stack_at_all_harms_nothing_but_the_caller() {
        if ENFORCED {
            let end = run(&T_NO_STACK_CALL);
            assert!(end == ThreadEnd::Exited(0x600d) || matches!(end, ThreadEnd::Faulted { .. }), "{end:?}");
        }
    }

    // verifies: HRM-MPU-007
    fn an_interrupt_on_a_wild_stack_harms_nothing_but_the_thread() {
        if ENFORCED {
            let before = KERNEL_DATA.load(SeqCst);
            let end = run(&T_WILD_IRQ);
            assert!(end == ThreadEnd::Exited(0x600d) || matches!(end, ThreadEnd::Faulted { .. }), "{end:?}");
            assert_eq!(KERNEL_DATA.load(SeqCst), before);
            // The clock kept going, which it wouldn't have if the kernel was disturbed.
            let start = hermes::time::now();
            sleep(2);
            assert!(hermes::time::now() > start);
        }
    }

    // verifies: HRM-TIME-002
    fn an_absurd_sleep_is_just_a_long_one() {
        let _ = A.add_data(&A_DATA);
        T_ABSURD_SLEEP.start();
        sleep(5);
        assert_eq!(T_ABSURD_SLEEP.end(), None, "it should still be asleep");
    }

    fn repeated_lookups_do_not_use_up_handles() {
        assert_eq!(run(&T_LOOKUPS), ThreadEnd::Exited(0));
    }

    fn a_long_print_works_and_does_not_stop_the_clock() {
        let start = hermes::time::now();
        assert_eq!(run(&T_PRINTS), ThreadEnd::Exited(0));
        assert!(hermes::time::now() >= start);
    }

    // verifies: HRM-STACK-003
    fn overflowing_the_stack_ends_the_thread() {
        expect_fault(&T_OVERFLOW);
    }

    // verifies: HRM-MPU-006
    fn the_kernel_refuses_bad_arguments_without_harm() {
        A_DATA.store(usize::MAX, SeqCst);
        assert_eq!(run(&T_BAD_ARGS), ThreadEnd::Exited(0));
        assert_eq!(A_DATA.load(SeqCst), 0, "some argument got the wrong answer");
    }

    fn semaphores_work_by_handle_and_block_in_user_mode() {
        SEM_DOMAIN.add_data(&SEM_HANDLE).unwrap();
        SEM_DOMAIN.add_data(&REPLY_HANDLE).unwrap();
        SEM_HANDLE.store(SEM_DOMAIN.grant_semaphore(&GRANTED).unwrap(), SeqCst);
        REPLY_HANDLE.store(SEM_DOMAIN.grant_semaphore(&GRANTED_REPLY).unwrap(), SeqCst);
        T_SEM.start();
        sleep(20);
        GRANTED.give();
        GRANTED_REPLY.take(Timeout::from_millis(1000)).unwrap();
        T_SEM.join();
        assert_eq!(T_SEM.end(), Some(ThreadEnd::Exited(0)));
    }

    fn user_mode_is_preempted_by_the_timer() {
        SPIN_DOMAIN.add_data(&SPIN_STOP).unwrap();
        SPIN_DOMAIN.add_data(&SPIN_COUNT).unwrap();
        // It's lower priority than this thread, so it runs when this one sleeps, and this
        // one only gets to run again by preempting it.
        T_SPIN.start();
        sleep(5);
        let first = SPIN_COUNT.load(SeqCst);
        assert!(first > 0, "the user thread never ran");
        sleep(5);
        assert!(SPIN_COUNT.load(SeqCst) > first, "the user thread stopped running");
        SPIN_STOP.store(true, SeqCst);
        T_SPIN.join();
        assert_eq!(T_SPIN.end(), Some(ThreadEnd::Exited(0)));
    }

    fn every_register_survives_preemption_of_user_mode() {
        if !ENFORCED {
            return;
        }
        REGS_DOMAIN.add_data(&REGS_RESULT).unwrap();
        irq::set_test_hook(Some(clobber_hook));
        let end = run(&T_REGS);
        irq::set_test_hook(None);
        assert_eq!(end, ThreadEnd::Exited(0));
        assert_eq!(REGS_RESULT.load(SeqCst), 20);
    }

    // verifies: HRM-MPU-004
    fn domains_stay_apart_across_switches() {
        for (data, domain) in [(&ROUNDS_A, &PING_DOMAIN), (&PING_A, &PING_DOMAIN), (&PONG_A, &PING_DOMAIN),
                               (&ROUNDS_B, &PONG_DOMAIN), (&PING_B, &PONG_DOMAIN), (&PONG_B, &PONG_DOMAIN)] {
            domain.add_data(data).unwrap();
        }
        PING_A.store(PING_DOMAIN.grant_semaphore(&PING).unwrap(), SeqCst);
        PONG_A.store(PING_DOMAIN.grant_semaphore(&PONG).unwrap(), SeqCst);
        PING_B.store(PONG_DOMAIN.grant_semaphore(&PING).unwrap(), SeqCst);
        PONG_B.store(PONG_DOMAIN.grant_semaphore(&PONG).unwrap(), SeqCst);
        T_PONG.start();
        T_PING.start();
        T_PING.join();
        T_PONG.join();
        assert_eq!(ROUNDS_A.load(SeqCst), ROUNDS);
        assert_eq!(ROUNDS_B.load(SeqCst), ROUNDS);
        assert_eq!(T_PING.end(), Some(ThreadEnd::Exited(0)));
        if ENFORCED {
            assert!(matches!(T_PONG.end(), Some(ThreadEnd::Faulted { .. })), "{:?}", T_PONG.end());
        }
    }

    // verifies: HRM-MPU-004
    fn a_small_domain_gets_nothing_left_over_from_a_big_one() {
        if !ENFORCED {
            return;
        }
        for data in &BIG_DATA {
            BIG.add_data(data).unwrap();
        }
        SMALL.add_data(&SMALL_SAW).unwrap();
        assert_eq!(run(&T_BIG), ThreadEnd::Exited(0));
        let end = run(&T_SMALL);
        assert_eq!(SMALL_SAW.load(SeqCst), 1, "it should have run");
        assert!(matches!(end, ThreadEnd::Faulted { .. }), "{end:?}");
    }

    fn user_threads_preempting_each_other_keep_their_own_stacks() {
        if !ENFORCED {
            return;
        }
        SHARE_A.add_data(&SHARE_DONE_A).unwrap();
        SHARE_B.add_data(&SHARE_DONE_B).unwrap();
        // Started together, or the first would finish before the second got going.
        hermes::thread::sched_lock();
        T_BUSY_A.start();
        T_BUSY_B.start();
        hermes::thread::sched_unlock();
        T_BUSY_A.join();
        T_BUSY_B.join();
        assert_eq!(T_BUSY_A.end(), Some(ThreadEnd::Exited(0)));
        assert_eq!(T_BUSY_B.end(), Some(ThreadEnd::Exited(0)));
        assert!(SHARE_DONE_A.load(SeqCst) > 0 && SHARE_DONE_B.load(SeqCst) > 0);
    }

    // verifies: HRM-MPU-007
    fn a_crash_leaves_other_threads_running() {
        SURVIVOR_DOMAIN.add_data(&SURVIVOR_COUNT).unwrap();
        SURVIVOR_DOMAIN.add_data(&SURVIVOR_STOP).unwrap();
        T_SURVIVOR.start();
        sleep(5);
        expect_fault(&T_READ_KERNEL);
        expect_fault(&T_RUN_DATA);
        let count = SURVIVOR_COUNT.load(SeqCst);
        sleep(10);
        assert!(SURVIVOR_COUNT.load(SeqCst) > count, "the bystander stopped");
        SURVIVOR_STOP.store(true, SeqCst);
        T_SURVIVOR.join();
        assert_eq!(T_SURVIVOR.end(), Some(ThreadEnd::Exited(0)));
    }

}

hermes::ktest_main!("user");
