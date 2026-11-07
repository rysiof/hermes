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

    # Special registers LLVM's assembler won't name for the esp32 it assembles for, by their encoding:
    # RSR and WSR, with t, the address register, in bits 7 to 4. PTEVADDR is 83 and RASID 90.
    .macro RSR_PTEVADDR t
    .byte (\t << 4), 0x53, 0x03
    .endm
    .macro WSR_PTEVADDR t
    .byte (\t << 4), 0x53, 0x13
    .endm
    .macro WSR_RASID t
    .byte (\t << 4), 0x5a, 0x13
    .endm

    .equ EXCCAUSE_SYSCALL, 1
    .equ EXCCAUSE_INTERRUPT, 4
    .equ EXCCAUSE_DIVIDE, 6
    .equ EXCCAUSE_PRIVILEGED, 8
    .equ EXCCAUSE_ITLB_MISS, 16
    .equ EXCCAUSE_DTLB_MISS, 24
    # The attribute that's no access: what an entry with nothing in it is. See kcore::xtensa_mmu.
    .equ ATTR_ILLEGAL, 12
    # A user thread: ring 3, the user vector, interrupts on, and in the exception mode until `rfe`.
    .equ PS_USER, 0xf0
    .equ PS_RING, 0xc0

    # Where VECBASE points: at the start, at these addresses, and with the MMU, at an alias of them
    # that ITLB and DTLB way 4 map for good, as the MMU's own misses are resolved here and a vector
    # that missed would miss again, without end. Nothing here may use an address the TLBs don't
    # always have, but the L1 table, which DTLB way 7 maps, and a page of the PTEVADDR window, which
    # a load from it brings in by itself, through that. So jumps out of here are by register.
    .section .text.vectors, "ax"
    .balign 4096
    .global __xtensa_vectors
__xtensa_vectors:
    .org 0x2f0
.Lvector_kernel:
    .long __exception_kernel
.Lvector_user:
    .long __exception_user
.Lvector_double:
    .long __double_exception
    .org 0x300
    wsr a0, excsave1
    wsr a2, misc0
    rsr a0, exccause
    j .Lkernel_miss
    .org 0x340
    wsr a0, excsave1
    wsr a2, misc0
    rsr a0, exccause
    j .Luser_miss
    .org 0x3c0
    wsr a0, misc1
    wsr a2, excsave2
    rsr a0, exccause
    j .Ldouble_miss
    .org 0x400

    # A miss the hardware couldn't refill, because the page of L2 tables it reads its entry from
    # wasn't in the DTLB: EXCCAUSE in a0, and a0 and a2 free. PTEVADDR reads as the entry's address
    # in the window. Its own entry, the L1 entry, is in the L1 table, which way 7 maps where the
    # window would show it, at PTEVADDR + (PTEVADDR >> 10). If that says there's a table, a load from
    # the entry's address refills the page of the window it's in, and the access, tried again, is
    # refilled by the hardware. Anything else goes to \slow, with a2 to put back.
    .macro RESOLVE_MISS slow
    beqi a0, EXCCAUSE_ITLB_MISS, 1f
    addi a2, a0, -EXCCAUSE_DTLB_MISS
    bnez a2, \slow
1:  RSR_PTEVADDR 0
    srli a2, a0, 12
    slli a2, a2, 2
    extui a0, a0, 22, 10
    slli a0, a0, 22
    add a2, a2, a0
    l32i a2, a2, 0
    extui a2, a2, 0, 4
    beqi a2, ATTR_ILLEGAL, \slow
    RSR_PTEVADDR 0
    l32i a0, a0, 0
    .endm

    # EXCCAUSE and EXCVADDR into EXCSAVE3 and EXCSAVE4, whose levels nothing enables, before the first
    # store to a stack, as a miss there is a double exception and leaves its own in them.
    .macro STASH_CAUSE
    rsr a2, exccause
    wsr a2, excsave3
    rsr a2, excvaddr
    wsr a2, excsave4
    .endm

.Lkernel_miss:
    RESOLVE_MISS .Lkernel_slow
    rsr a2, misc0
    rsr a0, excsave1
    rfe
.Lkernel_slow:
    STASH_CAUSE
    rsr a2, misc0
    l32r a0, .Lvector_kernel
    jx a0

