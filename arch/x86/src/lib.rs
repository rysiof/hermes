//! 32-bit x86 port, on QEMU's `q35` with `-cpu qemu32`, in ring 0 throughout, with paging off.
//!
//! There's no user mode: it'd need 32-bit page tables, which `memprot` hasn't got, and everything that
//! goes with them. PVH enters in the protected mode this all runs in, so there's little to boot: see
//! §7.26 of the design for the rest, including how it does without a target of its own.
//!
//! This compiles for a Pentium, which has an x87 and nothing newer, and its floating point is what
//! Rust's `f32` and `f64` are here. So a thread's x87 state is its own, in `hermes_switch`. Interrupt handlers
//! can't use floating point, which they don't otherwise: there's no saving of it on the way in.
#![no_std]

// i586's Rust target keeps floats in x87 registers, which every switch saves: Kconfig has to say so.
#[cfg(not(CONFIG_FPU))]
compile_error!("the 32-bit x86 Rust target uses x87 registers: the board's defconfig needs CONFIG_FPU=y");

use core::arch::{asm, global_asm};
use hermes_arch_api::cache::Cache;
use hermes_arch_api::{Arch, Context, ExitCode, ResetKind, hermes_pick_switch};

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
    .global _start
_start:
    cli
    cld
    lgdt __boot_gdt_ptr
    ljmp $0x08, $1f
1:  movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    xorw %ax, %ax
    movw %ax, %fs
    movw %ax, %gs
    movl $__stack_top, %esp

    # The x87: there, in its normal state, and in charge of reporting its own errors.
    movl %cr0, %eax
    andl $0xfffffffb, %eax      # not EM
    orl $0x22, %eax             # MP | NE
    movl %eax, %cr0
    fninit

    # Clear .bss.
    movl $__bss_start, %edi
    movl $__bss_end, %ecx
    subl %edi, %ecx
    xorl %eax, %eax
    rep stosb

    # Copy .data from its load address, a no-op when ROM and RAM coincide.
    movl $__data_start, %edi
    movl $__data_load, %esi
    movl $__data_end, %ecx
    subl %edi, %ecx
    rep movsb

    call hermes_boot
2:  hlt
    jmp 2b

    # One entry stub per vector: pushes a dummy error code where the CPU doesn't push
    # a real one, then the vector number. Each is exactly 16 bytes, so the IDT can be
    # filled in by arithmetic.
    .section .text.trap, "ax"
    .balign 16
    .global __idt_stubs
__idt_stubs:
    .set vector, 0
    .rept 256
    .balign 16
    .if vector == 8 || (vector >= 10 && vector <= 14) || vector == 17 || vector == 21
    .else
    pushl $0
    .endif
    pushl $vector
    jmp __trap_common
    .set vector, vector + 1
    .endr

    # What the C ABI lets a handler clobber, and ebx to remember the stack in. The CPU has
    # done its frame without aligning anything, so that's up to this, for each of the calls.
    .equ SLOT_EBX, 0
    .equ SLOT_EDX, 4
    .equ SLOT_ECX, 8
    .equ SLOT_EAX, 12
    .equ SLOT_VECTOR, 16
    .equ SLOT_CODE, 20
    .equ SLOT_EIP, 24
    .equ SLOT_CS, 28
    .equ SLOT_EFLAGS, 32
