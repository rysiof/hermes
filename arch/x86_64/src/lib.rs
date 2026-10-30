//! x86_64 port, on QEMU `q35`.
//!
//! QEMU's Multiboot loader rejects ELF64, so the image carries a PVH note. PVH
//! enters in 32-bit protected mode with paging off, and the trampoline below
//! takes the CPU to long mode before any Rust runs.
#![no_std]

use core::arch::{asm, global_asm};
use hermes_arch_api::{Arch, ExitCode};

global_asm!(
    r#"
    .pushsection .note.Xen, "a", @note
    .long 4
    .long 4
    .long 18                    # XEN_ELFNOTE_PHYS32_ENTRY
    .asciz "Xen"
    .long _start
    .popsection

    .section .text.boot, "ax"
    .code32
    .global _start
_start:
    cli
    cld
    # Clear .bss first: the page tables built below live there.
    movl $__bss_start, %edi
    movl $__bss_end, %ecx
    subl %edi, %ecx
    xorl %eax, %eax
    rep stosb

    # Identity map the low 4 GiB with 2 MiB pages.
    movl $__boot_pd, %edi
    movl $0x83, %eax            # present, writable, huge
    xorl %edx, %edx
    movl $2048, %ecx
1:  movl %eax, (%edi)
    movl %edx, 4(%edi)
    addl $0x200000, %eax
    addl $8, %edi
    decl %ecx
    jnz 1b

    movl $__boot_pdpt, %edi
    movl $__boot_pd, %eax
    orl $0x3, %eax
    movl $4, %ecx
2:  movl %eax, (%edi)
    addl $0x1000, %eax
    addl $8, %edi
    decl %ecx
    jnz 2b

    movl $__boot_pml4, %edi
    movl $__boot_pdpt, %eax
    orl $0x3, %eax
    movl %eax, (%edi)

    movl %cr4, %eax
    orl $(1 << 5), %eax         # PAE
    movl %eax, %cr4
    movl $__boot_pml4, %eax
    movl %eax, %cr3
    movl $0xc0000080, %ecx      # EFER
    rdmsr
    orl $(1 << 8), %eax         # LME
    wrmsr
    movl %cr0, %eax
    orl $0x80000001, %eax       # PG | PE
    movl %eax, %cr0

    lgdt __boot_gdt_ptr
    ljmp $0x08, $__start64

    .code64
__start64:
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    xorw %ax, %ax
    movw %ax, %fs
    movw %ax, %gs

    leaq __stack_top(%rip), %rsp

    # Copy .data from its load address, a no-op when ROM and RAM coincide.
    leaq __data_start(%rip), %rdi
    leaq __data_load(%rip), %rsi
    leaq __data_end(%rip), %rcx
    subq %rdi, %rcx
    rep movsb

    call hermes_boot
3:  hlt
    jmp 3b

    .section .rodata.boot_gdt, "a"
    .balign 8
__boot_gdt:
    .quad 0
    .quad 0x00af9a000000ffff    # 0x08: 64-bit code
    .quad 0x00cf92000000ffff    # 0x10: data
__boot_gdt_end:
__boot_gdt_ptr:
    .word __boot_gdt_end - __boot_gdt - 1
    .long __boot_gdt

    .section .bss.boot_tables, "aw", @nobits
    .balign 4096
__boot_pml4:
    .skip 4096
__boot_pdpt:
    .skip 4096
__boot_pd:
    .skip 4096 * 4
    .text
    "#,
    options(att_syntax)
);

const COM1: u16 = 0x3f8;
const COM1_LSR: u16 = COM1 + 5;
const LSR_THRE: u8 = 1 << 5;
const DEBUG_EXIT_PORT: u16 = 0xf4;

fn outb(port: u16, value: u8) {
    // SAFETY: only used on the UART and debug-exit ports.
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack)) };
}

fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: only used on the UART status port, which has no side effects.
    unsafe { asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack)) };
    value
}

pub struct Cpu;

// SAFETY: the ports are those of the QEMU `q35` machine with `isa-debug-exit`.
unsafe impl Arch for Cpu {
    fn exit(code: ExitCode) -> ! {
        // QEMU exits with (value << 1) | 1, so success is reported as status 3.
        outb(
            DEBUG_EXIT_PORT,
            match code {
                ExitCode::Success => 1,
                ExitCode::Failure => 2,
            },
        );
        loop {
            // SAFETY: halting has no memory effects.
            unsafe { asm!("hlt", options(nomem, nostack)) };
        }
    }

    fn early_putc(byte: u8) {
        while inb(COM1_LSR) & LSR_THRE == 0 {}
        outb(COM1, byte);
    }
}
