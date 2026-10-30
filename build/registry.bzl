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
            "virt,gic-version=3",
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
    },
}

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