.Luser_miss:
    RESOLVE_MISS .Luser_slow
    rsr a2, misc0
    rsr a0, excsave1
    rfe
.Luser_slow:
    STASH_CAUSE
    rsr a2, misc0
    l32r a0, .Lvector_user
    jx a0

    # A miss inside a vector's own work, in the exception mode, before it has a stack to work on:
    # resolved as any other, by registers of its own, as EXCSAVE1 and MISC0 may be in use.
.Ldouble_miss:
    RESOLVE_MISS .Ldouble_slow
    rsr a2, excsave2
    rsr a0, misc1
    rfde
.Ldouble_slow:
    rsr a2, excsave2
    l32r a0, .Lvector_double
    jx a0

    # What changes the TLB's ways in a way that the code doing it must not miss in the middle of, as a
    # fetch refilled from what's being changed could leave a stale entry behind: so it's here, and
    # called at the alias, which needs no refill, with no data but the literal before it.
    .equ L1_VADDR, 0x20080000
    .balign 4
.Lmmu_way7_l1:
    .long L1_VADDR | 7
    # hermes_xtensa_mmu_set_l1(root): the L1 table in way 7, and nothing left in the auto-refill ways,
    # ways 0 to 3 of four entries each, of either TLB, as what's there may be of the last map's tables.
    .balign 4
    .global hermes_xtensa_mmu_set_l1
hermes_xtensa_mmu_set_l1:
    l32r a3, .Lmmu_way7_l1
    wdtlb a2, a3
    dsync
    # Falls through.
    .global hermes_xtensa_tlb_flush
hermes_xtensa_tlb_flush:
    movi a4, 0
1:  movi a3, 0
2:  or a5, a4, a3
    iitlb a5
    idtlb a5
    addi a3, a3, 1
    blti a3, 4, 2b
    addmi a4, a4, 0x1000
    movi a5, 1
    slli a5, a5, 14
    bltu a4, a5, 1b
    isync
    dsync
    ret

    # hermes_xtensa_tlb_invalidate(addr): whatever the auto-refill ways have where this page would go.
    .balign 4
    .global hermes_xtensa_tlb_invalidate
hermes_xtensa_tlb_invalidate:
    srli a2, a2, 12
    slli a2, a2, 12
    movi a3, 0
1:  or a4, a2, a3
    iitlb a4
    idtlb a4
    addi a3, a3, 1
    blti a3, 4, 1b
    isync
    dsync
    ret

    # hermes_xtensa_mmu_finish(): way 6 goes, all of it, in both TLBs, and from here on everything is
    # what the tables say. The next fetch misses, and the vector, at the alias, resolves it.
    .balign 4
    .global hermes_xtensa_mmu_finish
hermes_xtensa_mmu_finish:
    movi a3, 0
    movi a4, 1
    slli a4, a4, 29
1:  addi a5, a3, 6
    iitlb a5
    idtlb a5
    add a3, a3, a4
    bnez a3, 1b
    isync
    dsync
    ret

    # Saved on the stack the trap is handled on: every register, with what's a thread's and isn't an
    # address register, and the cause and address, which a TLB miss from here on would overwrite.
    .equ FRAME, 112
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
    .equ F_EXCCAUSE, 92
    .equ F_EXCVADDR, 96

    # An exception the tables could have caused, cause in a2, frame at a1, to hermes_xtensa_page_fault,
    # which says if paging has seen to it: then it's tried again. If not, a2 is the cause again.
    .macro PAGE_FAULT
    l32i a3, a1, F_EXCVADDR
    l32i a4, a1, F_PS
    l32r a0, .Lpage_fault
    callx0 a0
    bnez a2, .Lrestore
    l32i a2, a1, F_EXCCAUSE
    .endm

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
.Lhermes_syscall:
    .long hermes_syscall
.Lhermes_user_fault:
    .long hermes_user_fault
.Lfault:
    .long hermes_xtensa_fault
.Ltrap_kernel_sp:
    .long hermes_xtensa_kernel_sp
.Lpage_fault:
    .long hermes_xtensa_page_fault
    .balign 4
    # From the kernel, on the stack it was using.
