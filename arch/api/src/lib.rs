//! The contract every architecture port implements.
//!
//! Besides implementing [`Arch`], a port calls back into the kernel through the
//! `extern "C"` functions declared here, which the kernel defines:
//!
//! - Its trap path runs [`hermes_irq`] on the interrupt stack, then
//!   [`hermes_irq_exit`] back on the interrupted stack.
//! - Its [`Arch::reschedule`] asks [`hermes_pick_switch`] what to do at the moment
//!   the switch happens, not earlier. An interrupt may arrive between a thread
//!   deciding to reschedule and the switch taking place (on Cortex-M it always
//!   can), so a from/to pair chosen in advance could be stale.
//! - Its trap path runs [`hermes_syscall`] for a system call from user mode, on the
//!   thread's kernel stack with interrupts enabled, and [`hermes_user_fault`] for any
//!   other exception taken from user mode.
#![no_std]

pub mod atomic;
pub mod cache;

/// Result reported to whatever is hosting the image (QEMU, the simulator).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExitCode {
    Success,
    Failure,
}

/// What sort of reset to ask the machine for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResetKind {
    /// Restarts the CPU and devices, and RAM stays as it is.
    Warm,
    /// As close to a power cycle as the board can do. RAM may or may not survive.
    Cold,
}

/// Saved state of a thread that isn't running. Everything else is on its stack.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Context {
    pub sp: usize,
}

impl Context {
    pub const fn empty() -> Self {
        Self { sp: 0 }
    }
}

unsafe extern "C" {
    /// Handles an interrupt. `cause` is meaningful to the interrupt controller
    /// driver, and runs with interrupts masked on the interrupt stack.
    pub fn hermes_irq(cause: usize);
    /// Called once the interrupted stack is current again; may switch threads.
    pub fn hermes_irq_exit();
    /// Picks the next thread. Returns true and fills `out` with the from and to
    /// contexts if a switch is due. Interrupts must be masked.
    pub fn hermes_pick_switch(out: *mut [*mut Context; 2]) -> bool;
    /// Where a new thread starts, with interrupts enabled.
    pub fn hermes_thread_main(arg: usize) -> !;
    /// With `CONFIG_SMP`: where a CPU started by [`Arch::start_cpu`] goes, in the kernel's mode with
    /// interrupts masked, on the stack it was given, with its MMU if any set up as the first CPU's was.
    pub fn hermes_secondary_main() -> !;
    /// An unrecoverable CPU exception.
    pub fn hermes_fatal(cause: usize, address: usize) -> !;
    /// A system call from user mode. Returns the value to hand back.
    pub fn hermes_syscall(number: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> usize;
    /// A CPU exception caused by user mode, reported where no interrupt can come in: with them
    /// masked, or in an exception more urgent than any. The thread is finished. Doesn't return on
    /// ports that switch here; on those that defer the switch (see [`Arch::reschedule`]) it returns
    /// to the port, which must then let the switch happen without touching the thread's user state
    /// again. Interrupts may come before it does.
    pub fn hermes_user_fault(cause: usize, address: usize);
    /// With `CONFIG_DEMAND_PAGING`: a fault that the page tables could have caused, at `address`,
    /// reported with interrupts masked on the stack of the thread that faulted, with everything the
    /// access needs to be tried again saved. Returns true, masked again, once it can be. False leaves
    /// it to be reported as any other fault would be.
    pub fn hermes_page_fault(address: usize, flags: usize) -> bool;
    /// With `CONFIG_GDBSTUB`: a breakpoint or a step in the kernel, with every register at `frame`, in the
    /// order of the port's `gdb::LAYOUT`, and interrupts masked. The port restores them from the frame
    /// when it returns, as GDB has left them. Called from assembly only.
    pub fn hermes_gdbstub_trap(frame: *mut u32);
}

/// See [`hermes_page_fault`]: the access was a write, as far as the hardware says.
pub const FAULT_WRITE: usize = 1 << 0;
/// It was an instruction fetch.
pub const FAULT_EXECUTE: usize = 1 << 1;
/// It was made from user mode.
pub const FAULT_USER: usize = 1 << 2;
/// Interrupts were enabled when it happened.
pub const FAULT_INTERRUPTS_ON: usize = 1 << 3;

/// Makes a system call. Unlike everything else here this runs in user mode, so it can
/// only be an instruction that traps, and needs nothing from the kernel to link.
///
/// # Safety
/// The kernel checks every argument, so what the call does depends only on its number and
/// arguments, but a call such as "exit" doesn't return, and the compiler isn't told that.
#[inline(always)]
pub unsafe fn syscall(number: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> usize {
    let result: usize;
    // Ports with no user mode, so nothing to call from. Stable Rust has no `asm!` for these either.
    #[cfg(any(
        target_arch = "mips",
        target_arch = "sparc",
        all(target_arch = "riscv32", not(target_has_atomic = "ptr"))
    ))]
    {
        let _ = (number, a0, a1, a2, a3);
        result = usize::MAX;
    }
    #[cfg(any(all(target_arch = "riscv32", target_has_atomic = "ptr"), target_arch = "riscv64"))]
    // SAFETY: traps to the kernel, which preserves every register but the result.
    unsafe {
        core::arch::asm!("ecall", inlateout("a0") a0 => result, in("a1") a1, in("a2") a2, in("a3") a3, in("a7") number)
    };
    #[cfg(target_arch = "aarch64")]
    // SAFETY: as above.
    unsafe {
        core::arch::asm!("svc #0", inlateout("x0") a0 => result, in("x1") a1, in("x2") a2, in("x3") a3, in("x8") number)
    };
    // Thumb-1 can't name r12 here, and a chip with only that has no MPU, so no user mode to call from.
    #[cfg(all(target_arch = "arm", not(target_has_atomic = "ptr")))]
    {
        let _ = (number, a0, a1, a2, a3);
        result = usize::MAX;
    }
    #[cfg(all(target_arch = "arm", target_has_atomic = "ptr"))]
    // SAFETY: as above. r12 is one of the registers hardware saves on the user stack.
    unsafe {
        core::arch::asm!("svc #0", inlateout("r0") a0 => result, in("r1") a1, in("r2") a2, in("r3") a3, in("r12") number)
    };
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    // SAFETY: as above.
    unsafe {
        core::arch::asm!("int 0x80", inlateout("rax") number => result, in("rdi") a0, in("rsi") a1, in("rdx") a2, in("r10") a3)
    };
    // esi and ebp can't be named, so the arguments are in what can be. The trap path keeps all of them.
    #[cfg(target_arch = "x86")]
    // SAFETY: as above.
    unsafe {
        core::arch::asm!("int 0x80", inlateout("eax") number => result, in("ecx") a0, in("edx") a1, in("ebx") a2, in("edi") a3)
    };
    // No asm! here, so it's a function of two instructions, `syscall` and `ret`: see xtensa_syscall.s.
    #[cfg(target_arch = "xtensa")]
    // SAFETY: as above, and the function follows the call0 ABI, with the result where it has it.
    unsafe {
        result = hermes_xtensa_syscall(number, a0, a1, a2, a3)
    };
    // The simulator has no user mode to trap out of, just a call, set up by `set_sim_syscall`.
    #[cfg(all(target_arch = "x86_64", not(target_os = "none")))]
    // SAFETY: only ever set to the kernel's `hermes_syscall`.
    unsafe {
        let entry: unsafe extern "C" fn(usize, usize, usize, usize, usize) -> usize =
            core::mem::transmute(SIM_SYSCALL.load(core::sync::atomic::Ordering::Relaxed));
        result = entry(number, a0, a1, a2, a3)
    };
    result
}

