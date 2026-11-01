//! x86_64 port, on QEMU `q35`.
//!
//! QEMU's Multiboot loader rejects ELF64, so the image carries a PVH note. PVH
//! enters in 32-bit protected mode with paging off, and the trampoline below
//! takes the CPU to long mode before any Rust runs.
#![no_std]

mod cache;

pub use cache::has_clflushopt;
use core::arch::{asm, global_asm};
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
    # Caches: reset has them off, in a way only a firmware has dealt with, and this isn't to rely on that.
    movl %cr0, %eax
    andl $0x9fffffff, %eax      # not CD, not NW
    .if {dcache} == 0
    orl $0x40000000, %eax       # CD
    .endif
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
    pushq $0
    .endif
    pushq $vector
    jmp __trap_common
    .set vector, vector + 1
    .endr

    # On entry the stack holds the CPU's 5-word frame, the error code and the vector: 7 words.
    # With the padding and the 10 registers pushed here that's 18, so the stack stays aligned
    # to 16, given the CPU aligned it before pushing its frame. A trap from user mode arrived
    # on the kernel stack in the TSS, and an IDT gate won't let user mode arrive any other way.
    .equ SLOT_RBX, 0
    .equ SLOT_R10, 16
    .equ SLOT_RDI, 40
    .equ SLOT_RSI, 48
    .equ SLOT_RDX, 56
    .equ SLOT_RAX, 72
    .equ SLOT_VECTOR, 88
    .equ SLOT_ERROR, 96
    .equ SLOT_RIP, 104
    .equ SLOT_CS, 112
    .equ SLOT_RFLAGS, 120
    .equ VECTOR_SYSCALL, 0x80
    .equ VECTOR_PAGE_FAULT, 14
__trap_common:
    pushq $0
    pushq %rax
    pushq %rcx
    pushq %rdx
    pushq %rsi
    pushq %rdi
    pushq %r8
    pushq %r9
    pushq %r10
    pushq %r11
    pushq %rbx

    movq %rsp, %rbx
    movq SLOT_VECTOR(%rsp), %rdi
    cmpq $32, %rdi
    jae 3f

    .if {paging}
    cmpq $VECTOR_PAGE_FAULT, %rdi
    jne 6f
    movq SLOT_ERROR(%rsp), %rdi
    movq %cr2, %rsi
    movq SLOT_RFLAGS(%rsp), %rdx
    call hermes_arch_page_fault
    testb %al, %al
    jnz 5f
    movq SLOT_VECTOR(%rsp), %rdi
6:
    .endif

    testb $3, SLOT_CS(%rsp)
    jnz 1f

    # A CPU exception in the kernel is always fatal. Cause is the vector, address the saved RIP.
    movq SLOT_RIP(%rsp), %rsi
    leaq __irq_stack_top(%rip), %rsp
    call hermes_fatal
1:
    movq SLOT_RIP(%rsp), %rsi
    cmpq $VECTOR_PAGE_FAULT, %rdi
    jne 2f
    movq %cr2, %rsi
2:
    call hermes_user_fault
    # It doesn't return here: this thread never runs again.
    ud2
3:
    cmpq $VECTOR_SYSCALL, %rdi
    jne 4f

    # A system call runs like any kernel code, preemptible on the thread's kernel stack.
    sti
    movq SLOT_RAX(%rsp), %rdi
    movq %rdi, %rax
    movq SLOT_RDI(%rsp), %rsi
    movq SLOT_RSI(%rsp), %rdx
    movq SLOT_RDX(%rsp), %rcx
    movq SLOT_R10(%rsp), %r8
    call hermes_syscall
    cli
    movq %rax, SLOT_RAX(%rsp)
    jmp 5f
4:
    leaq __irq_stack_top(%rip), %rsp
    call hermes_irq
    movq %rbx, %rsp
    call hermes_irq_exit
