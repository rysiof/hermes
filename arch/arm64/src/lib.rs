//! AArch64 port: runs at EL1, on whichever level the machine started it at.
//!
//! With hard float (`aarch64-unknown-none`) the compiler uses vector registers anywhere, in the
//! kernel and its interrupt handlers too, so the registers can't simply be a thread's. See the
//! comment on `__fp_take`.
#![no_std]

// Kconfig's FPU says what the Rust target does, which Kconfig can't choose: they have to agree.
#[cfg(all(target_feature = "neon", not(CONFIG_FPU)))]
compile_error!(
    "the Rust target uses the FP registers (aarch64-unknown-none): the board's defconfig needs CONFIG_FPU=y"
);
#[cfg(all(not(target_feature = "neon"), CONFIG_FPU))]
compile_error!("CONFIG_FPU=y, but the Rust target is aarch64-unknown-none-softfloat");

mod cache;

use core::arch::{asm, global_asm};
use hermes_arch_api::{Arch, Context, ExitCode, ResetKind, hermes_pick_switch};

/// What the boot code needs of the GIC if it's to leave the secure world: only code in that world
/// can give interrupts to the other one. Zero with no GICv3.
#[cfg(CONFIG_INTC_GICV3)]
mod boot_gic {
    pub const DIST: usize = hermes_dt::labels::gic::REG_ADDR;
    pub const REDIST: usize = hermes_dt::labels::gic::REG_ADDR_1;
}
#[cfg(not(CONFIG_INTC_GICV3))]
mod boot_gic {
    pub const DIST: usize = 0;
    pub const REDIST: usize = 0;
}

/// The PL061 only the secure world can reach that `virt,secure=on` has its power lines on, which
/// is what its firmware is meant to use. Zero on any other machine.
#[cfg(CONFIG_ARM64_SECURE_POWER_GPIO)]
const SECURE_POWER_GPIO: usize = hermes_dt::labels::secure_power_gpio::REG_ADDR;
#[cfg(not(CONFIG_ARM64_SECURE_POWER_GPIO))]
const SECURE_POWER_GPIO: usize = 0;

/// Whether all the machine's RAM is in the first gigabyte, with its devices just above it.
const LOW_RAM: bool = hermes_dt::chosen::sram::REG_ADDR < 0x4000_0000;
/// Where that low RAM's devices start, the first address that's not Normal memory at boot.
#[cfg(CONFIG_MMIO_WINDOW)]
const BOOT_DEVICES: usize = hermes_dt::labels::mmio_window::REG_ADDR;
#[cfg(not(CONFIG_MMIO_WINDOW))]
const BOOT_DEVICES: usize = 0;

