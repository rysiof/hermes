//! ARM GICv3. Line numbers are GIC INTIDs: 0-15 SGIs, 16-31 PPIs, 32 and up SPIs. SGI 0 is the soft
//! line, and with `CONFIG_SMP`, SGI 1 is how one CPU interrupts another.

use super::{Controller, gic};
use gic::{FIRST_SPI, read, write};
use hermes_dt::labels::gic as node;

const GICD: usize = node::REG_ADDR;
const GICD_CTLR: usize = GICD + gic::GICD_CTLR;
const GICD_IGROUPR: usize = GICD + 0x80;
/// GICD_IROUTER<n>, 64 bits each, from SPI 32: which CPU an SPI goes to, by affinity, with Interrupt_Routing_Mode
/// clear.
const GICD_IROUTER: usize = GICD + 0x6000;
/// CPU 0's affinity, 0.0.0.0, which every SPI goes to: its reset value is UNKNOWN on a real GIC, which QEMU's
/// makes zero, and firmware that would have set it may not be there.
const ROUTE_TO_CPU0: u64 = 0;
const CTLR_ENABLE_GRP1NS: u32 = 1 << 1;
const CTLR_ARE_NS: u32 = 1 << 4;

const GICR: usize = node::REG_ADDR_1;
const GICR_WAKER: usize = 0x14;
const GICR_SGI: usize = 0x1_0000;
const GICR_IGROUPR0: usize = GICR_SGI + 0x80;
const WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
const WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;

/// Each CPU has a redistributor, these two 64 KiB frames each, one after the other by CPU. So far as
/// this is concerned a CPU's number is its affinity, which `virt` makes so for sixteen of them.
const GICR_STRIDE: usize = 0x2_0000;

fn redistributor(cpu: usize) -> usize {
    GICR + cpu * GICR_STRIDE
}

/// This CPU's redistributor.
fn own_redistributor() -> usize {
    use hermes_arch_api::Arch;
    redistributor(hermes_arch::Cpu::cpu_id())
}

/// A CPU's redistributor wakes up, and takes all its local lines as group 1.
fn init_redistributor(gicr: usize) {
    write(gicr + GICR_WAKER, read(gicr + GICR_WAKER) & !WAKER_PROCESSOR_SLEEP);
    while read(gicr + GICR_WAKER) & WAKER_CHILDREN_ASLEEP != 0 {}
    write(gicr + GICR_IGROUPR0, !0);
}

/// This CPU's interface, in system registers, which have different names by architecture.
#[cfg(target_arch = "aarch64")]
mod icc {
    use core::arch::asm;

    pub fn enable_system_registers_and_group1() {
        // SAFETY: use the system registers rather than MMIO, admit all priorities, enable group 1.
        unsafe {
            asm!("msr ICC_SRE_EL1, {}", "isb", in(reg) 1u64 | 0b110);
            asm!("msr ICC_PMR_EL1, {}", in(reg) 0xffu64);
            // Every bit of priority says what preempts what, as far as this GIC lets it: the
            // kernel's priorities are 16 apart.
            asm!("msr ICC_BPR1_EL1, {}", in(reg) 0u64);
            asm!("msr ICC_IGRPEN1_EL1, {}", "isb", in(reg) 1u64);
        }
    }

    pub fn acknowledge() -> u32 {
        let intid: u64;
        // SAFETY: reading the acknowledge register claims the highest pending line.
        unsafe { asm!("mrs {}, ICC_IAR1_EL1", out(reg) intid) };
        intid as u32
    }

    pub fn end_of_interrupt(line: u32) {
        // SAFETY: signals end of interrupt for the claimed line.
        unsafe { asm!("msr ICC_EOIR1_EL1, {}", "isb", in(reg) u64::from(line)) };
    }

    /// Generates an SGI to the CPUs in the target list: INTID in bits 24-27, and the rest of the
    /// affinity zero, as a cluster has sixteen on `virt`.
    pub fn generate_sgi(line: u32, targets: u16) {
        // SAFETY: only generates an SGI.
        unsafe { asm!("msr ICC_SGI1R_EL1, {}", "isb", in(reg) u64::from(line) << 24 | u64::from(targets)) };
    }
}

