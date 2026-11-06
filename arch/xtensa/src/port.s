# Xtensa, with the call0 ABI on a dc233c. See `lib.rs`, and §7.26 of the design. Windows are left off, so
# a0 to a15 are all there is. An `l32r` can only look back, so literals come before what uses them.
    .equ PS_INTLEVEL_MASKED, 15
    .equ PS_EXCM, 0x10

    # Where QEMU starts, in the machine's ROM, whatever the ELF file says its entry is.
    .section .xtensa_reset, "ax"
    j 1f
    .balign 4
.Lreset_start:
    .long _start
1:  l32r a0, .Lreset_start
    jx a0

    .section .text.boot, "ax"
    .balign 4
.Lboot_ps:
    .long PS_INTLEVEL_MASKED
.Lboot_vectors:
    .long __xtensa_vectors
.Lboot_stack:
    .long __stack_top
.Lboot_data_start:
    .long __data_start
.Lboot_data_end:
    .long __data_end
.Lboot_data_load:
    .long __data_load
.Lboot_bss_start:
    .long __bss_start
.Lboot_bss_end:
    .long __bss_end
.Lboot_main:
    .long hermes_boot
    .balign 4
    .global _start
_start:
    l32r a0, .Lboot_ps
    wsr a0, ps
    rsync
    l32r a0, .Lboot_vectors
    wsr a0, vecbase
    rsync
    movi a0, 0
    wsr a0, intenable
    wsr a0, lcount
    # ATOMCTL: the bus does compare-and-swap, for memory of any kind, as this is all uncached.
    movi a0, 0x15
    wsr a0, 99
    rsync
    l32r a1, .Lboot_stack

    # Copy .data from its load address, a no-op when ROM and RAM coincide.
    l32r a2, .Lboot_data_start
    l32r a3, .Lboot_data_end
    l32r a4, .Lboot_data_load
1:  bgeu a2, a3, 2f
    l8ui a5, a4, 0
    s8i a5, a2, 0
    addi a2, a2, 1
    addi a4, a4, 1
    j 1b
2:
    # Clear .bss.
    l32r a2, .Lboot_bss_start
    l32r a3, .Lboot_bss_end
    movi a5, 0
3:  bgeu a2, a3, 4f
    s8i a5, a2, 0
    addi a2, a2, 1
    j 3b
4:
    l32r a0, .Lboot_main
    callx0 a0
5:  j 5b

    # Where VECBASE points. All that's used of what's here is for the kernel, whose mode everything
    # runs in, and a fault in the part of a trap that can't take one.
    .section .text.vectors, "ax"
    .balign 4096
__xtensa_vectors:
    .org 0x2f8
.Lvector_kernel:
    .long __exception
.Lvector_double:
    .long __double_exception
    .org 0x300
    wsr a0, excsave1
    l32r a0, .Lvector_kernel
    jx a0
    .org 0x3c0
    l32r a0, .Lvector_double
    jx a0
    .org 0x400

    # Saved on the interrupted stack: every register, with what's a thread's and isn't an address
    # register. The four words at the bottom are what's saved around calling hermes_irq_exit.
    .equ FRAME, 96
    .equ F_A0, 0
    .equ F_A2, 4
    .equ F_A3, 8
    .equ F_A4, 12
    .equ F_A5, 16
    .equ F_A6, 20
    .equ F_A7, 24
    .equ F_A8, 28
    .equ F_A9, 32
    .equ F_A10, 36
    .equ F_A11, 40
    .equ F_A12, 44
    .equ F_A13, 48
    .equ F_A14, 52
    .equ F_A15, 56
    .equ F_SP, 60
    .equ F_SAR, 64
    .equ F_EPC, 68
    .equ F_PS, 72
    .equ F_SCOMPARE1, 76
    .equ F_LBEG, 80
    .equ F_LEND, 84
    .equ F_LCOUNT, 88
    .equ EXCCAUSE_INTERRUPT, 4

    .section .text.trap, "ax"
    .balign 4
.Lirq_stack:
    .long __irq_stack_top
.Lhermes_irq:
    .long hermes_irq
.Lhermes_irq_exit:
    .long hermes_irq_exit
.Lhermes_fatal:
    .long hermes_fatal
