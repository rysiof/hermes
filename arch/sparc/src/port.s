! SPARC V8, as a LEON3 with QEMU's eight register windows. See `lib.rs`, and §7.26 of the design.
!
! A thread is always at the same window number, wherever else other threads have been, as a thread
! that's between reading and writing the processor state, for its interrupt mask, is about to write
! back the window it was in. All but its current window is in memory when it isn't running.
    .equ NWINDOWS, 8
    .equ WINDOW_MASK, 0xff
    .equ PSR_S, 0x80
    .equ PSR_ET, 0x20
    .equ PSR_PIL, 0xf00
    .equ PSR_CWP, 0x1f
    .equ CPU_FRAME, 96

    ! What the hardware has put in the trap window: %l1 and %l2 are the PC and next PC.
    .macro TRAP handler
    rd %psr, %l0
    sethi %hi(\handler), %l4
    jmp %l4 + %lo(\handler)
    nop
    .endm

    .macro WNOPS
    nop
    nop
    nop
    .endm

    ! Writes a window's locals and ins to where its stack pointer says, as its own.
    .macro SAVE_WINDOW
    std %l0, [%sp + 0]
    std %l2, [%sp + 8]
    std %l4, [%sp + 16]
    std %l6, [%sp + 24]
    std %i0, [%sp + 32]
    std %i2, [%sp + 40]
    std %i4, [%sp + 48]
    std %i6, [%sp + 56]
    .endm

    .macro LOAD_WINDOW
    ldd [%sp + 0], %l0
    ldd [%sp + 8], %l2
    ldd [%sp + 16], %l4
    ldd [%sp + 24], %l6
    ldd [%sp + 32], %i0
    ldd [%sp + 40], %i2
    ldd [%sp + 48], %i4
    ldd [%sp + 56], %i6
    .endm

    .section .text.boot, "ax"
    .global _start
_start:
    ! Supervisor, traps off, everything masked, window 0. The window above us is the invalid one, so
    ! going back past this frame traps, as does using all of those below it.
    set PSR_S | PSR_PIL, %g1
    wr %g1, %psr
    WNOPS
    mov 2, %g1
    wr %g1, %wim
    WNOPS
    set __sparc_traps, %g1
    wr %g1, %tbr
    WNOPS
    set __stack_top - CPU_FRAME, %sp
    mov %g0, %fp
    set PSR_S | PSR_PIL | PSR_ET, %g1
    wr %g1, %psr
    WNOPS

    ! Copy .data from its load address, a no-op when ROM and RAM coincide.
    set __data_start, %g1
    set __data_end, %g2
    set __data_load, %g3
1:  cmp %g1, %g2
    bgeu 2f
    nop
    ldub [%g3], %g4
    stb %g4, [%g1]
    inc %g1
    ba 1b
    inc %g3
2:
    ! Clear .bss.
    set __bss_start, %g1
    set __bss_end, %g2
3:  cmp %g1, %g2
    bgeu 4f
    nop
    stb %g0, [%g1]
    ba 3b
    inc %g1
4:
    call hermes_boot
    nop
5:  ba 5b
    nop

    .section .text.traps, "ax"
    .balign 4096
__sparc_traps:
    ! 0x00 to 0x04
    .rept 5
    TRAP __fatal_trap
    .endr
    ! 0x05, 0x06
    TRAP __window_overflow
    TRAP __window_underflow
    ! 0x07 to 0x10
    .rept 10
    TRAP __fatal_trap
    .endr
    ! 0x11 to 0x1f: the interrupt levels
    .rept 15
    TRAP __interrupt_trap
    .endr
    ! The rest, up to 0xff
    .rept 224
    TRAP __fatal_trap
    .endr

    .section .text.trap, "ax"
    ! A `save` that would use the window that's invalid: this is that window. The next one down has
    ! the oldest thing in registers, which goes to memory, and it becomes the invalid one instead.
__window_overflow:
    rd %wim, %l3
    srl %l3, 1, %l4
    sll %l3, NWINDOWS - 1, %l5
    or %l4, %l5, %l4
    and %l4, WINDOW_MASK, %l4
    wr %g0, %wim
    WNOPS
    save
    SAVE_WINDOW
    restore
    wr %l4, %wim
    WNOPS
    wr %l0, %psr
    WNOPS
    jmp %l1
    rett %l2

    ! A `restore` that would use the invalid window. This is one below the window it's from, and the
    ! one to bring back is two up from here. Its own stack pointer, in its outs, says where from.
