//! RISC-V port: RV32 and RV64, machine mode, on QEMU `virt`.
#![no_std]

use core::arch::{asm, global_asm};
use hermes_arch_api::{Arch, ExitCode};


global_asm!(
    r#"
    .section .text.boot, "ax"
    .global _start
_start:
    csrw mie, zero
    csrw mstatus, zero
    .option push
    .option norelax
    la gp, __global_pointer$
    .option pop
    la sp, __stack_top

    # Copy .data from its load address, a no-op when ROM and RAM coincide.
    la t0, __data_start
    la t1, __data_end
    la t2, __data_load
1:  bgeu t0, t1, 2f
    lbu t3, 0(t2)
    sb t3, 0(t0)
    addi t0, t0, 1
    addi t2, t2, 1
    j 1b
2:
    # Clear .bss.
    la t0, __bss_start
    la t1, __bss_end
3:  bgeu t0, t1, 4f
    sb zero, 0(t0)
    addi t0, t0, 1
    j 3b
4:
    call hermes_boot
5:  wfi
    j 5b
    "#
);

const UART0: *mut u8 = 0x1000_0000 as *mut u8;
const UART_LSR: usize = 5;
const UART_LSR_THRE: u8 = 1 << 5;
const SIFIVE_TEST: *mut u32 = 0x10_0000 as *mut u32;

pub struct Cpu;

// SAFETY: the MMIO addresses are those of the QEMU `virt` machine.
unsafe impl Arch for Cpu {
    fn exit(code: ExitCode) -> ! {
        let value = match code {
            ExitCode::Success => 0x5555,
            ExitCode::Failure => 0x3333 | (1 << 16),
        };
        // SAFETY: writing the finisher ends the machine.
        unsafe { SIFIVE_TEST.write_volatile(value) };
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi") };
        }
    }

    fn early_putc(byte: u8) {
        // SAFETY: NS16550 registers, always mapped in machine mode.
        unsafe {
            while UART0.add(UART_LSR).read_volatile() & UART_LSR_THRE == 0 {}
            UART0.write_volatile(byte);
        }
    }
}