__trap_common:
    pushl %eax
    pushl %ecx
    pushl %edx
    pushl %ebx
    cld
    movl %esp, %ebx
    movl SLOT_VECTOR(%esp), %eax
    movl SLOT_EIP(%esp), %ecx
    cmpl $32, %eax
    jae 1f

    # A CPU exception is always fatal. Cause is the vector, address the saved EIP.
    .if {coredump}
    # Every register as it was, for a core dump, in Zephyr's ia32 layout: the vector, the error code,
    # eax, ecx, edx, ebx, esp, ebp, esi, edi, eip, eflags and cs, and a word to say they're there. The
    # first four are in the frame, at ebx; ebp, esi and edi are as they were. In ring 0 the CPU pushes
    # no stack pointer, so the one before the fault is just past its frame, of eip, cs and eflags.
    movl SLOT_VECTOR(%ebx), %edx
    movl %edx, hermes_fault_regs
    movl SLOT_CODE(%ebx), %edx
    movl %edx, hermes_fault_regs+4
    movl SLOT_EAX(%ebx), %edx
    movl %edx, hermes_fault_regs+8
    movl SLOT_ECX(%ebx), %edx
    movl %edx, hermes_fault_regs+12
    movl SLOT_EDX(%ebx), %edx
    movl %edx, hermes_fault_regs+16
    movl SLOT_EBX(%ebx), %edx
    movl %edx, hermes_fault_regs+20
    leal SLOT_EFLAGS+4(%ebx), %edx
    movl %edx, hermes_fault_regs+24
    movl %ebp, hermes_fault_regs+28
    movl %esi, hermes_fault_regs+32
    movl %edi, hermes_fault_regs+36
    movl SLOT_EIP(%ebx), %edx
    movl %edx, hermes_fault_regs+40
    movl SLOT_EFLAGS(%ebx), %edx
    movl %edx, hermes_fault_regs+44
    movzwl SLOT_CS(%ebx), %edx
    movl %edx, hermes_fault_regs+48
    movl $1, hermes_fault_regs+52
    .endif
    movl $__irq_stack_top, %esp
    subl $8, %esp
    pushl %ecx
    pushl %eax
    call hermes_fatal
1:
    movl $__irq_stack_top, %esp
    subl $12, %esp
    pushl %eax
    call hermes_irq
    movl %ebx, %esp
    andl $-16, %esp
    call hermes_irq_exit
    movl %ebx, %esp
    popl %ebx
    popl %edx
    popl %ecx
    popl %eax
    addl $8, %esp
    iret

    # hermes_switch(from: *mut Context, to: *const Context)
    # Its own section, so images without threads can drop it.
    .section .text.switch, "ax"
    .global hermes_switch
hermes_switch:
    movl 4(%esp), %eax
    movl 8(%esp), %ecx
    pushl %ebp
    pushl %ebx
    pushl %esi
    pushl %edi
    subl $108, %esp
    fnsave (%esp)
    movl %esp, (%eax)
    movl (%ecx), %esp
    frstor (%esp)
    addl $108, %esp
    popl %edi
    popl %esi
    popl %ebx
    popl %ebp
    ret

    # First run of a thread: ebx holds its argument.
    .global __thread_start
__thread_start:
    pushl %ebx
    sti
    call hermes_thread_main

    # hermes_x86_probe_preempt(seed, iterations) -> bool. Fills what there is, checks it for as long as
    # it's told, and keeps esp, which isn't for filling. eax is what the others are checked with, and
    # is checked by edx, the other way round.
    .section .text.probes, "ax"
    .global hermes_x86_probe_preempt
hermes_x86_probe_preempt:
    pushl %ebp
    pushl %ebx
    pushl %esi
    pushl %edi
    movl 20(%esp), %ebx         # seed
    movl 24(%esp), %ebp         # iterations
    leal 1(%ebx), %ecx
    leal 2(%ebx), %esi
    leal 3(%ebx), %edi
1:  leal 4(%ebx), %eax
    leal 5(%ebx), %edx
    nop
    nop
    subl $4, %eax
    cmpl %eax, %ebx
    jne 9f
    movl %edx, %eax
    subl $5, %eax
    cmpl %eax, %ebx
    jne 9f
    movl %ecx, %eax
    subl $1, %eax
    cmpl %eax, %ebx
    jne 9f
    movl %esi, %eax
    subl $2, %eax
    cmpl %eax, %ebx
    jne 9f
    movl %edi, %eax
    subl $3, %eax
    cmpl %eax, %ebx
    jne 9f
    decl %ebp
    jnz 1b
    movl $1, %eax
    jmp 8f
9:  xorl %eax, %eax
8:  popl %edi
    popl %esi
    popl %ebx
    popl %ebp
    ret

    .global hermes_x86_probe_clobber
hermes_x86_probe_clobber:
    movl $-1, %eax
    movl $-1, %ecx
    movl $-1, %edx
    ret

    # hermes_x86_probe_switch(seed, f) -> bool: fills what a call keeps, calls f, and checks them.
    .global hermes_x86_probe_switch
hermes_x86_probe_switch:
    pushl %ebp
    pushl %ebx
    pushl %esi
    pushl %edi
    movl 20(%esp), %ebx
    movl 24(%esp), %eax
    leal 1(%ebx), %esi
    leal 2(%ebx), %edi
    leal 3(%ebx), %ebp
    subl $12, %esp
    call *%eax
    addl $12, %esp
    xorl %eax, %eax
    leal 1(%ebx), %ecx
    cmpl %ecx, %esi
    jne 9f
    leal 2(%ebx), %ecx
    cmpl %ecx, %edi
    jne 9f
    leal 3(%ebx), %ecx
    cmpl %ecx, %ebp
    jne 9f
    movl $1, %eax
