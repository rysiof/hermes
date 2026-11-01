# MIPS32r2, o32 ABI, in the kernel's mode the whole time. See `lib.rs`, and §7.26 of the design.
    .set noreorder
    .set nomips16

    .section .text.boot, "ax"
    .global _start
_start:
    # Everything off, from whatever QEMU's little boot loader or a monitor left: BEV, ERL and EXL too,
    # so from here exceptions come to the vectors below, and `eret` means EPC.
    la $t0, __mips_vectors
    mtc0 $t0, $15, 1
    ehb
    mtc0 $zero, $12
    mtc0 $zero, $13
    ehb
    la $sp, __stack_top
    addiu $sp, $sp, -16

    # Copy .data from its load address, a no-op when ROM and RAM coincide.
    la $t0, __data_start
    la $t1, __data_end
    la $t2, __data_load
1:  beq $t0, $t1, 2f
    nop
    lbu $t3, 0($t2)
    sb $t3, 0($t0)
    addiu $t0, $t0, 1
    b 1b
    addiu $t2, $t2, 1
2:
    # Clear .bss.
    la $t0, __bss_start
    la $t1, __bss_end
3:  beq $t0, $t1, 4f
    nop
    sb $zero, 0($t0)
    b 3b
    addiu $t0, $t0, 1
4:
    jal hermes_boot
    nop
5:  b 5b
    nop

    # Where EBase points. With the cause register's IV clear there's only these two: TLB refill, for
    # anything in a mapped segment, which with no TLB entries is a mistake; and everything else.
    .section .text.vectors, "ax"
    .balign 4096
__mips_vectors:
    j __exception
    nop
    .org 0x180
    j __exception
    nop

    # Saved on the interrupted stack: every register a Rust handler may clobber, s0 to remember that
    # stack, and the trap registers. The first four words are the argument slots that o32 gives
    # whatever's called, which the way out needs. k0 and k1 are this path's, and nothing else uses them.
    .equ FRAME, 112
    .equ F_AT, 16
    .equ F_V0, 20
    .equ F_V1, 24
    .equ F_A0, 28
    .equ F_A1, 32
    .equ F_A2, 36
    .equ F_A3, 40
    .equ F_T0, 44
    .equ F_T1, 48
    .equ F_T2, 52
    .equ F_T3, 56
    .equ F_T4, 60
    .equ F_T5, 64
    .equ F_T6, 68
    .equ F_T7, 72
    .equ F_T8, 76
    .equ F_T9, 80
    .equ F_GP, 84
    .equ F_RA, 88
    .equ F_HI, 92
    .equ F_LO, 96
    .equ F_EPC, 100
    .equ F_STATUS, 104
    .equ F_S0, 108

    .section .text.trap, "ax"
__exception:
    # A fault with EXL set, as one on this stack would be, comes back here with EPC unchanged, for
    # ever. So a stack pointer that can't be any good stops now. Only kseg0 has RAM in it.
    srl $k0, $sp, 29
    li $k1, 4
    bne $k0, $k1, __bad_stack
    nop
    addiu $sp, $sp, -FRAME
    .set noat
    sw $at, F_AT($sp)
    .set at
    sw $v0, F_V0($sp)
    sw $v1, F_V1($sp)
    sw $a0, F_A0($sp)
    sw $a1, F_A1($sp)
    sw $a2, F_A2($sp)
    sw $a3, F_A3($sp)
    sw $t0, F_T0($sp)
    sw $t1, F_T1($sp)
    sw $t2, F_T2($sp)
    sw $t3, F_T3($sp)
    sw $t4, F_T4($sp)
    sw $t5, F_T5($sp)
    sw $t6, F_T6($sp)
    sw $t7, F_T7($sp)
    sw $t8, F_T8($sp)
    sw $t9, F_T9($sp)
    sw $gp, F_GP($sp)
    sw $ra, F_RA($sp)
    sw $s0, F_S0($sp)
    mfhi $t0
    sw $t0, F_HI($sp)
    mflo $t0
    sw $t0, F_LO($sp)
    mfc0 $k0, $14
    sw $k0, F_EPC($sp)
    mfc0 $k1, $12
    sw $k1, F_STATUS($sp)
    # Out of the exception level, with interrupts masked, so that a fault in the kernel from here says
    # where it was, and a switch of threads finds what any other reschedule would.
    ori $t0, $k1, 3
    xori $t0, $t0, 3
    mtc0 $t0, $12
    ehb
    move $s0, $sp

    mfc0 $a0, $13
    andi $t1, $a0, 0x7c
    bnez $t1, __synchronous
    nop

    # If this arrived after `ei` and before `wait` started, `wait` would sleep through what it's for.
    # So it doesn't get to run: see `hermes_mips_idle_wait`.
    la $t2, __idle_start
    subu $t2, $k0, $t2
    sltiu $t2, $t2, __idle_end - __idle_start
    beqz $t2, 1f
    nop
    la $t2, __idle_end
    sw $t2, F_EPC($sp)
