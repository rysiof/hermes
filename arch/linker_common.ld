/* Layout shared by all ports. Generated fragments are prepended: memory.ld supplies
 * MEMORY and the ROM and RAM regions, config.ld supplies the stack sizes. */
ENTRY(_start)

/* Nothing references the port's boot object, so force it out of its archive. */
EXTERN(_start);

SECTIONS
{
    /* User mode can read and execute the image up to __rodata_end, and nothing above it.
     * Everything here is aligned to pages so that an MMU can tell these sections apart. */
    .text : {
        __text_start = .;
        KEEP(*(.text.boot))
        /* With NULL_POINTER_EXCEPTION_DETECTION_MPU, nothing but the vector table at the bottom of memory. */
        . = MAX(ABSOLUTE(.), __null_guard_end);
        /* Cortex-M's exception entry code, straight after that, where it was when it was part of .text.boot,
         * not wherever the linker puts it among the rest. Left to the linker it landed at 0xfa68 in the
         * loader test's M7 image, and QEMU then ran that image ten times slower: same exceptions, same
         * output, but its softmmu TLB grew to tens of megabytes, which each MPU register write's flush
         * clears (section 7.70, afterwards). */
        KEEP(*(.text.cortex_m_entry))
        /* Xtensa's literals are in sections of their own, and an `l32r` can only look back a little way. */
        *(.literal .text .literal.* .text.*)
        . = ALIGN(4096);
        __text_end = .;
    } > ROM

    .note : { KEEP(*(.note.Xen)) } > ROM

    .rodata : ALIGN(4096) {
        *(.rodata .rodata.*)
        /* Only written by the linker in a static image, and user code reads them: the
         * tables behind trait objects, and the addresses of what precompiled core calls. */
        *(.data.rel.ro .data.rel.ro.*)
        *(.got .got.*)
        . = ALIGN(8);
        __start_hermes_ktests = .;
        KEEP(*(hermes_ktests))
        __stop_hermes_ktests = .;
        . = ALIGN(8);
        __start_hermes_irq_records = .;
        KEEP(*(hermes_irq_records))
        __stop_hermes_irq_records = .;
        . = ALIGN(8);
        __start_hermes_init = .;
        KEEP(*(hermes_init))
        __stop_hermes_init = .;
        . = ALIGN(8);
        __start_hermes_modules = .;
        KEEP(*(hermes_modules))
        __stop_hermes_modules = .;
        . = ALIGN(8);
        __start_hermes_log_modules = .;
        KEEP(*(hermes_log_modules))
        __stop_hermes_log_modules = .;
        . = ALIGN(8);
        __start_hermes_stats_groups = .;
        KEEP(*(hermes_stats_groups))
        __stop_hermes_stats_groups = .;
        . = ALIGN(8);
        __start_hermes_shell_cmds = .;
        KEEP(*(hermes_shell_cmds))
        __stop_hermes_shell_cmds = .;
        . = ALIGN(8);
        __start_hermes_settings = .;
        KEEP(*(hermes_settings))
        __stop_hermes_settings = .;
        /* What C++ and C leave to be called before main, in the order they're to be called in: those
         * with a priority by it, then the rest as linked. With STATIC_INIT_GNU, the kernel calls them. */
        . = ALIGN(8);
        __init_array_start = .;
        KEEP(*(SORT_BY_INIT_PRIORITY(.init_array.*)))
        KEEP(*(.init_array))
        __init_array_end = .;
        . = ALIGN(4096);
        __rodata_end = .;
    } > ROM

    .data : ALIGN(4096) {
        __data_start = .;
        *(.data .data.*)
        *(.sdata .sdata.*)
        . = ALIGN(8);
        __data_end = .;
    } > RAM AT > ROM
    __data_load = LOADADDR(.data);

    .bss (NOLOAD) : ALIGN(8) {
        __bss_start = .;
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        . = ALIGN(8);
        __bss_end = .;
    } > RAM

    .stack (NOLOAD) : ALIGN(16) {
        . += __stack_size;
        __stack_top = .;
    } > RAM

    .irqstack (NOLOAD) : ALIGN(16) {
        . += __irq_stack_size;
        __irq_stack_top = .;
    } > RAM

    /* Retained RAM, at the very top, with a fixed address so that a new image can find what an old
     * one left. It's deliberately not an output section: nothing in the ELF file says this memory
     * exists, so no loader or reset that restores what the file describes can touch it. What really
     * happens is tested by tests/pm/reboot, which resets the machine. */
    __retained_start = (ORIGIN(RAM) + LENGTH(RAM) - __retained_size) & ~7;

    /* Everything left over is the heap's. */
    __heap_start = ALIGN(16);
    __heap_end = __retained_start;

    /* What tools/log_decode reads: in the file but in no segment, so the image doesn't carry it.
     * INFO is what makes a section that's allocated in the object files stop being so here. */
    hermes_log_dict 0 (INFO) : { KEEP(*(hermes_log_dict)) }

    /* In the ROM of an Xtensa `sim` machine, where the CPU starts. Nothing else has this section, or this. */
    .xtensa_reset 0xfe000000 : { KEEP(*(.xtensa_reset)) }

    /DISCARD/ : {
        *(.eh_frame .eh_frame_hdr)
        *(.ARM.exidx .ARM.exidx.*)
        *(.comment)
    }
}

ASSERT(__irq_stack_top <= __retained_start, "the image and retained RAM don't both fit in RAM")

/* RISC-V global pointer; harmless elsewhere. */
__global_pointer$ = __data_start + 0x800;