#[cfg(target_arch = "xtensa")]
#[link(name = "hermes_xtensa_syscall", kind = "static")]
unsafe extern "C" {
    fn hermes_xtensa_syscall(number: usize, a0: usize, a1: usize, a2: usize, a3: usize) -> usize;
}

#[cfg(all(target_arch = "x86_64", not(target_os = "none")))]
static SIM_SYSCALL: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Tells [`syscall`] where the kernel is, on the simulator. The kernel calls this for threads
/// in the image, and a loaded module for itself: it has its own copy of this code, and can't
/// find the kernel's by name. Does nothing elsewhere.
pub fn set_sim_syscall(_entry: usize) {
    #[cfg(all(target_arch = "x86_64", not(target_os = "none")))]
    SIM_SYSCALL.store(_entry, core::sync::atomic::Ordering::Relaxed);
}

/// One port of the kernel to a CPU architecture.
///
/// # Safety
/// Kernel soundness depends on implementations honouring each method's contract.
pub unsafe trait Arch {
    /// Interrupt mask state returned by [`Arch::irq_lock`].
    type IrqKey: Copy;

    /// One-time CPU setup: exception vectors and so on. Interrupts stay masked.
    fn init();

    /// Which CPU this is, numbered from 0 as `CONFIG_MP_MAX_NUM_CPUS` counts them. Only worth asking with
    /// interrupts masked, or a thread may be elsewhere by the time it has the answer.
    #[inline(always)]
    fn cpu_id() -> usize {
        0
    }

    /// With `CONFIG_SMP`: gets CPU `cpu` going, at [`hermes_secondary_main`] with `stack_top` as its
    /// stack, and doesn't wait for it to get there. False if the machine says it can't.
    fn start_cpu(_cpu: usize, _stack_top: *mut u8) -> bool {
        false
    }