__exception_kernel:
    addi a1, a1, -FRAME
    s32i a2, a1, F_A2
    rsr a2, excsave1
    s32i a2, a1, F_A0
    addi a2, a1, FRAME
    s32i a2, a1, F_SP
    j .Lsave

    # From ring 3, whose stack pointer is only a number, which nothing here reads through: the trap
    # is handled on the thread's kernel stack, set when it was switched to.
__exception_user:
    wsr a1, misc0
    l32r a1, .Ltrap_kernel_sp
    l32i a1, a1, 0
    addi a1, a1, -FRAME
    s32i a2, a1, F_A2
    rsr a2, excsave1
    s32i a2, a1, F_A0
    rsr a2, misc0
    s32i a2, a1, F_SP

.Lsave:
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
    rsr a2, excsave3
    s32i a2, a1, F_EXCCAUSE
    rsr a2, excsave4
    s32i a2, a1, F_EXCVADDR
    # Whatever it was doing, it's not looping in here.
    movi a2, 0
    wsr a2, lcount
    # Out of the exception mode with everything masked, in ring 0, so that a fault in the kernel from
    # here says where it was, and a switch of threads finds what any other reschedule would.
    movi a2, PS_INTLEVEL_MASKED
    wsr a2, ps
    rsync
    mov a12, a1

    l32i a2, a1, F_EXCCAUSE
    beqi a2, EXCCAUSE_INTERRUPT, 4f
    # Whose it was is what the ring it came from says.
    l32i a3, a1, F_PS
    movi a4, PS_RING
    and a3, a3, a4
    bnez a3, 6f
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

.Lrestore:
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
    # What the thread's mask and ring were, back in the exception mode, until `rfe` leaves it.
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

    # From ring 3. A system call runs as any kernel code does, preemptible on the thread's kernel stack:
    # its number is in a2 and its arguments in a3 to a6, as the caller left them, which are where the
    # call0 ABI has hermes_syscall's own. Its result goes back in a2. `syscall` leaves EPC1 at itself.
6:  bnei a2, EXCCAUSE_SYSCALL, 7f
    l32i a3, a1, F_EPC
    addi a3, a3, 3
    s32i a3, a1, F_EPC
    rsil a3, 0
    l32i a2, a1, F_A2
    l32i a3, a1, F_A3
    l32i a4, a1, F_A4
    l32i a5, a1, F_A5
    l32i a6, a1, F_A6
    l32r a0, .Lhermes_syscall
    callx0 a0
    rsil a3, PS_INTLEVEL_MASKED
    s32i a2, a12, F_A2
    mov a1, a12
    j .Lrestore

    # Any other exception from ring 3 ends the thread, which never runs again, so this doesn't return,
    # unless it's one paging sees to. An instruction that wasn't allowed has nothing to say of an
    # address but where it is.
7:  PAGE_FAULT
    l32i a3, a1, F_EXCVADDR
    beqz a2, 8f
    beqi a2, EXCCAUSE_DIVIDE, 8f
    bnei a2, EXCCAUSE_PRIVILEGED, 9f
8:  l32i a3, a1, F_EPC
9:  l32r a0, .Lhermes_user_fault
    callx0 a0
2:  j 2b

    # Any other exception, from the kernel: fatal, unless it's one paging sees to. Where its frame is,
    # with every register as it was, and EXCCAUSE and EXCVADDR, for a core dump.
1:  PAGE_FAULT
    l32i a3, a1, F_EXCVADDR
    l32r a4, .Lfault
    s32i a2, a4, 4
    s32i a3, a4, 8
    s32i a12, a4, 0
    # An illegal instruction has nothing to say of an address but where it is.
    bnez a2, 5f
    l32i a3, a1, F_EPC
5:  l32r a1, .Lirq_stack
    l32r a0, .Lhermes_fatal
    callx0 a0
3:  j 3b

    # In the part of the above that can't take one, most likely on a bad stack, and not a miss the
    # window resolves.
__double_exception:
    rsr a2, exccause
    rsr a3, excvaddr
    movi a4, PS_INTLEVEL_MASKED
    wsr a4, ps
    rsync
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

    # The MMU, for drivers/src/memprot/xtensa_mmu.rs. Way 6 is what reset left: eight entries of 512 MiB,
    # the identity, for ring 0. PTEVADDR is Zephyr's default, and the L1 table is where the window would
    # show it. The vectors' alias is a megabyte of its own, in ITLB and DTLB way 4.
    .equ PTEVADDR, 0x20000000
    .balign 4
