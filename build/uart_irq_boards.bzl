"""Boards whose console can be driven by its interrupts, for the tests of what's built on that."""

# The console is a UART with UartIrq, and an interrupt in the devicetree: PL011, NS16550 by memory and
# by port, CMSDK, SiFive and Cadence. Not the simulator, whose console is the host's stdin, nor nRF51,
# APBUART or Xtensa's, which have no UartIrq, nor the R52, whose console has no interrupt.
UART_IRQ_BOARDS = [
    "qemu_arm64",
    "qemu_arm64_gicv2",
    "qemu_cortex_a15",
    "qemu_cortex_a7",
    "qemu_cortex_a72",
    "qemu_cortex_a9",
    "qemu_cortex_m3",
    "qemu_cortex_m33",
    "qemu_cortex_m33f",
    "qemu_cortex_m4",
    "qemu_cortex_m55",
    "qemu_cortex_m55f",
    "qemu_cortex_m7",
    "qemu_malta",
    "qemu_raspi3b",
    "qemu_riscv32",
    "qemu_riscv32e",
    "qemu_riscv64",
    "qemu_riscv64_fp",
    "qemu_riscv64_sv39",
    "qemu_sifive_u",
    "qemu_x86",
    "qemu_x86_lakemont",
    "qemu_x86_64",
    "qemu_zcu102",
    "qemu_zynq_a9",
]
