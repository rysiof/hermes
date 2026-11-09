//! ARM GICv2, with its CPU interface in memory. Line numbers are GIC INTIDs: 0-15 SGIs, 16-31 PPIs,
//! 32 and up SPIs. Nothing here depends on the CPU's architecture. With `CONFIG_SMP`, SGI 1 is how
//! CPUs interrupt each other, and the soft line is SGI 0, as an SPI is one line for all of them, which
//! several CPUs raising at once would make one interrupt. It's then a line that can't be masked.
//!
//! The soft line is an SPI nothing's wired to, which the devicetree names, rather than an SGI as on
//! GICv3: whether an SGI can be disabled is up to each implementation, and on GIC-400 and QEMU's it
//! can't, whereas a line has to stay quiet when masked. Any line can be made pending in software.
//!
//! A GICv1, as on a Cortex-A9, works the same as far as this goes. The differences that need care
//! are few levels of priority, which [`gic::gic_priority`] allows for, and SPIs that need a target,
//! which comes from the GIC itself. An SGI's ID comes with the number of the CPU that sent it, and
//! this has no use for SGIs, so it doesn't have to keep that for completing one.
//!
//! Interrupt groups aren't touched. Without security extensions there's only the one, signalled as
//! IRQ. With them, the same bit enables whichever group this security state can see, and in
//! non-secure state the firmware has already put everything meant for it in group 1.

use super::{Controller, gic};
use hermes_dt::labels::gic as node;

const GICD: usize = node::REG_ADDR;
const GICC: usize = node::REG_ADDR_1;

#[cfg(not(CONFIG_SMP))]
const GICD_ISPENDR: usize = GICD + 0x200;
const GICD_ITARGETSR: usize = GICD + 0x800;
#[cfg(CONFIG_SMP)]
const GICD_SGIR: usize = GICD + 0xf00;
#[cfg(CONFIG_SMP)]
const SGIR_TO_SELF: u32 = 2 << 24;
#[cfg(CONFIG_SMP)]
const SGIR_TARGETS: u32 = 16;

const GICC_CTLR: usize = GICC;
const GICC_PMR: usize = GICC + 0x4;
const GICC_IAR: usize = GICC + 0xc;
const GICC_EOIR: usize = GICC + 0x10;
const GICC_BPR: usize = GICC + 0x8;
const CTLR_ENABLE: u32 = 1;
const PMR_ADMIT_ALL: u32 = 0xff;
const IAR_INTID: u32 = 0x3ff;

/// A mask of the one CPU reading it: the low byte of the first target register, which is banked,
/// says which CPU interface this CPU is on.
fn this_cpu() -> u8 {
    gic::read(GICD_ITARGETSR) as u8
}

/// Which CPU sent the SGI each CPU is handling, which its end has to say.
#[cfg(CONFIG_SMP)]
static SGI_SOURCE: [core::sync::atomic::AtomicU32; hermes_config::MP_MAX_NUM_CPUS as usize] =
    [const { core::sync::atomic::AtomicU32::new(0) }; hermes_config::MP_MAX_NUM_CPUS as usize];

#[cfg(CONFIG_SMP)]
fn own_sgi_source() -> &'static core::sync::atomic::AtomicU32 {
    use hermes_arch_api::Arch;
    &SGI_SOURCE[hermes_arch::Cpu::cpu_id()]
}

pub struct GicV2;

impl Controller for GicV2 {
    #[cfg(not(CONFIG_SMP))]
    const SOFT_LINE: u32 = node::SOFT_LINE;
    #[cfg(CONFIG_SMP)]
    const SOFT_LINE: u32 = 0;

    #[cfg(CONFIG_SMP)]
    const IPI_LINE: u32 = 1;

    /// Registers for SGIs are banked, so each CPU can only enable its own. Whether the first has
    /// connected these yet doesn't matter, as it's connected before any other CPU starts.
    #[cfg(CONFIG_SMP)]
    fn init_secondary() {
        gic::write(GICC_PMR, PMR_ADMIT_ALL);
        gic::write(GICC_BPR, 0);
        gic::write(GICC_CTLR, CTLR_ENABLE);
        gic::enable_in(GICD, Self::SOFT_LINE, 0);
        gic::enable_in(GICD, Self::IPI_LINE, 0);
    }

    #[cfg(CONFIG_SMP)]
    fn send_ipi(cpu: usize) {
        gic::write(GICD_SGIR, 1 << (SGIR_TARGETS + cpu as u32) | Self::IPI_LINE);
    }

    fn init() {
        gic::write(GICD + gic::GICD_CTLR, CTLR_ENABLE);
        gic::write(GICC_PMR, PMR_ADMIT_ALL);
        // As many bits of priority as preempt as the GIC lets: the kernel's priorities are 16 apart.
        gic::write(GICC_BPR, 0);
        gic::write(GICC_CTLR, CTLR_ENABLE);
    }

    /// The GIC's running priority holds off what isn't more urgent by itself. What's kept is which CPU
    /// this line's SGI came from, which a claim nested inside its handler replaces, for its end.
    #[cfg(all(CONFIG_NESTED_INTERRUPTS, CONFIG_SMP))]
    fn nest_enter(_line: u32) -> usize {
        own_sgi_source().load(core::sync::atomic::Ordering::Relaxed) as usize
    }

    #[cfg(all(CONFIG_NESTED_INTERRUPTS, CONFIG_SMP))]
    fn nest_exit(outer: usize) {
        own_sgi_source().store(outer as u32, core::sync::atomic::Ordering::Relaxed);
    }

    fn enable(line: u32, priority: u8) {
        // With more than one CPU on the GIC, an SPI goes nowhere until it has a target. These are
        // read-only on an SGI or PPI, and with only the one CPU.
        if line >= gic::FIRST_SPI {
            gic::write_byte(GICD_ITARGETSR + line as usize, this_cpu());
        }
        gic::enable_in(GICD, line, priority);
    }

    fn disable(line: u32) {
        gic::disable_in(GICD, line);
    }

    fn claim(_cause: usize) -> Option<u32> {
        let acknowledged = gic::read(GICC_IAR);
        #[cfg(CONFIG_SMP)]
        own_sgi_source().store(acknowledged >> 10, core::sync::atomic::Ordering::Relaxed);
        let line = acknowledged & IAR_INTID;
        (line < gic::SPURIOUS_FIRST).then_some(line)
    }

    fn complete(line: u32) {
        #[cfg(CONFIG_SMP)]
        let line = line | own_sgi_source().load(core::sync::atomic::Ordering::Relaxed) << 10;
        gic::write(GICC_EOIR, line);
    }

    #[cfg(CONFIG_SMP)]
    fn raise_soft() {
        gic::write(GICD_SGIR, SGIR_TO_SELF | Self::SOFT_LINE);
        // SAFETY: as below.
        unsafe { core::arch::asm!("dsb sy", "isb", options(nostack)) };
    }

    #[cfg(not(CONFIG_SMP))]
    fn raise_soft() {
        let line = Self::SOFT_LINE;
        gic::write(GICD_ISPENDR + (line / 32) as usize * 4, 1 << (line % 32));
        // SAFETY: only orders the write above, so that the interrupt arrives no later than the next
        // instruction able to take it, on any Arm this is used with.
        unsafe { core::arch::asm!("dsb sy", "isb", options(nostack)) };
    }
}
