//! CPU operations by the firmware beneath the kernel, Zephyr's `PM_CPU_OPS` and its `pm_cpu_on`,
//! `pm_cpu_off` and `pm_system_reset`: one interface, with each way of asking behind it.
//!
//! - `PM_CPU_OPS_PSCI`: Arm's PSCI, by `hvc` or `smc` as the devicetree's `arm,psci-0.2` node's
//!   `method` says, on AArch64 and on 32-bit Arm.
//! - `PM_CPU_OPS_SBI`: RISC-V's SBI, under firmware such as OpenSBI, with the kernel in supervisor mode:
//!   the HSM extension starts and stops harts, and SRST resets and turns off the machine.
//!
//! The ports call this for their `start_cpu`, `reset` and `power_off`, so there is one place that says
//! how each machine is asked. See §7.72 of docs/DESIGN.md.
//!
//! ```ignore
//! // SAFETY: `entry` is the port's code for a CPU it starts, and `stack_top` a stack only that CPU uses.
//! unsafe { hermes_pm_cpu_ops::cpu_on(1, entry, stack_top) }?;
//! hermes_pm_cpu_ops::system_reset(false);
//! ```
#![no_std]

#[cfg(all(CONFIG_PM_CPU_OPS_PSCI, CONFIG_PM_CPU_OPS_SBI))]
compile_error!("one way of asking the firmware: PM_CPU_OPS_PSCI or PM_CPU_OPS_SBI");

#[cfg(CONFIG_PM_CPU_OPS_PSCI)]
mod psci;
#[cfg(CONFIG_PM_CPU_OPS_PSCI)]
pub use psci::{cpu_off, cpu_on, system_off, system_reset, version};

#[cfg(CONFIG_RISCV_S_MODE_EXTERNAL_SBI)]
pub mod sbi;
#[cfg(CONFIG_PM_CPU_OPS_SBI)]
pub use sbi::{HartState, cpu_off, cpu_on, hart_state, system_off, system_reset, version};

/// What the firmware said when it didn't do what it was asked. Each interface's own codes, mapped to
/// what they have in common; anything else is kept as it came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// It doesn't have the call, or this machine can't do it.
    NotSupported,
    /// An argument it doesn't take: a CPU that isn't there, say.
    InvalidParameters,
    /// It won't, for this caller.
    Denied,
    /// The CPU is on already, or on its way.
    AlreadyOn,
    /// Where it's to start isn't somewhere it can.
    InvalidAddress,
    /// Any other code, as it was.
    Other(isize),
}