1:
    # What's pending and enabled, as a mask of lines.
    and $a0, $a0, $k1
    srl $a0, $a0, 8
    andi $a0, $a0, 0xff
    la $sp, __irq_stack_top
    addiu $sp, $sp, -16
    jal hermes_irq
    nop
    move $sp, $s0
    jal hermes_irq_exit
    nop

    di
    ehb
    lw $t0, F_HI($sp)
    mthi $t0
    lw $t0, F_LO($sp)
    mtlo $t0
    # Whether interrupts were on is the thread's, but which lines are enabled isn't, and they may have
    # changed since. From here on, back at the exception level, nothing can interrupt this.
    mfc0 $k1, $12
    lw $k0, F_STATUS($sp)
    andi $k0, $k0, 1
    or $k1, $k1, $k0
    ori $k1, $k1, 2
    mtc0 $k1, $12
    ehb
    lw $k0, F_EPC($sp)
    mtc0 $k0, $14
    .set noat
    lw $at, F_AT($sp)
    .set at
    lw $v0, F_V0($sp)
    lw $v1, F_V1($sp)
    lw $a0, F_A0($sp)
    lw $a1, F_A1($sp)
    lw $a2, F_A2($sp)
    lw $a3, F_A3($sp)
    lw $t0, F_T0($sp)
    lw $t1, F_T1($sp)
    lw $t2, F_T2($sp)
    lw $t3, F_T3($sp)
    lw $t4, F_T4($sp)
    lw $t5, F_T5($sp)
    lw $t6, F_T6($sp)
    lw $t7, F_T7($sp)
    lw $t8, F_T8($sp)
    lw $t9, F_T9($sp)
    lw $gp, F_GP($sp)
    lw $ra, F_RA($sp)
    lw $s0, F_S0($sp)
    addiu $sp, $sp, FRAME
    eret

    # Any exception that isn't an interrupt: with no user mode, always the kernel's own, and fatal.
__synchronous:
    srl $a0, $a0, 2
    andi $a0, $a0, 0x1f
    mfc0 $a1, $8
    li $t0, 16
    # Address errors and TLB exceptions have an address to report, and the rest only where they were.
    sltu $t0, $a0, $t0
    li $t1, 1
    bltu $a0, $t1, 2f
    nop
    li $t1, 5
    bleu $a0, $t1, 3f
    nop
2:  move $a1, $k0
3:  la $sp, __irq_stack_top
    addiu $sp, $sp, -16
    jal hermes_fatal
    nop
4:  b 4b
    nop

__bad_stack:
    mfc0 $a0, $13
    srl $a0, $a0, 2
    andi $a0, $a0, 0x1f
    move $a1, $sp
    # So that a fault in saying so comes to a stop here too, and doesn't go round again.
    mfc0 $t0, $12
    ori $t0, $t0, 3
    xori $t0, $t0, 3
    mtc0 $t0, $12
    ehb
    la $sp, __irq_stack_top
    addiu $sp, $sp, -16
    jal hermes_fatal
    nop
5:  b 5b
    nop

    # hermes_switch(from: *mut Context, to: *const Context)
    # Its own section, so images without threads can drop it.
    .section .text.switch, "ax"
    .equ SWITCH_FRAME, 48
    .global hermes_switch
hermes_switch:
    addiu $sp, $sp, -SWITCH_FRAME
    sw $ra, 0($sp)
    sw $s0, 4($sp)
    sw $s1, 8($sp)
    sw $s2, 12($sp)
    sw $s3, 16($sp)
    sw $s4, 20($sp)
    sw $s5, 24($sp)
    sw $s6, 28($sp)
    sw $s7, 32($sp)
    sw $fp, 36($sp)
    sw $gp, 40($sp)
    sw $sp, 0($a0)
    lw $sp, 0($a1)
    lw $ra, 0($sp)
    lw $s0, 4($sp)
    lw $s1, 8($sp)
    lw $s2, 12($sp)
    lw $s3, 16($sp)
    lw $s4, 20($sp)
    lw $s5, 24($sp)
    lw $s6, 28($sp)
    lw $s7, 32($sp)
    lw $fp, 36($sp)
    lw $gp, 40($sp)
    jr $ra
    addiu $sp, $sp, SWITCH_FRAME

    # First run of a thread: s0 holds its argument.
    .global __thread_start