__window_underflow:
    rd %wim, %l3
    sll %l3, 1, %l4
    srl %l3, NWINDOWS - 1, %l5
    or %l4, %l5, %l4
    and %l4, WINDOW_MASK, %l4
    wr %l4, %wim
    WNOPS
    restore
    restore
    LOAD_WINDOW
    save
    save
    wr %l0, %psr
    WNOPS
    jmp %l1
    rett %l2

    ! Makes the rest of a trap safe to run with traps on: this window has no use to anyone else, and
    ! the next `save` from it either has a window there or traps with somewhere to go. If this window
    ! is the invalid one, the one below it has something in it, so that goes to memory, as above.
    .macro TRAP_WINDOW_READY
    rd %wim, %l3
    mov 1, %l4
    sll %l4, %l0, %l4
    andcc %l3, %l4, %g0
    be 1f
    nop
    srl %l3, 1, %l4
    sll %l3, NWINDOWS - 1, %l5
    or %l4, %l5, %l4
    and %l4, WINDOW_MASK, %l4
    wr %g0, %wim
    WNOPS
    save
    SAVE_WINDOW
    restore
    wr %l4, %wim
    WNOPS
1:
    .endm

    ! Traps on, and everything masked but what can't be.
    .macro TRAPS_ON
    or %l0, PSR_PIL | PSR_ET, %l4
    wr %l4, %psr
    WNOPS
    .endm

    ! Saved under the interrupted stack, %fp from here, past a frame like any other for this window.
    ! The interrupted window's own registers are in the windows, or in memory where they go by themselves.
    .equ F_G1, CPU_FRAME + 0
    .equ F_G2, CPU_FRAME + 4
    .equ F_G3, CPU_FRAME + 8
    .equ F_G4, CPU_FRAME + 12
    .equ F_G5, CPU_FRAME + 16
    .equ F_G6, CPU_FRAME + 20
    .equ F_G7, CPU_FRAME + 24
    .equ F_Y, CPU_FRAME + 28
    .equ INTERRUPT_FRAME, CPU_FRAME + 32

__interrupt_trap:
    TRAP_WINDOW_READY
    add %fp, -INTERRUPT_FRAME, %sp
    st %g1, [%sp + F_G1]
    st %g2, [%sp + F_G2]
    st %g3, [%sp + F_G3]
    st %g4, [%sp + F_G4]
    st %g5, [%sp + F_G5]
    st %g6, [%sp + F_G6]
    st %g7, [%sp + F_G7]
    rd %y, %l3
    st %l3, [%sp + F_Y]
    TRAPS_ON

    ! The level, from the trap type, in the trap base register.
    rd %tbr, %o0
    srl %o0, 4, %o0
    and %o0, 0xf, %o0
    mov %sp, %l5
    set __irq_stack_top - CPU_FRAME, %sp
    call hermes_irq
    nop
    mov %l5, %sp
    call hermes_irq_exit
    nop

    ! Traps off again, and all that's left is to go back. `rett` has to find the window it's going to
    ! is there, and can't trap to get it, so that's done by hand.
    rd %psr, %l3
    andn %l3, PSR_ET, %l4
    wr %l4, %psr
    WNOPS
    ld [%sp + F_Y], %l5
    wr %l5, %y
    ld [%sp + F_G1], %g1
    ld [%sp + F_G2], %g2
    ld [%sp + F_G3], %g3
    ld [%sp + F_G4], %g4
    ld [%sp + F_G5], %g5
    ld [%sp + F_G6], %g6
    ld [%sp + F_G7], %g7
    and %l3, PSR_CWP, %l3
    ! As it was, but for the window number: the bits that are the interrupted code's.
    andn %l0, PSR_CWP | PSR_ET, %l0
    or %l0, %l3, %l0
    add %l3, 1, %l3
    and %l3, NWINDOWS - 1, %l3
    mov 1, %l4
    sll %l4, %l3, %l4
    rd %wim, %l5
    andcc %l5, %l4, %g0
    be 2f
    nop
    sll %l5, 1, %l6
    srl %l5, NWINDOWS - 1, %l7
    or %l6, %l7, %l6
    and %l6, WINDOW_MASK, %l6
    wr %l6, %wim
    WNOPS
    restore
    LOAD_WINDOW
    save
2:
    wr %l0, %psr
    WNOPS
    jmp %l1
    rett %l2

    ! Any other trap: with no user mode, always the kernel's own, and fatal.
