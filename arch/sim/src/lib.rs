//! The simulator port: the whole kernel as an ordinary host process.
//!
//! It's deterministic. Time is virtual, advancing with kernel activity and jumping
//! ahead when everything is idle, so a test that sleeps for an hour takes microseconds.
//! Interrupts aren't signals: they're delivered only at preemption points, which are
//! the moments a port would unmask them. A seed from `HERMES_SIM_SEED` varies when they
//! arrive, and replays exactly.
//!
//! The price is that a missing `irq_lock` around a critical section can't be found here,
//! and code spinning without calling into the kernel never gets interrupted. The QEMU
//! boards cover those.
#![no_std]

pub mod cache;

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering::Relaxed};
use hermes_arch_api::{
    Arch, Context, ExitCode, ResetKind, hermes_irq, hermes_irq_exit, hermes_pick_switch, hermes_thread_main,
};

global_asm!(
    r#"
    .text
    .global hermes_switch
hermes_switch:
    pushq %rbp
    pushq %rbx
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    movq %rsp, (%rdi)
    movq (%rsi), %rsp
    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbx
    popq %rbp
    ret

    # First run of a thread: r12 holds its argument.
    .global __thread_start
__thread_start:
    movq %r12, %rdi
    call {thread_entry}
    "#,
    thread_entry = sym thread_entry,
    options(att_syntax)
);

unsafe extern "C" {
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
    fn hermes_boot() -> !;
}

#[link(name = "c")]
unsafe extern "C" {
    fn write(fd: i32, buffer: *const u8, count: usize) -> isize;
    fn read(fd: i32, buffer: *mut u8, count: usize) -> isize;
    fn poll(fds: *mut PollFd, count: u64, timeout_ms: i32) -> i32;
    fn _exit(status: i32) -> !;
    fn getenv(name: *const core::ffi::c_char) -> *const core::ffi::c_char;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn memfd_create(name: *const core::ffi::c_char, flags: u32) -> i32;
    fn ftruncate(fd: i32, length: i64) -> i32;
    fn setenv(name: *const core::ffi::c_char, value: *const core::ffi::c_char, overwrite: i32) -> i32;
    fn unsetenv(name: *const core::ffi::c_char) -> i32;
    fn execv(path: *const core::ffi::c_char, argv: *const *const core::ffi::c_char) -> i32;
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    returned_events: i16,
}

const POLLIN: i16 = 1;
const STDIN: i32 = 0;

const HEAP_SIZE: usize = 64 * 1024 * 1024;
const PROT_READ_WRITE_EXEC: i32 = 1 | 2 | 4;
const MAP_PRIVATE_ANONYMOUS: i32 = 0x02 | 0x20;

/// The simulator has no linker script to leave RAM over, so the heap is mapped here. It's
/// executable because loaded modules run from it, and there's no MMU to do that properly.
pub fn heap_region() -> (*mut u8, usize) {
    // SAFETY: asks for fresh memory, with no address constraint.
    let memory = unsafe {
        mmap(
            core::ptr::null_mut(),
            HEAP_SIZE,
            PROT_READ_WRITE_EXEC,
            MAP_PRIVATE_ANONYMOUS,
            -1,
            0,
        )
    };
    assert!(memory as isize != -1, "sim: can't map the heap");
    (memory, HEAP_SIZE)
}

const PROT_READ_WRITE: i32 = 1 | 2;
const MAP_SHARED: i32 = 0x01;

/// Names the file descriptor holding retained RAM, for the process that replaces this one.
const RETAINED_FD_VARIABLE: &core::ffi::CStr = c"HERMES_SIM_RETAINED_FD";

static RETAINED: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static ARGV: AtomicPtr<*const core::ffi::c_char> = AtomicPtr::new(core::ptr::null_mut());

