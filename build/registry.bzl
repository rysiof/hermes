"""Single source of truth for supported boards. CI and test macros derive from it."""

BOARDS = {
    "qemu_riscv64": {
        "platform": "//build/platforms:riscv64",
        "qemu": "qemu-system-riscv64",
        "qemu_args": ["-machine", "virt", "-bios", "none", "-m", "64M"],
        "exit": "sifive_test",
    },
    "qemu_riscv32": {
        "platform": "//build/platforms:riscv32",
        "qemu": "qemu-system-riscv32",
        "qemu_args": ["-machine", "virt", "-bios", "none", "-m", "64M"],
        "exit": "sifive_test",
    },
    "qemu_arm64": {
        "platform": "//build/platforms:arm64",
        "qemu": "qemu-system-aarch64",
        "qemu_args": [
            "-machine",
            # Keeps PCI's registers below 4 GiB, where the devicetree says they are.
            "virt,gic-version=3,highmem=off",
            "-cpu",
            "cortex-a53",
            "-m",
            "64M",
            "-semihosting-config",
            "enable=on,target=native",
        ],
        "exit": "semihosting",
    },
    "qemu_cortex_m3": {
        "platform": "//build/platforms:cortex_m3",
        "qemu": "qemu-system-arm",
        "qemu_args": [
            "-machine",
            "mps2-an385",
            "-semihosting-config",
            "enable=on,target=native",
        ],
        "exit": "semihosting",
    },
    "qemu_x86_64": {
        "platform": "//build/platforms:x86_64",
        "qemu": "qemu-system-x86_64",
        "qemu_args": [
            "-machine",
            "q35",
            "-m",
            "64M",
            "-device",
            "isa-debug-exit,iobase=0xf4,iosize=0x04",
        ],
        "exit": "isa_debug_exit",
        "cpu_resets_per_reset": 2,
    },
}

# How many "CPU Reset" lines QEMU's `-d cpu_reset` log has per machine reset, unless a board says
# otherwise, and just from starting. It's what tests of resets compare against.
CPU_RESETS_PER_RESET = 1
CPU_RESETS_AT_START = 2

ALL_QEMU_BOARDS = sorted(BOARDS.keys())

# Runs as a host process, with virtual time.
SIM_BOARD = "native_sim"

BOARDS[SIM_BOARD] = {
    "platform": "@platforms//host",
    "exit": "process",
}

ALL_BOARDS = ALL_QEMU_BOARDS + [SIM_BOARD]

# Boards whose MMU keeps even the kernel's code and data apart.
MMU_BOARDS = ["qemu_arm64", "qemu_x86_64"]

_SD_ARGS = ["-device", "sdhci-pci", "-device", "sd-card,drive=disk0", "-drive", "if=none,id=disk0,format=raw,file={file}"]
_PFLASH_ARGS = ["-drive", "if=pflash,unit=1,format=raw,file={file}"]

# How each board attaches each kind of storage to QEMU, for tests with a `disk`. Boards left out
# have nothing to attach it to. There's no eMMC here: QEMU only offers it built into a few machines'
# SoCs, and refuses `-device emmc`, so eMMC is only tested against the model in kcore.
DISK_ARGS = {
    "sd": {b: _SD_ARGS for b in ["qemu_arm64", "qemu_riscv32", "qemu_riscv64", "qemu_x86_64"]},
    "pflash": {b: _PFLASH_ARGS for b in ["qemu_arm64", "qemu_riscv32", "qemu_riscv64"]},
}

# QEMU insists a flash image is exactly the size of the machine's flash bank.
PFLASH_SIZE = {"qemu_arm64": "64M", "qemu_riscv32": "32M", "qemu_riscv64": "32M"}