9:  popl %edi
    popl %esi
    popl %ebx
    popl %ebp
    ret

    .section .rodata.boot_gdt, "a"
    .balign 8
__boot_gdt:
    .quad 0
    .quad 0x00cf9a000000ffff    # 0x08: code
    .quad 0x00cf92000000ffff    # 0x10: data
__boot_gdt_end:
__boot_gdt_ptr:
    .word __boot_gdt_end - __boot_gdt - 1
    .long __boot_gdt
    .text
    "#,
    coredump = const cfg!(CONFIG_DEBUG_COREDUMP) as u32,
    options(att_syntax)
);

// What the C library has on a Linux target, which this isn't really. compiler_builtins only has these
// on bare-metal targets. By `rep` as otherwise they might compile into calls of themselves.
global_asm!(
    r#"
    .section .text.mem, "ax"
    .global memcpy
memcpy:
    pushl %esi
    pushl %edi
    movl 12(%esp), %edi
    movl 16(%esp), %esi
    movl 20(%esp), %ecx
    movl %edi, %eax
    rep movsb
    popl %edi
    popl %esi
    ret

    .global memmove
memmove:
    pushl %esi
    pushl %edi
    movl 12(%esp), %edi
    movl 16(%esp), %esi
    movl 20(%esp), %ecx
    movl %edi, %eax
    movl %edi, %edx
    subl %esi, %edx
    cmpl %ecx, %edx
    jae 1f
    # The destination starts inside the source, so it goes from the end.
    leal -1(%esi, %ecx), %esi
    leal -1(%edi, %ecx), %edi
    std
    rep movsb
    cld
    jmp 2f
1:  rep movsb
2:  popl %edi
    popl %esi
    ret

    .global memset
memset:
    pushl %edi
    movl 8(%esp), %edi
    movl 12(%esp), %eax
    movl 16(%esp), %ecx
    movl %edi, %edx
    rep stosb
    movl %edx, %eax
    popl %edi
    ret

    .global memcmp
    .global bcmp
memcmp:
bcmp:
    pushl %esi
    pushl %edi
    movl 12(%esp), %esi
    movl 16(%esp), %edi
    movl 20(%esp), %ecx
    xorl %eax, %eax
    # With a count of zero, this compares nothing, and leaves the flags as this zeroing did: equal.
    cmpl %ecx, %ecx
    repe cmpsb
    je 1f
    movzbl -1(%esi), %eax
    movzbl -1(%edi), %ecx
    subl %ecx, %eax
1:  popl %edi
    popl %esi
    ret
    .text
    "#,
    options(att_syntax)
);

// What the prebuilt `core` was compiled to call, for a panic to unwind. Nothing here does.
#[unsafe(no_mangle)]
extern "C" fn rust_eh_personality() {}

#[unsafe(no_mangle)]
extern "C" fn _Unwind_Resume() -> ! {
    unreachable!("nothing unwinds")
}

const DEBUG_EXIT_PORT: u16 = 0xf4;

/// The chipset's reset control register. Bit 2 going high resets, and bit 3 asks for a full
/// power cycle.
const RESET_CONTROL_PORT: u16 = 0xcf9;
const RESET_WARM: u8 = 0x06;
const RESET_COLD: u8 = 0x0e;

const PCI_CONFIG_ADDRESS: u16 = 0xcf8;
const PCI_CONFIG_DATA: u16 = 0xcfc;
const PCI_ENABLE: u32 = 1 << 31;
/// Bus 0, device 31, function 0.
const LPC_BRIDGE: u32 = 31 << 11;
const LPC_PMBASE: u32 = 0x40;
const PMBASE_MASK: u32 = 0xff80;
const PM1_CONTROL_OFFSET: u16 = 4;
/// `SLP_EN`, with a sleep type of zero, which on q35 is S5.
const PM1_SOFT_OFF: u16 = 1 << 13;
const POWER_OFF_WAIT_SPINS: u32 = 100_000_000;

const FLAGS_IF: usize = 1 << 9;
const VECTORS: usize = 256;
const STUB_SIZE: usize = 16;
const KERNEL_CS: u64 = 0x08;
const INTERRUPT_GATE: u64 = 0x8e;