__fatal_trap:
    TRAP_WINDOW_READY
    set __irq_stack_top - CPU_FRAME, %sp
    TRAPS_ON
    rd %tbr, %o0
    srl %o0, 4, %o0
    and %o0, 0xff, %o0
    call hermes_fatal
    mov %l1, %o1
1:  ba 1b
    nop

    ! hermes_switch(from: *mut Context, to: *const Context)
    ! Its own section, so images without threads can drop it.
    .section .text.switch, "ax"
    .equ S_CWP, CPU_FRAME
    .equ SWITCH_FRAME, CPU_FRAME + 8
    .global hermes_switch
hermes_switch:
    save %sp, -SWITCH_FRAME, %sp
    ! Every window older than this one goes to memory by going past it in `save`s. None of these
    ! windows has anything to save and nothing gets that far down. What's in them is nobody's.
    .rept NWINDOWS - 2
    save %sp, 0, %sp
    .endr
    .rept NWINDOWS - 2
    restore
    .endr
    ! No globals: LLVM's code has them as scratch across a call, and this is called.
    rd %psr, %g2
    and %g2, PSR_CWP, %g3
    st %g3, [%sp + S_CWP]
    SAVE_WINDOW
    st %sp, [%i0]
    ld [%i1], %g1

    ! The other thread's window, with traps off in the meantime. Nothing's there that isn't in memory.
    andn %g2, PSR_ET | PSR_CWP, %g2
    ld [%g1 + S_CWP], %g3
    or %g2, %g3, %g4
    wr %g4, %psr
    WNOPS
    ! The window above it being invalid, a `restore` from here brings that in from memory.
    add %g3, 1, %g3
    and %g3, NWINDOWS - 1, %g3
    mov 1, %g5
    sll %g5, %g3, %g5
    wr %g5, %wim
    WNOPS
    mov %g1, %sp
    LOAD_WINDOW
    or %g4, PSR_ET, %g4
    wr %g4, %psr
    WNOPS
    ret
    restore

    ! First run of a thread, where the `restore` above arrives: its outs are what were that frame's ins.
    .global __thread_start
__thread_start:
    add %sp, -CPU_FRAME, %sp
    rd %psr, %l0
    andn %l0, PSR_PIL, %l0
    wr %l0, %psr
    WNOPS
    call hermes_thread_main
    nop
1:  ba 1b
    nop

    ! The processor state the rest of the port is made of, there being no stable way to write these in Rust.
    .section .text.psr, "ax"
    .global hermes_sparc_irq_lock
hermes_sparc_irq_lock:
    rd %psr, %o1
    or %o1, PSR_PIL, %o2
    wr %o2, %psr
    WNOPS
    srl %o1, 8, %o0
    retl
    and %o0, 0xf, %o0

    .global hermes_sparc_irq_set
hermes_sparc_irq_set:
    rd %psr, %o1
    andn %o1, PSR_PIL, %o1
    sll %o0, 8, %o0
    or %o1, %o0, %o1
    wr %o1, %psr
    WNOPS
    retl
    nop

    ! Stops until there's an interrupt, even one masked by level, so with nothing to lose.
    .global hermes_sparc_power_down
hermes_sparc_power_down:
    wr %g0, %asr19
    retl
    nop

    ! `ta 0` with traps off is QEMU's way of being told to end, and it's what makes a real one stop
    ! too. Anything else with traps off aborts QEMU, which is a failure.
    .global hermes_sparc_end
hermes_sparc_end:
    rd %psr, %o1
    andn %o1, PSR_ET, %o1
    wr %o1, %psr
    WNOPS
    cmp %o0, 0
    bne 1f
    nop
    ta 0
1:  ta 1
2:  ba 2b
    nop

    ! hermes_sparc_sync_icache(start, size)
    .global hermes_sparc_sync_icache
hermes_sparc_sync_icache:
    add %o0, %o1, %o1
    andn %o0, 7, %o0
1:  cmp %o0, %o1
    bgeu 2f
    nop
    flush %o0
    ba 1b
    add %o0, 8, %o0