/// Retained RAM, on a machine whose reset is replacing the process, which loses all of its memory
/// the way a real machine's reset would lose its registers. The block is a file only in memory,
/// inherited across that, and shared so that it's up to date whenever the reset happens. A new
/// process that wasn't reset has no such file, and so gets zeroes, as a cold boot does.
pub fn retained_region(size: usize) -> *mut u8 {
    let existing = RETAINED.load(Relaxed);
    if !existing.is_null() {
        return existing;
    }
    // SAFETY: the name is NUL-terminated, and a result is a NUL-terminated string.
    let inherited = unsafe { getenv(RETAINED_FD_VARIABLE.as_ptr()) };
    let fd = if inherited.is_null() {
        create_retained_file(size)
    } else {
        // SAFETY: as above.
        let text = unsafe { core::ffi::CStr::from_ptr(inherited) };
        text.to_str()
            .ok()
            .and_then(|t| t.parse().ok())
            .expect("sim: bad retained fd")
    };
    // SAFETY: asks for fresh mapping of a file at least this long.
    let memory = unsafe { mmap(core::ptr::null_mut(), size, PROT_READ_WRITE, MAP_SHARED, fd, 0) };
    assert!(memory as isize != -1, "sim: can't map retained RAM");
    RETAINED.store(memory, Relaxed);
    memory
}

