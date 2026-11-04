/* The Secure image of qemu_cortex_m33_ns, at the Secure aliases of the lower half of SSRAM1 and of
 * SSRAM2. The same places are in that board's devicetree as secure_flash, secure_calls and
 * secure_sram, and the image checks at boot that they agree with this. */
MEMORY
{
    FLASH (rx) : ORIGIN = 0x10000000, LENGTH = 0x1ff000
    NSC (rx) : ORIGIN = 0x101ff000, LENGTH = 0x1000
    RAM (rwx) : ORIGIN = 0x38000000, LENGTH = 0x200000
}

ENTRY(__secure_reset)

SECTIONS
{
    .text : {
        __secure_flash_start = .;
        KEEP(*(.vectors))
        *(.text .text.*)
    } > FLASH

    .rodata : { *(.rodata .rodata.*) } > FLASH
    .ARM.exidx : { *(.ARM.exidx*) } > FLASH

    /* The veneers alone, so nothing else in memory marked Non-secure callable can look like an SG. */
    .gnu.sgstubs : {
        __secure_calls_start = .;
        KEEP(*(.gnu.sgstubs))
        __secure_calls_end = .;
    } > NSC

    .data : ALIGN(8) {
        __secure_sram_start = .;
        __data_start = .;
        *(.data .data.*)
        . = ALIGN(8);
        __data_end = .;
    } > RAM AT > FLASH
    __data_load = LOADADDR(.data);

    .bss (NOLOAD) : ALIGN(8) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(8);
        __bss_end = .;
    } > RAM

    /* This image's handlers run on MSP, and calls into it from Non-secure state on PSP. */
    .stacks (NOLOAD) : ALIGN(8) {
        __msp_limit = .;
        . += 0x2000;
        __msp_top = .;
        __call_stack_limit = .;
        . += 0x4000;
        __call_stack_top = .;
    } > RAM
}

ASSERT(__secure_calls_end - __secure_calls_start == 6 * 8, "a veneer for each of hermes_tz::abi::CALLS, 8 bytes each")