// EL1 needs nothing from above it to run, and everything above it can get in its way, so whatever
// level this starts at is set up to leave alone what EL1 does, and left at once. The MMU goes on
// before any Rust runs: with it off all memory is Device, where the unaligned accesses rustc
// assumes are legal would fault.
global_asm!(
    r#"
    .equ HERMES_FP, {fp}
    .equ HERMES_MM, {mm}
    .equ HERMES_PAGING, {paging}
    .equ HERMES_COREDUMP, {coredump}
    .equ HERMES_LOW_RAM, {low_ram}
    .equ BOOT_DEVICES, {boot_devices}
    .equ GICD, {gicd}
    .equ GICR, {gicr}
    .equ SECURE_GPIO, {secure_gpio}
    .equ DCACHE_ON, {dcache}
    .equ ICACHE_ON, {icache}
    .equ HERMES_SMP, {smp}
    .equ HERMES_NESTED, {nested}
    .equ ISR_STACK_SIZE, {isr_stack_size}

    // The top of this CPU's interrupt stack, in `reg`. Changes `tmp` too.
    .macro IRQ_STACK_TOP reg, tmp
    .if HERMES_SMP
    mrs \tmp, mpidr_el1
    and \tmp, \tmp, #0xff
    add \tmp, \tmp, #1
    ldr \reg, =ISR_STACK_SIZE
    mul \tmp, \tmp, \reg
    ldr \reg, =__smp_irq_stacks
    add \reg, \reg, \tmp
    .else
    ldr \reg, =__irq_stack_top
    .endif
    .endm

    .equ SCTLR_RES1, 0x30500800
    .equ SCTLR_SPAN, 1 << 23
    .equ SPSR_EL1H_MASKED, 0x3c5
    .equ SPSR_EL2H_MASKED, 0x3c9

    // The saved state of the FP unit: see `__fp_take`.
    .equ FP_OWNER, 0
    .equ FP_THREAD, 8
    .equ FP_IN_IRQ, 16
    .equ FP_WANT_SWITCH, 24
    .equ FP_TRAPS, 32
    .equ FP_AREA, 528
    .equ FP_AREA_FPCR, 512
    .equ FP_AREA_FPSR, 520
    .equ CPACR_FP_ON, 3 << 20

    .section .text.boot, "ax"
    .global _start
_start:
    msr daifset, #0xf
    .if HERMES_SMP
    mov x22, xzr                // not a CPU that's been started by the first
    .endif

    // Machines that start every CPU here have one that's the boot CPU. The kernel uses one.
    mrs x0, mpidr_el1
    tst x0, #0xff
    b.ne __park_cpu

    // Remembered for how to reach firmware.
    mrs x20, CurrentEL
    lsr x20, x20, #2
    cmp x20, #3
    b.eq __boot_el3
    cmp x20, #2
    b.eq __boot_el2
    b __boot_el1

    // Nothing's ever sent to these, so this is the end of them. Not `wfe`, which QEMU spins on.
__park_cpu:
    wfi
    b __park_cpu

__boot_el3:
    // Non-secure, as secure software would be firmware, with AArch64 below. Interrupts, external
    // aborts and FP are all left to EL1.
    msr cptr_el3, xzr
    .if GICD
    // The GIC's security state, which from here on can't be changed. EL1 can't reach this.
    mov x0, #0xf
    msr ICC_SRE_EL3, x0
    isb
    ldr x0, =GICD
    mov w1, #(3 << 4)           // ARE_S and ARE_NS, with every group still off
    str w1, [x0]
1:  ldr w1, [x0]
    tbnz w1, #31, 1b
    mov w1, #-1
    mov x2, #4                  // the first word is SGIs and PPIs, which are in the redistributor
2:  add x3, x0, #0x80
    str w1, [x3, x2]
    add x2, x2, #4
    cmp x2, #(32 * 4)
    b.ne 2b
    ldr x0, =GICR
    ldr w1, [x0, #0x14]
    bic w1, w1, #2
    str w1, [x0, #0x14]
3:  ldr w1, [x0, #0x14]
    tbnz w1, #2, 3b
    ldr x0, =(GICR + 0x10080)
    mov w1, #-1
    str w1, [x0]
    .endif
    .if SECURE_GPIO
    adr x0, __el3_vectors
    msr vbar_el3, x0
    .endif
    mrs x0, id_aa64pfr0_el1
    ubfx x0, x0, #8, #4         // has it EL2?
    cbz x0, 4f
    ldr x1, =((1 << 10) | (1 << 8) | (3 << 4) | 1)
    msr scr_el3, x1
    adr x1, __boot_el2
    mov x2, #SPSR_EL2H_MASKED
    b 5f
4:  ldr x1, =((1 << 10) | (3 << 4) | 1)
    msr scr_el3, x1
    adr x1, __boot_el1
    mov x2, #SPSR_EL1H_MASKED
5:  msr elr_el3, x1
    msr spsr_el3, x2
    isb
    eret

__boot_el2:
    // AArch64 below, nothing routed or trapped here, and EL1 gets the physical timer.
    mov x0, #(1 << 31)
    msr hcr_el2, x0
    mov x0, #0x33ff
    msr cptr_el2, x0
    msr hstr_el2, xzr
    mrs x0, cnthctl_el2
    orr x0, x0, #3
    msr cnthctl_el2, x0
    msr cntvoff_el2, xzr
    mrs x0, midr_el1
    msr vpidr_el2, x0
    mrs x0, mpidr_el1
    msr vmpidr_el2, x0
    .if GICD
    mov x0, #0xf                // SRE, and let EL1 use its registers rather than trap
    msr ICC_SRE_EL2, x0
    isb
    .endif
    adr x0, __boot_el1
    msr elr_el2, x0
    mov x0, #SPSR_EL1H_MASKED
    msr spsr_el2, x0
    isb
    eret

__boot_el1:
    // Nothing's defined about caches and TLBs at reset, and a CPU may have lines marked valid and dirty
    // that say anything at all: with them on, those would be what's read, and could later overwrite
    // whatever they name in memory. So off first, whatever got here, and everything in them gone, as a
    // loader has to have written the image back to memory already, on any boot protocol.
    mrs x0, sctlr_el1
    ldr x1, =((1 << 12) | (1 << 2) | 1)
    bic x0, x0, x1
    msr sctlr_el1, x0
    isb
    ic iallu
    tlbi vmalle1
    dsb nsh
    isb
    .if HERMES_SMP
    // Not one that's being started later: every level as far as memory has what the first has been
    // doing in it, some of them shared with this one. PSCI hands over a CPU whose own are clean.
    cbnz x22, 7f
    .endif
    mov x0, xzr
    bl __dcache_by_set_way
7:

    // FP off, as it's off in reset state or not at all, and on later by the hard float code.
    msr cpacr_el1, xzr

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

    // SCTLR, whole, as its reset value is unknown on real hardware and some of what this has to
    // say differs by CPU: M on, C and I as configured, alignment checking off, the stack alignment checks, EL0
    // allowed WFI and WFE. The rest is the old behaviour of each bit, of which the one that matters
    // is SPAN: without it, an exception sets PSTATE.PAN, and the kernel can't read what EL0 can.
    // That's the image itself, in a domain's map, so PAN isn't something this port can have.
    ldr x0, =(SCTLR_RES1 | SCTLR_SPAN | (1 << 18) | (1 << 16) | (ICACHE_ON << 12) | (3 << 3) | (DCACHE_ON << 2) | 1)
    msr sctlr_el1, x0
    isb

    .if HERMES_SMP
    cbnz x22, __secondary_mmu_on
    .endif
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
    adrp x0, __boot_el
    strb w20, [x0, :lo12:__boot_el]
    .if HERMES_FP
    // Boot has its own FP state like a thread, and has FP from the start.
    adrp x0, __fp_state
    add x0, x0, :lo12:__fp_state
    adrp x1, __fp_boot
    add x1, x1, :lo12:__fp_boot
    str x1, [x0, #FP_THREAD]
    str x1, [x0, #FP_OWNER]
    mov x1, #CPACR_FP_ON
    msr cpacr_el1, x1
    isb
    .endif
    bl hermes_boot
5:  wfi
    b 5b

    .if HERMES_SMP
    // Where PSCI starts each other CPU: at this level or the one it runs at, MMU off, with what's in
    // `Cpu::start_cpu`'s call in x0, which is its stack. It goes the same way as the first, as far as
    // its own registers go. It leaves memory and the caches alone, as those are the first CPU's now.
    .global __secondary_start
__secondary_start:
    msr daifset, #0xf
    mov x21, x0
    mov x22, #1
    mrs x20, CurrentEL
    lsr x20, x20, #2
    cmp x20, #2
    b.eq __boot_el2
    b __boot_el1

__secondary_mmu_on:
    mov sp, x21
    bl hermes_secondary_main
6:  wfi
    b 6b
    .endif

    .ltorg

    .if SECURE_GPIO
    // On `virt,secure=on` there's nothing above the kernel, unless this is it: QEMU doesn't answer
    // PSCI there, as that's firmware's to do. So the kernel's `smc` comes here, for the two calls it
    // makes, and this does what real firmware for this machine does: asks for them by the
    // lines of a PL061 only the secure world can reach, on the rising edge.
    .equ PSCI_SYSTEM_OFF, 0x84000008
    .equ PSCI_SYSTEM_RESET, 0x84000009
    .equ PSCI_NOT_SUPPORTED, -1
    .balign 0x800
__el3_vectors:
    .rept 256
    b .
    .endr
    // Sync, lower EL, AArch64. Every other slot is an exception that can't happen.
    ldr x1, =PSCI_SYSTEM_OFF
    mov x2, #1
    cmp x0, x1
    b.eq 1f
    ldr x1, =PSCI_SYSTEM_RESET
    mov x2, #2
    cmp x0, x1
    b.eq 1f
    mov x0, #PSCI_NOT_SUPPORTED
    eret
1:  ldr x0, =SECURE_GPIO
    str w2, [x0, #0x400]        // that line is an output...
    str wzr, [x0, x2, lsl #2]   // ...that's low...
    str w2, [x0, x2, lsl #2]    // ...and then high. PL061 writes through a mask in the address.
2:  wfi
    b 2b
    .ltorg
    .endif

    // Exception vectors: 16 slots of 0x80 bytes. Threads run on SP_EL1, so only the
    // current-EL-with-SPx group can be taken from normal operation.
    .section .text.trap, "ax"
    .balign 0x800
    .global __vectors
__vectors:
    .rept 4
    .balign 0x80
    b __fatal_entry
    .endr
    .balign 0x80
    .if HERMES_FP || HERMES_MM
    b __kernel_sync_entry       // sync, current EL, SPx
    .else
    b __fatal_entry             // sync, current EL, SPx
    .endif
    .balign 0x80
    b __irq_entry               // IRQ, current EL, SPx
    .balign 0x80
    b __fatal_entry             // FIQ
    .balign 0x80
    b __fatal_entry             // SError
    .balign 0x80
    b __user_sync_entry         // sync, lower EL, AArch64
    .balign 0x80
    b __irq_entry               // IRQ, lower EL, AArch64
    .rept 6
    .balign 0x80
    b __fatal_entry
    .endr

__fatal_entry:
    .if HERMES_COREDUMP
    // Every register as it was, for a core dump, in Zephyr's layout: x0 to x18, the link register,
    // SPSR, ELR, the frame pointer and the stack pointer, and then a word to say they're there.
    // TPIDRRO_EL0 is nothing to the kernel, and somewhere to keep x0 meanwhile.
    msr tpidrro_el0, x0
    adrp x0, hermes_fault_regs
    add x0, x0, :lo12:hermes_fault_regs
    stp x1, x2, [x0, #8]
    stp x3, x4, [x0, #24]
    stp x5, x6, [x0, #40]
    stp x7, x8, [x0, #56]
    stp x9, x10, [x0, #72]
    stp x11, x12, [x0, #88]
    stp x13, x14, [x0, #104]
    stp x15, x16, [x0, #120]
    stp x17, x18, [x0, #136]
    str x30, [x0, #152]
    mrs x1, spsr_el1
    str x1, [x0, #160]
    mrs x1, elr_el1
    str x1, [x0, #168]
    str x29, [x0, #176]
    mov x1, sp
    str x1, [x0, #184]
    mrs x1, tpidrro_el0
    str x1, [x0, #0]
    mov x1, #1
    str x1, [x0, #192]
    .endif
    mrs x0, esr_el1
    mrs x1, elr_el1
    IRQ_STACK_TOP x2, x3
    mov sp, x2
    bl hermes_fatal

    // Saved on the interrupted stack: x0-x18 and x29-x30 as a handler may clobber them, x19
    // to remember that stack, the exception return state, and the user stack pointer. The
    // exception took us to SP_EL1, which user mode can't change, and which on the way back
    // to user mode is left at the top of the thread's kernel stack.
    .equ TRAP_FRAME, 34 * 8
    .equ SLOT_X8, 64
    .equ SLOT_SP_EL0, 192
    .equ EC_SVC64, 0x15
    .equ EC_FP, 0x07
    .equ EC_INSTRUCTION_ABORT_LOWER, 0x20
    .equ EC_INSTRUCTION_ABORT_SAME, 0x21
    .equ EC_DATA_ABORT_LOWER, 0x24
    .equ EC_DATA_ABORT_SAME, 0x25
    .equ SLOT_ELR, 176
    .equ SLOT_SPSR, 184

    .macro SAVE_FRAME
    sub sp, sp, #TRAP_FRAME
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x29, x30, [sp, #160]
    mrs x0, elr_el1
    mrs x1, spsr_el1
    stp x0, x1, [sp, #176]
    mrs x0, sp_el0
    str x0, [sp, #SLOT_SP_EL0]
    .endm

    .macro FP_STATE reg
    adrp \reg, __fp_state
    add \reg, \reg, :lo12:__fp_state
    .endm

    .macro FP_ENABLE tmp
    mov \tmp, #CPACR_FP_ON
    msr cpacr_el1, \tmp
    isb
    .endm

    .macro FP_DISABLE
    msr cpacr_el1, xzr
    isb
    .endm

    .macro FP_STORE base, tmp
    stp q0, q1, [\base, #0]
    stp q2, q3, [\base, #32]
    stp q4, q5, [\base, #64]
    stp q6, q7, [\base, #96]
    stp q8, q9, [\base, #128]
    stp q10, q11, [\base, #160]
    stp q12, q13, [\base, #192]
    stp q14, q15, [\base, #224]
    stp q16, q17, [\base, #256]
    stp q18, q19, [\base, #288]
    stp q20, q21, [\base, #320]
    stp q22, q23, [\base, #352]
    stp q24, q25, [\base, #384]
    stp q26, q27, [\base, #416]
    stp q28, q29, [\base, #448]
    stp q30, q31, [\base, #480]
    mrs \tmp, fpcr
    str \tmp, [\base, #FP_AREA_FPCR]
    mrs \tmp, fpsr
    str \tmp, [\base, #FP_AREA_FPSR]
    .endm

    .macro FP_LOAD base, tmp
    ldp q0, q1, [\base, #0]
    ldp q2, q3, [\base, #32]
    ldp q4, q5, [\base, #64]
    ldp q6, q7, [\base, #96]
    ldp q8, q9, [\base, #128]
    ldp q10, q11, [\base, #160]
    ldp q12, q13, [\base, #192]
    ldp q14, q15, [\base, #224]
    ldp q16, q17, [\base, #256]
    ldp q18, q19, [\base, #288]
    ldp q20, q21, [\base, #320]
    ldp q22, q23, [\base, #352]
    ldp q24, q25, [\base, #384]
    ldp q26, q27, [\base, #416]
    ldp q28, q29, [\base, #448]
    ldp q30, q31, [\base, #480]
    ldr \tmp, [\base, #FP_AREA_FPCR]
    msr fpcr, \tmp
    ldr \tmp, [\base, #FP_AREA_FPSR]
    msr fpsr, \tmp
    .endm

__irq_entry:
    SAVE_FRAME
    .if HERMES_FP
    FP_STATE x0
    mov x1, #1
    str x1, [x0, #FP_IN_IRQ]
    FP_DISABLE
    .endif
    mov x19, sp
    IRQ_STACK_TOP x0, x1
    .if HERMES_NESTED
    // A handler that's let this in is on the interrupt stack already, and goes on from where it is.
    // The frame's on this CPU's stack if it's below the top by less than the stack's size. Not with
    // FP, whose handlers have nowhere to keep what's in its registers: see `__fp_take`.
    sub x1, x0, x19
    ldr x2, =ISR_STACK_SIZE
    cmp x1, x2
    csel x0, x19, x0, lo
    .endif
    mov sp, x0
    mov x0, xzr
    bl hermes_irq
    mov sp, x19
    bl hermes_irq_exit
    .if HERMES_FP
    // What was held back: see `Cpu::reschedule`. All that's on this stack now is the frame, so
    // from here on nothing's suspended with what an interrupt handler had in FP registers.
    FP_STATE x19
    ldr x0, [x19, #FP_WANT_SWITCH]
    cbz x0, 2f
    str xzr, [x19, #FP_WANT_SWITCH]
    sub sp, sp, #16
    mov x0, sp
    bl hermes_pick_switch
    ldp x1, x2, [sp], #16
    str xzr, [x19, #FP_IN_IRQ]
    cbz w0, 2f
    mov x0, x1
    mov x1, x2
    bl hermes_switch
2:  FP_STATE x19
    str xzr, [x19, #FP_IN_IRQ]
    .endif
    b __trap_return

    .if HERMES_FP
    // The FP unit is off until something uses it, which traps to here. Two kinds of code run:
    //
    // - Thread level: a thread, including a system call on its behalf. This has saved registers,
    //   in `FP_THREAD`, an area at the top of its kernel stack. A user thread has two, so that what
    //   a system call does with them can't reach it: its own, and one for the kernel's use.
    // - Interrupt handlers, with `FP_IN_IRQ` set. These have no state to keep: they start with
    //   nothing, can't be interrupted, and no switch happens until they've ended.
    //
    // `FP_OWNER` is the area whose state is only in the registers, which goes back there when
    // anything else wants them. It's only ever the current thread's, as a switch saves it: an
    // owner that had exited, so that its stack was reused, would otherwise get written to later.
    //
    // So no-one sees what was in the registers before them: a thread gets all of them from its
    // area, whose zeros it started with, and an interrupt handler has nothing to give away.
    //
    // Clobbers x0, x1 and x30. Returns with FP on and interrupts masked.
__fp_take:
    FP_ENABLE x0
    FP_STATE x1
    ldr x0, [x1, #FP_TRAPS]
    add x0, x0, #1
    str x0, [x1, #FP_TRAPS]
    ldr x0, [x1, #FP_OWNER]
    cbz x0, 1f
    FP_STORE x0, x1
    FP_STATE x1
    str xzr, [x1, #FP_OWNER]
1:  ldr x0, [x1, #FP_IN_IRQ]
    cbz x0, 2f
    msr fpcr, xzr
    ret
2:  ldr x0, [x1, #FP_THREAD]
    str x0, [x1, #FP_OWNER]
    FP_LOAD x0, x1
    ret

__kernel_sync_fp:
    stp x0, x1, [sp, #-16]!
    str x30, [sp, #-16]!
    mrs x0, esr_el1
    lsr x0, x0, #26
    cmp x0, #EC_FP
    b.ne 1f
    bl __fp_take
    ldr x30, [sp], #16
    ldp x0, x1, [sp], #16
    eret
1:  ldr x30, [sp], #16
    ldp x0, x1, [sp], #16
    b __fatal_entry
    .endif

    .if HERMES_MM && !HERMES_FP
__kernel_sync_fp:
    b __fatal_entry
    .endif

    .if !HERMES_MM && HERMES_FP
__kernel_sync_entry:
    b __kernel_sync_fp
    .endif

    .if HERMES_MM
    // A guard page may be what it hit, with the stack pointer in there or just about to be. Nothing
    // can be saved on a stack like that, and trying would only come back here, for ever. This
    // has nowhere to keep even a register until it knows, except two that nothing depends on in the
    // kernel: `sp_el0` only means something on the way to user mode, which restores it from the frame.
__kernel_sync_entry:
    msr tpidr_el1, x0
    msr sp_el0, x1
    mrs x0, esr_el1
    lsr x0, x0, #26
    cmp x0, #EC_DATA_ABORT_SAME
    b.eq 1f
    cmp x0, #EC_INSTRUCTION_ABORT_SAME
    b.ne 2f
1:  mrs x0, far_el1
    mov x1, sp
    eor x0, x0, x1
    lsr x0, x0, #12
    cbz x0, __fatal_entry
    .if HERMES_PAGING
    mrs x0, tpidr_el1
    mrs x1, sp_el0
    b __kernel_page_fault
    .endif
2:  mrs x0, tpidr_el1
    mrs x1, sp_el0
    b __kernel_sync_fp
    .endif

    .if HERMES_PAGING
__kernel_page_fault:
    SAVE_FRAME
    .if HERMES_FP
    // This could have stopped anything, and what's about to run will use FP like any other code, so
    // all of that is put away here. It has to be live to do that, and it can be, as this is
    // thread level, unless the fault's in an interrupt handler, which will be refused.
    FP_STATE x2
    ldr x0, [x2, #FP_IN_IRQ]
    cbnz x0, 3f
    ldr x0, [x2, #FP_OWNER]
    cbnz x0, 1f
    bl __fp_take
    b 2f
1:  FP_ENABLE x0
2:  sub sp, sp, #FP_AREA
    mov x0, sp
    FP_STORE x0, x1
    mrs x0, esr_el1
    mrs x1, far_el1
    ldr x2, [sp, #(FP_AREA + SLOT_SPSR)]
    bl hermes_arch_page_fault
    mov x3, x0
    FP_STATE x2
    ldr x0, [x2, #FP_THREAD]
    str x0, [x2, #FP_OWNER]
    FP_ENABLE x0
    mov x0, sp
    FP_LOAD x0, x1
    add sp, sp, #FP_AREA
    cbz x3, 4f
    b __trap_return
3:
    .endif
    mrs x0, esr_el1
    mrs x1, far_el1
    ldr x2, [sp, #SLOT_SPSR]
    bl hermes_arch_page_fault
    cbz x0, 4f
    b __trap_return
4:  mrs x0, esr_el1
    ldr x1, [sp, #SLOT_ELR]
    IRQ_STACK_TOP x2, x3
    mov sp, x2
    bl hermes_fatal
    .endif

__user_sync_entry:
    SAVE_FRAME
    mrs x0, esr_el1
    lsr x1, x0, #26
    .if HERMES_FP
    cmp x1, #EC_FP
    b.ne 2f
    bl __fp_take
    b __trap_return
2:
    // On the kernel's side now, with its own FP state. The user's stays in the registers, until
    // and unless the kernel uses them.
    FP_STATE x2
    ldr x3, [x2, #FP_THREAD]
    add x3, x3, #FP_AREA
    str x3, [x2, #FP_THREAD]
    FP_DISABLE
    .endif
    cmp x1, #EC_SVC64
    b.eq 1f
    .if HERMES_PAGING
    cmp x1, #EC_DATA_ABORT_LOWER
    b.eq 2f
    cmp x1, #EC_INSTRUCTION_ABORT_LOWER
    b.ne 3f
2:  mrs x1, far_el1
    // Kept for afterwards, as an interrupt could have changed the registers.
    stp x0, x1, [sp, #-16]!
    ldr x2, [sp, #(16 + SLOT_SPSR)]
    bl hermes_arch_page_fault
    ldp x1, x2, [sp], #16
    cbnz x0, 4f
    mov x0, x1
    mov x1, x2
    b 5f
3:
    .endif
    mrs x1, far_el1
5:
    bl hermes_user_fault
    // It doesn't return here: this thread never runs again.
    brk #0
1:
    // A system call runs like any kernel code, preemptible on the thread's kernel stack.
    msr daifclr, #2
    ldr x0, [sp, #SLOT_X8]
    ldp x1, x2, [sp, #0]
    ldp x3, x4, [sp, #16]
    bl hermes_syscall
    msr daifset, #2
    str x0, [sp, #0]
4:
    .if HERMES_FP
    // Back to the user's. If the registers have the kernel's in them they're nobody's, and the
    // user's will replace them all when the user next wants them.
    FP_STATE x0
    ldr x1, [x0, #FP_THREAD]
    ldr x2, [x0, #FP_OWNER]
    cmp x1, x2
    b.ne 2f
    str xzr, [x0, #FP_OWNER]
2:  sub x1, x1, #FP_AREA
    str x1, [x0, #FP_THREAD]
    .endif

__trap_return:
    .if HERMES_FP
    // Whatever's at thread level can only use FP right away if the registers are its own.
    FP_STATE x0
    ldr x1, [x0, #FP_THREAD]
    ldr x2, [x0, #FP_OWNER]
    mov x3, xzr
    cmp x1, x2
    b.ne 2f
    mov x3, #CPACR_FP_ON
2:  msr cpacr_el1, x3
    isb
    .endif
    ldr x0, [sp, #SLOT_SP_EL0]
    msr sp_el0, x0
    ldp x0, x1, [sp, #176]
    msr elr_el1, x0
    msr spsr_el1, x1
    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x29, x30, [sp, #160]
    add sp, sp, #TRAP_FRAME
    eret

    // hermes_switch(from: *mut Context, to: *const Context)
    // Its own section, so images without threads can drop it.
    .section .text.switch, "ax"
    .if HERMES_FP
    .equ SWITCH_FRAME, 14 * 8
    .else
    .equ SWITCH_FRAME, 12 * 8
    .endif
    .global hermes_switch
hermes_switch:
    sub sp, sp, #SWITCH_FRAME
    stp x19, x20, [sp, #0]
    stp x21, x22, [sp, #16]
    stp x23, x24, [sp, #32]
    stp x25, x26, [sp, #48]
    stp x27, x28, [sp, #64]
    stp x29, x30, [sp, #80]
    .if HERMES_FP
    // Saved now rather than when it's needed, so that nothing's owed to a thread once it's left.
    FP_STATE x2
    ldr x3, [x2, #FP_OWNER]
    cbz x3, 1f
    FP_ENABLE x4
    FP_STORE x3, x4
    str xzr, [x2, #FP_OWNER]
1:  ldr x3, [x2, #FP_THREAD]
    str x3, [sp, #96]
    .endif
    mov x9, sp
    str x9, [x0]
    ldr x9, [x1]
    mov sp, x9
    .if HERMES_FP
    ldr x3, [sp, #96]
    str x3, [x2, #FP_THREAD]
    FP_DISABLE
    .endif
    ldp x19, x20, [sp, #0]
    ldp x21, x22, [sp, #16]
    ldp x23, x24, [sp, #32]
    ldp x25, x26, [sp, #48]
    ldp x27, x28, [sp, #64]
    ldp x29, x30, [sp, #80]
    add sp, sp, #SWITCH_FRAME
    ret

    // First run of a thread: x19 holds its argument.
    .global __thread_start
__thread_start:
    mov x0, x19
    msr daifclr, #2
    bl hermes_thread_main
    .ltorg

    // Identity map. 1 GiB blocks: first gigabyte Device (MMIO), second Normal (RAM). Where RAM is
    // in the first gigabyte with the devices at the end of it, that one has a table of 2 MiB blocks,
    // and it's the second that's Device.
    .section .rodata.boot_tables, "a"
    .balign 4096
__boot_l1_table:
    .if HERMES_LOW_RAM
    .quad __boot_l2_table + 3
    .quad 0x0000000040000000 | (1 << 10) | (0 << 2) | 1
    .else
    .quad 0x0000000000000000 | (1 << 10) | (0 << 2) | 1
    .quad 0x0000000040000000 | (1 << 10) | (3 << 8) | (1 << 2) | 1
    .endif
    // As Device, for a machine whose devices are up here, such as ZynqMP's.
    .quad 0x0000000080000000 | (1 << 10) | (0 << 2) | 1
    .quad 0x00000000c0000000 | (1 << 10) | (0 << 2) | 1
    .fill 508, 8, 0
    .if HERMES_LOW_RAM
__boot_l2_table:
    .set boot_block, 0
    .rept 512
    .if boot_block < BOOT_DEVICES
    .quad boot_block | (1 << 10) | (3 << 8) | (1 << 2) | 1
    .else
    .quad boot_block | (1 << 10) | (0 << 2) | 1
    .endif
    .set boot_block, boot_block + 0x200000
    .endr
    .endif
    "#,
    fp = const cfg!(target_feature = "neon") as u32,
    mm = const cfg!(CONFIG_MM) as u32,
    paging = const cfg!(CONFIG_DEMAND_PAGING) as u32,
    coredump = const cfg!(CONFIG_DEBUG_COREDUMP) as u32,
    low_ram = const LOW_RAM as u32,
    boot_devices = const BOOT_DEVICES,
    gicd = const boot_gic::DIST,
    gicr = const boot_gic::REDIST,
    secure_gpio = const SECURE_POWER_GPIO,
    dcache = const cfg!(CONFIG_DCACHE) as u32,
    icache = const cfg!(CONFIG_ICACHE) as u32,
    smp = const cfg!(CONFIG_SMP) as u32,
    nested = const cfg!(CONFIG_NESTED_INTERRUPTS) as u32,
    isr_stack_size = const hermes_config::ISR_STACK_SIZE,
);

/// Every CPU's interrupt stack, by number, each one growing down from the end of its part. Boot's
/// `__irq_stack_top` is one CPU's worth of stack, and the linker has no notion of how many there are.
#[cfg(CONFIG_SMP)]
#[repr(C, align(16))]
struct IrqStacks([[u8; hermes_config::ISR_STACK_SIZE as usize]; hermes_config::MP_MAX_NUM_CPUS as usize]);

#[cfg(CONFIG_SMP)]
const _: () = assert!((hermes_config::ISR_STACK_SIZE as usize).is_multiple_of(16));

// SAFETY: for the assembly: each part is only used by one CPU, with interrupts masked.
#[cfg(CONFIG_SMP)]
#[unsafe(no_mangle)]
static mut __smp_irq_stacks: IrqStacks =
    IrqStacks([[0; hermes_config::ISR_STACK_SIZE as usize]; hermes_config::MP_MAX_NUM_CPUS as usize]);

#[cfg(CONFIG_SMP)]
unsafe extern "C" {
    fn __secondary_start();
}

/// A thread's FP registers, as they are when not in the CPU.
#[cfg(target_feature = "neon")]
#[repr(C, align(16))]
struct FpArea([u8; FP_AREA]);

#[cfg(target_feature = "neon")]
const FP_AREA: usize = 528;

#[cfg(all(target_feature = "neon", CONFIG_NESTED_INTERRUPTS))]
compile_error!("nested interrupts on AArch64 need handlers that leave FP alone, which this target doesn't");

/// What the assembly above uses, as `FP_OWNER` and so on.
#[cfg(target_feature = "neon")]
#[repr(C)]
struct FpState {
    owner: *mut FpArea,
    thread: *mut FpArea,
    in_irq: usize,
    want_switch: usize,
    traps: usize,
}

// SAFETY: for the assembly, which only uses them with interrupts masked on one CPU.
#[cfg(target_feature = "neon")]
#[unsafe(no_mangle)]
static mut __fp_state: FpState = FpState {
    owner: core::ptr::null_mut(),
    thread: core::ptr::null_mut(),
    in_irq: 0,
    want_switch: 0,
    traps: 0,
};

#[cfg(target_feature = "neon")]
#[unsafe(no_mangle)]
static mut __fp_boot: FpArea = FpArea([0; FP_AREA]);

/// How many times something has had to wait for the FP unit, for tests that it's as lazy as it says.
#[cfg(target_feature = "neon")]
pub fn fp_traps() -> usize {
    // SAFETY: a word, which only exceptions write.
    unsafe { (&raw const __fp_state.traps).read_volatile() }
}

/// The level the machine started this image at: 1, 2 or 3. Written at boot, and only read after.
#[unsafe(no_mangle)]
static mut __boot_el: u8 = 0;

/// The exception level the machine started at, before the boot code left it for EL1.
pub fn boot_el() -> u8 {
    // SAFETY: written once, before any Rust ran.
    unsafe { (&raw const __boot_el).read_volatile() }
}

const SEMIHOSTING_SYS_EXIT: u64 = 0x18;
const ADP_STOPPED_APPLICATION_EXIT: u64 = 0x20026;

/// Zephyr's `semihost_exec`: the call `op`, on the block of 64-bit words at `args`, by A64's
/// `hlt 0xf000`, and what the host answered.
///
/// # Safety
///
/// `args` is the block `op` reads, and whatever it names the host may write: a buffer for a read.
#[cfg(CONFIG_SEMIHOST)]
pub unsafe fn semihost_exec(op: usize, args: *mut usize) -> isize {
    let result: isize;
    // SAFETY: a semihosting call; the host reads the block and what it points to, as the caller
    // says it may, and writes only x0.
    unsafe { asm!("hlt #0xf000", inout("x0") op => result, in("x1") args, options(nostack)) };
    result
}

unsafe extern "C" {
    static __vectors: u8;
    fn __thread_start();
    fn hermes_switch(from: *mut Context, to: *const Context);
    fn __boot_image(entry: usize) -> !;
}

// Goes to another image's entry with the data cache off and written back, then the MMU and the instruction
// cache off, and the TLBs and instruction cache invalidated, which is where `_start` expects to begin. The
// cache maintenance uses no memory, and nothing after it does either: the MMU's map was the identity.
global_asm!(
    r#"
    .section .text.__boot_image, "ax"
    .global __boot_image
    .type __boot_image, %function
__boot_image:
    mov x19, x0
    mrs x0, sctlr_el1
    bic x0, x0, #(1 << 2)
    msr sctlr_el1, x0
    isb
    mov x0, #1
    bl __dcache_by_set_way
    mrs x0, sctlr_el1
    mov x1, #((1 << 12) | 1)
    bic x0, x0, x1
    msr sctlr_el1, x0
    isb
    ic iallu
    tlbi vmalle1
    dsb nsh
    isb
    mov x0, xzr
    mov x1, xzr
    br x19
    .size __boot_image, . - __boot_image
    "#
);

/// Works out what a fault was, and sends those that page tables could have caused to the kernel.
#[cfg(CONFIG_DEMAND_PAGING)]
#[unsafe(no_mangle)]
extern "C" fn hermes_arch_page_fault(esr: u64, far: usize, spsr: u64) -> usize {
    use hermes_arch_api::{FAULT_EXECUTE, FAULT_INTERRUPTS_ON, FAULT_USER, FAULT_WRITE, hermes_page_fault};
    const FAULT_CLASS_MASK: u64 = 0x3c;
    const FAULT_TRANSLATION: u64 = 0x04;
    const FAULT_ACCESS: u64 = 0x08;
    const FAULT_PERMISSION: u64 = 0x0c;
    const WRITE_NOT_READ: u64 = 1 << 6;
    const CACHE_MAINTENANCE: u64 = 1 << 8;
    const SPSR_IRQ_MASKED: u64 = 1 << 7;
    const SPSR_EL_MASK: u64 = 0xc;
    const EC_INSTRUCTION_LOWER: u64 = 0x20;
    const EC_INSTRUCTION_SAME: u64 = 0x21;
    if !matches!(
        esr & FAULT_CLASS_MASK,
        FAULT_TRANSLATION | FAULT_ACCESS | FAULT_PERMISSION
    ) {
        return 0;
    }
    let class = esr >> 26;
    let mut flags = 0;
    if matches!(class, EC_INSTRUCTION_LOWER | EC_INSTRUCTION_SAME) {
        flags |= FAULT_EXECUTE;
    } else if esr & WRITE_NOT_READ != 0 && esr & CACHE_MAINTENANCE == 0 {
        flags |= FAULT_WRITE;
    }
    if spsr & SPSR_EL_MASK == 0 {
        flags |= FAULT_USER;
    }
    if spsr & SPSR_IRQ_MASKED == 0 {
        flags |= FAULT_INTERRUPTS_ON;
    }
    // SAFETY: the trap path saved everything, so this is thread level on this thread's stack.
    usize::from(unsafe { hermes_page_fault(far, flags) })
}

// With hard float, a switch also keeps where the thread's saved FP state is.
#[cfg(not(target_feature = "neon"))]
const SWITCH_REGS: usize = 12;
#[cfg(target_feature = "neon")]
const SWITCH_REGS: usize = 14;
#[cfg(target_feature = "neon")]
const FP_AREA_SLOT: usize = 12;
const X19: usize = 0;
const X30: usize = 11;
const DAIF_I: u64 = 1 << 7;

#[cfg(not(CONFIG_ARM64_BCM2835_PM))]
const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;
#[cfg(not(CONFIG_ARM64_BCM2835_PM))]
const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;

/// Asks whatever's above for PSCI's service, by the way there is at the level this started at, if
/// there's anything to ask. On
/// QEMU's `virt`, QEMU itself answers: at the first level it hasn't let this have, which with no
/// EL2 is `hvc`, and with EL2 is `smc`. At EL3 there's nothing there but what the boot code left,
/// which only answers `smc` if there's a way to do what's asked. With no way, this returns.
#[cfg(not(CONFIG_ARM64_BCM2835_PM))]
fn psci_call(function: u64) {
    if cfg!(CONFIG_ARM64_NO_FIRMWARE) {
        return;
    }
    // SAFETY: a firmware call. These functions take no arguments, and only return on failure.
    unsafe {
        match boot_el() {
            1 => asm!("hvc #0", inlateout("x0") function => _, lateout("x1") _, lateout("x2") _, lateout("x3") _),
            2 => asm!("smc #0", inlateout("x0") function => _, lateout("x1") _, lateout("x2") _, lateout("x3") _),
            _ if SECURE_POWER_GPIO != 0 => {
                asm!("smc #0", inlateout("x0") function => _, lateout("x1") _, lateout("x2") _, lateout("x3") _)
            }
            _ => {}
        }
    }
}

/// The BCM2835's power manager, which is how Linux does these on a Raspberry Pi too: its watchdog
/// resets the chip right away. If the firmware's own partition number says "halt", it stops there.
#[cfg(CONFIG_ARM64_BCM2835_PM)]
fn bcm2835_reset(halt: bool) {
    const PASSWORD: u32 = 0x5a00_0000;
    const RSTC_FULL_RESET: u32 = 0x20;
    const RSTC_WRCFG_MASK: u32 = 0x30;
    const RSTS_PARTITION_HALT: u32 = 0x555;
    const WATCHDOG_TICKS: u32 = 10;
    const PM: usize = hermes_dt::labels::pm::REG_ADDR;
    let (rstc, rsts, wdog) = (PM + 0x1c, PM + 0x20, PM + 0x24);
    // SAFETY: these registers are on the map of the kernel and of each domain, and this resets.
    unsafe {
        if halt {
            let value = (rsts as *const u32).read_volatile();
            (rsts as *mut u32).write_volatile(value | PASSWORD | RSTS_PARTITION_HALT);
        }
        (wdog as *mut u32).write_volatile(PASSWORD | WATCHDOG_TICKS);
        let value = (rstc as *const u32).read_volatile() & !RSTC_WRCFG_MASK;
        (rstc as *mut u32).write_volatile(value | PASSWORD | RSTC_FULL_RESET);
    }
    // That's not instant, by the ticks given, or under QEMU, whose main loop acts on it. If this
    // gets to the end of this, a second by the clock, the hardware isn't what it was said to be.
    let start = Cpu::cycle_count();
    while Cpu::cycle_count() - start < frequency_hz() {
        core::hint::spin_loop();
    }
}

#[cfg(CONFIG_ARM64_BCM2835_PM)]
fn frequency_hz() -> u64 {
    let hz: u64;
    // SAFETY: reads a read-only register.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack)) };
    hz
}

pub struct Cpu;

// SAFETY: the assembly above follows the contract described on each trait method.
unsafe impl Arch for Cpu {
    type IrqKey = u64;

    fn init() {
        // SAFETY: installs the 2 KiB-aligned vector table above.
        unsafe { asm!("msr vbar_el1, {}", "isb", in(reg) &raw const __vectors) };
    }

    #[cfg(CONFIG_SMP)]
    #[inline(always)]
    fn cpu_id() -> usize {
        let mpidr: u64;
        // SAFETY: reads a read-only register, which says the same thing for as long as this CPU exists.
        unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack, preserves_flags)) };
        (mpidr & 0xff) as usize
    }

    /// By PSCI, as for turning the machine off, with its stack in what comes back in x0.
    #[cfg(CONFIG_SMP)]
    fn start_cpu(cpu: usize, stack_top: *mut u8) -> bool {
        const PSCI_CPU_ON: u64 = 0xc400_0003;
        let (target, entry, context) = (cpu as u64, __secondary_start as *const () as u64, stack_top as u64);
        let result: i64;
        // SAFETY: a firmware call, which starts that CPU running only code it's been told to.
        unsafe {
            match boot_el() {
                1 => asm!("hvc #0", inlateout("x0") PSCI_CPU_ON => result, inlateout("x1") target => _,
                          inlateout("x2") entry => _, inlateout("x3") context => _),
                _ => asm!("smc #0", inlateout("x0") PSCI_CPU_ON => result, inlateout("x1") target => _,
                          inlateout("x2") entry => _, inlateout("x3") context => _),
            }
        }
        result == 0
    }

    #[cfg(CONFIG_SMP)]
    fn init_secondary() {
        // SAFETY: as in `init`.
        unsafe { asm!("msr vbar_el1, {}", "isb", in(reg) &raw const __vectors) };
    }

    fn irq_lock() -> u64 {
        let daif: u64;
        // Not `nomem`: this has to be a barrier to the compiler as well, or memory the lock protects
        // could be accessed outside it, and values cached across a wait for an interrupt to change them.
        // SAFETY: reads and sets only the IRQ mask.
        unsafe { asm!("mrs {}, daif", "msr daifset, #2", out(reg) daif, options(nostack)) };
        daif
    }

    fn irq_unlock(key: u64) {
        if key & DAIF_I == 0 {
            Self::irq_enable();
        }
    }

    fn irq_enable() {
        // Not `nomem`: this has to be a barrier to the compiler as well, or memory the lock protects
        // could be accessed outside it, and values cached across a wait for an interrupt to change them.
        // SAFETY: clears only the IRQ mask.
        unsafe { asm!("msr daifclr, #2", options(nostack)) };
    }

    fn init_context(stack_top: *mut u8, arg: usize) -> Context {
        let top = stack_top as usize & !15;
        #[cfg(target_feature = "neon")]
        let top = top - FP_AREA;
        let sp = top - SWITCH_REGS * size_of::<usize>();
        let frame = sp as *mut usize;
        // SAFETY: the caller owns the stack, and the frame fits below its top, as with hard float
        // does the FP area, which starts as all zeros: no rounding mode, no exceptions, no secrets.
        unsafe {
            frame.write_bytes(0, SWITCH_REGS);
            frame.add(X19).write(arg);
            frame.add(X30).write(__thread_start as *const () as usize);
            #[cfg(target_feature = "neon")]
            {
                (top as *mut u8).write_bytes(0, FP_AREA);
                frame.add(FP_AREA_SLOT).write(top);
            }
        }
        Context { sp }
    }

    unsafe fn enter_user(pc: usize, arg: usize, user_sp: usize, kernel_sp: usize) -> ! {
        // The kernel's own FP area for this thread is at the top of this stack, from `init_context`.
        // The user's goes below that. Nothing's in the registers for user mode yet, and it gets
        // nothing of the kernel's: all it can get is these zeros.
        #[cfg(target_feature = "neon")]
        let kernel_sp = {
            let area = kernel_sp - 2 * FP_AREA;
            // SAFETY: as for `__fp_state`; interrupts stay masked until the eret below. Nothing that
            // stays in use is on this part of the stack, or will be once the stack pointer moves.
            unsafe {
                asm!("msr daifset, #2", "msr cpacr_el1, xzr", "isb", options(nostack));
                let state = &raw mut __fp_state;
                (*state).owner = core::ptr::null_mut();
                (*state).thread = area as *mut FpArea;
            }
            area
        };
        // SAFETY: eret goes to `pc` at EL0t with interrupts on, per the zero SPSR, and from
        // there on exceptions use SP_EL1, set here. Nothing of the kernel's stays in a register.
        unsafe {
            asm!(
                "msr daifset, #2",
                "msr sp_el0, {user_sp}",
                "msr elr_el1, {pc}",
                "msr spsr_el1, xzr",
                "mov sp, {kernel_sp}",
                // With hard float that's the user's FP area, which has to be zeros.
                "mov x1, sp",
                "mov x2, #{fp_pairs}",
                "2:",
                "cbz x2, 3f",
                "stp xzr, xzr, [x1], #16",
                "sub x2, x2, #1",
                "b 2b",
                "3:",
                "mov x1, xzr", "mov x2, xzr", "mov x3, xzr", "mov x4, xzr", "mov x5, xzr",
                "mov x6, xzr", "mov x7, xzr", "mov x8, xzr", "mov x9, xzr", "mov x10, xzr",
                "mov x11, xzr", "mov x12, xzr", "mov x13, xzr", "mov x14, xzr", "mov x15, xzr",
                "mov x16, xzr", "mov x17, xzr", "mov x18, xzr", "mov x19, xzr", "mov x20, xzr",
                "mov x21, xzr", "mov x22, xzr", "mov x23, xzr", "mov x24, xzr", "mov x25, xzr",
                "mov x26, xzr", "mov x27, xzr", "mov x28, xzr", "mov x29, xzr", "mov x30, xzr",
                "eret",
                pc = in(reg) pc,
                user_sp = in(reg) user_sp,
                kernel_sp = in(reg) kernel_sp,
                fp_pairs = const if cfg!(target_feature = "neon") { 33 } else { 0 },
                in("x0") arg,
                options(noreturn),
            )
        }
    }

    /// Nothing to do: SP_EL1 belongs to the thread, and the switch swaps it.
    fn set_kernel_stack(_kernel_sp: usize) {}

    fn sync_icache(start: usize, size: usize) {
        cache::sync_icache(start, size);
    }

    fn probe_privileged_operation() {
        // SAFETY: only reads a register, or traps.
        unsafe { asm!("mrs {}, sctlr_el1", out(reg) _, options(nomem, nostack)) };
    }

    fn reschedule() {
        // Rust code that was then switched away from could have things in FP registers that a
        // call keeps, and interrupt handlers have nowhere to save those. So the switch waits
        // until there's no such code on the stack: the end of `__irq_entry`.
        #[cfg(target_feature = "neon")]
        // SAFETY: as for `__fp_state`; interrupts are masked per this method's contract.
        unsafe {
            let state = &raw mut __fp_state;
            if (*state).in_irq != 0 {
                (*state).want_switch = 1;
                return;
            }
        }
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
        // SAFETY: wfi wakes on a pending interrupt even with IRQs masked, so one that
        // arrived before this point isn't lost.
        unsafe { asm!("wfi", options(nostack)) };
    }

    fn cycle_count() -> u64 {
        let count: u64;
        // SAFETY: reads a read-only counter.
        unsafe { asm!("mrs {}, cntpct_el0", out(reg) count, options(nomem, nostack)) };
        count
    }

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

    /// The timers stopped, so that nothing's pending that the image didn't ask for, then caches and
    /// MMU off as `_start` expects to find them, with what's in the data cache written back first.
    unsafe fn boot_image(entry: usize) -> ! {
        // SAFETY: the caller has an image at `entry`. Nothing after this needs this image's memory.
        unsafe {
            asm!(
                "msr daifset, #0xf",
                "msr cntp_ctl_el0, xzr",
                "msr cntv_ctl_el0, xzr",
                "isb",
                options(nostack)
            );
            __boot_image(entry)
        }
    }

    /// PSCI has a warm reset as an optional extra, and QEMU doesn't implement that, so the two
    /// kinds are the same here.
    fn reset(_kind: ResetKind) -> ! {
        #[cfg(CONFIG_ARM64_BCM2835_PM)]
        bcm2835_reset(false);
        #[cfg(not(CONFIG_ARM64_BCM2835_PM))]
        psci_call(PSCI_SYSTEM_RESET);
        // PSCI doesn't return from this if it's there at all.
        Self::exit(ExitCode::Failure)
    }

    fn power_off() -> ! {
        #[cfg(CONFIG_ARM64_BCM2835_PM)]
        bcm2835_reset(true);
        #[cfg(not(CONFIG_ARM64_BCM2835_PM))]
        psci_call(PSCI_SYSTEM_OFF);
        // The only way there is, or a failure if there was another that should have worked.
        Self::exit(if cfg!(CONFIG_ARM64_NO_FIRMWARE) {
            ExitCode::Success
        } else {
            ExitCode::Failure
        })
    }

    fn coredump_target() -> u16 {
        // Zephyr's COREDUMP_TGT_ARM64.
        6
    }

    #[cfg(CONFIG_DEBUG_COREDUMP)]
    fn coredump_registers(out: &mut [u8]) -> Option<(u16, usize)> {
        coredump::registers(out)
    }

    fn probe_regs_survive_preemption(seed: usize, iterations: usize) -> bool {
        let ok: usize;
        // SAFETY: x18 and x19 are off limits to asm operands, so x19 is saved by hand
        // along with x29 and x30. x18 is left out of the probe. Everything else used
        // is declared as a clobber.
        unsafe {
            asm!(
                "stp x19, x29, [sp, #-32]!",
                "str x30, [sp, #16]",
                "add x1, x16, #1",
                "add x2, x16, #2",
                "add x3, x16, #3",
                "add x4, x16, #4",
                "add x5, x16, #5",
                "add x6, x16, #6",
                "add x7, x16, #7",
                "add x8, x16, #8",
                "add x9, x16, #9",
                "add x10, x16, #10",
                "add x11, x16, #11",
                "add x12, x16, #12",
                "add x13, x16, #13",
                "add x14, x16, #14",
                "add x15, x16, #15",
                "add x19, x16, #19",
                "add x20, x16, #20",
                "add x21, x16, #21",
                "add x22, x16, #22",
                "add x23, x16, #23",
                "add x24, x16, #24",
                "add x25, x16, #25",
                "add x26, x16, #26",
                "add x27, x16, #27",
                "add x28, x16, #28",
                "add x29, x16, #29",
                "add x30, x16, #30",
                "2:",
                "sub x0, x1, #1", "cmp x0, x16", "b.ne 3f",
                "sub x0, x2, #2", "cmp x0, x16", "b.ne 3f",
                "sub x0, x3, #3", "cmp x0, x16", "b.ne 3f",
                "sub x0, x4, #4", "cmp x0, x16", "b.ne 3f",
                "sub x0, x5, #5", "cmp x0, x16", "b.ne 3f",
                "sub x0, x6, #6", "cmp x0, x16", "b.ne 3f",
                "sub x0, x7, #7", "cmp x0, x16", "b.ne 3f",
                "sub x0, x8, #8", "cmp x0, x16", "b.ne 3f",
                "sub x0, x9, #9", "cmp x0, x16", "b.ne 3f",
                "sub x0, x10, #10", "cmp x0, x16", "b.ne 3f",
                "sub x0, x11, #11", "cmp x0, x16", "b.ne 3f",
                "sub x0, x12, #12", "cmp x0, x16", "b.ne 3f",
                "sub x0, x13, #13", "cmp x0, x16", "b.ne 3f",
                "sub x0, x14, #14", "cmp x0, x16", "b.ne 3f",
                "sub x0, x15, #15", "cmp x0, x16", "b.ne 3f",
                "sub x0, x19, #19", "cmp x0, x16", "b.ne 3f",
                "sub x0, x20, #20", "cmp x0, x16", "b.ne 3f",
                "sub x0, x21, #21", "cmp x0, x16", "b.ne 3f",
                "sub x0, x22, #22", "cmp x0, x16", "b.ne 3f",
                "sub x0, x23, #23", "cmp x0, x16", "b.ne 3f",
                "sub x0, x24, #24", "cmp x0, x16", "b.ne 3f",
                "sub x0, x25, #25", "cmp x0, x16", "b.ne 3f",
                "sub x0, x26, #26", "cmp x0, x16", "b.ne 3f",
                "sub x0, x27, #27", "cmp x0, x16", "b.ne 3f",
                "sub x0, x28, #28", "cmp x0, x16", "b.ne 3f",
                "sub x0, x29, #29", "cmp x0, x16", "b.ne 3f",
                "sub x0, x30, #30", "cmp x0, x16", "b.ne 3f",
                "subs x17, x17, #1",
                "b.ne 2b",
                "mov x0, #1",
                "b 4f",
                "3:",
                "mov x0, #0",
                "4:",
                "ldr x30, [sp, #16]",
                "ldp x19, x29, [sp], #32",
                inout("x16") seed => _,
                inout("x17") iterations => _,
                out("x0") ok,
                out("x1") _, out("x2") _, out("x3") _, out("x4") _, out("x5") _, out("x6") _, out("x7") _,
                out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _, out("x14") _,
                out("x15") _, out("x20") _, out("x21") _, out("x22") _, out("x23") _, out("x24") _,
                out("x25") _, out("x26") _, out("x27") _, out("x28") _,
            );
        }
        ok != 0
    }

    fn probe_clobber_caller_saved() {
        // SAFETY: every register written is declared as clobbered.
        unsafe {
            asm!(
                "mov x0, #-1",
                "mov x1, #-1",
                "mov x2, #-1",
                "mov x3, #-1",
                "mov x4, #-1",
                "mov x5, #-1",
                "mov x6, #-1",
                "mov x7, #-1",
                "mov x8, #-1",
                "mov x9, #-1",
                "mov x10, #-1",
                "mov x11, #-1",
                "mov x12, #-1",
                "mov x13, #-1",
                "mov x14, #-1",
                "mov x15, #-1",
                "mov x16, #-1",
                "mov x17, #-1",
                out("x0") _, out("x1") _, out("x2") _, out("x3") _, out("x4") _, out("x5") _, out("x6") _, out("x7") _, out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _, out("x14") _, out("x15") _, out("x16") _, out("x17") _,
            );
        }
    }

    fn probe_regs_survive_switch(seed: usize, f: extern "C" fn()) -> bool {
        let ok: usize;
        // SAFETY: as in probe_regs_survive_preemption; `f` follows the C ABI, so it
        // must preserve exactly what this checks.
        unsafe {
            asm!(
                "stp x19, x29, [sp, #-32]!",
                "str x30, [sp, #16]",
                "mov x19, x1",
                "add x20, x19, #20",
                "add x21, x19, #21",
                "add x22, x19, #22",
                "add x23, x19, #23",
                "add x24, x19, #24",
                "add x25, x19, #25",
                "add x26, x19, #26",
                "add x27, x19, #27",
                "add x28, x19, #28",
                "add x29, x19, #29",
                // x18 can't be named as a clobber, and `f` can use it: it's not one a call keeps.
                "str x18, [sp, #24]",
                "blr x2",
                "ldr x18, [sp, #24]",
                "mov x0, #0",
                "sub x9, x20, #20", "cmp x9, x19", "b.ne 3f",
                "sub x9, x21, #21", "cmp x9, x19", "b.ne 3f",
                "sub x9, x22, #22", "cmp x9, x19", "b.ne 3f",
                "sub x9, x23, #23", "cmp x9, x19", "b.ne 3f",
                "sub x9, x24, #24", "cmp x9, x19", "b.ne 3f",
                "sub x9, x25, #25", "cmp x9, x19", "b.ne 3f",
                "sub x9, x26, #26", "cmp x9, x19", "b.ne 3f",
                "sub x9, x27, #27", "cmp x9, x19", "b.ne 3f",
                "sub x9, x28, #28", "cmp x9, x19", "b.ne 3f",
                "sub x9, x29, #29", "cmp x9, x19", "b.ne 3f",
                "mov x0, #1",
                "3:",
                "ldr x30, [sp, #16]",
                "ldp x19, x29, [sp], #32",
                inout("x1") seed => _,
                inout("x2") f => _,
                out("x0") ok,
                out("x3") _, out("x4") _, out("x5") _, out("x6") _, out("x7") _,
                out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _, out("x14") _,
                out("x15") _, out("x16") _, out("x17") _, out("x20") _, out("x21") _, out("x22") _, out("x23") _,
                out("x24") _, out("x25") _, out("x26") _, out("x27") _, out("x28") _,
            );
        }
        ok != 0
    }
}

/// Registers as a fatal exception found them, saved by `__fatal_entry`: x0 to x18, the link register,
/// SPSR, ELR, the frame pointer and the stack pointer, and a word that's non-zero once they're there.
#[cfg(CONFIG_DEBUG_COREDUMP)]
mod coredump {
    const WORDS: usize = 24;

    #[unsafe(no_mangle)]
    static mut hermes_fault_regs: [u64; WORDS + 1] = [0; WORDS + 1];

    /// Zephyr's architecture block, version 2.
    pub fn registers(out: &mut [u8]) -> Option<(u16, usize)> {
        // SAFETY: written only on the way to a fatal error, which doesn't return, and read by that
        // error's handling. A plain copy of words.
        let saved = unsafe { core::ptr::read_volatile(&raw const hermes_fault_regs) };
        if saved[WORDS] == 0 {
            return None;
        }
        for (word, chunk) in saved[..WORDS].iter().zip(out.get_mut(..WORDS * 8)?.chunks_mut(8)) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        Some((2, WORDS * 8))
    }
}
