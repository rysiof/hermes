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
    # Arm's MPS2 with AN385, a Cortex-M3, by Zephyr's name: what was qemu_cortex_m3 here until §7.78, as Zephyr's
    # qemu_cortex_m3 is a Stellaris LM3S6965.
    "mps2_an385": {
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

# How many "CPU Reset" lines QEMU's `-d cpu_reset` log has per CPU per machine reset, unless a board says
# otherwise, and just from starting. It's what tests of resets compare against.
CPU_RESETS_PER_RESET = 1
CPU_RESETS_AT_START = 2

# The boards every feature's tests run on. Each architecture is here once, as more would multiply
# hundreds of tests without testing much more.
ALL_QEMU_BOARDS = sorted(BOARDS.keys())

# Other CPUs and machines, which run the tests of what a port is responsible for: PORT_BOARDS.
_SEMIHOSTING = ["-semihosting-config", "enable=on,target=native"]
_ARM32_M_BOARDS = {
    "qemu_cortex_m0": {
        "platform": "//build/platforms:cortex_m0",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "microbit"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    "qemu_cortex_m4": {
        "platform": "//build/platforms:cortex_m4",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "mps2-an386"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    "qemu_cortex_m4f": {
        "platform": "//build/platforms:cortex_m4f",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "mps2-an386"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    "qemu_cortex_m7": {
        "platform": "//build/platforms:cortex_m7",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "mps2-an500"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    "qemu_cortex_m33": {
        "platform": "//build/platforms:cortex_m33",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "mps2-an505"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    "qemu_cortex_m55": {
        "platform": "//build/platforms:cortex_m55",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "mps3-an547"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    # As qemu_cortex_m33 and qemu_cortex_m55, with their FPUs in the ABI: thumbv8m.main-none-eabihf.
    "qemu_cortex_m33f": {
        "platform": "//build/platforms:cortex_m33f",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "mps2-an505"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    "qemu_cortex_m55f": {
        "platform": "//build/platforms:cortex_m55f",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "mps3-an547"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
}
_ARM32_A_VIRT_ARGS = [
    "-machine",
    # A GICv2, and keeps everything below 4 GiB, as short-descriptor tables can't see past that.
    "virt,gic-version=2,highmem=off",
    "-m",
    "64M",
    "-semihosting-config",
    "enable=on,target=native",
]
_ARM32_AR_BOARDS = {
    "qemu_cortex_a15": {
        "platform": "//build/platforms:cortex_a",
        "qemu": "qemu-system-arm",
        "qemu_args": _ARM32_A_VIRT_ARGS + ["-cpu", "cortex-a15"],
        "exit": "semihosting",
    },
    "qemu_cortex_a7": {
        "platform": "//build/platforms:cortex_a",
        "qemu": "qemu-system-arm",
        "qemu_args": _ARM32_A_VIRT_ARGS + ["-cpu", "cortex-a7"],
        "exit": "semihosting",
    },
    # As qemu_cortex_a15, with an FPU and a target using it.
    "qemu_cortex_a15f": {
        "platform": "//build/platforms:cortex_a_hard_float",
        "qemu": "qemu-system-arm",
        "qemu_args": _ARM32_A_VIRT_ARGS + ["-cpu", "cortex-a15"],
        "exit": "semihosting",
    },
    "qemu_cortex_r52": {
        "platform": "//build/platforms:cortex_r52",
        "qemu": "qemu-system-arm",
        "qemu_args": [
            "-machine",
            "mps3-an536",
            "-semihosting-config",
            "enable=on,target=native",
        ],
        "exit": "semihosting",
    },
    "qemu_cortex_a9": {
        "platform": "//build/platforms:cortex_a",
        "qemu": "qemu-system-arm",
        "qemu_args": [
            "-machine",
            "vexpress-a9",
            "-m",
            "64M",
            "-semihosting-config",
            "enable=on,target=native",
        ],
        "exit": "semihosting",
    },
    "qemu_zynq_a9": {
        "platform": "//build/platforms:cortex_a",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "xilinx-zynq-a9", "-m", "256M"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
}

def _arm64_virt(cpu, machine = "", platform = "//build/platforms:arm64"):
    return {
        "platform": platform,
        "qemu": "qemu-system-aarch64",
        "qemu_args": [
            "-machine",
            "virt,gic-version=3,highmem=off" + machine,
            "-cpu",
            cpu,
            "-m",
            "64M",
            "-semihosting-config",
            "enable=on,target=native",
        ],
        "exit": "semihosting",
    }

_ARM64_BOARDS = {
    # A Raspberry Pi 4B. As with the 3B, QEMU runs an ELF's entry on all four CPUs.
    "qemu_cortex_a72": {
        "platform": "//build/platforms:arm64",
        "qemu": "qemu-system-aarch64",
        "qemu_args": ["-machine", "raspi4b"] + _SEMIHOSTING,
        "exit": "semihosting",
        "cpus": 4,
    },
    "qemu_cortex_a57": _arm64_virt("cortex-a57"),
    "qemu_cortex_a76": _arm64_virt("cortex-a76"),
    "qemu_arm64_max": _arm64_virt("max"),
    # Started at the level given, by the machine, and leaves it for EL1 itself.
    "qemu_arm64_el2": _arm64_virt("cortex-a53", ",virtualization=on"),
    "qemu_arm64_el3": _arm64_virt("cortex-a53", ",secure=on"),
    "qemu_arm64_fp": _arm64_virt("cortex-a53", platform = "//build/platforms:arm64_fp"),
    "qemu_arm64_gicv2": {
        "platform": "//build/platforms:arm64",
        "qemu": "qemu-system-aarch64",
        "qemu_args": [
            "-machine",
            "virt,gic-version=2,highmem=off",
            "-cpu",
            "cortex-a53",
            "-m",
            "64M",
        ] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    # Starts at EL1, as it's not told `secure=on` or `virtualization=on`, with the other three
    # A53s powered off and the R5s not there.
    "qemu_zcu102": {
        "platform": "//build/platforms:arm64",
        "qemu": "qemu-system-aarch64",
        "qemu_args": ["-machine", "xlnx-zcu102", "-m", "256M"] + _SEMIHOSTING,
        "exit": "semihosting",
        # Its four A53s, which QEMU's log of resets counts. The R5s stay off.
        "cpus": 4,
    },
    # Versal's APU. QEMU starts an ELF at EL3 with no PSCI, on the first of its two A72s.
    "qemu_versal": {
        "platform": "//build/platforms:arm64",
        "qemu": "qemu-system-aarch64",
        "qemu_args": ["-machine", "xlnx-versal-virt", "-m", "128M"] + _SEMIHOSTING,
        "exit": "semihosting",
        # As QEMU's log of resets counts them: two A72s and the two R5Fs.
        "cpus": 4,
    },
    # No GIC and no PSCI. QEMU runs an ELF's entry on all four CPUs, at EL3, where the firmware it's
    # standing in for would have left the first at EL2. It only has the amount of RAM it has.
    "qemu_raspi3b": {
        "platform": "//build/platforms:arm64",
        "qemu": "qemu-system-aarch64",
        "qemu_args": [
            "-machine",
            "raspi3b",
            "-semihosting-config",
            "enable=on,target=native",
        ],
        "exit": "semihosting",
        # All of which QEMU's log of resets has in it.
        "cpus": 4,
    },
}
_RISCV_BOARDS = {
    # With no firmware, and both harts starting at the first address of RAM: the E51 parks itself.
    "qemu_sifive_u": {
        "platform": "//build/platforms:riscv64",
        "qemu": "qemu-system-riscv64",
        "qemu_args": ["-machine", "sifive_u", "-bios", "none", "-smp", "2", "-m", "64M"] + _SEMIHOSTING,
        "exit": "semihosting",
        "cpus": 2,
    },
    # The kernel in supervisor mode, on a shim, with page tables: see §7.23 of the design.
    "qemu_riscv64_sv39": {
        "platform": "//build/platforms:riscv64",
        "qemu": "qemu-system-riscv64",
        "qemu_args": ["-machine", "virt", "-bios", "none", "-m", "64M"],
        "exit": "sifive_test",
    },
    # As qemu_riscv64_sv39, with Sv48's four levels, and mappings above what Sv39 reaches: §7.72.
    "qemu_riscv64_sv48": {
        "platform": "//build/platforms:riscv64",
        "qemu": "qemu-system-riscv64",
        "qemu_args": ["-machine", "virt", "-bios", "none", "-m", "64M"],
        "exit": "sifive_test",
    },
    # RV32E: 16 registers, and no atomic instructions. QEMU's rv32e has none of the rest unless asked.
    "qemu_riscv32e": {
        "platform": "//build/platforms:riscv32e",
        "qemu": "qemu-system-riscv32",
        "qemu_args": ["-machine", "virt", "-bios", "none", "-cpu", "rv32e,zicsr=true,zifencei=true,zicntr=true", "-m", "64M"],
        "exit": "sifive_test",
    },
    # A HiFive1, running in place from flash, with 16 KiB of RAM. There's no way to reset it.
    "qemu_riscv32_xip": {
        "platform": "//build/platforms:riscv32",
        "qemu": "qemu-system-riscv32",
        "qemu_args": ["-machine", "sifive_e"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    # As qemu_riscv64_sv39, with the hypervisor extension and Sstc, which QEMU's rv64 has, asked for
    # by name so a change of default can't take them away: the kernel in HS-mode, as a hypervisor of
    # guests in VS-mode. See §7.48 of the design.
    "qemu_riscv64_hyp": {
        "platform": "//build/platforms:riscv64",
        "qemu": "qemu-system-riscv64",
        "qemu_args": ["-machine", "virt", "-bios", "none", "-cpu", "rv64,h=true,sstc=true", "-m", "64M"],
        "exit": "sifive_test",
    },
    # As qemu_riscv64, on riscv64gc-unknown-none-elf: F and D, which QEMU's rv64 has, asked for by name.
    "qemu_riscv64_fp": {
        "platform": "//build/platforms:riscv64_fp",
        "qemu": "qemu-system-riscv64",
        "qemu_args": ["-machine", "virt", "-bios", "none", "-cpu", "rv64,f=true,d=true", "-m", "64M"],
        "exit": "sifive_test",
    },
    "qemu_riscv32_sv32": {
        "platform": "//build/platforms:riscv32",
        "qemu": "qemu-system-riscv32",
        "qemu_args": ["-machine", "virt", "-bios", "none", "-m", "64M"],
        "exit": "sifive_test",
    },
    # The AIA in the PLIC's place: the APLIC sending each wired line to the IMSIC as a message. §7.72.
    "qemu_riscv64_aia": {
        "platform": "//build/platforms:riscv64",
        "qemu": "qemu-system-riscv64",
        "qemu_args": ["-machine", "virt,aia=aplic-imsic", "-bios", "none", "-m", "64M"],
        "exit": "sifive_test",
    },
    # The kernel in supervisor mode under QEMU's own OpenSBI, rather than the shim: SBI for the timer,
    # and PM_CPU_OPS_SBI's SRST to reset and turn off. See §7.72 of the design.
    "qemu_riscv64_opensbi": {
        "platform": "//build/platforms:riscv64",
        "qemu": "qemu-system-riscv64",
        "qemu_args": ["-machine", "virt", "-bios", "default", "-m", "64M"],
        "exit": "sifive_test",
    },
}

# Several CPUs at once, really at once. They run the same tests as PORT_BOARDS can only where those tests
# hold for threads running in parallel, so they're a list of their own, and only the tests that name it
# run on them: see §7.25 of the design.
_MTTCG = ["-accel", "tcg,thread=multi"]
_SMP_BOARDS = {
    "qemu_arm64_smp": dict(
        _arm64_virt("cortex-a53"),
        qemu_args = _arm64_virt("cortex-a53")["qemu_args"] + ["-smp", "4"] + _MTTCG,
        cpus = 4,
        # QEMU's log of resets also has one for each CPU that PSCI starts, in every boot.
        cpu_resets_per_boot = 3,
    ),
    # All four harts start at the same place, and wait there.
    "qemu_riscv64_smp": dict(
        BOARDS["qemu_riscv64"],
        qemu_args = BOARDS["qemu_riscv64"]["qemu_args"] + ["-smp", "4"] + _MTTCG,
        cpus = 4,
    ),
    # The AIA, with an interrupt file for each hart: §7.72.
    "qemu_riscv64_aia_smp": dict(
        _RISCV_BOARDS["qemu_riscv64_aia"],
        qemu_args = _RISCV_BOARDS["qemu_riscv64_aia"]["qemu_args"] + ["-smp", "4"] + _MTTCG,
        cpus = 4,
    ),
    # OpenSBI holds three of them, until HSM's hart_start asks for each: §7.72.
    "qemu_riscv64_opensbi_smp": dict(
        _RISCV_BOARDS["qemu_riscv64_opensbi"],
        qemu_args = _RISCV_BOARDS["qemu_riscv64_opensbi"]["qemu_args"] + ["-smp", "4"] + _MTTCG,
        cpus = 4,
    ),
    # Three of them wait for a message from the first in real mode, as PCs do.
    "qemu_x86_64_smp": dict(
        BOARDS["qemu_x86_64"],
        qemu_args = BOARDS["qemu_x86_64"]["qemu_args"] + ["-smp", "4"] + _MTTCG,
        cpus = 4,
        # And two for each CPU that gets an INIT, in every boot.
        cpu_resets_per_boot = 6,
    ),
    "qemu_cortex_a15_smp": dict(
        _ARM32_AR_BOARDS["qemu_cortex_a15"],
        qemu_args = _ARM32_AR_BOARDS["qemu_cortex_a15"]["qemu_args"] + ["-smp", "4"] + _MTTCG,
        cpus = 4,
        cpu_resets_per_boot = 3,
    ),
}
SMP_BOARDS = sorted(_SMP_BOARDS.keys())
# Those of them with user mode alongside: see §7.60 of the design.
USER_SMP_BOARDS = ["qemu_arm64_smp", "qemu_cortex_a15_smp", "qemu_riscv64_smp", "qemu_x86_64_smp"]
# Those of them with an MMU, and so `MM` and demand paging with several CPUs: see §7.80 of the design. RISC-V's
# is the one in supervisor mode, under the firmware; its other SMP boards have a PMP.
MM_SMP_BOARDS = ["qemu_arm64_smp", "qemu_cortex_a15_smp", "qemu_riscv64_opensbi_smp", "qemu_x86_64_smp"]

# Architectures other than those above, each with only the tests of what its port does: see §7.26.
_NEW_ARCH_BOARDS = {
    "qemu_xtensa": {
        "platform": "//build/platforms:xtensa",
        "qemu": "qemu-system-xtensa",
        "qemu_args": ["-machine", "sim", "-cpu", "dc233c", "-m", "128M", "-semihosting"],
        "exit": "semihosting",
    },
    "qemu_x86": {
        "platform": "//build/platforms:x86_32",
        "qemu": "qemu-system-i386",
        "qemu_args": [
            "-machine",
            "q35",
            "-cpu",
            # qemu32 has PAE, but no NX without being asked, as Zephyr's qemu_x86 asks.
            "qemu32,+nx",
            "-m",
            "64M",
            "-device",
            "isa-debug-exit,iobase=0xf4,iosize=0x04",
        ],
        "exit": "isa_debug_exit",
        "cpu_resets_per_reset": 2,
    },
    # Quark's Lakemont core is a Pentium's instruction set with a local APIC. QEMU has no Lakemont, and
    # Zephyr's qemu_x86_lakemont ran on qemu32, a Pentium Pro, as qemu_x86 does: CMOV and the rest of
    # i686 there run without complaint. A Pentium with its APIC refuses them, as a Lakemont would. A
    # Lakemont has PAE and the XD bit too, which a Pentium hadn't, and paging needs: see §7.52.
    "qemu_x86_lakemont": {
        "platform": "//build/platforms:x86_32",
        "qemu": "qemu-system-i386",
        "qemu_args": [
            "-machine",
            "q35",
            "-cpu",
            "pentium,+apic,+pae,+nx",
            "-m",
            "64M",
            "-device",
            "isa-debug-exit,iobase=0xf4,iosize=0x04",
        ],
        "exit": "isa_debug_exit",
        "cpu_resets_per_reset": 2,
    },
    # With no semihosting, this has a software trap for it: see the port.
    "qemu_leon3": {
        "platform": "//build/platforms:sparc32",
        "qemu": "qemu-system-sparc",
        "qemu_args": ["-machine", "leon3_generic", "-m", "64M"],
        "exit": "ta0_shutdown",
    },
    # The FPGA's UART is the third serial port QEMU counts, after the two on the southbridge.
    "qemu_malta": {
        "platform": "//build/platforms:mips32",
        "qemu": "qemu-system-mipsel",
        "qemu_args": ["-machine", "malta", "-cpu", "24Kc", "-m", "128M"] + _SEMIHOSTING,
        "exit": "semihosting",
        "console_serial": 2,
    },
}

# Cortex-M beyond the M3, for what's specific to that family's machines.
ARM32_M_BOARDS = sorted(_ARM32_M_BOARDS.keys())

PORT_BOARDS = sorted(
    _ARM32_M_BOARDS.keys() + _ARM32_AR_BOARDS.keys() + _ARM64_BOARDS.keys() + _RISCV_BOARDS.keys() + _NEW_ARCH_BOARDS.keys(),
)
# PORT_BOARDS without those that have no way to do user mode, and without those with too little RAM
# for what most tests take: tests such as those of the heap ask for 1 MiB, others for dozens of threads.
NEW_ARCH_BOARDS = sorted(_NEW_ARCH_BOARDS.keys())
# 32-bit x86 with PAE paging, and so user mode: see §7.52 of the design.
IA32_PAGING_BOARDS = ["qemu_x86", "qemu_x86_lakemont"]
# Xtensa's dc233c with its MMU, and so user mode: see §7.59 of the design.
XTENSA_MMU_BOARDS = ["qemu_xtensa"]
_NO_USER_MODE_BOARDS = ["qemu_cortex_m0", "qemu_riscv32e", "qemu_riscv32_xip"] + [b for b in NEW_ARCH_BOARDS if b not in IA32_PAGING_BOARDS + XTENSA_MMU_BOARDS]
# User mode, but no loadable modules: nothing links Xtensa's to be loaded anywhere. See §7.59.
_NO_MODULE_BOARDS = XTENSA_MMU_BOARDS
SMALL_RAM_BOARDS = ["qemu_cortex_m0", "qemu_riscv32_xip", "hifive1_revb"]
# The console on these has no interrupt in the devicetree, so nothing can wait for input on it.
NO_CONSOLE_IRQ_BOARDS = ["qemu_cortex_r52", "qemu_xtensa"]
PORT_BOARDS_WITH_USER_MODE = [b for b in PORT_BOARDS if b not in _NO_USER_MODE_BOARDS]
PORT_BOARDS_WITH_MODULES = [b for b in PORT_BOARDS_WITH_USER_MODE if b not in _NO_MODULE_BOARDS]
PORT_BOARDS_WITH_RAM = [b for b in PORT_BOARDS if b not in SMALL_RAM_BOARDS]
# Without those whose memory protection can't hold many separate regions in a domain, as user mode's
# own tests ask for. A U54's eight PMP entries hold an image and a stack and little else.
PORT_BOARDS_WITH_MANY_REGIONS = [b for b in PORT_BOARDS_WITH_USER_MODE if b != "qemu_sifive_u"]

# Boards that run beside a TrustZone-M Secure image, as their `secure_image`, which QEMU starts: see
# docs/DESIGN.md §7.40. Not in EVERY_BOARD, so samples and the usual lists leave them out: tests that
# want one name it.
_TRUSTZONE_NS_BOARDS = {
    "qemu_cortex_m33_ns": {
        "platform": "//build/platforms:cortex_m33",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "mps2-an505"] + _SEMIHOSTING,
        "exit": "semihosting",
        "secure_image": "//boards/qemu_cortex_m33_ns/secure",
    },
}
TRUSTZONE_NS_BOARDS = sorted(_TRUSTZONE_NS_BOARDS.keys())

# Real boards, on Renode's models of their SoCs rather than on QEMU: see docs/DESIGN.md §7.47. Their `emulator`
# says so, as the others' `qemu` or `exit` of `process` does for them. `renode_platform` is the board's platform
# description, `renode_console` the UART in it that's the console, and `renode_commands` what else the monitor's
# told before the machine starts. They're not in
# EVERY_BOARD or PORT_BOARDS, so only the tests and samples that name them build for them.
_RENODE_BOARDS = {
    # STM32F407VG, a Cortex-M4F, on its 16 MHz HSI.
    "stm32f4_disco": {
        "platform": "//build/platforms:cortex_m4f",
        "emulator": "renode",
        "renode_platform": "//boards/stm32f4_disco:renode.repl",
        "renode_console": "sysbus.usart2",
        # An instruction a cycle, more or less, at the HSI's 16 MHz, rather than Renode's 100 MIPS.
        "renode_commands": ["cpu PerformanceInMips 16"],
        "exit": "semihosting",
    },
    # nRF52840, a Cortex-M4F, with RTC1 as its timer.
    "nrf52840dk": {
        "platform": "//build/platforms:cortex_m4f",
        "emulator": "renode",
        "renode_platform": "//boards/nrf52840dk:renode.repl",
        "renode_console": "sysbus.uart0",
        # Its 64 MHz, which it always runs at.
        "renode_commands": ["cpu PerformanceInMips 64"],
        "exit": "semihosting",
    },
    # FE310-G002, an E31, running in place from flash with 16 KiB of RAM. Renode has no semihosting for
    # RISC-V, so its platform has a finisher where QEMU's `virt` has one.
    "hifive1_revb": {
        "platform": "//build/platforms:riscv32",
        "emulator": "renode",
        "renode_platform": "//boards/hifive1_revb:renode.repl",
        "renode_console": "sysbus.uart0",
        "exit": "sifive_test",
    },
}
RENODE_BOARDS = sorted(_RENODE_BOARDS.keys())

# Real boards on QEMU's models of the whole board, built for the board's addresses and peripherals, by Zephyr's
# names: see docs/DESIGN.md §7.62. As RENODE_BOARDS, they're not in EVERY_BOARD or PORT_BOARDS: the tests and
# samples that run on real boards name them, as REAL_BOARDS.
_QEMU_REAL_BOARDS = {
    # STM32L475VG, a Cortex-M4F, moved onto its PLL at 80 MHz. QEMU models its RCC and clock tree.
    "disco_l475_iot1": {
        "platform": "//build/platforms:cortex_m4f",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "b-l475e-iot01a"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    # STM32F405RG, a Cortex-M4F, whose console is QEMU's second serial port.
    "olimex_stm32_h405": {
        "platform": "//build/platforms:cortex_m4f",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "olimex-stm32-h405"] + _SEMIHOSTING,
        "exit": "semihosting",
        "console_serial": 1,
    },
    # STM32F100RB, a Cortex-M3 with 8 KiB of SRAM and no MPU.
    "stm32vl_disco": {
        "platform": "//build/platforms:cortex_m3",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "stm32vldiscovery"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    # TI's Stellaris LM3S6965, a Cortex-M3 with 64 KiB of SRAM: Zephyr's qemu_cortex_m3, on QEMU's model of its
    # evaluation board. See §7.78.
    "qemu_cortex_m3": {
        "platform": "//build/platforms:cortex_m3",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "lm3s6965evb"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    # SiFive's HiFive Unleashed, an FU540: on its first U54, and on its E51, each with the other harts parked, from
    # the L2 cache's memory, where MSEL 11 starts them, as the board's mask ROM does. All five harts. See §7.78.
    "hifive_unleashed_u54": {
        "platform": "//build/platforms:riscv64",
        "qemu": "qemu-system-riscv64",
        "qemu_args": ["-machine", "sifive_u,msel=11", "-bios", "none", "-smp", "5", "-m", "64M"] + _SEMIHOSTING,
        "exit": "semihosting",
        "cpus": 5,
    },
    "hifive_unleashed_e51": {
        "platform": "//build/platforms:riscv64",
        "qemu": "qemu-system-riscv64",
        "qemu_args": ["-machine", "sifive_u,msel=11", "-bios", "none", "-smp", "5", "-m", "64M"] + _SEMIHOSTING,
        "exit": "semihosting",
        "cpus": 5,
    },
    # BCM2710A1, four Cortex-A53s of which one runs, on QEMU's 3 A+, the nearest it has, with the mini UART, QEMU's
    # second serial port, as the console. See §7.78.
    "rpi_zero_2w": {
        "platform": "//build/platforms:arm64",
        "qemu": "qemu-system-aarch64",
        "qemu_args": ["-machine", "raspi3ap"] + _SEMIHOSTING,
        "exit": "semihosting",
        "console_serial": 1,
        "cpus": 4,
    },
    # i.MX 8M Plus, a Cortex-A53, started at EL3 with no firmware, its console UART4, QEMU's fourth serial port. RAM
    # up to 0x100000000, for the board's DDR at 0xc0000000. See §7.78.
    "imx8mp_evk_a53": {
        "platform": "//build/platforms:arm64",
        "qemu": "qemu-system-aarch64",
        "qemu_args": ["-machine", "imx8mp-evk", "-m", "3G"] + _SEMIHOSTING,
        "exit": "semihosting",
        "console_serial": 3,
    },
    # And MPS2+ with AN521, its first Cortex-M33 in Secure state, the second held waiting.
    "mps2_an521_cpu0": {
        "platform": "//build/platforms:cortex_m33",
        "qemu": "qemu-system-arm",
        "qemu_args": ["-machine", "mps2-an521"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    # MAX78000, a Cortex-M4F with 3 bits of priority, on its 60 MHz ISO, which QEMU's is fixed at.
    "max78000fthr": {
        "platform": "//build/platforms:cortex_m4f",
        "qemu": "qemu-system-arm",
        # The chip's ROM starts what's in flash, with VTOR there; QEMU has no ROM, and its VTOR starts at 0, where
        # nothing is, so it's given flash's address, which is what the ROM leaves it at.
        "qemu_args": ["-machine", "max78000fthr", "-global", "armv7m.init-nsvtor=0x10000000"] + _SEMIHOSTING,
        "exit": "semihosting",
    },
    # BCM2711, four Cortex-A72s of which one runs, with its mini UART, QEMU's second serial port, as the console.
    "rpi_4b": {
        "platform": "//build/platforms:arm64",
        "qemu": "qemu-system-aarch64",
        "qemu_args": ["-machine", "raspi4b"] + _SEMIHOSTING,
        "exit": "semihosting",
        "console_serial": 1,
    },
}
QEMU_REAL_BOARDS = sorted(_QEMU_REAL_BOARDS.keys())

BOARDS.update(_ARM32_M_BOARDS)
BOARDS.update(_ARM32_AR_BOARDS)
BOARDS.update(_ARM64_BOARDS)
BOARDS.update(_RISCV_BOARDS)
BOARDS.update(_SMP_BOARDS)
BOARDS.update(_NEW_ARCH_BOARDS)
BOARDS.update(_TRUSTZONE_NS_BOARDS)
BOARDS.update(_RENODE_BOARDS)
BOARDS.update(_QEMU_REAL_BOARDS)

# Other boards that can really reset themselves, as tests of that need. mps3-an536 can't, and
# nothing answers on zcu102 or Versal with no firmware.
# Renode's Cortex-M boards, for what's of the M profile and its NVIC, and those with more than a few KiB of RAM.
RENODE_ARM32_M_BOARDS = [b for b in RENODE_BOARDS if "cortex_m" in BOARDS[b]["platform"]]
RENODE_BOARDS_WITH_RAM = [b for b in RENODE_BOARDS if b not in SMALL_RAM_BOARDS]

# Boards with 8 KiB of RAM, which is less than most of a port's tests take even at SMALL_RAM's sizes: their own
# threads' stacks alone are more. They run what fits, which names them as TINY_RAM_BOARDS: see §7.62.
TINY_RAM_BOARDS = ["stm32vl_disco"]

# Every real board, on Renode or on QEMU, but those with 8 KiB, for what a port's tests are on each: and the same of
# the M profile, and with more than a few KiB of RAM.
REAL_BOARDS = sorted([b for b in RENODE_BOARDS + QEMU_REAL_BOARDS if b not in TINY_RAM_BOARDS])
REAL_ARM32_M_BOARDS = [b for b in REAL_BOARDS if "cortex_m" in BOARDS[b]["platform"]]
REAL_BOARDS_WITH_RAM = [b for b in REAL_BOARDS if b not in SMALL_RAM_BOARDS]

RESET_PORT_BOARDS = [b for b in PORT_BOARDS if b not in ["qemu_cortex_r52", "qemu_leon3", "qemu_riscv32_xip", "qemu_versal", "qemu_xtensa", "qemu_zcu102"]]

# Runs as a host process, with virtual time.
SIM_BOARD = "native_sim"

BOARDS[SIM_BOARD] = {
    "platform": "@platforms//host",
    "exit": "process",
}

ALL_BOARDS = ALL_QEMU_BOARDS + [SIM_BOARD]

# RISC-V with the kernel in supervisor mode, and so page tables. The others are in machine mode, with PMP.
RISCV_S_BOARDS = ["qemu_riscv32_sv32", "qemu_riscv64_opensbi", "qemu_riscv64_sv39", "qemu_riscv64_sv48"]

# With the hypervisor extension, which the kernel has guests by: see §7.48 of the design.
HYP_BOARDS = ["qemu_riscv64_hyp"]

# RISC-V with a PLIC, one hart to the kernel, and RISCV_NESTED_INTERRUPTS to ask for: see §7.63.
RISCV_NESTED_BOARDS = ["qemu_riscv32", "qemu_riscv64"] + sorted([b for b in _RISCV_BOARDS.keys() if b != "qemu_riscv64_aia"]) + ["hifive1_revb"]
# Those of QEMU's `virt`, with the Goldfish RTC as a PLIC source that software can raise.
RISCV_VIRT_NESTED_BOARDS = [b for b in RISCV_NESTED_BOARDS if b not in ["qemu_riscv32_xip", "qemu_sifive_u", "hifive1_revb"]]

# Those with a GIC, v1, v2 or v3, and NESTED_INTERRUPTS to ask for: not AArch64 with FP, whose handlers
# have nowhere to keep FP registers. See §7.63.
GIC_NESTED_BOARDS = ["qemu_arm64"] + [
    b
    for b in sorted(_ARM64_BOARDS.keys()) + sorted(_ARM32_AR_BOARDS.keys())
    if b not in ["qemu_arm64_fp", "qemu_raspi3b"]
]

# Boards whose MMU keeps even the kernel's code and data apart.
MMU_BOARDS = (
    ["qemu_arm64", "qemu_x86_64"] +
    [b for b in _ARM32_AR_BOARDS if "cortex_a" in b] +
    sorted(_ARM64_BOARDS.keys()) +
    RISCV_S_BOARDS +
    IA32_PAGING_BOARDS +
    XTENSA_MMU_BOARDS
)

_SD_ARGS = ["-device", "sdhci-pci", "-device", "sd-card,drive=disk0", "-drive", "if=none,id=disk0,format=raw,file={file}"]
_PFLASH_ARGS = ["-drive", "if=pflash,unit=1,format=raw,file={file}"]

_NVME_ARGS = [
    "-device",
    "nvme,serial=hermes-nvme,id=nvme0,addr=4",
    "-device",
    "nvme-ns,drive=disk0,bus=nvme0,nsid=1",
    "-drive",
    "if=none,id=disk0,format=raw,file={file}",
    # Two null namespaces after the disk's own: one of 512-byte blocks that reads as zeros, and one of 4096.
    "-drive",
    "if=none,id=nvme2,driver=null-co,size=32M,read-zeroes=on",
    "-device",
    "nvme-ns,drive=nvme2,bus=nvme0,nsid=2",
    "-drive",
    "if=none,id=nvme3,driver=null-co,size=16M,read-zeroes=on",
    "-device",
    "nvme-ns,drive=nvme3,bus=nvme0,nsid=3,logical_block_size=4096,physical_block_size=4096",
]

# QEMU's MMIO transport is the legacy interface unless told otherwise, and only modern is handled.
VIRTIO_MMIO_ARGS = ["-global", "virtio-mmio.force-legacy=false"]
_VIRTIO_DRIVE = ["-drive", "if=none,id=disk0,format=raw,file={file}"]
_VIRTIO_BLK_MMIO = VIRTIO_MMIO_ARGS + ["-device", "virtio-blk-device,drive=disk0"] + _VIRTIO_DRIVE
_VIRTIO_BLK_PCI = ["-device", "virtio-blk-pci,drive=disk0"] + _VIRTIO_DRIVE
_VIRTIO_MMIO_BOARDS = ["qemu_arm64", "qemu_riscv32", "qemu_riscv64", "qemu_riscv32_sv32", "qemu_riscv64_aia", "qemu_riscv64_sv39"]

# How each board attaches each kind of storage to QEMU, for tests with a `disk`. Boards left out
# have nothing to attach it to. There's no eMMC here: QEMU only offers it built into a few machines'
# SoCs, and refuses `-device emmc`, so eMMC is only tested against the model in kcore.
DISK_ARGS = {
    "sd": {b: _SD_ARGS for b in ["qemu_arm64", "qemu_riscv32", "qemu_riscv64", "qemu_x86_64"]},
    "pflash": {b: _PFLASH_ARGS for b in ["qemu_arm64", "qemu_riscv32", "qemu_riscv64"]},
    # What's natural for the board: q35 has no MMIO transport.
    "virtio": dict({b: _VIRTIO_BLK_MMIO for b in _VIRTIO_MMIO_BOARDS}, qemu_x86_64 = _VIRTIO_BLK_PCI),
    "virtio_pci": {b: _VIRTIO_BLK_PCI for b in _VIRTIO_MMIO_BOARDS + ["qemu_x86_64"]},
    # A USB stick, on an xHCI controller the test's own arguments add first, with `id=xhci`.
    "usb": {b: ["-device", "usb-storage,bus=xhci.0,drive=disk0"] + _VIRTIO_DRIVE for b in ["qemu_arm64", "qemu_riscv64", "qemu_x86_64"]},
    # The same behind port 2 of a hub the test's arguments put on root port 1.
    "usb_hub": {b: ["-device", "usb-storage,bus=xhci.0,port=1.2,drive=disk0"] + _VIRTIO_DRIVE for b in ["qemu_arm64", "qemu_riscv64", "qemu_x86_64"]},
    # QEMU's NVMe controller at slot 4, the disk its namespace 1. Its INTA is the line the devicetree says on
    # both virts, and on q35 it's MSI-X, whose slot is anyone's.
    "nvme": {b: _NVME_ARGS for b in ["qemu_arm64", "qemu_riscv64", "qemu_x86_64"]},
    # A disk on port 0 of q35's own AHCI controller, a null one that reads as zeros on port 1, and an empty
    # CD-ROM drive on port 2.
    "ahci": {"qemu_x86_64": [
        "-device",
        "ide-hd,drive=disk0,bus=ide.0,serial=hermes-sata,model=HERMES-DISK",
        "-drive",
        "if=none,id=disk0,format=raw,file={file}",
        "-drive",
        "if=none,id=ahci1,driver=null-co,size=16M,read-zeroes=on",
        "-device",
        "ide-hd,drive=ahci1,bus=ide.1",
        "-device",
        "ide-cd,bus=ide.2",
    ]},
    # An SD card in SPI mode, behind sifive_u's QSPI2, which takes the machine's own SD drive.
    "sd_spi": {b: ["-drive", "if=sd,format=raw,file={file}"] for b in ["qemu_sifive_u", "hifive_unleashed_u54", "hifive_unleashed_e51"]},
    # The Raspberry Pi 4's SD slot, which raspi4b has on its SDHCI until GPIO 48 to 53 move it to the SDHost.
    "sdhost": {b: ["-drive", "if=sd,format=raw,file={file}"] for b in ["rpi_4b", "rpi_zero_2w"]},
    # A file on the host in QEMU's directory, opened by semihosting, which riscv64's virt has only if asked.
    "semihost": dict(
        {b: [] for b in ["qemu_arm64", "qemu_cortex_a9", "mps2_an385", "qemu_cortex_r52", "qemu_sifive_u"]},
        qemu_riscv64 = ["-semihosting-config", "enable=on,target=native"],
    ),
    # The first SD slot of Xilinx's SoCs, on their own SDHCI.
    "xlnx_sd": {b: ["-drive", "if=sd,index=0,format=raw,file={file}"] for b in ["qemu_versal", "qemu_zcu102"]},
    "virtio_read_only": {
        "qemu_riscv64": VIRTIO_MMIO_ARGS + ["-device", "virtio-blk-device,drive=disk0", "-drive", "if=none,id=disk0,format=raw,readonly=on,file={file}"],
        "qemu_x86_64": ["-device", "virtio-blk-pci,drive=disk0", "-drive", "if=none,id=disk0,format=raw,readonly=on,file={file}"],
    },
}

# QEMU insists a flash image is exactly the size of the machine's flash bank.
PFLASH_SIZE = {"qemu_arm64": "64M", "qemu_riscv32": "32M", "qemu_riscv64": "32M"}

# Every board there is, once each, as samples run on them all unless they need what a board lacks.
EVERY_BOARD = sorted([b for b in BOARDS.keys() if b not in TRUSTZONE_NS_BOARDS + RENODE_BOARDS + QEMU_REAL_BOARDS])
# Of those, the ones that load modules, which run in user mode. Not with SMP, as Kconfig has it.
EVERY_BOARD_WITH_MODULES = sorted(ALL_BOARDS + PORT_BOARDS_WITH_MODULES)
