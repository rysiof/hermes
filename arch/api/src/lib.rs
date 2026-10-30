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
#![no_std]

/// Result reported to whatever is hosting the image (QEMU, the simulator).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExitCode {
    Success,
    Failure,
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
    /// An unrecoverable CPU exception.
    pub fn hermes_fatal(cause: usize, address: usize) -> !;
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

    /// With interrupts masked: waits until an interrupt is pending or has been
    /// serviced. Must not lose one that arrived just before the call. Returns with
    /// interrupts masked.
    fn idle_wait();

    /// A free-running count of CPU or timer cycles, for measurement only.
    fn cycle_count() -> u64;

    /// Ends the image. Never returns.
    fn exit(code: ExitCode) -> !;

    /// Conformance probe: fills every general register with a pattern derived from
    /// `seed`, spins for `iterations` checking them, and reports whether they
    /// survived. Anything that interrupts this must restore all of them.
    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool;

    /// Conformance probe: overwrites every register a handler is allowed to clobber.
    /// Run during interrupts, this makes a trap path that forgets one fail reliably,
    /// rather than only if the compiler happened to use that register in a handler.
    fn probe_clobber_caller_saved();

    /// Conformance probe: fills every callee-saved register, calls `f`, and reports
    /// whether they survived the call, which is expected to switch threads.
    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool;
}