/// Saved by `hermes_switch`: x87 state, four registers, and the address it returns to.
const X87_STATE: usize = 108;
const SWITCH_REGS: usize = 4;
const WORD: usize = size_of::<usize>();
const EBX_SLOT: usize = 2;
/// What `fninit` leaves, as far as `frstor` is concerned: the control word, the status word, and an
/// empty stack by its tags.
const X87_CONTROL: usize = 0x37f;
const X87_TAGS_EMPTY: usize = 0xffff;

#[repr(C, align(8))]
struct Idt([u64; VECTORS]);

/// Filled in once by `init`, before interrupts are enabled, and then only read by the CPU.
static mut IDT: Idt = Idt([0; VECTORS]);

#[repr(C, packed)]
struct IdtPointer {
    limit: u16,
    base: u32,
}

unsafe extern "C" {
    static __idt_stubs: u8;
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
    fn hermes_x86_probe_preempt(seed: usize, iterations: usize) -> usize;
    fn hermes_x86_probe_clobber();
    fn hermes_x86_probe_switch(seed: usize, f: extern "C" fn()) -> usize;
}

fn outb(port: u16, value: u8) {
    // SAFETY: only used on the debug-exit and reset control ports.
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack)) };
}

fn outw(port: u16, value: u16) {
    // SAFETY: only used on the ACPI control port found by `acpi_pm_base`.
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack)) };
}

fn outl(port: u16, value: u32) {
    // SAFETY: only used to select a PCI configuration register.
    unsafe { asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack)) };
}

fn inl(port: u16) -> u32 {
    let value: u32;
    // SAFETY: only used to read a PCI configuration register.
    unsafe { asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack)) };
    value
}

/// Where the firmware put the ACPI registers, from the q35 LPC bridge's configuration space.
fn acpi_pm_base() -> u16 {
    outl(PCI_CONFIG_ADDRESS, PCI_ENABLE | LPC_BRIDGE | LPC_PMBASE);
    (inl(PCI_CONFIG_DATA) & PMBASE_MASK) as u16
}

pub struct Cpu;

// SAFETY: the assembly above follows the contract described on each trait method.
unsafe impl Arch for Cpu {
    type IrqKey = usize;

    fn init() {
        let stubs = &raw const __idt_stubs as u64;
        let idt = &raw mut IDT;
        for vector in 0..VECTORS {
            let stub = stubs + (vector * STUB_SIZE) as u64;
            let gate = (stub & 0xffff) | KERNEL_CS << 16 | INTERRUPT_GATE << 40 | (stub >> 16) << 48;
            // SAFETY: interrupts are masked and no other code touches the table.
            unsafe { (*idt).0[vector] = gate };
        }
        let pointer = IdtPointer {
            limit: (size_of::<Idt>() - 1) as u16,
            base: idt as u32,
        };
        // SAFETY: the table above is complete and static.
        unsafe { asm!("lidt [{}]", in(reg) &raw const pointer, options(nostack)) };
    }

    fn irq_lock() -> usize {
        let flags: usize;
        // SAFETY: reads EFLAGS and clears IF.
        unsafe { asm!("pushfd", "pop {}", "cli", out(reg) flags) };
        flags
    }

    fn irq_unlock(key: usize) {
        if key & FLAGS_IF != 0 {
            Self::irq_enable();
        }
    }

