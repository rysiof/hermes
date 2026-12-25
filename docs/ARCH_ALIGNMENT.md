# Architecture Kconfig and features, aligned with Zephyr

Measured against Zephyr mainline `d1d74eba22d` (2026-10-26), `arch/Kconfig` and `arch/<arch>/**/Kconfig*`. The
rules of `docs/ZEPHYR_PORT.md` hold here too: a symbol must change what gets built, Zephyr's name is used where
the meaning is the same, and each feature is *runs*, *model* or *absent*.

## How Zephyr does it

- `arch/Kconfig` declares the arch symbols, `ARM`, `ARM64`, `RISCV`, `X86`, `XTENSA`, `MIPS`, `SPARC` and
  `ARCH_POSIX`. They are hidden bools, selected by a SoC, and each selects `ARCH_IS_SET`. `X86_64` is an option
  of `X86`, in `arch/x86/Kconfig`, not an arch of its own.
- Each arch has its own `arch/<arch>/Kconfig`, all of them parsed, each in a `menu "<X> Options"` with
  `depends on <ARCH>`. That is also how an arch sets its own defaults for a generic symbol: by declaring the
  symbol again inside its menu, with a `default`. The per-arch files are loaded before the generic ones, so
  that their defaults come first. `arch/arm` is split further: `core/`, `cortex_m/` (with `tz/`), `cortex_a_r/`,
  `mpu/` and `mmu/`. `arch/x86` has `Kconfig.ia32` and `Kconfig.intel64` under `if !X86_64` and `if X86_64`.
- Two layers. Hidden capability symbols, `ARCH_HAS_*`, `ARCH_SUPPORTS_*` and `CPU_HAS_*`, are selected by
  the arch, the core or the memory-protection hardware: `ARCH_HAS_USERSPACE` comes from `ARM_MPU`, `ARM_MMU`,
  `RISCV_PMP`, `X86_MMU` or `XTENSA_MMU`, never from a list of arches. The generic options then `depends on`
  the capability: `USERSPACE` on `ARCH_HAS_USERSPACE`, `HW_STACK_PROTECTION` on `ARCH_HAS_STACK_PROTECTION`,
  `DEMAND_PAGING` on `ARCH_HAS_DEMAND_PAGING`, `DEBUG_COREDUMP` on `ARCH_SUPPORTS_COREDUMP`, `FPU` on
  `CPU_HAS_FPU`, `MPU` on `CPU_HAS_MPU`, `MMU` on `CPU_HAS_MMU`, `DCACHE` on `CPU_HAS_DCACHE`, `GDBSTUB` on
  `ARCH_HAS_GDBSTUB`, `SEMIHOST` on `ARCH_HAS_SEMIHOST`.

## What Hermes had

One `arch/Kconfig` of 392 lines, with a `choice` of `ARCH_RISCV`, `ARCH_ARM32`, `ARCH_ARM64`, `ARCH_X86_64`,
`ARCH_X86`, `ARCH_MIPS`, `ARCH_SPARC`, `ARCH_XTENSA` and `ARCH_SIM`, set by each board's defconfig. No
capability layer: what an arch can do was decided by