.Lfault:
    .long hermes_xtensa_fault
    .balign 4
__exception:
    addi a1, a1, -FRAME
    s32i a2, a1, F_A2
    rsr a2, excsave1
    s32i a2, a1, F_A0
    s32i a3, a1, F_A3
    s32i a4, a1, F_A4
    s32i a5, a1, F_A5
    s32i a6, a1, F_A6
    s32i a7, a1, F_A7
    s32i a8, a1, F_A8
    s32i a9, a1, F_A9
    s32i a10, a1, F_A10
    s32i a11, a1, F_A11
    s32i a12, a1, F_A12
    s32i a13, a1, F_A13
    s32i a14, a1, F_A14
    s32i a15, a1, F_A15
    addi a2, a1, FRAME
    s32i a2, a1, F_SP
    rsr a2, sar
    s32i a2, a1, F_SAR
    rsr a2, epc1
    s32i a2, a1, F_EPC
    rsr a2, ps
    s32i a2, a1, F_PS
    rsr a2, scompare1
    s32i a2, a1, F_SCOMPARE1
    rsr a2, lbeg
    s32i a2, a1, F_LBEG
    rsr a2, lend
    s32i a2, a1, F_LEND
    rsr a2, lcount
    s32i a2, a1, F_LCOUNT
    # Whatever it was doing, it's not looping in here.
    movi a2, 0
    wsr a2, lcount
    # Out of the exception mode with everything masked, so that a fault in the kernel from here says
    # where it was, and a switch of threads finds what any other reschedule would.
    movi a2, PS_INTLEVEL_MASKED
    wsr a2, ps
    rsync
    mov a12, a1

    rsr a2, exccause
    movi a3, EXCCAUSE_INTERRUPT
    beq a2, a3, 4f
    j 1f
4:
    # What's pending and enabled, as a mask of lines.
    rsr a2, interrupt
    rsr a3, intenable
    and a2, a2, a3
    l32r a1, .Lirq_stack
    l32r a0, .Lhermes_irq
    callx0 a0
    mov a1, a12
    l32r a0, .Lhermes_irq_exit
    callx0 a0

    l32i a2, a1, F_LBEG
    wsr a2, lbeg
    l32i a2, a1, F_LEND
    wsr a2, lend
    l32i a2, a1, F_LCOUNT
    wsr a2, lcount
    l32i a2, a1, F_SCOMPARE1
    wsr a2, scompare1
    l32i a2, a1, F_SAR
    wsr a2, sar
    # What the thread's mask was, back in the exception mode, until `rfe` leaves it.
    l32i a2, a1, F_PS
    movi a3, PS_EXCM
    or a2, a2, a3
    wsr a2, ps
    rsync
    l32i a2, a1, F_EPC
    wsr a2, epc1
    l32i a0, a1, F_A0
    l32i a2, a1, F_A2
    l32i a3, a1, F_A3
    l32i a4, a1, F_A4
    l32i a5, a1, F_A5
    l32i a6, a1, F_A6
    l32i a7, a1, F_A7
    l32i a8, a1, F_A8
    l32i a9, a1, F_A9
    l32i a10, a1, F_A10
    l32i a11, a1, F_A11
    l32i a12, a1, F_A12
    l32i a13, a1, F_A13
    l32i a14, a1, F_A14
    l32i a15, a1, F_A15
    l32i a1, a1, F_SP
    rsync
    rfe

    # Any exception that isn't an interrupt: with no user mode, always the kernel's own, and fatal.
    # Where its frame is, with every register as it was, and EXCCAUSE and EXCVADDR, for a core dump.
1:  rsr a3, excvaddr
    l32r a4, .Lfault
    s32i a2, a4, 4
    s32i a3, a4, 8
    s32i a12, a4, 0
    # An illegal instruction has nothing to say of an address but where it is.
    bnez a2, 5f
    rsr a3, epc1
5:  l32r a1, .Lirq_stack
    l32r a0, .Lhermes_fatal
    callx0 a0
2:  j 2b

    # In the part of the above that can't take one, most likely on a bad stack.