__thread_start:
    move $a0, $s0
    ei
    ehb
    jal hermes_thread_main
    addiu $sp, $sp, -16
1:  b 1b
    nop

    # The CP0 accesses the rest of the port is made of, there being no stable way to write these in Rust.
    .section .text.cp0, "ax"
    .global hermes_mips_irq_lock
hermes_mips_irq_lock:
    di $v0
    ehb
    jr $ra
    andi $v0, $v0, 1

    .global hermes_mips_irq_enable
hermes_mips_irq_enable:
    ei
    ehb
    jr $ra
    nop

    # With interrupts masked. `wait` only wakes for an interrupt that can be taken, so they have to go
    # on first, and one could arrive before it starts. The trap path moves anything interrupted between
    # __idle_start and __idle_end to __idle_end, as sleeping now would be sleeping through it.
    .global hermes_mips_idle_wait
hermes_mips_idle_wait:
__idle_start:
    ei
    ehb
    wait
__idle_end:
    di
    ehb
    jr $ra
    nop

    .global hermes_mips_read_status
hermes_mips_read_status:
    mfc0 $v0, $12
    jr $ra
    nop

    .global hermes_mips_write_status
hermes_mips_write_status:
    mtc0 $a0, $12
    ehb
    jr $ra
    nop

    .global hermes_mips_read_cause
hermes_mips_read_cause:
    mfc0 $v0, $13
    jr $ra
    nop

    .global hermes_mips_write_cause
hermes_mips_write_cause:
    mtc0 $a0, $13
    ehb
    jr $ra
    nop

    .global hermes_mips_read_count
hermes_mips_read_count:
    mfc0 $v0, $9
    jr $ra
    nop

    .global hermes_mips_write_count
hermes_mips_write_count:
    mtc0 $a0, $9
    ehb
    jr $ra
    nop

    .global hermes_mips_write_compare
hermes_mips_write_compare:
    mtc0 $a0, $11
    ehb
    jr $ra
    nop

    # `sdbbp 1` is how a program asks QEMU, by the UHI convention: t9 says what for, and exit is 1.
    .global hermes_mips_semihosting_exit
hermes_mips_semihosting_exit:
    li $t9, 1
    sdbbp 1
1:  b 1b
    nop

    # hermes_mips_sync_icache(start, size)
    .global hermes_mips_sync_icache
hermes_mips_sync_icache:
    rdhwr $t0, $1
    beqz $t0, 3f
    addu $a1, $a0, $a1
    # Down to a line: synci takes any address in one.
    subu $t1, $zero, $t0
    and $a0, $a0, $t1
1:  sltu $t1, $a0, $a1
    beqz $t1, 2f
    nop
    synci 0($a0)
    b 1b
    addu $a0, $a0, $t0
2:  sync
3:  jr.hb $ra
    nop

    # hermes_mips_probe_preempt(seed, iterations) -> bool: fills all the registers that can be, and
    # checks them for as long as it's told. v0 and at take turns being what the others are checked with.
    .section .text.probes, "ax"
    .macro CHECK reg, by
    addiu $v0, \reg, -\by
    bne $v0, $a0, 9f
    nop
    .endm
    .global hermes_mips_probe_preempt
hermes_mips_probe_preempt:
    addiu $sp, $sp, -48
    sw $ra, 0($sp)
    sw $s0, 4($sp)
    sw $s1, 8($sp)
    sw $s2, 12($sp)
    sw $s3, 16($sp)
    sw $s4, 20($sp)
    sw $s5, 24($sp)
    sw $s6, 28($sp)
    sw $s7, 32($sp)
    sw $fp, 36($sp)
    sw $gp, 40($sp)
    .set noat
    addiu $at, $a0, 1
    addiu $v1, $a0, 3
    addiu $a2, $a0, 4
    addiu $a3, $a0, 5
    addiu $t0, $a0, 6
    addiu $t1, $a0, 7
    addiu $t2, $a0, 8
    addiu $t3, $a0, 9
    addiu $t4, $a0, 10
    addiu $t5, $a0, 11
    addiu $t6, $a0, 12
    addiu $t7, $a0, 13
    addiu $t8, $a0, 14
    addiu $t9, $a0, 15
    addiu $s0, $a0, 16
    addiu $s1, $a0, 17
    addiu $s2, $a0, 18
    addiu $s3, $a0, 19
    addiu $s4, $a0, 20
    addiu $s5, $a0, 21
    addiu $s6, $a0, 22
    addiu $s7, $a0, 23
    addiu $fp, $a0, 24
    addiu $gp, $a0, 25
    addiu $ra, $a0, 26
    addiu $v0, $a0, 27
    mthi $v0
    addiu $v0, $a0, 28
    mtlo $v0