#[cfg(target_arch = "arm")]
mod icc {
    use core::arch::asm;

    pub fn enable_system_registers_and_group1() {
        // SAFETY: as for AArch64, by the CP15 encodings of ICC_SRE, ICC_PMR and ICC_IGRPEN1.
        unsafe {
            asm!("mcr p15, 0, {}, c12, c12, 5", "isb", in(reg) 1u32 | 0b110);
            asm!("mcr p15, 0, {}, c4, c6, 0", in(reg) 0xffu32);
            asm!("mcr p15, 0, {}, c12, c12, 3", in(reg) 0u32);
            asm!("mcr p15, 0, {}, c12, c12, 7", "isb", in(reg) 1u32);
        }
    }

    pub fn acknowledge() -> u32 {
        let intid: u32;
        // SAFETY: ICC_IAR1: reading it claims the highest pending line.
        unsafe { asm!("mrc p15, 0, {}, c12, c12, 0", out(reg) intid) };
        intid
    }

    pub fn end_of_interrupt(line: u32) {
        // SAFETY: ICC_EOIR1: signals end of interrupt for the claimed line.
        unsafe { asm!("mcr p15, 0, {}, c12, c12, 1", "isb", in(reg) line) };
    }

    /// As on AArch64.
    pub fn generate_sgi(line: u32, targets: u16) {
        // SAFETY: ICC_SGI1R, 64 bits: only generates an SGI.
        unsafe { asm!("mcrr p15, 0, {}, {}, c12", "isb", in(reg) line << 24 | u32::from(targets), in(reg) 0u32) };
    }
}

const FIRST_SGI_END: u32 = 16;
const CPUS: usize = hermes_config::MP_MAX_NUM_CPUS as usize;

pub struct GicV3;

impl Controller for GicV3 {
    const SOFT_LINE: u32 = 0;

    fn init() {
        write(GICD_CTLR, CTLR_ENABLE_GRP1NS | CTLR_ARE_NS);

        // All local lines in group 1, which is what this CPU interface handles.
        init_redistributor(own_redistributor());

        icc::enable_system_registers_and_group1();
    }

    const IPI_LINE: u32 = 1;

    fn init_secondary() {
        init_redistributor(own_redistributor());
        icc::enable_system_registers_and_group1();
    }

    fn send_ipi(cpu: usize) {
        icc::generate_sgi(Self::IPI_LINE, 1 << cpu);
    }

    fn enable(line: u32, priority: u8) {
        if line < FIRST_SGI_END {
            // SGIs mean the same thing on every CPU, whether it's here yet or not.
            for cpu in 0..CPUS {
                gic::enable_in(redistributor(cpu) + GICR_SGI, line, priority);
            }
        } else if line < FIRST_SPI {
            gic::enable_in(own_redistributor() + GICR_SGI, line, priority);
        } else {
            let word = (line / 32) as usize * 4;
            write(GICD_IGROUPR + word, read(GICD_IGROUPR + word) | 1 << (line % 32));
            let route = GICD_IROUTER + line as usize * 8;
            write(route, ROUTE_TO_CPU0 as u32);
            write(route + 4, (ROUTE_TO_CPU0 >> 32) as u32);
            gic::enable_in(GICD, line, priority);
        }
    }

    fn disable(line: u32) {
        if line < FIRST_SGI_END {
            for cpu in 0..CPUS {
                gic::disable_in(redistributor(cpu) + GICR_SGI, line);
            }
            return;
        }
        let block = if line < FIRST_SPI {
            own_redistributor() + GICR_SGI
        } else {
            GICD
        };
        gic::disable_in(block, line);
    }

    fn claim(_cause: usize) -> Option<u32> {
        let intid = icc::acknowledge();
        (intid < gic::SPURIOUS_FIRST).then_some(intid)
    }

    fn complete(line: u32) {
        icc::end_of_interrupt(line);
    }

    fn raise_soft() {
        // SGI 0, to this CPU, in the target list.
        use hermes_arch_api::Arch;
        icc::generate_sgi(0, 1 << hermes_arch::Cpu::cpu_id());
    }
}