__double_exception:
    movi a2, PS_INTLEVEL_MASKED
    wsr a2, ps
    rsync
    rsr a2, exccause
    rsr a3, excvaddr
    l32r a1, .Lirq_stack
    l32r a0, .Lhermes_fatal
    callx0 a0
3:  j 3b

    # hermes_switch(from: *mut Context, to: *const Context)
    # Its own section, so images without threads can drop it.
    .section .text.switch, "ax"
    .equ SWITCH_FRAME, 32
    .balign 4
    .global hermes_switch
hermes_switch:
    addi a1, a1, -SWITCH_FRAME
    s32i a0, a1, 0
    s32i a12, a1, 4
    s32i a13, a1, 8
    s32i a14, a1, 12
    s32i a15, a1, 16
    s32i a1, a2, 0
    l32i a1, a3, 0
    l32i a0, a1, 0
    l32i a12, a1, 4
    l32i a13, a1, 8
    l32i a14, a1, 12
    l32i a15, a1, 16
    addi a1, a1, SWITCH_FRAME
    ret

    # First run of a thread: a12 holds its argument.
    .balign 4
.Lthread_main:
    .long hermes_thread_main
    .balign 4
    .global __thread_start
__thread_start:
    mov a2, a12
    rsil a3, 0
    rsync
    l32r a0, .Lthread_main
    callx0 a0
1:  j 1b

    # The special registers the rest of the port is made of, there being no stable way to write these in Rust.
    .section .text.sr, "ax"
    .balign 4
    .global hermes_xtensa_irq_lock
hermes_xtensa_irq_lock:
    rsil a2, PS_INTLEVEL_MASKED
    rsync
    ret

    .balign 4
    .global hermes_xtensa_irq_restore
hermes_xtensa_irq_restore:
    wsr a2, ps
    rsync
    ret

    # Sets the interrupt level to nothing as it waits, in one instruction, so nothing arrives between
    # the two, and whatever wakes it is taken before this goes on to mask them again.
    .balign 4
    .global hermes_xtensa_idle_wait
hermes_xtensa_idle_wait:
    waiti 0
    rsil a2, PS_INTLEVEL_MASKED
    rsync
    ret

    .balign 4
    .global hermes_xtensa_read_intenable
hermes_xtensa_read_intenable:
    rsr a2, intenable
    ret

    .balign 4
    .global hermes_xtensa_write_intenable
hermes_xtensa_write_intenable:
    wsr a2, intenable
    rsync
    ret

    .balign 4
    .global hermes_xtensa_write_intset
hermes_xtensa_write_intset:
    wsr a2, intset
    rsync
    ret

    .balign 4
    .global hermes_xtensa_write_intclear
hermes_xtensa_write_intclear:
    wsr a2, intclear
    rsync
    ret

    .balign 4
    .global hermes_xtensa_read_ccount
hermes_xtensa_read_ccount:
    rsr a2, ccount
    ret

    .balign 4
    .global hermes_xtensa_write_ccount
hermes_xtensa_write_ccount:
    wsr a2, ccount
    rsync
    ret

    .balign 4
    .global hermes_xtensa_write_ccompare0
hermes_xtensa_write_ccompare0:
    wsr a2, ccompare0
    rsync
    ret

    .balign 4
    .global hermes_xtensa_isync
hermes_xtensa_isync:
    isync
    ret

    # hermes_xtensa_simcall(what, a, b, c) -> result: a call on what QEMU's simulating, which
    # is `simcall`, by its encoding, as the assembler here has no such instruction.
    .balign 4
    .global hermes_xtensa_simcall
hermes_xtensa_simcall:
    .byte 0x00, 0x51, 0x00
    ret

    # hermes_xtensa_probe_preempt(seed, iterations) -> bool. a4 is what the others are checked with.
    .section .text.probes, "ax"
    .macro CHECK reg, by
    addi a4, \reg, -\by
    bne a4, a2, 9f
    .endm
    .balign 4
    .global hermes_xtensa_probe_preempt