1:  addiu $v0, $a0, 2
    nop
    nop
    addiu $at, $v0, -2
    bne $at, $a0, 9f
    addiu $at, $a0, 1
    CHECK $at, 1
    CHECK $v1, 3
    CHECK $a2, 4
    CHECK $a3, 5
    CHECK $t0, 6
    CHECK $t1, 7
    CHECK $t2, 8
    CHECK $t3, 9
    CHECK $t4, 10
    CHECK $t5, 11
    CHECK $t6, 12
    CHECK $t7, 13
    CHECK $t8, 14
    CHECK $t9, 15
    CHECK $s0, 16
    CHECK $s1, 17
    CHECK $s2, 18
    CHECK $s3, 19
    CHECK $s4, 20
    CHECK $s5, 21
    CHECK $s6, 22
    CHECK $s7, 23
    CHECK $fp, 24
    CHECK $gp, 25
    CHECK $ra, 26
    mfhi $v0
    CHECK $v0, 27
    mflo $v0
    CHECK $v0, 28
    addiu $a1, $a1, -1
    bnez $a1, 1b
    nop
    b 8f
    li $v0, 1
9:  li $v0, 0
8:  .set at
    lw $ra, 0($sp)
    lw $s0, 4($sp)
    lw $s1, 8($sp)
    lw $s2, 12($sp)
    lw $s3, 16($sp)
    lw $s4, 20($sp)
    lw $s5, 24($sp)
    lw $s6, 28($sp)
    lw $s7, 32($sp)
    lw $fp, 36($sp)
    lw $gp, 40($sp)
    jr $ra
    addiu $sp, $sp, 48

    # Overwrites every register a handler is allowed to clobber, of which ra is the awkward one.
    .global hermes_mips_probe_clobber
hermes_mips_probe_clobber:
    move $t9, $ra
    .set noat
    li $at, -1
    .set at
    li $v0, -1
    li $v1, -1
    li $a0, -1
    li $a1, -1
    li $a2, -1
    li $a3, -1
    li $t0, -1
    li $t1, -1
    li $t2, -1
    li $t3, -1
    li $t4, -1
    li $t5, -1
    li $t6, -1
    li $t7, -1
    li $t8, -1
    li $ra, -1
    mthi $v0
    mtlo $v0
    jr $t9
    nop

    # hermes_mips_probe_switch(seed, f) -> bool: fills the callee-saved registers, calls f, checks them.
    .global hermes_mips_probe_switch
hermes_mips_probe_switch:
    addiu $sp, $sp, -56
    sw $ra, 16($sp)
    sw $s0, 20($sp)
    sw $s1, 24($sp)
    sw $s2, 28($sp)
    sw $s3, 32($sp)
    sw $s4, 36($sp)
    sw $s5, 40($sp)
    sw $s6, 44($sp)
    sw $s7, 48($sp)
    sw $fp, 52($sp)
    move $s0, $a0
    addiu $s1, $s0, 1
    addiu $s2, $s0, 2
    addiu $s3, $s0, 3
    addiu $s4, $s0, 4
    addiu $s5, $s0, 5
    addiu $s6, $s0, 6
    addiu $s7, $s0, 7
    jalr $a1
    addiu $fp, $s0, 8
    .macro CHECK_SAVED reg, by
    addiu $t0, \reg, -\by
    bne $t0, $s0, 9f
    li $v0, 0
    .endm
    CHECK_SAVED $s1, 1
    CHECK_SAVED $s2, 2
    CHECK_SAVED $s3, 3
    CHECK_SAVED $s4, 4
    CHECK_SAVED $s5, 5
    CHECK_SAVED $s6, 6
    CHECK_SAVED $s7, 7
    CHECK_SAVED $fp, 8
    li $v0, 1
9:  lw $ra, 16($sp)
    lw $s0, 20($sp)
    lw $s1, 24($sp)
    lw $s2, 28($sp)
    lw $s3, 32($sp)
    lw $s4, 36($sp)
    lw $s5, 40($sp)
    lw $s6, 44($sp)
    lw $s7, 48($sp)
    lw $fp, 52($sp)
    jr $ra
    addiu $sp, $sp, 56