fn create_retained_file(size: usize) -> i32 {
    // SAFETY: the name is NUL-terminated. No MFD_CLOEXEC, as surviving exec is the point.
    let fd = unsafe { memfd_create(c"hermes-retained".as_ptr(), 0) };
    assert!(fd >= 0, "sim: can't make retained RAM");
    // SAFETY: an ordinary call on the file just made.
    let status = unsafe { ftruncate(fd, size as i64) };
    assert!(status == 0, "sim: can't size retained RAM");
    // Enough for an i32's digits and the NUL.
    let mut text = [0u8; 12];
    let mut at = text.len() - 1;
    let mut rest = fd;
    loop {
        at -= 1;
        text[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    // SAFETY: both strings are NUL-terminated, and nothing else is running to read the environment.
    let status = unsafe { setenv(RETAINED_FD_VARIABLE.as_ptr(), text[at..].as_ptr().cast(), 1) };
    assert!(status == 0, "sim: can't set the environment");
    fd
}

/// The host's entry point.
#[unsafe(no_mangle)]
extern "C" fn main(_argc: i32, argv: *mut *const core::ffi::c_char) -> i32 {
    ARGV.store(argv, Relaxed);
    // SAFETY: called once, as a port's reset path does, and never returns.
    unsafe { hermes_boot() }
}

/// Precompiled `core` refers to this. Unwinding never happens with `panic=abort`.
#[unsafe(no_mangle)]
extern "C" fn rust_eh_personality() {}

/// Precompiled `alloc` refers to this as well, for the same reason.
#[unsafe(no_mangle)]
extern "C" fn _Unwind_Resume() -> ! {
    // SAFETY: ends the process, which is all there is to do if this ever did run.
    unsafe { _exit(1) }
}

/// Lines below this are deliverable.
pub const NUM_LINES: u32 = 64;
pub const TIMER_LINE: u32 = 0;
pub const SOFT_LINE: u32 = 1;

static MASKED: AtomicBool = AtomicBool::new(true);
static PENDING: AtomicU64 = AtomicU64::new(0);
static ENABLED: AtomicU64 = AtomicU64::new(0);
static TICKS: AtomicU64 = AtomicU64::new(0);
static ALARM: AtomicU64 = AtomicU64::new(u64::MAX);
static STEPS: AtomicU64 = AtomicU64::new(0);
static RNG: AtomicU64 = AtomicU64::new(0);
static NESTED: AtomicBool = AtomicBool::new(false);
/// Which line standard input raises, or `NO_LINE`.
static STDIN_LINE: AtomicU32 = AtomicU32::new(NO_LINE);
/// Nothing more will ever come in, so it's not worth asking the host.
static STDIN_ENDED: AtomicBool = AtomicBool::new(false);

const NO_LINE: u32 = u32::MAX;

/// How many preemption points make up a tick of virtual time.
const STEPS_PER_TICK: u64 = 32;
/// How many pass between asking the host about standard input, as that takes a system call.
const STEPS_PER_STDIN_POLL: u64 = 32;

const IRQ_STACK_SIZE: usize = 256 * 1024;

#[repr(align(16))]
struct IrqStack(core::cell::UnsafeCell<[u8; IRQ_STACK_SIZE]>);

// SAFETY: only used by `run_on_irq_stack`, which never reenters.
unsafe impl Sync for IrqStack {}

static IRQ_STACK: IrqStack = IrqStack(core::cell::UnsafeCell::new([0; IRQ_STACK_SIZE]));

fn next_random() -> u64 {
    let mut x = RNG.load(Relaxed);
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    RNG.store(x, Relaxed);
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

fn seed_from_environment() {
    // SAFETY: the name is NUL-terminated, and a result is a NUL-terminated string.
    let text = unsafe { getenv(c"HERMES_SIM_SEED".as_ptr()) };
    if text.is_null() {
        return;
    }
    // SAFETY: as above.
    let text = unsafe { core::ffi::CStr::from_ptr(text) };
    let seed = text.to_str().ok().and_then(|t| t.parse::<u64>().ok()).unwrap_or(0);
    RNG.store(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, Relaxed);
}

/// Waits up to this long for standard input to have something to say, end included, and marks
/// its line pending if so. Input comes from outside, so unlike all else here it isn't deterministic,
/// though it arrives only at the same points as any other interrupt.
fn poll_stdin(timeout_ms: i32) {
    let line = STDIN_LINE.load(Relaxed);
    if line == NO_LINE || STDIN_ENDED.load(Relaxed) {
        return;
    }
    let mut fd = PollFd {
        fd: STDIN,
        events: POLLIN,
        returned_events: 0,
    };
    // SAFETY: passes one valid entry.
    if unsafe { poll(&mut fd, 1, timeout_ms) } > 0 {
        PENDING.fetch_or(1 << line, Relaxed);
    }
}

fn check_alarm() {
    let now = TICKS.load(Relaxed);
    if now >= ALARM.load(Relaxed) {
        ALARM.store(u64::MAX, Relaxed);
        PENDING.fetch_or(1 << TIMER_LINE, Relaxed);
    }
    // This runs at every preemption point, and hardly any image has anything here.
    let mut armed = DEVICE_TIMERS_ARMED.load(Relaxed);
    while armed != 0 {
        let line = armed.trailing_zeros();
        armed &= armed - 1;
        if now >= DEVICE_TIMERS[line as usize].load(Relaxed) {
            device_timer_cancel(line);
            PENDING.fetch_or(1 << line, Relaxed);
        }
    }
    if now >= WATCHDOG_AT.load(Relaxed) {
        watchdog_bite();
    }
}

/// What the kernel's own alarm can't see coming: what simulated devices are waiting for.
fn next_event() -> u64 {
    DEVICE_TIMERS
        .iter()
        .map(|timer| timer.load(Relaxed))
        .fold(ALARM.load(Relaxed).min(WATCHDOG_AT.load(Relaxed)), u64::min)
}

/// One kernel activity's worth of virtual time.
fn step() {
    if (STEPS.fetch_add(1, Relaxed) + 1).is_multiple_of(STEPS_PER_TICK) {
        TICKS.fetch_add(1, Relaxed);
    }
    check_alarm();
    if STEPS.load(Relaxed).is_multiple_of(STEPS_PER_STDIN_POLL) {
        poll_stdin(0);
    }
    // With a seed, sometimes deliver the timer early. The kernel must cope, since real
    // hardware can do the equivalent by racing with a reprogrammed alarm.
    if RNG.load(Relaxed) != 0 && next_random().is_multiple_of(8) {
        PENDING.fetch_or(1 << TIMER_LINE, Relaxed);
    }
}

fn take_deliverable() -> Option<u32> {
    let ready = PENDING.load(Relaxed) & ENABLED.load(Relaxed);
    if ready == 0 {
        return None;
    }
    let line = ready.trailing_zeros();
    PENDING.fetch_and(!(1 << line), Relaxed);
    Some(line)
}

extern "C" fn dispatch(line: usize) {
    // SAFETY: running on the interrupt stack with interrupts masked, as this requires.
    unsafe { hermes_irq(line) };
}

fn run_on_irq_stack(line: usize) {
    let top = (IRQ_STACK.0.get() as usize + IRQ_STACK_SIZE) & !15;
    // SAFETY: rbx is saved by hand because it can't be an asm operand, and holds the
    // old stack pointer across the call. The handler follows the C ABI on its own stack.
    unsafe {
        asm!(
            "push rbx",
            "mov rbx, rsp",
            "mov rsp, {top}",
            "call {dispatch}",
            "mov rsp, rbx",
            "pop rbx",
            top = in(reg) top,
            dispatch = sym dispatch,
            in("rdi") line,
            clobber_abi("C"),
        );
    }
}

/// A preemption point. Delivers whatever is pending, as hardware would on unmasking.
fn deliver() {
    if MASKED.load(Relaxed) || NESTED.load(Relaxed) {
        return;
    }
    step();
    while let Some(line) = take_deliverable() {
        MASKED.store(true, Relaxed);
        NESTED.store(true, Relaxed);
        run_on_irq_stack(line as usize);
        NESTED.store(false, Relaxed);
        // SAFETY: back on the interrupted stack with interrupts masked. May switch to
        // another thread; this resumes when the interrupted thread is rescheduled.
        unsafe { hermes_irq_exit() };
        MASKED.store(false, Relaxed);
    }
}

extern "C" fn thread_entry(arg: usize) -> ! {
    // A switch always happens with interrupts masked, and threads start unmasked.
    MASKED.store(false, Relaxed);
    deliver();
    // SAFETY: this is how a thread enters the kernel, once.
    unsafe { hermes_thread_main(arg) }
}

/// The simulated interrupt controller's operations.
pub fn line_enable(line: u32) {
    ENABLED.fetch_or(1 << line, Relaxed);
}

pub fn line_disable(line: u32) {
    ENABLED.fetch_and(!(1 << line), Relaxed);
}

pub fn line_raise(line: u32) {
    PENDING.fetch_or(1 << line, Relaxed);
}

/// The simulated timer's operations.
pub fn ticks() -> u64 {
    TICKS.load(Relaxed)
}

pub fn set_alarm(tick: u64) {
    ALARM.store(tick, Relaxed);
    check_alarm();
}

/// A simulated device's timer: raises `line` when the simulator's time gets to `tick`. A line has
/// one timer, and setting it replaces what was there.
pub fn device_timer_set(line: u32, tick: u64) {
    DEVICE_TIMERS[line as usize].store(tick, Relaxed);
    DEVICE_TIMERS_ARMED.fetch_or(1 << line, Relaxed);
    check_alarm();
}

pub fn device_timer_cancel(line: u32) {
    DEVICE_TIMERS[line as usize].store(u64::MAX, Relaxed);
    DEVICE_TIMERS_ARMED.fetch_and(!(1 << line), Relaxed);
    PENDING.fetch_and(!(1 << line), Relaxed);
}

static DEVICE_TIMERS: [AtomicU64; NUM_LINES as usize] = [const { AtomicU64::new(u64::MAX) }; NUM_LINES as usize];
static DEVICE_TIMERS_ARMED: AtomicU64 = AtomicU64::new(0);

/// What the simulated watchdog does when it expires.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WatchdogBite {
    /// As a reset does on this board. The next process can tell that this was why.
    ReplaceProcess,
    /// With a status that only this does, and which the test runner can see.
    EndProcess,
}

/// The status the process ends with, when that's the watchdog's way.
pub const WATCHDOG_EXIT_STATUS: i32 = 74;
const WATCHDOG_BITTEN_VARIABLE: &core::ffi::CStr = c"HERMES_SIM_WATCHDOG_BITTEN";

static WATCHDOG_AT: AtomicU64 = AtomicU64::new(u64::MAX);
static WATCHDOG_ENDS_PROCESS: AtomicBool = AtomicBool::new(false);

/// Starts or restarts the simulated watchdog, to expire when the simulator's time gets to `tick`.
pub fn watchdog_arm(tick: u64, bite: WatchdogBite) {
    WATCHDOG_ENDS_PROCESS.store(bite == WatchdogBite::EndProcess, Relaxed);
    WATCHDOG_AT.store(tick, Relaxed);
    check_alarm();
}

pub fn watchdog_disarm() {
    WATCHDOG_AT.store(u64::MAX, Relaxed);
}

/// True if the watchdog is what replaced the last process. Asking clears it, as a real status bit
/// is cleared, so it doesn't get blamed for later resets too.
pub fn watchdog_take_bitten() -> bool {
    // SAFETY: the name is NUL-terminated, and nothing else is running to use the environment.
    unsafe {
        let bitten = !getenv(WATCHDOG_BITTEN_VARIABLE.as_ptr()).is_null();
        unsetenv(WATCHDOG_BITTEN_VARIABLE.as_ptr());
        bitten
    }
}

/// The machine goes, with nothing told. This is where it's decided rather than in a driver, as the
/// point of a watchdog is that software that's gone wrong can't argue with it.
fn watchdog_bite() -> ! {
    if WATCHDOG_ENDS_PROCESS.load(Relaxed) {
        // SAFETY: ends the process.
        unsafe { _exit(WATCHDOG_EXIT_STATUS) }
    }
    // SAFETY: both strings are NUL-terminated, and nothing else is running to use the environment.
    let status = unsafe { setenv(WATCHDOG_BITTEN_VARIABLE.as_ptr(), c"1".as_ptr(), 1) };
    assert!(status == 0, "sim: can't set the environment");
    Cpu::reset(ResetKind::Warm)
}

/// Writes to the host's standard output.
pub fn console_write(byte: u8) {
    // SAFETY: passes a valid one-byte buffer. A failed write has nowhere to be reported.
    let _ = unsafe { write(1, &byte, 1) };
}

/// A byte from the host's standard input, if there's one to have.
pub fn console_read() -> Option<u8> {
    if STDIN_ENDED.load(Relaxed) {
        return None;
    }
    let mut fd = PollFd {
        fd: STDIN,
        events: POLLIN,
        returned_events: 0,
    };
    // SAFETY: passes one valid entry.
    if unsafe { poll(&mut fd, 1, 0) } <= 0 {
        return None;
    }
    let mut byte = 0;
    // SAFETY: passes a valid one-byte buffer. Being told it's ready means this won't block.
    match unsafe { read(STDIN, &mut byte, 1) } {
        1 => Some(byte),
        _ => {
            STDIN_ENDED.store(true, Relaxed);
            None
        }
    }
}

/// Which line to raise when there's something on standard input, if any.
pub fn console_rx_line(line: Option<u32>) {
    STDIN_LINE.store(line.unwrap_or(NO_LINE), Relaxed);
}

const SWITCH_REGS: usize = 6;
const R12_SLOT: usize = 3;
const RETURN_SLOT: usize = 6;

pub struct Cpu;

// SAFETY: runs on one host thread, so the relaxed atomics above are really plain state,
// and the assembly follows the contract described on each trait method.
unsafe impl Arch for Cpu {
    type IrqKey = bool;

    fn init() {
        hermes_arch_api::set_sim_syscall(hermes_arch_api::hermes_syscall as *const () as usize);
        seed_from_environment();
    }

    fn irq_lock() -> bool {
        MASKED.swap(true, Relaxed)
    }

    fn irq_unlock(key: bool) {
        MASKED.store(key, Relaxed);
        deliver();
    }

    fn irq_enable() {
        Self::irq_unlock(false);
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let sp = (stack_top as usize & !15) - (SWITCH_REGS + 1) * size_of::<usize>();
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            frame.write_bytes(0, SWITCH_REGS + 1);
            frame.add(R12_SLOT).write(arg);
            frame.add(RETURN_SLOT).write(__thread_start as *const () as usize);
        }
        Context { sp }
    }

    /// There's no user mode to enter: this only moves to the thread's other stack. A second
    /// argument says where system calls go, which is what a loaded module's start code needs.
    unsafe fn enter_user(pc: usize, arg: usize, user_sp: usize, _kernel_sp: usize) -> ! {
        // SAFETY: `pc` is a function following the C ABI, which never returns, and the stack
        // is aligned as the ABI requires at a call.
        unsafe {
            asm!(
                "mov rsp, {user_sp}",
                "call {pc}",
                "ud2",
                pc = in(reg) pc,
                user_sp = in(reg) user_sp,
                in("rdi") arg,
                in("rsi") hermes_arch_api::hermes_syscall as *const () as usize,
                options(noreturn),
            )
        }
    }

    fn set_kernel_stack(_kernel_sp: usize) {}

    fn sync_icache(_start: usize, _size: usize) {}

    fn probe_privileged_operation() {}

    fn reschedule() {
        let mut pair = [core::ptr::null_mut(); 2];
        // SAFETY: interrupts are masked per this method's contract, and the kernel
        // returns contexts that outlive the switch.
        unsafe {
            if hermes_pick_switch(&mut pair) {
                hermes_switch(pair[0], pair[1]);
            }
        }
    }

    /// Everything is idle, so jump to the next event. With none, nothing can ever
    /// happen again, which on real hardware would be a silent hang.
    fn idle_wait() {
        if PENDING.load(Relaxed) & ENABLED.load(Relaxed) == 0 {
            // Input is the one event that takes real time. With something else due it's only looked
            // at in passing, since virtual time doesn't wait for anything.
            poll_stdin(if next_event() == u64::MAX { -1 } else { 0 });
        }
        if PENDING.load(Relaxed) & ENABLED.load(Relaxed) == 0 {
            let event = next_event();
            assert!(
                event != u64::MAX,
                "sim: idle with no pending event, so nothing can run again"
            );
            TICKS.fetch_max(event, Relaxed);
            check_alarm();
        }
        // Lets the interrupt in, then masks again as the contract requires.
        MASKED.store(false, Relaxed);
        deliver();
        MASKED.store(true, Relaxed);
    }

    fn cycle_count() -> u64 {
        STEPS.load(Relaxed)
    }

    fn exit(code: ExitCode) -> ! {
        let status = match code {
            ExitCode::Success => 0,
            ExitCode::Failure => 1,
        };
        // SAFETY: ends the process.
        unsafe { _exit(status) }
    }

    /// Replaces the process with a fresh copy of itself, so all its memory starts over, with the
    /// same process ID, the same output and only retained RAM carried across. Both kinds are the
    /// same here: what makes a cold reboot cold is the kernel wiping that RAM.
    fn reset(_kind: ResetKind) -> ! {
        // SAFETY: the path is NUL-terminated, and `argv` is what the host started this with.
        unsafe { execv(c"/proc/self/exe".as_ptr(), ARGV.load(Relaxed)) };
        panic!("sim: can't replace the process");
    }

    /// A process just ends.
    fn power_off() -> ! {
        Self::exit(ExitCode::Success)
    }

    fn probe_regs_survive_preemption(_seed: usize, _iterations: usize) -> bool {
        unimplemented!("nothing preempts asynchronously here, so the probe has no meaning")
    }

    fn probe_clobber_caller_saved() {}

    fn probe_regs_survive_switch(_seed: usize, _f: extern "C" fn()) -> bool {
        unimplemented!("the conformance suite doesn't run on the simulator")
    }
}
