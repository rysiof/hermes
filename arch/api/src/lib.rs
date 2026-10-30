//! The contract every architecture port implements.
#![no_std]

/// Result reported to whatever is hosting the image (QEMU, the simulator).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExitCode {
    Success,
    Failure,
}

/// One port of the kernel to a CPU architecture.
///
/// # Safety
/// Kernel soundness depends on implementations honouring each method's contract.
pub unsafe trait Arch {
    /// Ends the image. Never returns.
    fn exit(code: ExitCode) -> !;
    /// Writes one byte to the boot console, usable before any driver is up.
    fn early_putc(byte: u8);
}
