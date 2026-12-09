//! Interrupt controllers, reached through static dispatch.
//!
//! Interrupts are numbered by "line", the number the devicetree uses. Each
//! controller also offers a software-triggerable line, which is how tests fire
//! interrupts on any board.

/// An interrupt controller. All methods run with interrupts masked except `init`,
/// which runs before they are ever enabled.
pub trait Controller {
    /// A line that [`Controller::raise_soft`] triggers.
    const SOFT_LINE: u32;

    fn init();
    fn enable(line: u32, priority: u8);
    fn disable(line: u32);
    /// Identifies and acknowledges the pending line, given the port's `cause`.
    /// `None` means the interrupt was spurious.
    fn claim(cause: usize) -> Option<u32>;
    /// Tells the controller the handler for `line` has finished.
    fn complete(line: u32);
    /// Marks the soft line pending.
    fn raise_soft();

    /// With `CONFIG_NESTED_INTERRUPTS`: holds off every line that isn't more urgent than `line`, whose
    /// handler is about to run with interrupts on, and returns what puts that back. A controller whose
    /// running priority does this by itself, as a GIC's and a LAPIC's do, needs nothing here.
    fn nest_enter(_line: u32) -> usize {
        0
    }
    /// Puts back what [`Controller::nest_enter`] returned, with interrupts masked again, before
    /// [`Controller::complete`].
    fn nest_exit(_outer: usize) {}

    /// With `CONFIG_SMP`: the line [`Controller::send_ipi`] arrives on.
    const IPI_LINE: u32 = u32::MAX;
    /// With `CONFIG_SMP`: what [`Controller::init`] does for each CPU after the first.
    fn init_secondary() {}
    /// With `CONFIG_SMP`: makes the line between CPUs pending on `cpu`. Comes back at once, whether or
    /// not that's been noticed. Sending twice before it's noticed is one interrupt.
    fn send_ipi(_cpu: usize) {}
}

#[cfg(CONFIG_INTC_BCM2836)]
pub mod bcm2836;
#[cfg(any(CONFIG_INTC_GICV2, CONFIG_INTC_GICV3))]
mod gic;
#[cfg(CONFIG_INTC_GICV2)]
pub mod gicv2;
#[cfg(CONFIG_INTC_GICV3)]
pub mod gicv3;
#[cfg(CONFIG_INTC_IOAPIC)]
pub mod ioapic;
#[cfg(CONFIG_INTC_IRQMP)]
pub mod irqmp;
#[cfg(CONFIG_INTC_MIPS_CP0)]
pub mod mips_cp0;
#[cfg(CONFIG_INTC_NVIC)]
pub mod nvic;
#[cfg(any(CONFIG_INTC_PLIC, CONFIG_RISCV_AIA))]
pub mod plic;
#[cfg(CONFIG_RISCV_AIA)]
pub mod aia;
#[cfg(CONFIG_SIM_DEVICES)]
pub mod sim;
#[cfg(CONFIG_INTC_XTENSA_CORE)]
pub mod xtensa_core;

macro_rules! intc_type {
    (riscv_aplic, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`: the PLIC's, with the AIA's external lines.
        pub type Intc = plic::Plic;
    };
    (sifive_plic_1_0_0, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`.
        pub type Intc = plic::Plic;
    };
    (arm_gic_v2, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`.
        pub type Intc = gicv2::GicV2;
    };
    (arm_gic_v3, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`.
        pub type Intc = gicv3::GicV3;
    };
    (brcm_bcm2836_l1_intc, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`.
        pub type Intc = bcm2836::Bcm2836;
    };
    (arm_armv7m_nvic, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`.
        pub type Intc = nvic::Nvic;
    };
    (intel_lapic_timer, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`.
        pub type Intc = crate::timer::lapic::Lapic;
    };
    (mti_cpu_intc, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`.
        pub type Intc = mips_cp0::MipsCp0;
    };
    (gaisler_irqmp, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`.
        pub type Intc = irqmp::Irqmp;
    };
    (cdns_xtensa_core_intc, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`.
        pub type Intc = xtensa_core::XtensaCore;
    };
    (hermes_sim_intc, $node:ident) => {
        /// The controller named by `chosen { hermes,intc }`.
        pub type Intc = sim::SimIntc;
    };
}
hermes_dt::dt_chosen_intc!(intc_type);