    /// With `CONFIG_SMP`: as [`Arch::init`], for each CPU after the first, which has run that.
    fn init_secondary() {}

    /// Masks interrupts and returns the previous state. Nests.
    fn irq_lock() -> Self::IrqKey;
    /// Restores the state returned by the matching [`Arch::irq_lock`].
    fn irq_unlock(key: Self::IrqKey);
    /// Unmasks interrupts unconditionally. Used once, at the end of boot.
    fn irq_enable();

    /// Sets up a stack so that switching to it enters [`hermes_thread_main`].
    /// `stack_top` is the high end of the stack and need not be aligned.
    fn init_context(stack_top: *mut u8, arg: usize) -> Context;

    /// With interrupts masked: performs any switch [`hermes_pick_switch`] asks for.
    /// Returns once this thread runs again, with interrupts masked. From interrupt
    /// context the switch may be deferred until the interrupt unwinds.
    fn reschedule();

    /// Leaves the kernel for good, at `pc` in user mode with `arg` as its first argument and
    /// `user_sp` as its stack. Traps from there run on the stack ending at `kernel_sp`.
    /// Called on that same stack, by a new thread.
    ///
    /// # Safety
    /// The memory protection for this thread must already be active.
    unsafe fn enter_user(pc: usize, arg: usize, user_sp: usize, kernel_sp: usize) -> !;

    /// With interrupts masked: the thread about to run is a user thread, whose traps run
    /// on the stack ending at `kernel_sp`.
    fn set_kernel_stack(kernel_sp: usize);

    /// With interrupts masked, when switching to a thread: `lowest` is the lowest address the thread
    /// may keep anything on its stack, or 0 if nothing is known. For hardware that can stop a thread
    /// running off its stack before the damage is done, for which going further is a fatal exception.
    fn set_stack_limit(_lowest: usize) {}

    /// Makes instructions just written to memory executable.
    fn sync_icache(start: usize, size: usize);

    /// With interrupts masked: waits until an interrupt is pending or has been
    /// serviced. Must not lose one that arrived just before the call. Returns with
    /// interrupts masked.
    fn idle_wait();

    /// A free-running count of CPU or timer cycles, for measurement only.
    fn cycle_count() -> u64;

    /// Ends the image. Never returns.
    fn exit(code: ExitCode) -> !;

    /// Resets the machine, by whatever means it really has, so that the image starts again from
    /// its reset vector. Never returns.
    fn reset(kind: ResetKind) -> !;

    /// Turns the machine off, by whatever means it really has. Never returns. If the machine has
    /// no way to do that, this ends the image with a failure, rather than pretending.
    fn power_off() -> !;

    /// Starts another image at `entry`, as a bootloader does once it's put one in memory: interrupts
    /// masked, and the CPU as near as it can be to how reset leaves it, with what's been written to
    /// memory there for the new image to fetch. With interrupts masked, and every line disabled.
    /// A port that can't ends the image with a failure.
    ///
    /// # Safety
    /// `entry` has to be the entry point of a whole image, already in memory, that expects to start
    /// as it would from reset. Nothing of this image is used again.
    unsafe fn boot_image(_entry: usize) -> ! {
        Self::exit(ExitCode::Failure)
    }

    /// Zephyr's target code for a core dump of this CPU, as `enum coredump_tgt_code` has it, or 0 where
    /// Zephyr's core dumps have none.
    fn coredump_target() -> u16 {
        0
    }

    /// With `CONFIG_DEBUG_COREDUMP`: the registers the port saved on its way to [`hermes_fatal`],
    /// copied into `out` as Zephyr's architecture block for the target lays them out. Returns the
    /// block's version and length, or `None` if nothing was saved, as after a panic, or the port
    /// doesn't save them.
    fn coredump_registers(_out: &mut [u8]) -> Option<(u16, usize)> {
        None
    }

    /// Conformance probe: fills every general register with a pattern derived from
    /// `seed`, spins for `iterations` checking them, and reports whether they
    /// survived. Anything that interrupts this must restore all of them.
    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool;

    /// Conformance probe: overwrites every register a handler is allowed to clobber.
    /// Run during interrupts, this makes a trap path that forgets one fail reliably,
    /// rather than only if the compiler happened to use that register in a handler.
    fn probe_clobber_caller_saved();

    /// Conformance probe: does something only the kernel may do. In user mode, this traps.
    fn probe_privileged_operation();

    /// Conformance probe: fills every callee-saved register, calls `f`, and reports
    /// whether they survived the call, which is expected to switch threads.
    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool;
}