- lists of arches in the options themselves: `SMP`'s `depends on (ARCH_ARM64 && INTC_GICV3 &&
  !ARM64_HARD_FLOAT) || (ARCH_RISCV && !RISCV_S_MODE) || ...`, `ARCH_SUPPORTS_COREDUMP`'s `default y if`
  arches, `CPU_HAS_DCACHE`'s list of cores;
- a choice of memory protection in `drivers/Kconfig`, `MEMPROT_PMP`, `MEMPROT_ARMV7M_MPU` and seven more,
  each from the devicetree, which `USERSPACE` and `MM` listed one by one, and `NO_MEMPROT` set by hand;
- the Rust target, read as `target_abi` or `target_feature`, with nothing in Kconfig to agree with it. `FPU`
  was read by no code at all, and `qemu_cortex_a15f`, whose target uses the FP registers, didn't set it.
  `RISCV_64BIT` wasn't set on three of the five RV64 boards.

## Phase 1: the structure

| | Zephyr | Hermes now |
|---|---|---|
| Arch symbols | `ARM`, `ARM64`, `RISCV`, `X86` + `X86_64`, `XTENSA`, `MIPS`, `SPARC`, `ARCH_POSIX`; `ARCH_IS_SET`; `ARCH` string | the same. A QEMU board has no SoC in Hermes, so its defconfig sets the arch, which is why they have prompts; a SoC selects it, as in Zephyr. `tools/kconfig` refuses a configuration without exactly one |
| Per-arch files | `arch/<arch>/Kconfig`, each a `menu` that `depends on` its arch, loaded before the generic options | `arch/{arm32,arm64,riscv,x86,xtensa,mips,sparc,sim}/Kconfig`, the same way. `arch/arm32/` splits as Zephyr's `arch/arm` does: `Kconfig.cortex_m`, `Kconfig.cortex_a_r`, `Kconfig.mpu`, `Kconfig.mmu`, `tz/Kconfig`. `arch/x86/Kconfig` has `X86_64`, as Zephyr's does, for both the `x86` and `x86_64` crates |
| Cores | `CPU_CORTEX_M0`…, selecting `CPU_CORTEX_M`, `ARMV6_M_ARMV8_M_BASELINE`, `ARMV7_M_ARMV8_M_MAINLINE`, `ARMV8_M_MAINLINE`, `ARMV8_1_M_MAINLINE`; `CPU_AARCH32_CORTEX_A`, `CPU_AARCH32_CORTEX_R` | the same names, selected by the core a board sets |
| Memory protection | `CPU_HAS_MPU`/`CPU_HAS_MMU`; `ARM_MPU`, `ARM_AARCH32_MMU`, `ARM_MMU` (arm64), `RISCV_PMP`, `X86_MMU`; `MPU`, `MMU`, `SRAM_REGION_PERMISSIONS` | the same, each from the devicetree's `hermes,memprot` as before. Zephyr had no RISC-V MMU when this was measured, so `RISCV_MMU` (Sv32/Sv39) was Hermes's; it has had one of the same name since `0a305d74cff` (2026-11-26), Sv39 and Sv48. What that has and Hermes's lacks is *absent*, planned for §7.107: user mode in a build with SMP, `RISCV_MMU_STACK_GUARD`, and ASIDs (`RISCV_MMU_ASID_BITS`). `ARCH_POSIX_MEMPROT`, the simulator's model, is Hermes's. `NO_MEMPROT` goes: it's `!SRAM_REGION_PERMISSIONS` |
| Capabilities | `ARCH_HAS_USERSPACE`, `ARCH_HAS_STACK_PROTECTION`, `ARCH_HAS_DEMAND_PAGING`, `ARCH_SUPPORTS_COREDUMP`, `CPU_HAS_FPU`, `CPU_HAS_DCACHE`/`ICACHE`, `64BIT` | the same, selected by the arch, core or hardware that has them. SMP has no capability in Zephyr (it `depends on USE_SWITCH`, which has no meaning here), so Hermes keeps its own, `ARCH_SUPPORTS_SMP` |
| Options on them | `USERSPACE`, `HW_STACK_PROTECTION`, `DEMAND_PAGING`, `DEBUG_COREDUMP`, `FPU`, `MM`, `SMP` | `depends on` the capability, as Zephyr's. `HW_STACK_PROTECTION` is new, and now what turns PSPLIM on |
| FP and the target | `FPU` | must agree with the Rust target: each port checks it at compile time, so a board can't say one thing and build another. `ARM64_HARD_FLOAT` becomes `FPU` on arm64. So does `RISCV_ISA_RV64I`, Zephyr's name for what was `RISCV_64BIT`, against the target's pointer width |
| Other renames | | `RISCV_RV32E` is `RISCV_ISA_RV32E`, `RISCV_BOOT_HART` is `RV_BOOT_HART`, `RISCV_ZICBOM` is `RISCV_ISA_EXT_ZICBOM` (Zephyr has none, so the name follows its pattern), `ARCH_SIM` is `ARCH_POSIX` |

Checked by resolving all 49 boards' configurations before and after, with the old names mapped to the new: the
only differences are the three fixes above (`FPU` on `qemu_x86`, `qemu_x86_lakemont` and `qemu_cortex_a15f`,
`RISCV_ISA_RV64I` on `qemu_riscv64`, `qemu_riscv64_smp` and `qemu_sifive_u`) and `ARMV7_M_ARMV8_M_MAINLINE` now
being set on Armv8-M too, which is what Zephyr's name means. The compile-time checks are tested by every board
building; `ci/mutation_test.py` has `arch: HW_STACK_PROTECTION, and still no PSPLIM`.

## The features, per arch

*Y* runs, *–* not provided. Zephyr's column is what its arch Kconfig offers; Hermes's what runs before this work.

| Feature | Zephyr | Hermes before | Plan |
|---|---|---|---|
| User mode | Cortex-M, Cortex-R, arm64, RISC-V (PMP), x86 32 and 64, Xtensa (MMU/MPU) | Cortex-M (not v6-M), Cortex-A, Cortex-R52, arm64, RISC-V (PMP, Sv32/39), x86_64, sim | **2a**, done, *runs*: 32-bit x86 by PAE paging, ring 3 and `int 0x80`, on `qemu_x86` and `qemu_x86_lakemont` (§7.52 of the design). **2b**, done, *runs*: Xtensa's dc233c on `qemu_xtensa`, by `XTENSA_MMU`: Zephyr's two levels, refilled into the TLB by the hardware through PTEVADDR, ring 3 and `syscall` (§7.59). Its loadable modules are *absent* |
| Demand paging | arm64, x86 32 (its RISC-V MMU, since November 2026, hasn't it) | Cortex-A, arm64, RISC-V Sv, x86_64 | **2a**, done, *runs*: 32-bit x86, on both boards (§7.52). With 2b, Xtensa too, accessed and dirty by faults (§7.59) |
| HW stack protection | Cortex-M (PSPLIM or MPU guard), arm64-R, RISC-V (PMP guard), x86 (guard pages) | v8-M PSPLIM; guard pages for mapped stacks | **2c, done** (§7.53): `MPU_STACK_GUARD` *runs* on `mps2_an385`, `m4`, `m4f` and `m7`, `PMP_STACK_GUARD` on `qemu_riscv32`, `riscv64`, `riscv64_smp` and `sifive_u`, in machine mode; PSPLIM is now `BUILTIN_STACK_GUARD`, chosen by `ARM_STACK_PROTECTION` as in Zephyr. Cortex-R52's PMSAv8-R guard and the guard on user threads' kernel stacks are *absent* |
| Core dumps | Cortex-M, arm64, RISC-V, x86 32 and 64, Xtensa | Cortex-M (not v6-M), arm64, RISC-V (not RV32E), x86_64 | **2d**, done: v6-M, RV32E, 32-bit x86 (and Lakemont) and Xtensa run, in Zephyr's block for each, on all 13 boards of `tests/coredump`; GDB doesn't read Xtensa's, for want of a dc233c GDB on the host. `DESIGN.md` §7.54 |
| FPU sharing | Cortex-M4F/M7/M33/M55, A/R, arm64, RISC-V F/D, x86, Xtensa, SPARC (by SoC) | M4F, A15F, arm64 FP, x86 x87 | **2e**, done: RISC-V F/D runs on `qemu_riscv64_fp` (`riscv64gc`), lazy by `mstatus.FS`; the M33 and M55 with FP run as `qemu_cortex_m33f` and `qemu_cortex_m55f` (`thumbv8m.main-none-eabihf`), lazily stacked as the M4F. `DESIGN.md` §7.55 |
| Semihosting API | Arm, arm64, RISC-V, Xtensa | used only to exit | **2f, done** (§7.56): `SEMIHOST` on `ARCH_HAS_SEMIHOST`, selected by `ARM`, `ARM64`, `RISCV` and `XTENSA`; `hermes::semihost`'s `exec`, `open`, `close`, `read`, `write`, `seek`, `flen`, `poll_in` and `poll_out` *run* on `qemu_cortex_m0`, `m3`, `a9`, `a15`, `r52`, `arm64`, `riscv32`, `riscv64` and `xtensa`, against files the test's runner puts and checks on the host. `SEMIHOST_CONSOLE` *runs* on `mps2_an385`, `r52` and `arm64`. Xtensa's trap is `simcall`, not `break 1, 14`, which QEMU doesn't answer |
| Zero-latency and direct interrupts | Cortex-M (`ZERO_LATENCY_IRQS`), direct on Arm, RISC-V, x86 32, posix | none: Cortex-M masks by PRIMASK | **2g**, done: irq_lock is BASEPRI on every M core but v6-M; `ZERO_LATENCY_IRQS` and `ZERO_LATENCY_LEVELS` *run*, and `irq::connect_direct` into a vector table in RAM (`SRAM_VECTOR_TABLE`) *runs*, on `mps2_an385`, `m4`, `m4f`, `m7`, `m33`, `m33f`, `m55`, `m55f` and `m33_ns` (`tests/irq`). Direct interrupts on RISC-V are *absent*: one `mtvec` and one external interrupt for every PLIC line, and no CLIC on QEMU. `DESIGN.md` §7.57 |
| GDB stub | x86 32, Cortex-A (AArch32), Xtensa SoCs | none | **2h**, done, *runs*: 32-bit x86 (and Lakemont) and Cortex-A (A9, A15, A15 with FP), over a second UART, against the host's GDB, in `tests/gdbstub`. Xtensa's is *absent*, as no GDB here knows the dc233c's registers (as for 2d). `DESIGN.md` §7.58 |
| User mode with SMP | arm64, x86_64, RISC-V | not allowed together | **2i**, done, *runs*: `USERSPACE` no longer `depends on !SMP`. Each CPU has its own domain in force, and a domain changed while another CPU is in it is put in force there by an IPI that's waited for, which is the TLB shootdown, before its old tables go. On `qemu_arm64_smp` (MMU), `qemu_x86_64_smp` (paging) and `qemu_riscv64_smp` (each hart's PMP), and `qemu_cortex_a15_smp` too, in `tests/user`, `tests/user_smp` and `tests/loader`, and `tests/user_sync` on one of the CPUs, as its cases go by priority order; `tests/memprot` on the three with an MMU. `MM` and `DEMAND_PAGING` with `SMP` came later, §7.80, on four boards. `DESIGN.md` §7.60 |
| Thread-local storage | an arch register, by the compiler | every arch, by a lookup | nothing: `#[thread_local]` is nightly-only, and the lookup works everywhere |
| Stack canaries | x86, RISC-V (TLS canaries), any by the compiler | none | absent: `-Zstack-protector` is nightly-only |
| SMP on Xtensa | by SoC (ESP32, ADSP) | none | absent, could run: every Xtensa machine of QEMU's takes `-smp 4`, on each core tried (`dc233c`, `sample_controller`, `test_mmuhifi_c3`). Not written |
| User mode on MIPS, SPARC, v6-M | none | none | nothing to align |

Each item of Phase 2 is done as the earlier sections of `docs/DESIGN.md` were: the port's code, its Kconfig in
the arch's own file with Zephyr's names, a test that runs it on the QEMU board, a mutation in
`ci/mutation_test.py` for each protection, and its row here and in `docs/ZEPHYR_PORT.md` set to what runs.
