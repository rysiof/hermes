//! Armv7-M port, on QEMU `mps2-an385`.
#![no_std]

use core::arch::{asm, global_asm};
use hermes_arch_api::{Arch, ExitCode};

global_asm!(
    r#"
    .section .text.boot, "ax"
    .syntax unified
    .thumb
    .global __vectors
    .balign 128
__vectors:
    .word __stack_top
    .word _start
    .rept 46
    .word __default_exception
    .endr

    .thumb_func
    .global _start
_start:
    cpsid i
    // Copy .data from flash to RAM.
    ldr r0, =__data_start
    ldr r1, =__data_end
    ldr r2, =__data_load
1:  cmp r0, r1
    bhs 2f
    ldrb r3, [r2], #1
    strb r3, [r0], #1
    b 1b
2:
    // Clear .bss.
    ldr r0, =__bss_start
    ldr r1, =__bss_end
    movs r3, #0
3:  cmp r0, r1
    bhs 4f
    strb r3, [r0], #1
    b 3b
4:
    bl hermes_boot
5:  wfi
    b 5b

    .thumb_func
__default_exception:
    bkpt #0
    b __default_exception

    .ltorg
    "#
);

const UART0_DATA: *mut u32 = 0x4000_4000 as *mut u32;
const UART0_STATE: *mut u32 = 0x4000_4004 as *mut u32;
const UART0_CTRL: *mut u32 = 0x4000_4008 as *mut u32;
const UART0_BAUDDIV: *mut u32 = 0x4000_4010 as *mut u32;
const UART_STATE_TX_FULL: u32 = 1 << 0;
const UART_CTRL_TX_EN: u32 = 1 << 0;

const SEMIHOSTING_SYS_EXIT: u32 = 0x18;
const ADP_STOPPED_APPLICATION_EXIT: u32 = 0x20026;
const ADP_STOPPED_RUN_TIME_ERROR: u32 = 0x20023;

pub struct Cpu;

// SAFETY: the MMIO addresses are those of the QEMU `mps2-an385` machine.
unsafe impl Arch for Cpu {
    fn exit(code: ExitCode) -> ! {
        // 32-bit semihosting takes only a reason, so failure maps to QEMU exit 1.
        let reason = match code {
            ExitCode::Success => ADP_STOPPED_APPLICATION_EXIT,
            ExitCode::Failure => ADP_STOPPED_RUN_TIME_ERROR,
        };
        // SAFETY: semihosting call; the host stops the machine.
        unsafe {
            asm!(
                "bkpt #0xab",
                in("r0") SEMIHOSTING_SYS_EXIT,
                in("r1") reason,
            );
        }
        loop {
            // SAFETY: wfi has no memory effects.
            unsafe { asm!("wfi") };
        }
    }

    fn early_putc(byte: u8) {
        // SAFETY: CMSDK UART registers. Enabling TX repeatedly is idempotent.
        unsafe {
            UART0_BAUDDIV.write_volatile(16);
            UART0_CTRL.write_volatile(UART_CTRL_TX_EN);
            while UART0_STATE.read_volatile() & UART_STATE_TX_FULL != 0 {}
            UART0_DATA.write_volatile(byte as u32);
        }
    }
}