5:
    popq %rbx
    popq %r11
    popq %r10
    popq %r9
    popq %r8
    popq %rdi
    popq %rsi
    popq %rdx
    popq %rcx
    popq %rax
    addq $24, %rsp
    iretq

    # hermes_switch(from: *mut Context, to: *const Context)
    # Its own section, so images without threads can drop it.
    .section .text.switch, "ax"
    .global hermes_switch
hermes_switch:
    pushq %rbp
    pushq %rbx
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    movq %rsp, (%rdi)
    movq (%rsi), %rsp
    popq %r15
    popq %r14
    popq %r13
    popq %r12
    popq %rbx
    popq %rbp
    ret

    # First run of a thread: r12 holds its argument.
    .global __thread_start
__thread_start:
    movq %r12, %rdi
    sti
    call hermes_thread_main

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
    paging = const cfg!(CONFIG_DEMAND_PAGING) as u32,
    dcache = const cfg!(CONFIG_DCACHE) as u32,
    options(att_syntax)
);

/// Works out what a page fault was, and sends it to the kernel.
#[cfg(CONFIG_DEMAND_PAGING)]
#[unsafe(no_mangle)]
extern "C" fn hermes_arch_page_fault(error: u64, address: usize, rflags: u64) -> bool {
    use hermes_arch_api::{FAULT_EXECUTE, FAULT_INTERRUPTS_ON, FAULT_USER, FAULT_WRITE, hermes_page_fault};
    const WRITE: u64 = 1 << 1;
    const USER: u64 = 1 << 2;
    const RESERVED_BITS: u64 = 1 << 3;
    const INSTRUCTION: u64 = 1 << 4;
    // That's a page table that's wrong, and nothing paging could do about it.
    if error & RESERVED_BITS != 0 {
        return false;
    }
    let mut flags = 0;
    if error & WRITE != 0 {
        flags |= FAULT_WRITE;
    }
    if error & INSTRUCTION != 0 {
        flags |= FAULT_EXECUTE;
    }
    if error & USER != 0 {
        flags |= FAULT_USER;
    }
    if rflags & FLAGS_IF != 0 {
        flags |= FAULT_INTERRUPTS_ON;
    }
    // SAFETY: the trap path saved everything, so this is thread level on this thread's stack.
    unsafe { hermes_page_fault(address, flags) }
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

const FLAGS_IF: u64 = 1 << 9;
const VECTORS: usize = 256;
const STUB_SIZE: usize = 16;
const KERNEL_CS: u64 = 0x08;
const INTERRUPT_GATE: u64 = 0x8e;
/// An interrupt gate user mode may use as well, with `int`.
const USER_INTERRUPT_GATE: u64 = 0xee;
const VECTOR_SYSCALL: usize = 0x80;

const USER_CS: u64 = 0x18 | 3;
const USER_SS: u64 = 0x20 | 3;
const TSS_SELECTOR: u16 = 0x28;
/// Interrupts on, and no I/O privilege.
const USER_FLAGS: u64 = 1 << 9 | 1 << 1;

/// The CPU's task state segment: only the stack it loads on entering the kernel is used.
#[repr(C, packed)]
struct Tss {
    reserved0: u32,
    rsp0: u64,
    rsp1_2: [u64; 2],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

static mut TSS: Tss = Tss {
    reserved0: 0,
    rsp0: 0,
    rsp1_2: [0; 2],
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    iomap_base: size_of::<Tss>() as u16,
};

/// Where a double fault runs, as what causes one could be a stack that's gone, on a guard page: there's
/// no other way out of pushing a frame there, and the CPU would just reset.
#[cfg(CONFIG_MM)]
static mut DOUBLE_FAULT_STACK: DoubleFaultStack = DoubleFaultStack([0; 4096]);

#[cfg(CONFIG_MM)]
#[repr(align(16))]
struct DoubleFaultStack(#[allow(dead_code)] [u8; 4096]);

/// The first of the TSS's interrupt stacks.
#[cfg(CONFIG_MM)]
const DOUBLE_FAULT_IST: u64 = 1;
#[cfg(CONFIG_MM)]
const VECTOR_DOUBLE_FAULT: usize = 8;

/// The boot flow's descriptors, the same again for user mode, and the TSS's, filled in by
/// `init`. An I/O map base past the TSS's end means user mode gets no I/O ports.
static mut GDT: [u64; 7] = [
    0,
    0x00af_9a00_0000_ffff,
    0x00cf_9200_0000_ffff,
    0x00af_fa00_0000_ffff,
    0x00cf_f200_0000_ffff,
    0,
    0,
];

#[repr(C, packed)]
struct GdtPointer {
    limit: u16,
    base: u64,
}

/// Saved by `hermes_switch`, followed by the address it returns to. The thread's first
/// instruction therefore finds the stack aligned to 16, and `call` keeps it to the ABI.
const SWITCH_REGS: usize = 6;
const R12_SLOT: usize = 3;
const RETURN_SLOT: usize = 6;

#[repr(C, align(16))]
struct Idt([[u64; 2]; VECTORS]);

/// Filled in once by `init`, before interrupts are enabled, and then only read by the CPU.
static mut IDT: Idt = Idt([[0; 2]; VECTORS]);

#[repr(C, packed)]
struct IdtPointer {
    limit: u16,
    base: u64,
}

unsafe extern "C" {
    static __idt_stubs: u8;
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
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
    type IrqKey = u64;

    fn init() {
        #[cfg(CONFIG_MM)]
        // SAFETY: interrupts are masked and nothing's using this yet.
        unsafe {
            let top = (&raw mut DOUBLE_FAULT_STACK) as u64 + size_of::<DoubleFaultStack>() as u64;
            (&raw mut TSS.ist).cast::<u64>().write_unaligned(top);
        }
        let tss = &raw const TSS as u64;
        let gdt = &raw mut GDT;
        let limit = size_of::<Tss>() as u64 - 1;
        // SAFETY: interrupts are masked and no other code touches the table.
        unsafe {
            (*gdt)[5] = limit & 0xffff | (tss & 0xff_ffff) << 16 | 0x89 << 40 | (tss >> 24 & 0xff) << 56;
            (*gdt)[6] = tss >> 32;
        }
        let pointer = GdtPointer {
            limit: (size_of::<[u64; 7]>() - 1) as u16,
            base: gdt as u64,
        };
        // SAFETY: the table above holds what the CPU's segment registers already refer to.
        unsafe {
            asm!("lgdt [{}]", in(reg) &raw const pointer, options(nostack));
            asm!("ltr {:x}", in(reg) TSS_SELECTOR, options(nostack));
        }

        let stubs = &raw const __idt_stubs as u64;
        let idt = &raw mut IDT;
        for vector in 0..VECTORS {
            let stub = stubs + (vector * STUB_SIZE) as u64;
            let gate = if vector == VECTOR_SYSCALL {
                USER_INTERRUPT_GATE
            } else {
                INTERRUPT_GATE
            };
            #[cfg(CONFIG_MM)]
            let gate = if vector == VECTOR_DOUBLE_FAULT {
                gate << 8 | DOUBLE_FAULT_IST
            } else {
                gate << 8
            };
            #[cfg(not(CONFIG_MM))]
            let gate = gate << 8;
            let low = (stub & 0xffff) | KERNEL_CS << 16 | gate << 32 | (stub >> 16 & 0xffff) << 48;
            let high = stub >> 32;
            // SAFETY: interrupts are masked and no other code touches the table.
            unsafe { (*idt).0[vector] = [low, high] };
        }
        let pointer = IdtPointer {
            limit: (size_of::<Idt>() - 1) as u16,
            base: idt as u64,
        };
        // SAFETY: the table above is complete and static.
        unsafe { asm!("lidt [{}]", in(reg) &raw const pointer, options(nostack)) };
    }

    fn irq_lock() -> u64 {
        let flags: u64;
        // SAFETY: reads RFLAGS and clears IF.
        unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags) };
        flags
    }

    fn irq_unlock(key: u64) {
        if key & FLAGS_IF != 0 {
            Self::irq_enable();
        }
    }

    fn irq_enable() {
        // Not `nomem`: this has to be a barrier to the compiler as well, or memory the lock protects
        // could be accessed outside it, and values cached across a wait for an interrupt to change them.
        // SAFETY: sets IF.
        unsafe { asm!("sti", options(nostack)) };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let sp = (stack_top as usize & !15) - (SWITCH_REGS + 1) * size_of::<usize>();
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top.
        unsafe {
            frame.write_bytes(0, SWITCH_REGS + 1);
            frame.add(R12_SLOT).write(arg);
            frame.add(RETURN_SLOT).write(__thread_start as *const () as usize);
        }
        Context { sp }
    }

    unsafe fn enter_user(pc: usize, arg: usize, user_sp: usize, _kernel_sp: usize) -> ! {
        // SAFETY: iretq goes to `pc` in ring 3 with interrupts on, and from there on traps use
        // the stack in the TSS, set when this thread was switched to. Nothing of the kernel's
        // stays in a register.
        unsafe {
            asm!(
                "cli",
                "push {ss}",
                "push {user_sp}",
                "push {flags}",
                "push {cs}",
                "push {pc}",
                "xor eax, eax", "xor ebx, ebx", "xor ecx, ecx", "xor edx, edx",
                "xor esi, esi", "xor ebp, ebp", "xor r8d, r8d", "xor r9d, r9d",
                "xor r10d, r10d", "xor r11d, r11d", "xor r12d, r12d", "xor r13d, r13d",
                "xor r14d, r14d", "xor r15d, r15d",
                "iretq",
                ss = const USER_SS,
                cs = const USER_CS,
                flags = const USER_FLAGS,
                pc = in(reg) pc,
                user_sp = in(reg) user_sp,
                in("rdi") arg,
                options(noreturn),
            )
        }
    }

    fn set_kernel_stack(kernel_sp: usize) {
        // SAFETY: interrupts are masked, and the CPU only reads this on a trap from user mode.
        unsafe {
            (&raw mut TSS)
                .cast::<u8>()
                .add(4)
                .cast::<u64>()
                .write_unaligned(kernel_sp as u64)
        };
    }

    /// Nothing to do: x86 keeps instruction fetches coherent by itself.
    /// Nothing, but for what the compiler might do: hardware notices writes to code, and a jump to it,
    /// as the next thing that happens to it is, is what the architecture asks for.
    fn sync_icache(_start: usize, _size: usize) {
        // SAFETY: does nothing, but has to be thought to read memory.
        unsafe { asm!("", options(nostack, preserves_flags)) };
    }

    fn probe_privileged_operation() {
        // SAFETY: only changes the interrupt flag, or traps. It's put back at once.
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

    /// ACPI's S5, which SeaBIOS has set up by the time the image runs.
    fn power_off() -> ! {
        let base = acpi_pm_base();
        if base != 0 {
            outw(base + PM1_CONTROL_OFFSET, PM1_SOFT_OFF);
            // It doesn't take effect at once. On QEMU, this keeps running until the emulator gets
            // to the request, and carrying on to report a failure could get there first.
            for _ in 0..POWER_OFF_WAIT_SPINS {
                core::hint::spin_loop();
            }
        }
        Self::exit(ExitCode::Failure)
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        let ok: usize;
        // SAFETY: rbx and rbp can't be asm operands, so they're saved by hand and the
        // stack pointer doesn't move between saving and restoring. Everything else used
        // is a declared clobber. r14 and r15 hold the seed and counter.
        unsafe {
            asm!(
                "push rbx",
                "push rbp",
                "lea rax, [r15 + 1]",
                "lea rbx, [r15 + 2]",
                "lea rcx, [r15 + 3]",
                "lea rdx, [r15 + 4]",
                "lea rsi, [r15 + 5]",
                "lea rdi, [r15 + 6]",
                "lea rbp, [r15 + 7]",
                "lea r8, [r15 + 8]",
                "lea r9, [r15 + 9]",
                "lea r10, [r15 + 10]",
                "lea r11, [r15 + 11]",
                "lea r12, [r15 + 12]",
                "lea r13, [r15 + 13]",
                "2:",
                "lea rax, [rax - 1]", "cmp rax, r15", "jne 3f",
                "lea rax, [rbx - 2]", "cmp rax, r15", "jne 3f",
                "lea rax, [rcx - 3]", "cmp rax, r15", "jne 3f",
                "lea rax, [rdx - 4]", "cmp rax, r15", "jne 3f",
                "lea rax, [rsi - 5]", "cmp rax, r15", "jne 3f",
                "lea rax, [rdi - 6]", "cmp rax, r15", "jne 3f",
                "lea rax, [rbp - 7]", "cmp rax, r15", "jne 3f",
                "lea rax, [r8 - 8]", "cmp rax, r15", "jne 3f",
                "lea rax, [r9 - 9]", "cmp rax, r15", "jne 3f",
                "lea rax, [r10 - 10]", "cmp rax, r15", "jne 3f",
                "lea rax, [r11 - 11]", "cmp rax, r15", "jne 3f",
                "lea rax, [r12 - 12]", "cmp rax, r15", "jne 3f",
                "lea rax, [r13 - 13]", "cmp rax, r15", "jne 3f",
                "lea rax, [r15 + 1]",
                "dec r14",
                "jnz 2b",
                "mov eax, 1",
                "jmp 4f",
                "3:",
                "xor eax, eax",
                "4:",
                "pop rbp",
                "pop rbx",
                inout("r15") seed => _,
                inout("r14") iterations => _,
                out("rax") ok,
                out("rcx") _, out("rdx") _, out("rsi") _, out("rdi") _,
                out("r8") _, out("r9") _, out("r10") _, out("r11") _, out("r12") _, out("r13") _,
            );
        }
        ok != 0
    }

    fn probe_clobber_caller_saved() {
        // SAFETY: every register written is declared as clobbered.
        unsafe {
            asm!(
                "mov rax, -1",
                "mov rcx, -1",
                "mov rdx, -1",
                "mov rsi, -1",
                "mov rdi, -1",
                "mov r8, -1",
                "mov r9, -1",
                "mov r10, -1",
                "mov r11, -1",
                out("rax") _, out("rcx") _, out("rdx") _, out("rsi") _, out("rdi") _, out("r8") _, out("r9") _, out("r10") _, out("r11") _,
            );
        }
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        let ok: usize;
        // SAFETY: as in probe_regs_survive_preemption; `f` follows the C ABI, so it
        // must preserve exactly what this checks. The stack is realigned for the call.
        unsafe {
            asm!(
                "push rbx",
                "push rbp",
                "mov rbp, rsp",
                "and rsp, -16",
                "mov r12, rax",
                "lea rbx, [r12 + 1]",
                "lea r13, [r12 + 2]",
                "lea r14, [r12 + 3]",
                "lea r15, [r12 + 4]",
                "push rbp",
                "sub rsp, 8",
                "lea rbp, [r12 + 5]",
                "call rcx",
                "lea rax, [rbp - 5]",
                "cmp rax, r12",
                "sete dl",
                "lea rax, [rbx - 1]", "cmp rax, r12", "sete al", "and dl, al",
                "lea rax, [r13 - 2]", "cmp rax, r12", "sete al", "and dl, al",
                "lea rax, [r14 - 3]", "cmp rax, r12", "sete al", "and dl, al",
                "lea rax, [r15 - 4]", "cmp rax, r12", "sete al", "and dl, al",
                "movzx eax, dl",
                "add rsp, 8",
                "pop rbp",
                "mov rsp, rbp",
                "pop rbp",
                "pop rbx",
                inout("rax") seed => ok,
                inout("rcx") f => _,
                out("rdx") _, out("rsi") _, out("rdi") _,
                out("r8") _, out("r9") _, out("r10") _, out("r11") _,
                out("r12") _, out("r13") _, out("r14") _, out("r15") _,
            );
        }
        ok != 0
    }
}