hermes_xtensa_probe_preempt:
    addi a1, a1, -32
    s32i a0, a1, 0
    s32i a12, a1, 4
    s32i a13, a1, 8
    s32i a14, a1, 12
    s32i a15, a1, 16
    addi a0, a2, 1
    addi a5, a2, 5
    addi a6, a2, 6
    addi a7, a2, 7
    addi a8, a2, 8
    addi a9, a2, 9
    addi a10, a2, 10
    addi a11, a2, 11
    addi a12, a2, 12
    addi a13, a2, 13
    addi a14, a2, 14
    addi a15, a2, 15
    wsr a5, scompare1
    movi a4, 5
    wsr a4, sar
1:  CHECK a0, 1
    CHECK a5, 5
    CHECK a6, 6
    CHECK a7, 7
    CHECK a8, 8
    CHECK a9, 9
    CHECK a10, 10
    CHECK a11, 11
    CHECK a12, 12
    CHECK a13, 13
    CHECK a14, 14
    CHECK a15, 15
    rsr a4, scompare1
    bne a4, a5, 9f
    rsr a4, sar
    bnei a4, 5, 9f
    addi a3, a3, -1
    bnez a3, 1b
    movi a2, 1
    j 8f
9:  movi a2, 0
8:  l32i a0, a1, 0
    l32i a12, a1, 4
    l32i a13, a1, 8
    l32i a14, a1, 12
    l32i a15, a1, 16
    addi a1, a1, 32
    ret

    # Overwrites every register a handler is allowed to clobber, of which a0 is the awkward one.
    .balign 4
    .global hermes_xtensa_probe_clobber
hermes_xtensa_probe_clobber:
    mov a11, a0
    movi a0, -1
    movi a2, -1
    movi a3, -1
    movi a4, -1
    movi a5, -1
    movi a6, -1
    movi a7, -1
    movi a8, -1
    movi a9, -1
    movi a10, -1
    wsr a2, scompare1
    movi a2, 31
    wsr a2, sar
    jx a11

    # hermes_xtensa_probe_switch(seed, f) -> bool: fills what a call keeps, calls f, and checks them.
    .balign 4
    .global hermes_xtensa_probe_switch
hermes_xtensa_probe_switch:
    addi a1, a1, -32
    s32i a0, a1, 0
    s32i a12, a1, 4
    s32i a13, a1, 8
    s32i a14, a1, 12
    s32i a15, a1, 16
    mov a12, a2
    addi a13, a12, 1
    addi a14, a12, 2
    addi a15, a12, 3
    callx0 a3
    movi a2, 0
    addi a4, a13, -1
    bne a4, a12, 9f
    addi a4, a14, -2
    bne a4, a12, 9f
    addi a4, a15, -3
    bne a4, a12, 9f
    movi a2, 1
9:  l32i a0, a1, 0
    l32i a12, a1, 4
    l32i a13, a1, 8
    l32i a14, a1, 12
    l32i a15, a1, 16
    addi a1, a1, 32
    ret

    # hermes_xtensa_probe_sp() -> its caller's stack pointer, which call0 doesn't move.
    .balign 4
    .global hermes_xtensa_probe_sp
hermes_xtensa_probe_sp:
    mov a2, a1
    ret

    # hermes_xtensa_probe_coredump_fault(marker, values) -> !: keeps the marker in a2, loads a4 to a15
    # and then a3 from the 13 words at values, and faults at hermes_coredump_fault_here, for a core
    # dump to be held to them. There's no asm! for Xtensa, so tests/coredump can't do this itself.
    .balign 4
    .global hermes_xtensa_probe_coredump_fault
hermes_xtensa_probe_coredump_fault:
    l32i a4, a3, 0
    l32i a5, a3, 4
    l32i a6, a3, 8
    l32i a7, a3, 12
    l32i a8, a3, 16
    l32i a9, a3, 20
    l32i a10, a3, 24
    l32i a11, a3, 28
    l32i a12, a3, 32
    l32i a13, a3, 36
    l32i a14, a3, 40
    l32i a15, a3, 44
    l32i a3, a3, 48
    .global hermes_coredump_fault_here
hermes_coredump_fault_here:
    ill
1:  j 1b

    # Saved by a fatal exception: where its frame is, then EXCCAUSE and EXCVADDR. See `lib.rs`.
    .section .bss.xtensa_fault, "aw", @nobits
    .balign 4
    .global hermes_xtensa_fault
hermes_xtensa_fault:
    .skip 12
