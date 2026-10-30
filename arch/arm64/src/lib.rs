//! AArch64 port: EL1 on QEMU `virt`.
#![no_std]

use core::arch::{asm, global_asm};
use hermes_arch_api::{Arch, ExitCode};

// The MMU goes on before any Rust runs: with it off all memory is Device, where
// the unaligned accesses rustc assumes are legal would fault.
global_asm!(
    r#"
    .section .text.boot, "ax"
    .global _start
_start:
    msr daifset, #0xf

    // MAIR: index 0 Device-nGnRnE, index 1 Normal write-back.
    mov x0, #0xff00
    msr mair_el1, x0

    // TCR: 39-bit VA, 4K granule, write-back walks, 40-bit PA, TTBR1 walks off.
    ldr x0, =((25 << 0) | (1 << 8) | (1 << 10) | (3 << 12) | (1 << 23) | (2 << 32))
    msr tcr_el1, x0

    adrp x0, __boot_l1_table
    add x0, x0, :lo12:__boot_l1_table
    msr ttbr0_el1, x0
    isb

    // SCTLR: enable M, C and I; keep alignment checking off.
    mrs x0, sctlr_el1
    mov x1, #((1 << 0) | (1 << 2) | (1 << 12))
    orr x0, x0, x1
    bic x0, x0, #(1 << 1)
    msr sctlr_el1, x0
    isb

    adrp x0, __stack_top
    add x0, x0, :lo12:__stack_top
    mov sp, x0

    // Copy .data from its load address, a no-op when ROM and RAM coincide.
    ldr x0, =__data_start
    ldr x1, =__data_end
    ldr x2, =__data_load
1:  cmp x0, x1
    b.hs 2f
    ldrb w3, [x2], #1
    strb w3, [x0], #1
    b 1b
2:
    // Clear .bss.
    ldr x0, =__bss_start
    ldr x1, =__bss_end
3:  cmp x0, x1
    b.hs 4f
    strb wzr, [x0], #1
    b 3b
4:
    bl hermes_boot
5:  wfi
    b 5b

    .ltorg

    // Identity map: 1 GiB blocks. First gigabyte Device (MMIO), second Normal (RAM).
    .section .rodata.boot_tables, "a"
    .balign 4096
__boot_l1_table:
    .quad 0x0000000000000000 | (1 << 10) | (0 << 2) | 1
    .quad 0x0000000040000000 | (1 << 10) | (3 << 8) | (1 << 2) | 1
    .fill 510, 8, 0
    "#
);

const UART0: *mut u32 = 0x0900_0000 as *mut u32;
const UART_FR: usize = 0x18 / 4;
const UART_FR_TXFF: u32 = 1 << 5;

const SEMIHOSTING_SYS_EXIT: u64 = 0x18;
const ADP_STOPPED_APPLICATION_EXIT: u64 = 0x20026;

pub struct Cpu;

// SAFETY: the MMIO addresses are those of the QEMU `virt` machine.
unsafe impl Arch for Cpu {
    fn exit(code: ExitCode) -> ! {
        let subcode = match code {
            ExitCode::Success => 0,
            ExitCode::Failure => 1,
        };
        let block: [u64; 2] = [ADP_STOPPED_APPLICATION_EXIT, subcode];
        // SAFETY: semihosting call; the host reads `block` and stops the machine.
        unsafe {
            asm!(
                "hlt #0xf000",
                in("x0") SEMIHOSTING_SYS_EXIT,
                in("x1") block.as_ptr(),
            );
        }
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi") };
        }
    }

    fn early_putc(byte: u8) {
        // SAFETY: PL011 registers, mapped Device by the boot page tables.
        unsafe {
            while UART0.add(UART_FR).read_volatile() & UART_FR_TXFF != 0 {}
            UART0.write_volatile(byte as u32);
        }
    }
}