.Lmmu_ptevaddr:
    .long PTEVADDR
.Lmmu_way6_window:
    .long PTEVADDR | 6
.Lmmu_way4_alias:
    .long 0x30000000 | 4

    # hermes_xtensa_mmu_prepare(vecbase, alias_entry): the window and the alias, which way 6's entry
    # for 0x20000000 to 0x3fffffff would otherwise also map, and the vectors moved to the alias.
    .balign 4
    .global hermes_xtensa_mmu_prepare
hermes_xtensa_mmu_prepare:
    l32r a4, .Lmmu_way6_window
    iitlb a4
    idtlb a4
    isync
    dsync
    l32r a4, .Lmmu_ptevaddr
    WSR_PTEVADDR 4
    l32r a4, .Lmmu_way4_alias
    witlb a3, a4
    wdtlb a3, a4
    isync
    dsync
    wsr a2, vecbase
    rsync
    ret

    # hermes_xtensa_set_rasid(rasid): the ASID of each ring, ring 0's in the low byte.
    .balign 4
    .global hermes_xtensa_set_rasid
hermes_xtensa_set_rasid:
    WSR_RASID 2
    isync
    dsync
    ret

    # hermes_xtensa_enter_user(pc, arg, user_sp, kernel_sp) -> !: ring 3, by `rfe`, with interrupts on,
    # the argument in a2, a return address of 0, and nothing of the kernel's in any register. From
    # then on traps run on kernel_sp, which `set_kernel_stack` keeps up to date. The exception mode
    # comes first, so a miss on the way is a double exception, which leaves EPC1 alone.
    .balign 4
.Luser_kernel_sp:
    .long hermes_xtensa_kernel_sp
    .balign 4
    .global hermes_xtensa_enter_user
hermes_xtensa_enter_user:
    rsil a6, PS_INTLEVEL_MASKED
    l32r a6, .Luser_kernel_sp
    s32i a5, a6, 0
    movi a6, PS_USER
    wsr a6, ps
    rsync
    wsr a2, epc1
    mov a1, a4
    mov a2, a3
    movi a0, 0
    wsr a0, sar
    wsr a0, lcount
    wsr a0, scompare1
    movi a3, 0
    movi a4, 0
    movi a5, 0
    movi a6, 0
    movi a7, 0
    movi a8, 0
    movi a9, 0
    movi a10, 0
    movi a11, 0
    movi a12, 0
    movi a13, 0
    movi a14, 0
    movi a15, 0
    rsync
    rfe

    # hermes_xtensa_probe_privileged(): reads PS, which only ring 0 may.
    .balign 4
    .global hermes_xtensa_probe_privileged
hermes_xtensa_probe_privileged:
    rsr a2, ps
    ret

    # hermes_xtensa_probe_syscall_on_stack(sp, number, arg, spins) -> !: for tests/user, as there's no
    # asm! here. Puts its stack pointer at sp, spins for as many turns as it's told, so that an
    # interrupt can find it there, and makes a system call that doesn't return.
    .balign 4
    .global hermes_xtensa_probe_syscall_on_stack
hermes_xtensa_probe_syscall_on_stack:
    mov a1, a2
    mov a2, a3
    mov a3, a4
1:  beqz a5, 2f
    addi a5, a5, -1
    j 1b
2:  syscall
3:  j 3b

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

    # hermes_xtensa_probe_dhi(address): `dhi a2, 0`, by its encoding, which LLVM won't assemble for the
    # esp32: invalidating data that hasn't been written back, which only ring 0 may, for tests/cache.
    .balign 4
    .global hermes_xtensa_probe_dhi
hermes_xtensa_probe_dhi:
    .byte 0x62, 0x72, 0x00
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

    # The kernel stack of the user thread that runs, for a trap from ring 3. See `set_kernel_stack`.
    .section .bss.xtensa_user, "aw", @nobits
    .balign 4
    .global hermes_xtensa_kernel_sp
hermes_xtensa_kernel_sp:
    .skip 4