2:  retl
    nop

    ! hermes_sparc_probe_preempt(seed, iterations) -> bool
    .section .text.probes, "ax"
    .equ P_FRAME, CPU_FRAME + 32
    .macro SAVE_GLOBALS
    st %g2, [%sp + CPU_FRAME + 0]
    st %g3, [%sp + CPU_FRAME + 4]
    st %g4, [%sp + CPU_FRAME + 8]
    st %g5, [%sp + CPU_FRAME + 12]
    st %g6, [%sp + CPU_FRAME + 16]
    st %g7, [%sp + CPU_FRAME + 20]
    .endm
    .macro LOAD_GLOBALS
    ld [%sp + CPU_FRAME + 0], %g2
    ld [%sp + CPU_FRAME + 4], %g3
    ld [%sp + CPU_FRAME + 8], %g4
    ld [%sp + CPU_FRAME + 12], %g5
    ld [%sp + CPU_FRAME + 16], %g6
    ld [%sp + CPU_FRAME + 20], %g7
    .endm
    .macro CHECK reg, by
    sub \reg, \by, %i5
    cmp %i5, %i0
    bne 9f
    nop
    .endm
    .global hermes_sparc_probe_preempt
hermes_sparc_probe_preempt:
    save %sp, -P_FRAME, %sp
    SAVE_GLOBALS
    add %i0, 1, %g1
    add %i0, 2, %g2
    add %i0, 3, %g3
    add %i0, 4, %g4
    add %i0, 5, %g5
    add %i0, 6, %g6
    add %i0, 7, %g7
    add %i0, 8, %o0
    add %i0, 9, %o1
    add %i0, 10, %o2
    add %i0, 11, %o3
    add %i0, 12, %o4
    add %i0, 13, %o5
    add %i0, 14, %o7
    add %i0, 15, %l0
    add %i0, 16, %l1
    add %i0, 17, %l2
    add %i0, 18, %l3
    add %i0, 19, %l4
    add %i0, 20, %l5
    add %i0, 21, %l6
    add %i0, 22, %l7
    add %i0, 23, %i2
    add %i0, 24, %i3
    add %i0, 25, %i4
    add %i0, 26, %i5
    wr %i5, %y
    WNOPS
1:  CHECK %g1, 1
    CHECK %g2, 2
    CHECK %g3, 3
    CHECK %g4, 4
    CHECK %g5, 5
    CHECK %g6, 6
    CHECK %g7, 7
    CHECK %o0, 8
    CHECK %o1, 9
    CHECK %o2, 10
    CHECK %o3, 11
    CHECK %o4, 12
    CHECK %o5, 13
    CHECK %o7, 14
    CHECK %l0, 15
    CHECK %l1, 16
    CHECK %l2, 17
    CHECK %l3, 18
    CHECK %l4, 19
    CHECK %l5, 20
    CHECK %l6, 21
    CHECK %l7, 22
    CHECK %i2, 23
    CHECK %i3, 24
    CHECK %i4, 25
    rd %y, %i5
    CHECK %i5, 26
    subcc %i1, 1, %i1
    bne 1b
    nop
    ba 8f
    mov 1, %i0
9:  mov 0, %i0
8:  LOAD_GLOBALS
    ret
    restore

    ! Overwrites every register a handler is allowed to clobber: a leaf, so %o7 is what gets it back.
    .global hermes_sparc_probe_clobber
hermes_sparc_probe_clobber:
    mov -1, %g1
    mov -1, %o0
    mov -1, %o1
    mov -1, %o2
    mov -1, %o3
    mov -1, %o4
    mov -1, %o5
    wr %g1, %y
    WNOPS
    retl
    nop

    ! hermes_sparc_probe_switch(seed, f) -> bool: fills what a call keeps, calls f, and checks them.
    .global hermes_sparc_probe_switch
hermes_sparc_probe_switch:
    save %sp, -P_FRAME, %sp
    SAVE_GLOBALS
    add %i0, 1, %l0
    add %i0, 2, %l1
    add %i0, 3, %l2
    add %i0, 4, %l3
    add %i0, 5, %l4
    add %i0, 6, %l5
    add %i0, 7, %l6
    add %i0, 8, %l7
    add %i0, 9, %i2
    add %i0, 10, %i3
    add %i0, 11, %i4
    call %i1
    nop
    CHECK %l0, 1
    CHECK %l1, 2
    CHECK %l2, 3
    CHECK %l3, 4
    CHECK %l4, 5
    CHECK %l5, 6
    CHECK %l6, 7
    CHECK %l7, 8
    CHECK %i2, 9
    CHECK %i3, 10
    CHECK %i4, 11
    ba 8f
    mov 1, %i0
9:  mov 0, %i0
8:  LOAD_GLOBALS
    ret
    restore
