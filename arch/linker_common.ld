/* Layout shared by all ports. Generated fragments are prepended: memory.ld supplies
 * MEMORY and the ROM and RAM regions, config.ld supplies the stack sizes. */
ENTRY(_start)

/* Nothing references the port's boot object, so force it out of its archive. */
EXTERN(_start);

SECTIONS
{
    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    } > ROM

    .note : { KEEP(*(.note.Xen)) } > ROM

    .rodata : ALIGN(8) {
        *(.rodata .rodata.*)
        . = ALIGN(8);
        __ktests_start = .;
        KEEP(*(.ktests))
        __ktests_end = .;
        . = ALIGN(8);
        __irq_records_start = .;
        KEEP(*(.irq_records))
        __irq_records_end = .;
    } > ROM

    .data : ALIGN(8) {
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

    /DISCARD/ : {
        *(.eh_frame .eh_frame_hdr)
        *(.ARM.exidx .ARM.exidx.*)
        *(.comment)
    }
}

/* RISC-V global pointer; harmless elsewhere. */
__global_pointer$ = __data_start + 0x800;