    fn irq_enable() {
        // SAFETY: sets IF. Not `nomem`: this has to be a barrier to the compiler as well.
        unsafe { asm!("sti", options(nostack)) };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        // `__thread_start` pushes one word and calls, at which point the stack has to be aligned.
        let entry_sp = (stack_top as usize & !15) - 3 * WORD;
        let sp = entry_sp - (X87_STATE + (SWITCH_REGS + 1) * WORD);
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            (sp as *mut u8).write_bytes(0, X87_STATE + (SWITCH_REGS + 1) * WORD);
            let x87 = sp as *mut usize;
            x87.write(X87_CONTROL);
            x87.add(2).write(X87_TAGS_EMPTY);
            let registers = (sp + X87_STATE) as *mut usize;
            registers.add(EBX_SLOT).write(arg);
            registers.add(SWITCH_REGS).write(__thread_start as *const () as usize);
        }
        Context { sp }
    }

    unsafe fn enter_user(_pc: usize, _arg: usize, _user_sp: usize, _kernel_sp: usize) -> ! {
        unreachable!("this port has no user mode: CONFIG_USERSPACE isn't set")
    }

    fn set_kernel_stack(_kernel_sp: usize) {}

    /// Nothing, but for what the compiler might do: hardware notices writes to code.
    fn sync_icache(_start: usize, _size: usize) {
        // SAFETY: does nothing, but has to be thought to read memory.
        unsafe { asm!("", options(nostack, preserves_flags)) };
    }

    fn probe_privileged_operation() {
        // SAFETY: only changes the interrupt flag, and everything's in ring 0.
        unsafe { asm!("cli", "sti", options(nomem, nostack)) };
    }

    fn reschedule() {
        let mut pair = [core::ptr::null_mut(); 2];
        // SAFETY: interrupts are masked per this method's contract, and the kernel
        // returns contexts that outlive the switch.
        unsafe {
            if hermes_pick_switch(&mut pair) {
                hermes_switch(pair[0], pair[1]);
            }
        }
    }

    fn idle_wait() {
        // SAFETY: sti only takes effect after the next instruction, so an interrupt
        // can't slip in between it and hlt and leave the CPU halted with it serviced.
        unsafe { asm!("sti", "hlt", "cli", options(nostack)) };
    }

    fn cycle_count() -> u64 {
        let (low, high): (u32, u32);
        // SAFETY: reads the time stamp counter.
        unsafe { asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack)) };
        (high as u64) << 32 | low as u64
    }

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

    fn reset(kind: ResetKind) -> ! {
        outb(
            RESET_CONTROL_PORT,
            match kind {
                ResetKind::Warm => RESET_WARM,
                ResetKind::Cold => RESET_COLD,
            },
        );
        loop {
            // SAFETY: halting has no memory effects.
            unsafe { asm!("hlt", options(nomem, nostack)) };
        }
    }

    fn power_off() -> ! {
        outw(acpi_pm_base() + PM1_CONTROL_OFFSET, PM1_SOFT_OFF);
        // QEMU acts on that when it next gets a moment, and the CPU runs on until then.
        for _ in 0..POWER_OFF_WAIT_SPINS {
            core::hint::spin_loop();
        }
        Self::exit(ExitCode::Failure)
    }

    fn coredump_target() -> u16 {
        // Zephyr's COREDUMP_TGT_X86.
        1
    }

    #[cfg(CONFIG_DEBUG_COREDUMP)]
    fn coredump_registers(out: &mut [u8]) -> Option<(u16, usize)> {
        coredump::registers(out)
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        // SAFETY: saves and restores what the ABI says it must, and only then fills them.
        unsafe { hermes_x86_probe_preempt(seed, iterations) != 0 }
    }

    fn probe_clobber_caller_saved() {
        // SAFETY: only touches what a call may.
        unsafe { hermes_x86_probe_clobber() };
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        // SAFETY: as for the other probes, and `f` follows the C ABI.
        unsafe { hermes_x86_probe_switch(seed, f) != 0 }
    }
}

/// x86 keeps caches coherent with each other and with devices. There's little to do by them, so none
/// of it is done: `CPU_HAS_DCACHE` isn't set for this port.
// SAFETY: says it has none, by the trait's defaults.
unsafe impl Cache for Cpu {}

/// Registers as a fatal exception found them, saved by `__trap_common`: the vector, the error code,
/// eax, ecx, edx, ebx, esp, ebp, esi, edi, eip, eflags and cs, and a word that's non-zero once they're
/// there.
#[cfg(CONFIG_DEBUG_COREDUMP)]
mod coredump {
    const WORDS: usize = 13;

    #[unsafe(no_mangle)]
    static mut hermes_fault_regs: [u32; WORDS + 1] = [0; WORDS + 1];

    /// Zephyr's ia32 architecture block, version 1.
    pub fn registers(out: &mut [u8]) -> Option<(u16, usize)> {
        // SAFETY: written only on the way to a fatal error, which doesn't return, and read by that
        // error's handling. A plain copy of words.
        let saved = unsafe { core::ptr::read_volatile(&raw const hermes_fault_regs) };
        if saved[WORDS] == 0 {
            return None;
        }
        for (word, chunk) in saved[..WORDS].iter().zip(out.get_mut(..WORDS * 4)?.chunks_mut(4)) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        Some((1, WORDS * 4))
    }
}
