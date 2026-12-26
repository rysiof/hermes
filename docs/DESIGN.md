# Hermes RTOS: Design

Status: implemented through Phase 6 of §12, plus shared interrupts, dynamic memory, memory
protection, user mode, loadable modules, storage, synchronization, devices and power, logging,
device classes and services (§7.6 to §7.18), on QEMU and the simulator. §16
records what's built, where the code differs from this document, and what's left. Upstream facts marked
*(verified)* were checked against upstream sources on 2026-10-30.

## 1. Summary

Hermes is a statically configured RTOS written in stable Rust. Its model comes from Zephyr:
Kconfig selects features, a devicetree describes hardware at compile time, and one
application links with one kernel into one image. Bazel is the only build system.

Five decisions shape everything else:

1. **Configuration runs as Bazel actions.** A Starlark transition selects the board and app
   config. Kconfig and DTS generators then run as ordinary actions and feed every crate
   through a generated rustc argfile. One `bazel test //...` can therefore build every board
   and config in the same invocation (§5).
2. **Kernel logic is safe code with no hardware dependency.** Schedulers, wait lists, timeout
   queues and the work-item state machine live in `kcore`, which is `#![forbid(unsafe_code)]`,
   has no dependencies and refers to threads by integer ID. `unsafe` is confined to a thin
   kernel shell and the arch crates (§4).
3. **The kernel core is static and monomorphized.** Kernel paths use no heap and no `dyn`, so
   they can't run out of memory at run time. The scheduler is a type alias chosen by Kconfig
   (§7.3). A heap exists for what truly is dynamic: applications and loaded modules (§7.7).
4. **One `Arch` trait and one conformance suite define a port.** A new architecture is done
   when the shared suite passes on it, with no per-arch test logic (§6, §10.5).
5. **Tests come in four levels with different speed and fidelity:** pure logic, a
   deterministic simulator, QEMU, then hardware. Most kernel bugs should be caught in the
   first two (§10).

### Interpretation of the brief

| Brief says | Hermes v1 does | Why |
|---|---|---|
| arm32 | Armv7-M (Cortex-M3) | Primary 32-bit Arm RTOS target. Cortex-A/R is a separate later port because its exception and banked-register model shares almost nothing with M. |
| riscv | Both RV64 and RV32, machine mode | The two differ mainly in register width, so RV32 is cheap to add. |
| single/multithreading | `CONFIG_MULTITHREADING=y/n` | With `n`, the image has no threads, scheduler or context-switch code (§7.5). |
| "somewhat similar to Zephyr" | Same concepts and config UX, and Zephyr's DTS binding format | Not source compatible. The API is idiomatic Rust. |

### Non-goals for v1

SMP, FPU context, separate address spaces, and networking. The design left
room for SMP and FPU (§14), and v1 paid no cost for them. All have been added since, each with what it costs when it's off.

## 2. Requirements mapped to design

| Requirement | Mechanism | Section |
|---|---|---|
| Rust | Stable toolchain only, edition 2024, `no_std`, no `build-std` | §3 |
| Kconfig | kconfiglib action generating cfg flags and a typed const crate | §5.3 |
| Bazel | bzlmod, rules_rust, per-image config transitions | §5 |
| Compile-time DTS | dtlib/edtlib front end generating a Rust crate; no DTB in the image | §5.2 |
| x86_64, arm32, arm64, riscv | Five boards behind one `Arch` trait | §6 |
| More architectures later | Port checklist; CI matrix derived from the board registry | §6.5 |
| Single/multithreading, context switch | Kconfig switch; arch-level `switch` contract | §6.2, §7.5 |
| Interrupts | Static table from `irq_connect!`, controller trait, common exit path | §7.1 |
| Multiple schedulers | `Scheduler` trait with three implementations and a shared conformance suite | §7.3 |
| Work queues | System and user queues, delayable work, ISR-safe submit | §7.4 |
| CI | Bazel as the only entry point; tiered pipeline; meta-tests of the harness | §10, §11 |

## 3. Repository layout

```
MODULE.bazel  MODULE.bazel.lock  .bazelversion  .bazelrc
Kconfig                     # root; sources arch/, kernel/, drivers/, lib/
arch/
  api/                      # `Arch` trait and shared types
  riscv/  arm64/  arm32/  x86_64/  sim/
kernel/
  kcore/                    # forbid(unsafe): schedulers, lists, timeouts, work FSM
  src/                      # threads, IRQ core, sync, workq, boot; owns all kernel state
  macros/                   # proc macros: #[ktest], thread!, irq_connect!
drivers/
  serial/  timer/  intc/    # one crate per class; compiled out via #![cfg]
dts/
  bindings/                 # YAML, Zephyr binding format
  include/dt-bindings/
  common/                   # per-SoC .dtsi
boards/
  registry.bzl              # single source of truth for board facts
  qemu_riscv64/  qemu_riscv32/  qemu_arm64/  qemu_cortex_m3/  qemu_x86_64/  native_sim/
    BUILD.bazel  board.dts  defconfig
build/                      # Starlark: transitions, hermes_image, hermes_test, flags
tools/
  kconfig/  dts/  linker/  qemu_runner/  hermes_cli/      # Python, each with py_tests
samples/  tests/
third_party/
  python/devicetree/        # vendored from Zephyr at a pinned commit (§5.2)
ci/                         # Containerfile, thin workflow files, size budgets
docs/
```

Bazel's module graph is authoritative. The one `Cargo.toml` in the tree is
`third_party/rust`'s, which cargo only resolves, for `generate.py` to make Bazel targets of the
crates it names (§7.37). Nothing is built by cargo.

Pins at bootstrap *(verified current)*: Bazel 9.3.1, rules_rust 0.75.0, rules_python 2.4.6,
Rust 1.99.1. Bazel downloads its own Rust toolchain, so the toolchain on a developer's
`PATH` is irrelevant.

## 4. Architecture

```
 application crate(s)                         samples/, tests/
 ───────────────────────────────────────────────────────────
 hermes (public API facade)
 ───────────────────────────────────────────────────────────
 kernel                       drivers/*        hermes_config (generated)
   threads, irq core, sync,   serial,timer,    hermes_dt     (generated)
   workq, boot, KernelLock    intc
      │                          │
      ├── kcore (safe, pure, host-testable)
      │     Scheduler + impls, IdList, TimeoutQueue, WorkState
      └── arch/<x> : impl Arch  (asm, vectors, MMU tables, exit)
```

Dependencies point downward only. `kcore` knows nothing about the arch, Kconfig or DTS, so
capacities reach it as const generics. It therefore compiles exactly once, and its host tests
stay cached across every board and config.

### Memory safety strategy

- **Threads are IDs.** `ThreadId(u16)` indexes a static table sized by `CONFIG_MAX_THREADS`.
  List links are arrays indexed by ID, so schedulers and wait lists need no pointers and no
  `unsafe`. Every thread is on at most one list at a time, which bounds the storage. The price
  is a compile-time thread limit, which an RTOS wants anyway.
- **Kernel state has one owner.** All of it lives in one `KernelState`, reachable only through
  `KernelLock`, which masks IRQs (and will also take a spinlock under SMP). State embedded in
  user-declared objects uses `KCell<T>`, which can only be opened with a `&mut KernelGuard`
  token. Holding the lock is therefore checked by the compiler.
- **Kernel objects are `'static`.** Threads, stacks, work items and semaphores are declared as
  statics. This avoids the `Pin`/`mem::forget` soundness traps of scoped kernel objects. Scoped
  APIs can come later as an addition.
- **Rules are lint-enforced.** `deny(unsafe_op_in_unsafe_fn)` and
  `clippy::undocumented_unsafe_blocks` apply to all kernel crates. A CI check reports `unsafe`
  counts per crate so growth is visible in review.
- **Panic is `abort`.** The panic handler prints through the early console, then halts, or
  calls `Arch::exit(FAIL)` in test builds.

## 5. Build and configuration

### 5.1 The central constraint

Bazel's analysis phase cannot read action outputs, so `select()` cannot depend on a generated
`.config`. Running Kconfig in a repository rule or module extension avoids that, but it allows
only a fixed set of configs, runs outside the sandbox and makes per-app config awkward.

Hermes takes a different route:

- **What depends on the board** (target triple, arch crate, linker template) is known at
  analysis time from `boards/registry.bzl` and is selected through platform constraints.
- **What depends on Kconfig** is resolved at compile time. Every optional crate stays in
  `deps` unconditionally and begins with `#![cfg(CONFIG_X)]`, so when disabled it compiles to
  an empty rlib and contributes nothing to the link.
- **Consequence:** Kconfig cannot choose the toolchain or target triple. FPU use, for example,
  is a board variant rather than a Kconfig symbol.

### 5.2 Pipeline

For each image, one Starlark transition sets `--platforms`, `//build:board`, `//build:app_conf`
and `//build:app_overlay`. Everything below then runs as actions inside that configuration:

```
 board.dts + app.overlay + dts/**
      │  dts_compile  (pcpp → dtlib/edtlib → validate against bindings)
      ▼
 edt.json ──────► final.dts, Kconfig.dts, memory.ld
      │                      │
      │  dts_gen_rust        │  defconfig + prj.conf + --//build:kconfig_extra
      ▼                      ▼
 hermes_dt.rs          kconfig_gen (kconfiglib, strict mode)
                             │
                             ├── .config
                             ├── hermes_config.rs   typed consts
                             └── cfg.args           --cfg / --check-cfg
      │                      │
      ▼                      ▼
 every rust crate:  rustc_flags=["@$(execpath //build:cfg_args)"]
      │
      ▼
 linker.ld (arch template + memory.ld)  →  rust_binary (rust-lld)  →  image.elf
```

DTS runs first because Kconfig depends on it. `Kconfig.dts` holds a generated
`DT_HAS_<COMPAT>_ENABLED` symbol for each compatible with an okay node, so enabling a node
enables its driver by default, as in Zephyr.

*(verified)* rules_rust documents the `@$(location …)` argfile pattern for `rustc_flags`. Its
targets request the CC toolchain with `mandatory = False`, and its link path handles a direct
`rust-lld` linker, so `os:none` builds should not need a C compiler. Phase 0 proves both.

### 5.3 Kconfig

- **Engine:** kconfiglib 14.1.0 from PyPI, pinned through rules_python. *(verified: last
  released in 2020.)* The language it implements is stable and Zephyr has long relied on it.
  It comes with `menuconfig`.
- **Merge order:** arch defaults, board `defconfig`, app `prj.conf`, then
  `--//build:kconfig_extra`.
- **Strict mode:** an assignment that does not survive dependency resolution fails the build.
  So does setting an unknown symbol. Silent misconfiguration is the most common Kconfig defect.

Three outputs serve three uses:

```rust
// Whole items that must not exist when off: --cfg CONFIG_WORKQUEUE
#![cfg(CONFIG_SCHED_EDF)]

// Values and ordinary branches: typed, and all paths are still type-checked.
if hermes_config::TIMESLICING { /* ... */ }
const SLICE: u32 = hermes_config::TIMESLICE_MS;
```

`cfg.args` emits `--check-cfg` for **every** symbol in the Kconfig tree, enabled or not, and
the workspace sets `-D unexpected_cfgs`. A typo such as `#[cfg(CONFIG_SCHED_EFD)]` is then a
compile error rather than silently dead code. Code should use `hermes_config` consts by default
and `cfg` only where an item must truly be absent.

### 5.4 Devicetree

**Front end.** Zephyr's `dtlib`/`edtlib`, vendored from Zephyr's in-tree python-devicetree at
a pinned commit. *(verified: the PyPI `devicetree` package is stuck at 0.0.2 from 2022, so it
is not used.)* `dtlib` does not implement `#include` or `#define`, so `pcpp`, a pure-Python
preprocessor, runs first. This keeps a C compiler out of the build. Reusing the format means
Zephyr's `.dtsi` files and YAML bindings can be imported directly.

**Why not a Rust front end?** Writing a DTS parser would be new work with no user-visible
benefit. `edt.json` is the only interface to later stages, so the front end can be replaced
without touching anything downstream.

**Generated crate.** Nothing is parsed at runtime and no DTB is linked:

```rust
// hermes_dt.rs (generated)
pub mod nodes {
    pub mod soc_uart_9000000 {
        pub const REG_ADDR: usize = 0x0900_0000;
        pub const REG_SIZE: usize = 0x1000;
        pub const IRQ: u32 = 33;
        pub const IRQ_PRIORITY: u8 = 1;
        pub const CURRENT_SPEED: u32 = 115_200;   // typed from the binding
        pub const ORDINAL: u32 = 14;              // topological init order
    }
}
pub mod labels { pub use super::nodes::soc_uart_9000000 as uart0; }
pub mod chosen { pub use super::nodes::soc_uart_9000000 as console; }

#[macro_export]
macro_rules! dt_foreach_okay_arm_pl011 {
    ($m:ident) => { $m!(soc_uart_9000000); };
}
```

A driver instantiates itself once per enabled node:

```rust
#![cfg(CONFIG_UART_PL011)]

macro_rules! define_pl011 {
    ($node:ident) => {
        hermes::device_define!($node, Pl011,
            Pl011::new(hermes_dt::nodes::$node::REG_ADDR,
                       hermes_dt::nodes::$node::CURRENT_SPEED));
    };
}
hermes_dt::dt_foreach_okay_arm_pl011!(define_pl011);
```

**Validation** happens at generation time: required properties, types and enums come from the
binding, and a dangling phandle is a build error. Device init order comes from a topological
sort over phandle dependencies, and each device is registered at its `ORDINAL`.

**The memory map comes from the tree.** `chosen { hermes,sram; hermes,flash; }` generates
`memory.ld`, so the linker script has no hard-coded addresses. Arm64 and x86_64 page tables
are generated as `const` data from `memory` and `reg` nodes in the same way.

**Device access.**
- Kernel-critical devices (interrupt controller, system timer, early console) are reached with
  static dispatch through generated type aliases.
- Everything else uses class traits through `&'static dyn Uart`. A vtable is cheap here and
  keeps application code board-independent.

### 5.5 Bazel surface

```starlark
hermes_image(
    name = "blinky",
    srcs = ["src/main.rs"],
    boards = ["qemu_riscv64", "qemu_arm64"],
    conf = "prj.conf",
    overlay = "app.overlay",
)

hermes_test(
    name = "sched_preempt",
    srcs = ["src/lib.rs"],
    boards = ALL_QEMU_BOARDS + ["native_sim"],
    conf = "prj.conf",
)
```

- Each macro expands per board into `<name>_<board>`, plus a suite named `<name>`.
- The inner `rust_binary` is `manual`, and an outer rule applies the transition and forwards
  outputs. This is the usual `platform_transition_binary` pattern.
- Bare kernel crates build under a default board, so `bazel build //...` still works.
  Arch crates use `target_compatible_with` and are skipped elsewhere.

Developer commands wrap Bazel and add no build logic:

```
bazel run //tools/hermes_cli -- menuconfig --app samples/blinky --board qemu_arm64
bazel run //samples/blinky:blinky_qemu_arm64.run       # boot under QEMU
bazel test //tests/kernel/...
```

`menuconfig` writes back to the source tree through `BUILD_WORKSPACE_DIRECTORY`.

### 5.6 Known costs of this approach

- **Kernel rebuilds per configuration.** Each distinct board and config pair gets its own
  output directory, so N boards × M profiles means N×M kernel builds. Bazel will not reuse
  outputs across them even when two configs are equivalent. The kernel is small, and tests
  share a few named profiles (`tests/profiles/`) rather than one-off configs. Hash-keyed test
  configs are the fallback if this becomes a problem.
- **rust-analyzer does not see the cfgs.** *(verified: rules_rust's analyzer path parses only
  literal `--cfg` flags from `rustc_flags`, not argfiles.)* `hermes_cli ide --board X` runs
  `gen_rust_project` and then injects the cfgs from `.config`.

## 6. Architecture layer

### 6.1 Supported targets

| Board | Rust target | QEMU machine | Interrupts / timer | Console | Test exit |
|---|---|---|---|---|---|
| `qemu_riscv64` | `riscv64imac-unknown-none-elf` | `virt -bios none` | PLIC / CLINT | NS16550 | `sifive_test` |
| `qemu_riscv32` | `riscv32imac-unknown-none-elf` | `virt -bios none` | PLIC / CLINT | NS16550 | `sifive_test` |
| `qemu_arm64` | `aarch64-unknown-none-softfloat` | `virt,gic-version=3 -cpu cortex-a53` | GICv3 / generic timer | PL011 | semihosting |
| `qemu_cortex_m3` | `thumbv7m-none-eabi` | `mps2-an385` | NVIC / SysTick | CMSDK UART | semihosting |
| `qemu_x86_64` | `x86_64-unknown-none` | `q35` | LAPIC + IOAPIC / LAPIC timer | 16550 (port I/O) | `isa-debug-exit` |
| `native_sim` | host triple | none | simulated | stdout | process exit |

**Soft-float triples are deliberate.** With no FP use in the image, neither context switches
nor interrupt entry save FP registers. That eliminates a class of bug in which an ISR corrupts
FP state because the compiler used a vector register for `memcpy`, and it keeps frames small.

*(verified)* All of these targets exist in Rust's platform-support list. The rules_rust triple
table doesn't list `riscv64imac-unknown-none-elf` or `aarch64-unknown-none-softfloat`, and
using them through `extra_target_triples` fails. `repository_set` with explicit
`target_compatible_with` bypasses the table, and works with no patch.

### 6.2 The `Arch` trait

```rust
pub unsafe trait Arch {
    type IrqKey: Copy;
    type Context;                               // per-thread saved state, normally just SP

    // Interrupt masking. Nestable.
    fn irq_lock() -> Self::IrqKey;
    fn irq_unlock(key: Self::IrqKey);
    fn in_isr() -> bool;

    // Threads. Compiled only under CONFIG_MULTITHREADING.
    fn init_context(stack: &'static mut [MaybeUninit<u8>],
                    entry: ThreadEntry, arg: usize) -> Self::Context;

    /// With the IRQ lock held: save the current thread, resume `to`. Returns when
    /// `from` is next scheduled, with the IRQ state described by `key`.
    unsafe fn switch(from: *mut Self::Context, to: *const Self::Context, key: Self::IrqKey);

    // CPU services.
    fn wait_for_interrupt();
    fn cycle_count() -> u64;
    fn exit(code: ExitCode) -> !;
}
```

Controllers and timers are driver classes rather than `Arch` methods. An arch names its
controller through the generated DTS type alias, so a RISC-V SoC with a CLIC or an arm64 board
with a GICv2 only needs a new driver.

Hand-written asm uses `global_asm!`/`asm!`, or stable naked functions where they read better.
No nightly features are needed.

### 6.3 Context switching

The kernel core always makes the same call. Three pieces differ per arch:

| | Voluntary `switch` | Preemption at ISR exit | Frame location |
|---|---|---|---|
| RISC-V | Save callee-saved regs and `ra`, swap SP | Trap entry saves caller-saved regs and `mepc`; exit calls the switch path | Thread stack |
| arm64 | Save callee-saved regs and `x30`, swap SP | Same, saving `ELR_EL1`/`SPSR_EL1` | Thread stack |
| x86_64 | Save callee-saved regs and `RFLAGS`, swap SP | Same, returning through the `iretq` frame | Thread stack |
| Cortex-M | Record from/to, pend **PendSV**, unmask | Pend PendSV | Hardware-stacked + R4–R11 |

**Common ISR exit:**

```rust
fn irq_exit(guard: KernelGuard) -> Option<(FromCtx, ToCtx)> {
    // Decrement nesting. If outermost and scheduler says preempt: return the pair.
}
```

On Cortex-M, PendSV runs at the lowest exception priority, so the actual switch always occurs
after all ISRs unwind. `irq_lock` uses `BASEPRI` on Armv7-M and later, so that zero-latency
interrupts above it are never masked (§7.57); Armv6-M has only `PRIMASK`. Each CPU has a dedicated interrupt stack, using `MSP` on M and IST via TSS on x86_64.

### 6.4 Arch-specific gotchas to design for

| Arch | Issue | Handling |
|---|---|---|
| x86_64 | QEMU's Multiboot loader rejects ELF64 images | Boot through a **PVH ELF note**. Entry is in 32-bit protected mode, so the arch crate has a `.code32` trampoline that enables paging and long mode. *(verified: `pvh.bin` ships with the local QEMU.)* |
| x86_64 | Long mode requires paging | Static identity map built at compile time. |
| arm64 | With the MMU off, all memory is Device, so unaligned access faults, and Rust assumes it is legal. Exclusives also need Normal cacheable memory on real hardware. | Enable the MMU with a generated identity map in the asm reset path, **before** any Rust code runs. |
| RISC-V | No firmware | Start in M-mode with `-bios none`. No S-mode: the kernel stays in M-mode, and user mode is U-mode under PMP. |
| Cortex-M | Exceptions stack 8 words on the current stack | Stack sizing and sentinel checks account for it. |
| All | Exit codes differ per mechanism | `Arch::exit` hides them, and the runner never trusts them alone (§10.4). |

### 6.5 Adding an architecture

1. Add `arch/<x>/` implementing `Arch`, plus trap entry and a linker template.
2. Add `arch/<x>/Kconfig` and source it from the root.
3. Add the target triple to `MODULE.bazel` and a platform to `build/platforms`.
4. Add a board and DTS, plus any missing intc, timer or UART driver.
5. Add one entry in `boards/registry.bzl`, including QEMU arguments. The CI matrix and
   `ALL_QEMU_BOARDS` derive from this registry, so nothing else changes.
6. The port is complete when `//tests/arch_conformance/...` passes (§10.5).

CPUs without compare-and-swap, such as `thumbv6m`, stay in scope: all kernel state is protected
by `KernelLock`, so the kernel itself needs no CAS. Lock-free APIs must be built on a small
`hermes::atomic` wrapper rather than directly on `core::sync::atomic`.

## 7. Kernel

### 7.1 Interrupts

```rust
irq_connect!(hermes_dt::labels::uart0, uart_isr, &UART0);

fn uart_isr(dev: &'static Pl011) {
    dev.ack_rx();
    RX_WORK.submit();           // defer the rest
}
```

- **Registration.** `irq_connect!` places a record in a dedicated linker section. Boot copies
  these into a static table of `CONFIG_NUM_IRQS` entries and rejects duplicates and out-of-range
  lines. `CONFIG_DYNAMIC_IRQ` adds runtime connection. Line number and priority come from the
  devicetree node, so app code never hard-codes them.
- **Flow.** Vector → asm entry (save frame, switch to IRQ stack, nesting++) → `Controller::ack()`
  → table dispatch → `Controller::eoi()` → `irq_exit` → return or switch.
- **Controller trait:** `enable`, `disable`, `set_priority`, `ack`, `eoi`, `raise` (the last
  exists so tests can fire any line from software).
- **Nesting.** On Cortex-M always, where the NVIC preempts a handler with any more urgent exception,
  and nothing masks them while a handler runs unless it takes the kernel's lock: the timer's own
  handler holds that throughout, so it is never interrupted. On RISC-V and the GIC ports with
  `NESTED_INTERRUPTS` (`RISCV_NESTED_INTERRUPTS` on RISC-V), by the PLIC's threshold or the GIC's
  running priority: §7.63. Every other port, and those without the symbol, runs a handler with
  interrupts masked to its end. `tests/timing:nesting` and `tests/irq:nesting` hold each port to
  what this says. See §7.31.
- **ISR-context checking.** Blocking calls from an ISR take a `Timeout`. Passing anything other
  than `NoWait` from an ISR returns an error and asserts under `CONFIG_ASSERT`.

### 7.2 Threads and time

```rust
thread!(SENSOR, stack = 2048, priority = 5, sensor_main, autostart);

fn sensor_main() -> ! {
    loop {
        DATA_READY.take(Timeout::Forever).unwrap();
        hermes::time::sleep(Duration::from_millis(10));
    }
}
```

- **States:** `Ready`, `Blocked { on, timeout }`, `Suspended`, `Exited`. Transitions are in
  `kcore`, so all of them can be tested on the host.
- **Priorities:** 0 is the highest. Values below `CONFIG_NUM_COOP_PRIORITIES` are cooperative
  and are never preempted by another thread. `sched_lock()` covers short critical regions.
- **Idle thread:** lowest priority, calls `wait_for_interrupt`.
- **Time:** `Timer` driver with `now()`, `set_alarm()`, and the counter `cycles()` it counts
  from. `TimeoutQueue` is a sorted list. `CONFIG_TICKLESS_KERNEL`, on by default, programs the next
  deadline instead of a periodic tick, on every timer: §7.31.
- **Stack checking:** `CONFIG_STACK_SENTINEL` checks a canary at every switch, and
  `CONFIG_STACK_USAGE` adds a high-water mark. MPU guard regions come with MPU support.
- **Sync primitives in v1:** `Semaphore`, `Mutex` (with priority inheritance), `MsgQueue`, all
  built on one `WaitList`.

**Boot sequence.** Reset → arch early init (clear `.bss`, copy `.data`, set up stack, plus MMU
on arm64 and long mode on x86_64) → `kernel::boot()` → init levels `EARLY`, `PRE_KERNEL_1`,
`PRE_KERNEL_2` → start idle and main → `POST_KERNEL`, `APPLICATION` → `main`. Devices register
into these levels through `device_define!` and other code through `sys_init!`.

### 7.3 Schedulers

The scheduler is pure data, operating on IDs. Common parameters mean application code ports
across schedulers unchanged.

```rust
pub struct ThreadParams { pub priority: Priority, pub deadline: Option<Instant> }

pub trait Scheduler<const N: usize> {
    /// Add a runnable thread. Running threads stay in the structure.
    fn insert(&mut self, id: ThreadId, p: ThreadParams);
    fn remove(&mut self, id: ThreadId);
    /// Best runnable thread. Must be O(1) or documented otherwise.
    fn peek(&self) -> Option<ThreadId>;
    /// Move `id` behind its peers. Used by yield and time slice expiry.
    fn rotate(&mut self, id: ThreadId);
    /// Change parameters, including priority-inheritance boosts.
    fn update(&mut self, id: ThreadId, p: ThreadParams);
    /// Advance time. Returns true if `cur` should give up the CPU.
    fn on_tick(&mut self, cur: ThreadId, elapsed: Ticks) -> bool;
}
```

Constructors are inherent `const fn`s since trait `const fn` isn't stable. Selection is a type
alias, so calls monomorphize with no vtable:

```rust
#[cfg(CONFIG_SCHED_BITMAP)] pub type ActiveScheduler = kcore::sched::Bitmap<MAX_THREADS>;
#[cfg(CONFIG_SCHED_FIFO)]   pub type ActiveScheduler = kcore::sched::Fifo<MAX_THREADS>;
#[cfg(CONFIG_SCHED_EDF)]    pub type ActiveScheduler = kcore::sched::Edf<MAX_THREADS>;
```

| Kconfig | Algorithm | Cost | Behaviour |
|---|---|---|---|
| `SCHED_FIFO` | One run-to-block list | O(1), smallest | Cooperative; priorities are ignored for ordering. |
| `SCHED_BITMAP` (default) | Priority bitmap with per-level FIFO | O(1), ≤ 64 levels | Fixed-priority preemptive, optional time slicing. |
| `SCHED_EDF` | Priority, then earliest deadline; indexed binary heap | O(log n) | Deadline breaks ties within a priority, as in Zephyr. |

Kconfig expresses the selection as a `choice`, so exactly one is always active. Mutex priority
inheritance goes through `update()`, so each scheduler defines its own boost semantics, and EDF
inherits the deadline too. Out-of-tree schedulers can be supported later with a Bazel
`label_flag` on the selection crate and a `SCHED_CUSTOM` choice.

**Conformance.** One generic suite, `fn conformance<S: Scheduler<N>>()`, runs against every
implementation. It checks no lost or duplicated threads, FIFO order among equals, and the
ordering each scheduler claims. `proptest` then drives random operation sequences against a
naive reference model.

### 7.4 Work queues

```rust
static RX_WORK: Work = Work::new(on_rx);
static SLOW: DelayableWork = DelayableWork::new(on_timeout);
workqueue!(NET_Q, stack = 4096, priority = 3);

RX_WORK.submit();                          // system queue; ISR-safe
RX_WORK.submit_to(&NET_Q);
SLOW.schedule(Duration::from_millis(50));  // uses the kernel's timeout queue
SLOW.cancel_sync();                        // thread context only
```

State machine (in `kcore`, so it's exhaustively testable on the host):

```
           submit                 dequeue
   Idle ───────────► Queued ───────────────► Running ──── return ───► Idle
    ▲                  │  cancel               │  submit
    └──────────────────┘                       ▼
                                        Running+Requeue ─ return ─► Queued
```

Semantics are fixed explicitly because they are where work queue bugs usually live:

- Submitting a `Queued` item is a no-op returning `AlreadyQueued`.
- Submitting a `Running` item queues it to run **once more** after the current run ends.
- A handler can resubmit itself.
- `flush()` waits for everything queued at the time of the call.
- `cancel_sync()` returns only once the handler is not running, and returns an error when
  called from that item's own handler instead of deadlocking.
- `Work` is single-owner: one item is on one queue at a time.

Each queue is a thread blocking on a wait list. The **system work queue** is enabled with
`CONFIG_SYSTEM_WORKQUEUE`, with stack and priority configurable, and stays preemptible by
default. Each handler should return promptly: with `CONFIG_WORKQUEUE_WORK_TIMEOUT` one that doesn't is reported and its
queue ended (§7.70), and a queue yields to its equals between items unless told `no_yield`.

### 7.5 Single-threaded mode

With `CONFIG_MULTITHREADING=n`:

| Feature | Behaviour |
|---|---|
| `thread!`, `Mutex`, schedulers, `Arch::switch` | Compiled out; use is a compile error with a clear message. |
| Interrupts, timers, devices, init levels | Unchanged. |
| `main` | Runs on the boot stack and may never return. |
| `Semaphore::take`, `sleep`, and §7.11's others | Loop on `wait_for_interrupt` until signalled or expired. ISRs can give semaphores. |
| Work queues | No thread. The app calls `workq::run_pending()` from its main loop. |

Zephyr requires threads for its system work queue. Hermes differs here because a super-loop
draining work items is a natural pattern for this mode, and it keeps driver bottom halves
usable in both modes.

### 7.6 Shared interrupts

One pin often serves several sources, and each source's driver shouldn't need to know about the
others. So a line is either *exclusive*, the default, or *shared*:

```rust
fn on_timer(unit: usize) -> IrqClaim {
    if TIMERS[unit].take_pending() { IrqClaim::Handled } else { IrqClaim::NotMine }
}
irq_connect_shared!(hermes_dt::labels::timer0, on_timer, 0);
irq_connect_shared!(hermes_dt::labels::timer1, on_timer, 1);   // same pin in the devicetree
```

- **All clients run on each interrupt**, because several sources can assert one pin at once. The
  controller is told the interrupt is complete only after the last.
- **Modes don't mix.** An exclusive client on a shared line, or the reverse, is an error at
  connection time. So is a client with another priority, since the pin has only one.
- **Disconnecting is exact.** Dispatch looks each handler up afresh, so a handler that's been
  disconnected, even by a nested interrupt, never starts again. Unloading code relies on this.
- **Storms end.** A level-triggered line that nothing claims would hold the CPU forever, so after
  `CONFIG_IRQ_STORM_LIMIT` unclaimed interrupts in a row the line is masked and reported.

The table is `kcore::irq`, with no hardware in it, so these rules are tested on the host against a
model. `CONFIG_IRQ_MAX_HANDLERS` sets how many handlers can be connected, across all lines.

### 7.7 Dynamic memory

`kcore::heap` is a segregated-fit allocator: chunks with boundary tags, and one free list per
power-of-two size class. Allocation looks at a bounded number of chunks (see `SEARCH_LIMIT`) and
freeing merges both neighbours in constant time, so each operation takes bounded time with
interrupts masked, and is usable from an interrupt handler. Being bounded means it can report
out-of-memory while a fit exists, deep in a free list. It trades that for its timing.

It manages whatever RAM the image leaves over, from `__heap_start` to the end of the devicetree's
`hermes,sram`, or less with `CONFIG_HEAP_MAX_SIZE`. It's also the global allocator, so `alloc`'s
`Box`, `Vec` and so on work anywhere, with the failure behaviour of `alloc` (panic), or `mem::alloc`
for a `Result`.

Its metadata goes through a word-access trait, not a slice, because a `&mut [u64]` over the heap
would alias every live allocation. Headers sit in a unit of their own, before each payload, so that
page-aligned allocations can be mapped to user mode without any metadata in the page.

### 7.8 Memory protection and user mode

**A domain is the unit of protection**: like a process, without a separate address space, as all
addresses are identity mapped. Its threads share its regions, including each other's stacks, and
hold kernel objects only by handles granted to it.

```rust
static DOMAIN: MemDomain = MemDomain::new();
static SHARED: UserData<AtomicU32> = UserData::new(AtomicU32::new(0));
user_thread!(WORKER, stack = 8192, domain = &DOMAIN, priority = 5, worker);

fn worker() {                                // runs unprivileged
    SHARED.store(1, SeqCst);                 // its own memory: fine
    hermes::user::write(b"hello\n").unwrap();// the kernel: only by system call
    unsafe { *KERNEL_THING.get() = 0 };      // fault: this thread ends, nothing else notices
}
```

A domain sees the image's code and read-only data, plus what it's been given. The kernel's data,
devices and other domains all fault.

**Drivers.** Hardware is chosen by `chosen { hermes,memprot }` like the other driver classes, behind
`MemProtect`:

| Board | Hardware | Driver | Regions | Protects the kernel from itself |
|---|---|---|---|---|
| `qemu_riscv64`, `qemu_riscv32` | PMP, machine mode kernel | `memprot/pmp.rs` | 8 regions | No: M-mode bypasses unlocked PMP |
| `qemu_cortex_m3` | ARMv7-M MPU | `memprot/armv7m_mpu.rs` | 8 aligned blocks | No: the default map stays on for privileged code |
| `qemu_arm64` and others (§7.19) | VMSA, 39-bit, 4 KiB pages | `memprot/arm64_mmu.rs` | limited by the table pool | Yes: code is read-only, data doesn't execute, null faults |
| `qemu_x86_64` | 4-level paging, NX, WP | `memprot/x86_64_paging.rs` | limited by the table pool | Yes: as above, and MMIO is uncached |
| `qemu_x86`, `qemu_x86_lakemont` (§7.52) | PAE paging, NX, WP | `memprot/ia32_paging.rs` | limited by the table pool | Yes: as `qemu_x86_64` |
| `native_sim` | none | `memprot/sim.rs` | no limit | No: see below |

The MMU drivers share `memprot/mmu.rs`, over `kcore::pagetable`, in safe code. A domain's map is a
copy-on-write clone of the kernel's, which is built from the devicetree and linker symbols, so a new
domain costs about 6 tables from a static pool. Replacing a map builds the new one first and only then
frees the old, so a failure changes nothing and no live table is ever edited, which also keeps to
Arm's break-before-make rule. Entries of `hermes::mm`'s windows are edited live, by that rule: §7.23.

An MPU's few regions need natural power-of-two alignment. `kcore::mem::pow2_blocks` splits a region
into as few as possible, and the loader lays modules out to suit (§7.9). An MPU or PMP is reloaded
when a different domain becomes active; on an MMU that's a change of root.

**Entering and leaving user mode.** Each user thread has a kernel stack, which its traps use, and its
own stack, which the kernel never trusts.

| | Mode | Trap switches to kernel stack by | System call |
|---|---|---|---|
| RISC-V | U-mode | `mscratch`, which is zero in the kernel so the entry path can tell | `ecall` |
| arm64 | EL0 | `SP_EL1`, by the architecture | `svc #0` |
| x86_64 | Ring 3 | RSP0 in the TSS, set on each switch to a user thread | `int 0x80`, the only gate open to ring 3 |
| 32-bit x86 | Ring 3 | ESP0 in the TSS, as x86_64 | `int 0x80`, as x86_64; a double fault is a task of its own (§7.52) |
| Cortex-M | Unprivileged thread | Handlers use MSP; a system call rebuilds its frame on the kernel stack, and returns to thread mode there, privileged | `svc #0`, back with `svc #1`, which only privileged code may use |

All paths then call `hermes_syscall` with interrupts enabled, as a thread, so a call can block and be
preempted. The Cortex-M path differs because the hardware saves registers on the current stack, so:

> **PendSV keeps a user thread's PSP, CONTROL and r4-r11 on its kernel stack, not its own.** If they
> were on its own stack another thread of the domain could rewrite the saved CONTROL and be restored
> privileged, and PendSV's write itself would go to an address user mode chose.

**System calls** are in `kernel/abi`, numbered, with `kernel/user` as the user-mode wrapper, which
depends on no kernel code. Everything passed in is treated as hostile: buffers are checked against the
caller's domain, in full, with overflow accounted for; structures are copied before they're used;
kernel objects are only reachable by handle. A check failure returns an error rather than ending the
thread. Faults from user mode end the thread with `ThreadEnd::Faulted`, and reach nothing else.

**On `native_sim`** there is no hardware to enforce anything and no privilege to drop: a system call is
a function call, and a stray access goes unnoticed. Everything the kernel checks by itself still runs,
under every seed, so domains' handles and buffer checks and all of the logic above them are tested at
L1. Faults can only be tested at L2.

### 7.9 Loadable modules

On by default: `CONFIG_LOADER` needs only a heap. A module is an ELF image, found anywhere in memory,
copied into the heap and relocated, so the original can then go away.

```starlark
hermes_module(name = "logger", srcs = ["logger.rs"])
hermes_image(name = "app", srcs = ["main.rs"], modules = [":logger"])   # starts during boot
```

```rust
let module = loader::load(image_from_anywhere)?;   // or: by name, if it's embedded
let end = loader::wait(module);                    // ThreadEnd, as for any thread
loader::unload(module)?;                           // stops it if it's still going, frees it all
```

| Kind | Declared with | Runs | Reaches the kernel by | If it's wrong |
|---|---|---|---|---|
| App | `hermes_user::app!` | User mode, in a new domain | System calls | Its thread ends |
| Service | `hermes_user::service!` | User mode, in a new domain, answering requests | System calls | Its thread ends; its callers get `ServiceGone` |
| Driver | `hermes_driver::driver!` | In the kernel, fully privileged | A table of functions | Anything: it's as trusted as the kernel |

**Format.** Modules can't import symbols. A kernel ABI by name would mean a dynamic linker, and a driver
gets a versioned table of functions, `DriverApi`, instead. Precompiled `core` forced a split:

| Target | How it's linked | Relocations applied |
|---|---|---|
| RV64, arm64, x86_64, simulator | `-shared`, position independent | Dynamic: `RELATIVE`, and symbols the module defines itself |
| RV32, Thumb | At zero, with `--emit-relocs`, as `core` there uses absolute addressing | Static: only those holding absolute addresses need the load address. A split address's low half needs nothing if the base is aligned enough, so Thumb modules load at multiples of 64 KiB. |

**Trust.** `kcore::elf` assumes the image is hostile: every field is checked, writes only land inside the
memory lent to it, W+X segments and pages shared between different access are refused, and it's been
fed corrupted images by the thousand on the host without a panic. Priority in a manifest is the module's
own word, so it's capped by `CONFIG_MODULE_MIN_PRIORITY`. That makes a hostile *app or service* safe to
load, within the limits of §16. It doesn't make a hostile *driver* safe. Without `CONFIG_MODULE_SIG`,
**nothing checks who built an image**, so whatever feeds `loader::load` decides what runs in the
kernel. With it, a module has to carry an Ed25519 signature by `CONFIG_MODULE_SIG_KEY` (§7.37), and with
`CONFIG_MODULE_SIG_FORCE` one with none is refused. User mode has no system call to load anything.

**Services** are named, and a call is a rendezvous: the caller blocks until the reply, and the kernel
copies both ways, so neither sees the other's memory. A service is a thread on receive and reply, or a
driver's function, which runs on the caller's thread. Requests and replies are limited by
`CONFIG_IPC_MAX_MESSAGE`, since they're copied with interrupts masked.

**Unloading** always stops an app or service, wherever it is. A driver's exit routine runs, and then if
one of its interrupt handlers or services is still connected it stays loaded and `StillInUse` is
returned, because the code is still needed.

**Layout on an MPU.** With 8 regions, read-only data shares a region with code, and a module's writable
memory is extended to a good block boundary inside its own allocation. Modules that still don't fit are
refused with a `Domain` error, rather than getting less protection.

### 7.10 Storage and files

Protocols live in `kcore::storage`, with no hardware in them, over small traits: `BlockDevice` for
disks, `Flash` for flash, `SdHost` for an SD host controller and `SpiBus` for an SPI transaction.
`drivers/src/storage` holds what talks to real registers. A device is opened when asked for, so
storage costs nothing unless it's used.

```rust
let mut card = hermes::storage::sd_card()?;     // SD or eMMC, identified on the way
hermes::fs::format(&mut card)?;                 // FAT, of the kind its size calls for
hermes::fs::mount("sd", card)?;
hermes::fs::write("/sd/LOG.TXT", b"hello")?;
let module = hermes::loader::load(&hermes::fs::read("/sd/APP.ELF")?)?;
```

**Files are optional**: `CONFIG_FILE_SYSTEM`, off by default. `kcore::fs::fat` is FAT12/16/32 in safe
code, treating what it reads as untrusted, with one lock over all volumes in the kernel's `fs`.

| Zephyr has | Hermes has | Tested against |
|---|---|---|
| `drivers/sdhc/sdhc_standard_core.c` | `drivers/src/storage/sdhci.rs`, by programmed I/O and polling, on PCI | QEMU's `sdhci-pci`, on four boards |
| `subsys/sd/sd.c` | `kcore::storage::sdmmc`, standard and high capacity, one block per command | QEMU's `sd-card`, 64 MiB and 4 GiB, plus a model |
| `subsys/sd/mmc.c` | The same module, eMMC identification and extended CSD | **A model only.** QEMU refuses `-device emmc`. |
| `drivers/flash/flash_intel_pflash_cfi01.c` | `drivers/src/storage/cfi_flash.rs`, a word at a time | QEMU's `cfi.pflash01`, on three boards |
| `drivers/flash/spi_nor.c`, `jesd216.c` | `kcore::storage::spi_nor`, with SFDP for the size | QEMU's chips through its PL022, on one board, with the chip select by test bench, and a simulation on the rest: see §7.14 |
| `drivers/flash/flash_simulator.c` | `kcore::storage::sim::SimFlash`, enforcing flash's rules | Every board |
| `drivers/disk/ramdisk.c`, `flashdisk.c` | `RamDisk`, and `FlashDisk` with an LRU of erase blocks | Every board, and QEMU's flash |
| `subsys/fs/fat_fs.c` | `kcore::fs::fat`, 8.3 names only | A model, corruption, and the host's `mkfs.fat`, `fsck.fat` and `mtools` |
| `subsys/fs/littlefs_fs.c`, littlefs | `kcore::fs::littlefs`, littlefs 2.1's own format, written here | littlefs 2.11's C, through `littlefs-python`, and power cut at every operation: §7.39 |
| `subsys/kvss/zms` | `kcore::storage::zms`, ZMS's own layout | Itself, losing power at every operation: §7.39 |
| `subsys/usb/host`, mass storage | `kcore::usb::msc`, Bulk-Only Transport and SCSI, as `hermes::usb::UsbDisk` | QEMU's `usb-storage` on its xHCI, with FAT the host's tools made and check: §7.44 |

**Other systems judge the result.** Tests with a `disk` get a real image: `mkfs.fat` and `mcopy` can
prepare it, and `fsck.fat` and `mtype` check it after the image has finished. An image Hermes
formatted or wrote to has to satisfy them, or the test fails. That's how a stale FAT32 free count
was found.

**What "all of Zephyr's devices" comes to.** At the time of writing Zephyr's mainline has 113 source
files under `drivers/flash` and 24 under `drivers/sdhc`. Most are controllers built into particular
SoCs: STM32, nRF, ESP32, NXP, Microchip, Renesas, Infineon, Silicon Labs, TI and so on. Hermes has no
port to those SoCs, so such a driver could neither be linked into an image nor run, and writing one
untested from a datasheet would be worse than not having it. Each becomes reasonable alongside a port
to its SoC. The table above is everything that isn't tied to one. Not built, though not tied to a SoC:
NAND and its FTL (`ftl_dhara`), SD over SPI (`sdhc_spi`), SDIO, NVMe, long file
names, and DMA or interrupt-driven transfers. littlefs and ZMS are in §7.39.

### 7.11 Synchronization

| | Modelled on | Without threads | From user mode | From an interrupt handler |
|---|---|---|---|---|
| `SpinLock<T>` | `k_spinlock` | Same | No | Yes |
| `Semaphore` | `k_sem` | Polled | By handle | `give`, and `take` with `NoWait` |
| `Mutex`, `Locked<T>` | `k_mutex` | Not there | `hermes_user::Mutex<T>`, on a futex | No |
| `CondVar` | `k_condvar` | Not there | No | Notify |
| `RwLock<T>` | none in Zephyr's kernel | Not there | No | No |
| `Barrier` | `pthread_barrier`, as Zephyr has no kernel one | Not there | No | The last arrival, with `NoWait` |
| `Futex` | `k_futex` | Polled, and only an interrupt can wake it | By address | `wake`, and `wait` with `NoWait` |
| `Event` | `k_event` | Polled | By handle | All but waiting; waiting with `NoWait` |
| `MsgQueue<T, N>` | `k_msgq` | Polled | By handle | With `NoWait` |
| `Queue<T, N>`, `Stack<T, N>` | `k_fifo`, `k_stack` | Polled | No | `push`, and `pop` with `NoWait` |
| `Pipe<N>` | `k_pipe` | Polled | No | With `NoWait` |
| `MemSlab<T, N>` | `k_mem_slab` | Polled | No | With `NoWait` |
| `Timer` | `k_timer` | Not there | No | Starting and stopping, and it calls one |

"Not there" means there's nothing to coordinate with, or for `Timer`, that the single-threaded image
keeps time differently; use is a compile error. "Polled" means the call loops on `Cpu::idle_wait`, as
`Semaphore` always has there, since only an interrupt can change what it's waiting for.

**Rules live in `kcore::sync`, and blocking in `kernel/src/sync`.** Event matching, barrier rounds, the
futex table, the readers-writer policy, a slab's free list, the ring under queues and pipes and priority
inheritance are all safe code. They're each compared against a naive model under random operations.

**A waiter and the object it waits on can talk.** `thread::wait_with` leaves a `WaitData` in the thread's
slot, whose meaning is the object's business: where to put a message, or which events to look for. So
most things are handed straight over rather than the waiter being woken to look: a message, a slab block,
a mutex. A woken thread can't then find what it was woken for already gone, there's no barging, and
timeouts need no recomputing. Pointers in there are to kernel stacks, which stay valid until the thread
is off the list, and no way of ending a wait can skip that. `Pipe` is the exception: it moves partial
transfers, so readers and writers look again when woken, with a shared deadline.

**A spinlock on one CPU never spins.** It masks interrupts, so nothing else can run until it's released,
and finding it held can only mean this CPU holds it, which would be a deadlock. With several it does: see
§7.25, which only needed a CPU number for `holder_tag` and little else. Under `CONFIG_ASSERT` it's
a panic to lock one twice, to block while holding one, or to release two out of order, which would unmask
interrupts early.

**Priority inheritance is recomputed, not adjusted.** A thread's priority is its own, or that of the most
urgent waiter on any mutex it holds. A thread blocked on a mutex has `blocked_on`, a holder has a list
through the mutexes it holds, and `kcore::sync::pi::propagate` walks up the chain from whichever thread
was affected, stopping at the first that doesn't change. The same walk serves a waiter arriving, a waiter
timing out, and a release, so a boost goes as soon as it's no longer owed. A thread whose priority changes
also moves within whatever wait list it's on, since that's what the next walk reads, and which thread is
woken next. Deadlocked threads make the walk stop too, as priorities in a cycle can only head towards the
most urgent of them.

`Locked<T>` is a `Mutex` around a value. It isn't recursive, as two guards on one thread would be two
`&mut`, so locking it twice is an error. `CondVar::wait` refuses a mutex held recursively for a similar
reason: it couldn't let anyone in.

**Futexes have no state per word.** A word is user memory, and can't hold anything of the kernel's. All
that's bounded is how many are being waited on, as each needs a waiter and a thread waits on one at a
time, so there's a table of `CONFIG_MAX_THREADS` queues and it can't run out. The word's address is the
key, and a queue with no waiters is free, however it got that way. That matters, since timeouts and
`kill` take a thread off its wait list by way of general code that has never heard of futexes.

```rust
static SHARED: UserData<hermes_user::Mutex<u32>> = UserData::new(hermes_user::Mutex::new(0));

fn worker() {                           // two of these, in one domain
    *SHARED.lock() += 1;                // no system call, unless the other has it
}
```

A word has to be aligned, and writable by the caller, even though a wake doesn't write it. So a thread can
only reach waiters on memory it could already scribble over, and two domains can only share a futex by being
given the same memory, which is then a feature. The check, the read of the word, and joining the queue all
happen under one hold of the lock, which is the guarantee: no wake can fall in the gap.

`hermes_user::Mutex` is the usual three states on a word: free, held, and held with others perhaps waiting.
Taking a free one and releasing one nobody waits for are one atomic operation each. Having no owner in the
word is what keeps that fast, since user mode has no cheap way to know who it is.

**What happens when a thread is killed.** A waiter is taken off its list, whichever list, and nothing else
needs to know. What does need care is a thread chosen by a wake that's killed before it runs: its waiters
take turns to pass one wake along, so if that were lost, the rest would sleep with the mutex free. The table
notes each wake until its thread is back, and `kill` passes on any still outstanding. Waking a thread in
vain is no harm, since a futex wait may always end early.

`Thread::kill` is there for user threads only, which can't hold a kernel `Mutex`, because no system call
leaves one held.

**By handle, like semaphores.** `MemDomain::grant_event` and `grant_msgq` give a domain a handle, checked
per domain and per kind. A queue can only be granted if its message is `Pod`: any bytes are a valid value,
and it has no padding to leak. Messages go through the kernel stack, so they're limited to
`CONFIG_USER_MSGQ_MAX_SIZE`, which is a compile error at the grant. `EVENT_WAIT` returns its bits through a
structure and not as the call's result, because on a 32-bit target a set with its top bits on would read as
an error code.

**Timers** run from the timer interrupt and share the queue of thread timeouts, with `CONFIG_MAX_TIMERS`
slots beyond those for threads and delayed work. A timer takes a slot the first time it's started and keeps
it, as a static one never goes away.

### 7.12 Devices and power

**The device model** is always on. A device is a static with a linker section record, as in Zephyr's
`DEVICE_DT_DEFINE`:

```rust
fn init(_device: &'static Device) -> Result<(), i32> { WIDGET.start() }
fn power(_device: &'static Device, action: PmAction) -> Result<(), i32> { WIDGET.set_power(action) }

static WIDGET: Widget = Widget::new();

hermes::device_define!(
    pub DEVICE,
    node = hermes_dt::labels::widget0,   // its node gives the ordinal, labels and power domain
    level = PostKernel,                  // Early, PreKernel1, PreKernel2, PostKernel or Application
    init = init,                         // optional; without it, ready as soon as the level runs
    pm = power,                          // optional; without it, it can't be suspended on its own
    api = &WIDGET,                       // optional; anything, found again by its type
);

hermes::sys_init!(start_something, PreKernel2, 0);     // for what isn't a device

let widget = hermes::device::get("widget0").unwrap();  // by label or path
assert!(widget.is_ready());                            // or status(): NotReady, Ready, Failed(code)
widget.api::<Widget>().unwrap().do_something();
```

A driver can't use the kernel, as it sits below it, so the records are in `kcore` and a driver writes
`hermes_kcore::device_define!`, usually once per node, inside `pub mod $node { ... }` in the callback
of a `hermes_dt::dt_foreach_okay_*!`, which keeps the names apart. `drivers/src/power_domain/sim.rs`
is an example. Link-time order can't be chosen from Rust, so boot works out the order of records once,
with no memory, then runs each level by walking them. `sys_init!`'s number is on the same scale as
ordinals. A failed `init` marks its device, prints a line and carries on.

| Level | Runs | What's there |
|---|---|---|
| `Early` | After the console and memory protection | No heap, interrupts or timer |
| `PreKernel1` | After the heap and interrupt controller | `irq::connect`; interrupts masked |
| `PreKernel2` | After the timer starts | As above. Time moves, as every timer's is read from its counter |
| `PostKernel` | On the main thread, before `main` | Interrupts and threads; can block |
| `Application` | After that | The same |

The console, interrupt controller, timer and memory protection are still started directly by
`hermes_boot`, as they're what reports anything going wrong, and what the levels need. The console is
also registered, so that `device::get` finds it, as a `&'static (dyn Uart + Sync)`.

**Device power** works as in Zephyr's `pm_device`. A driver's callback gets `Suspend`, `Resume`,
`TurnOn` or `TurnOff`, and while it runs the device shows `Suspending` or `Resuming`. All the rules are in
`kcore::pm::tree`, over a `Tree` trait, and were tested against a naive model with a checker inside the
driver callback:

```rust
pm::device::suspend(dev)?;                 // Busy if held, or if something below it is awake
pm::device::resume(dev)?;                  // DomainNotActive if the domain above it isn't active
pm::device::state(dev);                    // Active, Suspending, Suspended, Resuming or Off
pm::device::runtime_get(dev)?;             // first hold: resumes it, and every domain above it
pm::device::runtime_put(dev)?;             // last hold: suspends it, and lets go of the domain
pm::device::runtime_put_async(dev, 50)?;   // the same in 50 ms, unless a get comes first
```

These block, so can't be called from an interrupt, which is refused. Only one runs at a time. An
asynchronous put keeps its hold until its time comes, through one delayed work item that looks at every
device. Without threads, that's whenever `workq::run_pending` gets called.

**Power domains** are devices with `power-domains` pointing at them. `tools/dts` generates each node's
`POWER_DOMAIN` and a table of all of them in `hermes_dt::power`, and refuses a cycle, or an enabled device
under a disabled domain.

```rust
pm::domain::turn_off(dev)?;   // Busy if anything below it has a usage count, with nothing changed
pm::domain::turn_on(dev)?;    // whatever was on comes back as it was; the domains above come on too
```

Turning off goes deepest first, each device suspended and told. If a driver refuses, whatever had gone
comes back. A device turned off in its own right stays off when its domain comes back. A `runtime_get`
under an off domain turns it on. `hermes,sim-power-domain` is a domain with nothing behind it but a flag,
so that all this can be tested on every board.

**System states** follow Zephyr's `pm_state`, from the devicetree's `power-states`
(`dts/common/power_states.dtsi`, on all boards). When nothing is runnable the idle thread asks the policy,
which takes the deepest state that isn't locked and for which there's time: at least `min-residency-us`
plus `exit-latency-us` until the next timeout. Without threads, `time::sleep` does the same.

```rust
pm::policy::state_lock(SystemState::Standby);   // and state_unlock: they count
pm::policy::set_policy(Some(my_policy));        // locks still beat it
pm::system::on_change(notifier)?;               // told on entry and exit
pm::system::state();                            // threads only ever see Active
pm::system::soft_off()?;                        // the default policy never chooses this
```

In order: notifiers are told, devices are suspended last started first, the CPU waits, devices are resumed
first started first, and notifiers are told. All of that is with interrupts masked, in the idle thread or in
the first interrupt handler to arrive, so a callback must not block when `system::state()` isn't `Active`.
A device held, or a domain with something awake below it, stays awake. A refusal stops the suspending there,
and the CPU rests anyway, with what did go coming back on waking. A thread part way through a power operation means devices are left alone.

**What each state really does.** There's no power to save under QEMU, and none of these machines models
any of what makes these states differ on hardware.

| State | `qemu_riscv32/64` | `qemu_arm64` | `qemu_cortex_m3` | `qemu_x86_64` | `native_sim` |
|---|---|---|---|---|---|
| `Active` | `wfi` | `wfi` | `wfi` | `sti; hlt` | Jumps to the next event |
| `RuntimeIdle` | As `Active`, with notifiers | The same | The same | The same | The same |
| `SuspendToIdle` | Devices suspended, then `wfi` | The same | The same | The same, `hlt` | The same, with the jump |
| `Standby` | **The same as `SuspendToIdle`** | The same | The same, no `SLEEPDEEP` | The same | The same |
| `SuspendToRam` | **The same as `SuspendToIdle`** | The same | The same | The same, no ACPI S3 | The same |
| `SoftOff` | Real: `sifive_test` 0x5555 | Real: PSCI `SYSTEM_OFF` | Semihosting exit: the emulator's, with no equivalent on hardware | Real: ACPI S5, through PM1a_CNT at the LPC bridge's `PMBASE` | The process ends |

Nothing here loses CPU state or RAM, so nothing saves or restores any. Only the policy's numbers and what
notifiers do with the news differ between the middle three. Those numbers are placeholders. A board
with real states has to fill in a port hook that doesn't exist yet.

**Resets.**

| | `qemu_riscv32/64` | `qemu_arm64` | `qemu_cortex_m3` | `qemu_x86_64` | `native_sim` |
|---|---|---|---|---|---|
| `Warm` | `sifive_test` 0x7777 | PSCI `SYSTEM_RESET` | `SYSRESETREQ` in AIRCR | Port 0xCF9, value 6 | Replaces its process |
| `Cold` | The same | The same | The same | Port 0xCF9, value 0xE | The same |
| QEMU restarts | The ELF's sections, then the reset vector | The same | The same | SeaBIOS, then the PVH loader | |

No machine here has a warm reset distinct from a cold one, or a reset cause register. So a cold reboot wipes
retained RAM first, and `boot::reason()` comes from retained RAM alone:

| `boot::reason()` | `boot::kind()` | When |
|---|---|---|
| `PowerOn` | `Cold` | Nothing recognisable was there |
| `Damaged` | `Cold` | It was recognisable, and failed its checksum |
| `SoftwareWarm` | `Warm` | `sys_reboot(Warm)` |
| `SoftwareCold` | `Cold` | `sys_reboot(Cold)`, and RAM survived it, which on hardware it might not |
| `Unexplained` | `Warm` | Intact, and nobody asked: a watchdog, a debugger, a button |

`boot::warm_boots()` counts since the last cold boot. `boot::retained_mem` is what's left of
`CONFIG_RETAINED_RAM_SIZE` for the application, all under a CRC-32 and zeroed on a cold boot.

**Why retained RAM isn't a `.noinit` section.** It's a range at the top of RAM, with the heap ending below it.
No section or segment in the ELF file covers it, so its address doesn't move as the image changes, and nothing
that restores what the file describes can touch it. Whether QEMU's reset really leaves RAM alone was tested
rather than assumed: it does, on all five machines, even with SeaBIOS running again on q35. A NOLOAD section
also survives on QEMU 10.1, but that relies on the linker having put it in a segment with nothing from the
file in it.

**Testing a reset.** `hermes_test(expect_resets = N)` leaves out `-no-reboot`, adds `-d cpu_reset` and has the
runner count QEMU's log, which the image can't fake. The test reports across boots with
`hermes::test::{begin, resume, case, finish}`. `tests/pm/reboot` goes through its four resets by what retained RAM
says, so a retention bug goes round for ever or reaches the wrong stage. It also checks `.data` and `.bss` came back as
new. On `native_sim`, a reset is the process replacing itself, with retained RAM in a shared `memfd` inherited by
number, so that the simulator's memory really is lost and a fresh process really is cold. Only the test's own stages
witness that. `hermes_test(power_off = True)` expects the machine to turn itself off, reported only on the way there.

### 7.13 Logging and telemetry

Zephyr has `subsys/logging`, `subsys/stats` and `subsys/tracing`. Hermes has the first two, and takes
from the third only the idea of a compact stream for a host tool to decode. §7.76 adds Zephyr's CTF, and the syslog
and semihosting backends.

```rust
hermes::log_module!(sensor, Info);                 // this Rust module's name, and its level

hermes::log_info!("reading {} at {:#x}", value, address);   // from a thread or an interrupt
hermes::log::set_level("sensor", Threshold::Warn);          // at run time, up to what's declared
```

**Off by default**: `CONFIG_LOG` and `CONFIG_TELEMETRY`. A thread and its stack, and a slot in
`CONFIG_MAX_THREADS` shouldn't be the price of an image that doesn't log. Without them the macros
compile to nothing, though their arguments are still type-checked, so a call never needs a `cfg`.

**A call's path.** Each step may stop it, and everything before a step is free if it does.

| Step | Decided by | Cost if it says no |
|---|---|---|
| In the image at all? | `CONFIG_LOG_MAX_LEVEL`, and the module's declared level | Nothing: no code, text or argument evaluation |
| Wanted right now? | The module's current level, set by `log::set_level` | One atomic load and a branch |
| Room in the queue? | `CONFIG_LOG_BUFFER_SIZE`; only in deferred mode | Forming the record: the message is dropped and counted |

**Deferred, by default.** The caller formats the message into a record on its own stack, then masks
interrupts for the one copy into the queue, which is the same code from a thread or a handler and can't
block. A thread at the lowest priority above idle writes records to backends, with no lock held. Each
record stays queued until it's written, so a panic meanwhile can't lose it, though it can repeat it.
Only one drainer runs at once, so a record can't overtake another. `log::flush` waits for that to finish.
In an image without threads there's no drainer but the main loop's call to `log::process`, and the same
call at the end of `main`. `CONFIG_LOG_MODE_IMMEDIATE` has neither queue nor thread: each message goes to
the backends from the call itself, with interrupts masked, which is why it isn't the default.

**Overflow** drops the newest message and counts it. A report saying how many goes in the queue itself,
in the place the gap was, ahead of the next message accepted, so a reader can see exactly what's missing.
`kcore::log::queue` is compared with a model, and every test of overflow is exact: a queue of N bytes
holds N / (record + 2) records and no fewer or more.

**A panic** writes out what's queued to the backends that can run with interrupts masked, before the
panic's own message. After that, messages go straight to them. A backend that panics isn't given another
go, so that can't go on forever.

**Backends** implement `log::Backend`, and four can be registered.

| Backend | Selected by | Holds |
|---|---|---|
| Console | `CONFIG_LOG_BACKEND_CONSOLE`, on with `CONFIG_LOG` | Lines of text, or frames in binary mode |
| Memory | `CONFIG_LOG_BACKEND_MEMORY` | Raw records, for `log::memory::read`. The newest push out the oldest. |
| File | `CONFIG_LOG_BACKEND_FILE`, with `CONFIG_FILE_SYSTEM` | Lines or frames, appended to `CONFIG_LOG_BACKEND_FILE_PATH` |

A file can't be written with interrupts masked, so it says so through `safe_when_masked`, and misses
messages from handlers in immediate mode, and any during a panic. A volume that's not there costs
messages, counted by `log::file::lost`, and nothing else.

```text
[00061.234] <wrn> t3 sensor: reading 7          time, level, thread or "isr", module, message
HLOG1:DQEG8jamvbJtAf8BAf8BAQUBCA==*c96b         the same in binary: a record in base64, and CRC-16
```

**Binary logging**, `CONFIG_LOG_DICTIONARY_SUPPORT`, leaves format strings out of the image. It was the
stable-Rust constraints that shaped it, as there are no proc macros here (§16):

- `macro_rules!` can't take a format string apart, but it can pass one to a `const fn`. That's what
  checks it, so unsupported syntax stops the build at the call, and what builds its entry.
- The entry is a `#[used] #[link_section]` static whose array length is a const expression. A call
  that's compiled out has length zero, because the static exists whatever the code around it does.
- A section that's allocated in the object files stops being so in the image, because the linker script
  places it as `(INFO)`. Its contents are in the ELF file and in no segment, so no loader takes them.
- Code refers to a format string by a constant, a hash of module, file, line and text, and not by its
  address. A hash needs no relocation, whereas an address would be against a section with no business
  being in range: on RISC-V a code address and a low one can be more than 2 GiB apart.
  `tools/log_decode` refuses a dictionary in which two different call sites came out the same.
- Each argument goes through the `ToArg` trait, as a tagged value, so the stream describes itself and
  the tool needs no type information. A dead `format_args!` still type-checks the call.

`native_sim` has no linker script of ours, so there the section is loaded like any other, though nothing
at run time reads it. Its size isn't what's being measured.

**What it can't do**, each a build error rather than wrong text:

| | String mode | Binary mode |
|---|---|---|
| Arguments | Anything with `Display` and so on | Integers to 64 bits, `bool`, `char`, `str`, and references to those |
| Floats | Yes | No, as Python and Rust print them differently |
| A type's own `Display` | Yes | No: the tool would have to run it |
| `{0}`, `{name}`, `{x}` captured from scope | Yes | No, as a macro can't see them to pass on |
| Precision, `{:e}`, `{:p}`, `{:#?}`, `{:x?}`, `{:w$}` | Yes | No |
| Fill, alignment, `+`, `#`, `0`, width, `x X b o ?` | Yes | Yes |

Strings are copied at the call, so they needn't be static, but they count against
`CONFIG_LOG_MAX_MESSAGE`. `u128`/`i128` have no tag. A string in `{:?}` is escaped by Python's idea of
what's printable, which differs from Rust's only for characters outside ASCII. Otherwise, one program
built both ways has to produce the same text (`tests/logging/roundtrip.rs`).

**Measured size**, with `bazel test //tests/logging:image_checks --test_output=all`: 240 log calls of
ordinary length, whose strings come to 12,584 bytes. Bytes of the ELF that get loaded, with padding at the
ends of segments left out:

| Board | No logging | String | Binary | Saved | Saved, in whole pages |
|---|---|---|---|---|---|
| `qemu_arm64` | 628,790 | 669,025 | 655,037 | 13,988 | 12,288 |
| `qemu_cortex_m3` | 61,596 | 99,883 | 87,291 | 12,592 | 12,288 |
| `qemu_riscv32` | 72,224 | 115,719 | 100,557 | 15,162 | 16,384 |
| `qemu_riscv64` | 68,722 | 117,835 | 101,840 | 15,995 | 16,384 |
| `qemu_x86_64` | 611,637 | 658,623 | 645,855 | 12,768 | 12,288 |

So the win is the strings, or a little more: about 13% of a small image, though only 2% of the two
whose page tables make them big. It's a third of what logging adds; the other two thirds are the code of 240 calls and of logging itself, which are there either way.
The stream is smaller too, though by how much depends on the message: `HLOG1:` and a checksum add 11
bytes to a record in base64, and a call with a few small arguments comes to about 40 on the console.

**User mode** logs by `sys::LOG_WRITE`, or `hermes_user::ulog_info!`, under a module name of its choosing.
A message is always text, since a module has no dictionary in the image. Everything goes through
`check_buffer`, as for any system call, and the struct is copied. Text is copied, then control characters
and anything that isn't UTF-8 become `?`, so it stays on its own line. Two things limit the damage a flood
can do: a token bucket per domain (`CONFIG_LOG_USER_RATE`, `CONFIG_LOG_USER_BURST`), refilled by a
new domain, and the queue's own drops. Filtered messages aren't charged. They all share the filter of a
module named `user`. A loaded driver logs through `DriverApi`, with no limit, as it's trusted anyway.

**Telemetry.** A statistic is one `AtomicU32`, so updating it is safe anywhere and costs one instruction.

```rust
hermes::stats_group!(NET, "net", { rx_packets: counter, queue_depth: gauge });

hermes::stat_inc!(NET::rx_packets);       // read as net.rx_packets
hermes::stat_set!(NET::queue_depth, 12);
```

The kernel adds its own, which cost a few instructions per interrupt and per context switch only when
`CONFIG_TELEMETRY` is on.

| Name | Is |
|---|---|
| `kernel.uptime_ms`, `kernel.context_switches` | As they say. Context switches need threads. |
| `kernel.log_dropped`, `kernel.log_written`, `kernel.log_user_limited` | With `CONFIG_LOG` |
| `heap.capacity`, `free_bytes`, `allocated_bytes`, `peak_allocated_bytes`, `allocations`, `largest_free` | `hermes::mem::stats`, with `CONFIG_HEAP` |
| `irq.line<N>` | Interrupts on a line, once it's had any |
| `thread.<N>.cpu_ticks` | Ticks used by the thread in slot N, charged at each switch away from it |

**The service** is named `telemetry`, registered with `ipc::register_function` during boot, before any
module can take its name, and runs on its caller's thread, so asking costs only the caller. It needs
`CONFIG_USERSPACE`, like all of IPC. Kernel code has `telemetry::read` and `read_entries` regardless. The
format's in `kcore::telemetry`, and the client's decoder with it, as `hermes_user::telemetry`. In short:

```text
request   1 (u8), cursor (u16)              a page, starting from 0, then the last reply's `next`
          2 (u8), "group.name"              one entry
reply     0x4854 (u16), version 1 (u8), op (u8), total (u16), next (u16, 0xffff at the end), count (u16)
entry     kind (u8: 1 counter, 2 gauge), name length (u8), name, value (u64)
```

Pages hold whole entries, as many as fit, so a client with a small buffer asks more often, and one too
small for any entry gets `TooBig`. It isn't a snapshot: entries are read as a page is built, and a line that
wakes up between pages can make one appear twice. A reply can be framed for a host, like a log record:
`write_frame_as(TELEMETRY_PREFIX, ...)`, and `tools/log_decode telemetry` reads it. `log_decode decode` and
the test harness (`hermes_test(log_expect = ..., telemetry_expect = ...)`) handle both kinds in one stream.

**Snapshots.** With `CONFIG_TELEMETRY_SNAPSHOT_PERIOD_MS` or `telemetry::set_snapshot_period`, a delayable
work item logs every statistic at the info level, module `telemetry`. It uses a slot of
`CONFIG_MAX_DELAYABLE_WORK` and the system work queue. `samples/telemetry` shows all of this.

### 7.14 GPIO and buses

Zephyr's device classes for what these six machines can really do: `GpioPort`, `I2cBus`, `SpiController` and
`Eeprom`, each the same to use on any driver of its class, found through the device model by label or path.

```rust
let port = hermes::gpio::get("gpio0").unwrap();
port.configure(3, PinConfig::input())?;
port.add_callback(1 << 3, on_edge, 0)?;
port.interrupt_configure(3, PinInterrupt::EdgeBoth)?;

let bus = hermes::i2c::get("i2c_shield1").unwrap();
bus.write_read(0x48, &[0], &mut temperature)?;

let chip = hermes::eeprom::get("eeprom0").unwrap();
chip.write(0, b"split at pages, and back when it's finished")?;

let spi = hermes::spi::get("spi_apb").unwrap();
spi.transceive(&SpiConfig::new(1_000_000), Some(&MY_CS), &out, &mut back)?;
let mut nor = hermes::spi::nor("nor0", Some(&MY_CS))?;    // a kcore::storage::Flash
```

**Where things are.** Traits and all the logic are in `kcore`, against a `Regs` trait or `I2cLines`, so that they
run on the host against models written from datasheets. A driver in `drivers/src/<class>/` is only a way into
registers, with what's needed to share it, and a re-export of its class. The traits can't be in `drivers`, as they
were asked to be, because `kcore`'s protocols, like AT24 paging, are generic over them. `SpiBus` stays in
`kcore::storage::spi_nor`, as one peripheral's view: a transaction, with the chip already chosen. `SpiController` is
the class, and `SpiDevice` makes a `SpiBus` from a controller, a configuration and a chip select, as a Zephyr
`spi_dt_spec` does. There's a Kconfig option per class, on by default, and a `DT_HAS_*`-driven one per driver.

| Class | Zephyr has | Hermes has | Compatible | Ran on, against |
|---|---|---|---|---|
| GPIO | Nothing for this | `gpio/pl061.rs` | `arm,pl061`, Linux's | `qemu_arm64`, QEMU's PL061 and its `gpio-key`, by qtest and the monitor |
| GPIO | `gpio_mmio32` | `gpio/mps2_fpgaio.rs` | `arm,mps2-fpgaio-gpio` | `qemu_cortex_m3`, QEMU's `mps2-fpgaio` |
| GPIO | `gpio_emul` | `gpio/sim.rs` | `hermes,sim-gpio` | All six: **a simulation** |
| I2C | `i2c_sbcon`, `i2c_bitbang` | `i2c/versatile.rs` | `arm,versatile-i2c` | `qemu_cortex_m3`, QEMU's SBCon with `at24c-eeprom` and `tmp105` |
| I2C | `intel,pch-smbus`, as an SMBus class | `i2c/ich9.rs` | `intel,pch-smbus` | `qemu_x86_64`, QEMU's `ICH9-SMB` and `smbus-eeprom` |
| I2C | `i2c_emul` | `i2c/sim.rs` | `hermes,sim-i2c` | All six: **a simulation** |
| SPI | `spi_pl022` | `spi/pl022.rs` | `arm,pl022` | `qemu_cortex_m3`, QEMU's PL022 alone by loopback, and with its SPI NOR chips |
| SPI | `spi_emul` | `spi/sim.rs` | `hermes,sim-spi` | All six: **a simulation** |
| SPI NOR | `spi_nor` | `kcore::storage::spi_nor`, `spi/nor.rs` | `jedec,spi-nor` | `qemu_cortex_m3`, QEMU's `w25q80bl`, `n25q128a13`, `w25q256`; all six by simulation |
| EEPROM | `eeprom_at2x` | `kcore::eeprom`, `eeprom/at24.rs` | `atmel,at24` | `qemu_cortex_m3`, `at24c-eeprom`; `qemu_x86_64`, `smbus-eeprom`; all six by simulation |

**Simulations are simulations.** `hermes,sim-*` run on every board, and are how `kcore::storage::spi_nor` runs under
a kernel everywhere, FAT on top included. They keep to rules: `SimNor` has write enable, cleared bits only, wrapping pages and
busy polls, and the simulated I2C bus really moves its wires through the bit-banging, with a state machine on the far end that
counts protocol violations. But the same hand wrote both sides, so they show only that the two agree. They also have what
QEMU's models lack, so they're what checks AT24 paging and write cycles: **QEMU's `at24c-eeprom` and `smbus-eeprom` have
neither pages nor a write cycle**, and a run over a page there just works, so only a hand-written model has ever
seen that go wrong. The same goes for a NOR chip's page wrap, and for its write enable, which QEMU's chips refuse to do without,
but never clear after a program or an erase, as real ones do, so that leaving one out goes unnoticed there as long as any
other operation has set it.

**What's between a guest and the outside.** An image can't move a line outside its machine. Without help, its PL061
inputs and buttons never change, and QEMU's PL022 has no way to move a chip select: `-device` chips stay selected from reset,
so only one command ever works, and `mps2-fpgaio`'s `MISC` register only remembers what's put in it. But QEMU's qtest protocol
can run alongside TCG, given `-accel tcg`, and `set_irq_in` sets any named GPIO input.

```rust
hermes::test::bench("qtest", format_args!("set_irq_in {{type:pl061}} unnamed-gpio-in 4 1"));
hermes::test::bench("monitor", format_args!("system_powerdown"));
```

With `hermes_test(bench = True)` the runner opens QEMU's qtest and monitor over socket pairs, and does what the image asks by a
`HERMES-BENCH` line, then writes to an address the image gave it, which the image spins on. So `tests/drivers/gpio/pl061.rs` gets
real edges and levels on QEMU's model, and the power button that the machine itself wired to pin 3 gets pressed as a
person would, and `tests/drivers/spi/nor_pl022.rs` gets chip selects, a serial line's round trip each. That's enough to run all of
`kcore::storage::spi_nor` against QEMU's chip models. The chip select there is the bench's and not a line from the guest, and
stands for a GPIO, which `GpioChipSelect` is for. Nothing else is imitated: the PL022's FIFOs and the chip's commands are QEMU's.

**Interrupts.**

| What | How it fires | Where |
|---|---|---|
| PL061 edges | From outside, by the bench | QEMU's model, GIC line 39 |
| PL061 level | The bench, or an input left at the level, with no outside help | QEMU's model |
| PL061 power button | `system_powerdown`, by the monitor | QEMU's own wiring to pin 3; it's only there with no firmware |
| PL061 on a shared line | A second client, made up by the test. Nothing else is on that line | QEMU's model |
| PL022 on a shared line | By the image, on TX FIFO half-empty. Two PL022s per line, behind QEMU's OR gate | QEMU's model, on lines 11 and 24 |
| Simulated pins | Callbacks run in the caller, not in an interrupt | A simulation |

No transaction here waits for an interrupt, unless `CONFIG_SPI_PL022_INTERRUPT` has the PL022's move it (§7.32). They're polled
otherwise, including the PL022's, whose interrupt then only offers to tell someone once there's room. Pin callbacks run in the handler, and a level interrupt keeps coming until the callback deals with it, or the
storm guard masks the line. `configure` turns a pin's interrupt off, as what it was asked for may no longer mean the same.

**Sharing.** A transaction takes too long to mask interrupts for, and drivers are below the kernel's mutexes. So `BusLock` is an
atomic flag, and waiting means `hermes_bus_wait` in the kernel sleeping for a millisecond at a time. A handler, or anything with no
threads, can't wait, so it gets `Busy` right away. That's simple, and lends no priority: a high-priority thread waits by polling
with no inheritance, unlike a `Mutex`, and no turns: a thread going straight on to its next transfer usually beats one that's asleep. An AT24 request is many transfers, so it has its own lock for the whole request. GPIO's
registers are quick enough for `IrqCell` to mask interrupts around them. `pm` callbacks never wait: a busy PL022 refuses to suspend.

**What SMBus isn't.** An ICH9 does fixed-form transactions, not messages: quick, byte, byte data, and two block forms. So `I2cBus` over
it can do any write of up to 33 bytes, a read, or a read after one command byte, and refuses everything else with `Unsupported`. A
target with two-byte addresses is out. It can't tell which byte went unacknowledged, so all of that comes back as `AddressNack`.

**Bus-level devices in the tree.** `tools/dts` now gives every node a `PARENT`. An AT24's `init` finds its bus through that, as a parent
always comes first in the ordinals, so one `atmel,at24` binding works over any controller. Boards hold controllers, and an overlay
holds what's on them, as the machine's `-device` arguments do for QEMU. `hermes_test(qemu_args = [...])` adds those for one test.

**Boards that can't.** `qemu_riscv32`, `qemu_riscv64` and `native_sim` run simulations only: QEMU's RISC-V `virt` has no GPIO, I2C or
SPI to attach anything to. `qemu_arm64` has no I2C or SPI, nor `qemu_x86_64` GPIO, SPI or a user-attachable I2C target, as
`at24c-eeprom` isn't built into `qemu-system-x86_64`.

**Found by QEMU's models that a datasheet model missed.** The PL061 ignores data written to a pin that isn't an output yet, so setting
the level first, the way to avoid a glitch, left an output at its old level. Linux writes it twice, and now so does this. `-device`
SSI peripherals on QEMU 10 also need `cs=N`, or the second one is refused.

**Found by a mutation test surviving.** `BusLock::try_lock` used `then_some(guard)`, which makes the guard even when the
attempt failed, and dropping that released the lock for whoever had it. Every test of threads on a bus passed regardless, as the
holder only slept for as long as a waiter did. A test of two AT24 writers, strengthened because removing a different lock went
unnoticed, is what showed it. Those tests now hold the bus for longer than a waiter sleeps.

### 7.15 Clocks and watchdogs

Four device classes, as Zephyr has them, for what these machines really have. Each has a trait in
`drivers/src/<class>/mod.rs`, and a device of the class has `&'static dyn Trait` as its `api`, so that
`hermes::rtc::get("rtc0")` and its like find one whichever driver it is. Each is optional, by `CONFIG_RTC`,
`CONFIG_COUNTER`, `CONFIG_WATCHDOG` and `CONFIG_HWINFO`, and each driver follows its devicetree node.

```rust
let rtc = hermes::rtc::get("rtc0").unwrap();
rtc.set_time(&DateTime::new(2024, 2, 29, 12, 0, 0))?;
rtc.set_alarm(&DateTime::new(2024, 2, 29, 12, 0, 5), on_alarm, 0)?;

let counter = hermes::counter::get("timer0").unwrap();
counter.start()?;
counter.set_alarm(counter.frequency() / 10, on_alarm, 0)?;
counter.set_top_value(1000, Some(Callback::new(on_wrap, 0)))?;

let watchdog = hermes::watchdog::get("watchdog0").unwrap();
let channel = watchdog.install_timeout(Window::up_to(5000), Action::Reset)?;
watchdog.setup()?;
watchdog.feed(channel)?;

hermes::hwinfo::device_id(&mut buffer)?;
hermes::hwinfo::reset_cause();     // PowerOn, Software, Watchdog or Unknown
```

| Class | Zephyr's compatible | Driver | `qemu_arm64` | `qemu_riscv32/64` | `qemu_cortex_m3` | `qemu_x86_64` | `native_sim` |
|---|---|---|---|---|---|---|---|
| RTC | `arm,pl031`, not in Zephyr | `rtc/pl031.rs` | Yes | | | | |
| RTC | `google,goldfish-rtc`, not in Zephyr | `rtc/goldfish.rs` | | Yes | | | |
| RTC | `motorola,mc146818` | `rtc/mc146818.rs` | | | | Yes | |
| RTC | `zephyr,rtc-emul` | `rtc/sim.rs` | | | | | Virtual time |
| Counter | `arm,cmsdk-timer` | `counter/cmsdk_timer.rs` | | | Two | | |
| Counter | `arm,cmsdk-dtimer` | `counter/cmsdk_dualtimer.rs` | | | Yes | | |
| Counter | `intel,hpet` | `counter/hpet.rs` | | | | Yes | |
| Counter | `intel,i8254`, not in Zephyr | `counter/i8254.rs` | | | | Yes | |
| Counter | `zephyr,native-sim-counter` | `counter/sim.rs` | | | | | Virtual time |
| Watchdog | `hermes,i6300esb-pci`, not in Zephyr | `watchdog/i6300esb.rs` | With `-device` | With `-device` | | With `-device` | |
| Watchdog | `intel,tco-wdt` | `watchdog/tco.rs` | | | | Yes | |
| Watchdog | `arm,cmsdk-watchdog` | `watchdog/cmsdk.rs` | | | Yes | | |
| Watchdog | `hermes,sim-watchdog` | `watchdog/sim.rs` | | | | | Virtual time |
| hwinfo | `qemu,fw-cfg-mmio`, `qemu,fw-cfg-ioport` | `hwinfo/fw_cfg.rs` | `-uuid` | `-uuid` | | `-uuid` | |
| hwinfo | `arm,mps2-scc`, not in Zephyr | `hwinfo/mps2.rs` | | | The kind of machine | | |
| hwinfo | `hermes,sim-hwinfo` | `hwinfo/sim.rs` | | | | | Its devicetree |

Nothing a watchdog needs exists on `qemu_arm64` or `qemu_riscv*` without being asked for. There's no `sp805`
in QEMU's list at all. But the Intel 6300ESB is a PCI device, so it goes on any machine with PCI, and
`hermes_test`'s `qemu_args` asks for it. It's `status = "disabled"` in those boards' trees, and an overlay
turns it on along with that: otherwise each boot would report a device that failed to start.

**What's in kcore.** `kcore::calendar`, `kcore::counter` and `kcore::watchdog` hold everything but the
register access. The calendar goes between dates and seconds with no walking, in UTC, from 1970 to 9999, and
is tested on every day of that against a model that does walk it. Below it are BCD, MC146818 registers in each
of its formats, and FAT's fields. `Segments` is a counter over hardware with one interrupt, and maybe with few
bits. `SegmentCounter` over a small `DownTimer` trait is then all three of the CMSDK timer, the i8254 and the
simulator's. The hardware only counts to the next thing that matters: the top, the alarm, or as far as it can
go, so a 16-bit i8254 offers a 32-bit counter with an alarm, at the cost of an interrupt every 40 ms. A
`Lifecycle` keeps all watchdogs to Zephyr's order, and for each kind of hardware there's a choice of the
longest timeout that fits its window.

**Getting interrupts to drivers.** A driver can't reach `irq_connect!`, in the kernel, so each one with an
interrupt offers `on_interrupt` per node, in the `pub mod $node`, and `kernel/src/clocks.rs` connects those.
That's 1 to 3 entries of `CONFIG_IRQ_MAX_HANDLERS` on a board. It needed two things below it:

- **x86_64 has its IOAPIC in use.** A line below 24 that isn't the soft line is that pin, edge-triggered, on
  `line + 32`, set up by `Lapic::enable`. The RTC is on pin 8, the i8254 on pin 2, and the HPET's comparator on
  20, out of those its capabilities allow.
- **Cortex-M has an NMI that isn't fatal.** `hermes_arch::set_nmi_handler`, with a handler saying whether it
  was its to deal with, as the MPS2 machines wire the CMSDK watchdog's interrupt there. A callback there is
  outside every lock in the kernel, because masking interrupts doesn't stop it.

On the simulator, `device_timer_set` raises a line at a virtual time, and idling jumps to the first of those,
the kernel's own alarm and the watchdog's.

**What watchdogs do, as tested.** Tests let them bite. `tests/drivers/watchdog/bite.rs` feeds it for longer than
its timeout, lets it go off while timing that, then lets it go off again with interrupts masked and the CPU
spinning, which is what a hang looks like. The runner counts the resets in QEMU's own log.

| Watchdog | When it expires | Knows it did it |
|---|---|---|
| Intel 6300ESB | Two stages of the same length, then a reset. The first could interrupt, but QEMU only prints a complaint, so it's off | Yes: a bit that survives the reset |
| ICH9 TCO | A reset after running out twice, 0.6 s ticks. At least 2.4 s. Needs `GCS.NR` cleared, in the RCBA | Yes: `TCO2_STS` |
| CMSDK | Reset after two timeouts, or instead a callback in the NMI after one | No: its status is reset too |
| Simulated | The process is replaced, as a reset does, or if its node says `exit-on-bite`, it ends with status 74. Or a callback | Yes |

Whether a CMSDK reset could happen on `mps2-an385` wasn't obvious from the machine's own source, as nothing's
connected to the device's reset output. A test written to show nothing happening found the machine reset: QEMU's
model does it by itself. A real board has to say so with `hermes,reset-connected`, or `Action::Reset` is refused.

**A reset cause** is `hermes::boot::reason()`, made more specific by asking every watchdog whether it did it. Each
reads and clears its own status while starting, so it's only blamed for the one.

**FAT and the clock.** `Volume::set_clock` gives a volume a function to ask the time with, each time it writes a
directory entry, and `fs::mount` gives it the one for `rtc0`. If there's no clock, or it doesn't know the time, or
the time isn't one FAT can say, which covers a clock not yet set, every byte of an entry is exactly what it was
before this existed, with a test comparing whole disks: 1980, midnight, and whatever the file had before is forgotten.
With a clock, creating a file stamps both, writing moves only the last-written time, and renaming moves neither.
Other systems judge this too: `tests/drivers/rtc/fat.rs` sets the clock, and `mdir` has to show that date.

### 7.16 Virtio

One driver class that gives real devices on many boards, in the place of Zephyr's `drivers/virtio`,
`drivers/disk/virtio_blk.c` and `drivers/entropy/entropy_virtio.c`.

| Device | MMIO | PCI | Against |
|---|---|---|---|
| `virtio-rng`, as `Entropy` | `qemu_arm64`, `qemu_riscv32`, `qemu_riscv64` | Those and `qemu_x86_64` | QEMU's device. Modern and transitional PCI IDs |
| `virtio-blk`, as `BlockDevice` | The same | The same | QEMU's device, with the host's `mkfs.fat`, `fsck.fat` and `mtools` around it |
| `virtio-net`, as `Ethernet` | The same | The same | QEMU's device. Two of them on a hub, with frames going from one to the other |
| Simulated entropy | `native_sim` only | | Not cryptographic: the same bytes on every run, so that a failure can be replayed |

`qemu_cortex_m3` has none of it: `mps2-an385` has no virtio transport and no PCI.

**Where things are.** All decisions are in `kcore::virtio`, in safe code, over two traits: `Registers`, a
window of a device's registers, and `SharedMemory`, the block of memory that rings and buffers sit in. Those
two are all that `drivers/src/virtio` has, along with finding devices. The queue, feature negotiation, the
MMIO and PCI register layouts, walking PCI capabilities and all three device protocols then run on the host
against `kcore::virtio::model`, which reads the rings as a device would, and can lie.

**A device's word isn't believed.** Rings are in memory a device can write to, so what decides anything is
kept out of them, and the rings only get a copy: the free list, chain links, and how much of a chain a device
may write. So a used element is checked against what's really in flight, and refused if its ID is out of
range or isn't the head of a chain in flight, or if its length is more than the chain could take, or if the
used index claims more than is outstanding. A refusal, or a timeout, resets the device so that it leaves the
memory alone from then on, and the queue stays broken. On PCI, a capability list that loops or points out of
bounds, a window outside its region and a notification address outside its window are refused the same way.
This defends against bugs and corruption and not a malicious device: without an IOMMU, a device can write
anywhere in memory if it wants to.

**Everything goes through shared memory**, rather than pointing a device at a caller's buffer. It costs a
copy, and a request is limited to the size of the block, 32 sectors for a disk, with longer transfers taking
several. In return a device that wakes up after a timeout can't write on a stack frame that has gone, callers'
buffers don't have to be reachable by a device, and the model can check data in safe code.

**Barriers.** `SharedMemory::barrier` is `dsb sy`, `fence iorw, iorw` or `mfence`. It comes between a request
and the index that publishes it, between that index and the notification, and between reading the used index
and what it says is there. QEMU would never notice their absence, so the model counts the order of accesses,
and those are the only tests of them.

**Polling.** All of this polls, with `VIRTQ_AVAIL_F_NO_INTERRUPT` set so that a device doesn't raise a line
nobody is listening to. A thread waiting for a device spins, so nothing of lower priority runs meanwhile. MMIO
slots have their interrupts in the devicetree, for when this changes. Waiting would have to happen in the kernel,
above these drivers, and PCI would need MSI-X or its INTx routing as well. There's a limit of 100 million looks
at a device before it counts as gone, as nothing at this level has a clock.

**Devices are found, not described.** What's behind a transport depends on QEMU's command line, so a board's
devicetree lists its transports, and `dts/common/virtio.dtsi` lists what can be behind them, `disabled`. An image
enables what it wants with an overlay, as one enabled and missing says so at every boot:

```dts
&entropy0 { status = "okay"; };
```

```rust
let entropy = hermes_drivers::entropy::of(hermes::device::get("entropy0").unwrap()).unwrap();
entropy.fill(&mut key)?;

let mut disk = hermes::storage::virtio_disk("virtio_blk0")?;   // a BlockDevice, so FAT goes on top
hermes::fs::mount("vd", disk)?;

let eth = hermes_drivers::ethernet::of(hermes::device::get("eth0").unwrap()).unwrap();
eth.send(&frame)?;                                             // from the destination address on
let got = eth.receive(&mut buffer)?;                           // Some(length) if a frame was there
```

At boot each takes the next device of its type that nobody has, MMIO before PCI. `drivers/src/entropy/mod.rs`
and `drivers/src/ethernet/mod.rs` hold the classes. `Entropy::fill` and `Ethernet`'s methods take `&self` on a
shared device, so a thread finding it in use gets `Busy` rather than waiting: nothing below the kernel can block,
and spinning could wait for ever on a lower-priority thread this one keeps from running. A disk is opened by
one owner, and `Busy` for anyone else.

**PCI.** `pci.rs` finds virtio by vendor, on bus 0 at function 0, and places each one's registers at
`bar-address` plus 64 KiB per slot, turning on memory decoding and bus mastering, which SeaBIOS may or may not have
left on. Only the modern, capability-based interface is handled, on both ID ranges. A transitional device's
type is in its subsystem ID.

QEMU's virtio devices reach memory with bus mastering off, as they don't use the PCI address space unless the
IOMMU feature is negotiated, and "disabled" there only stops interrupts. So a test reads the command register, as
nothing a polling driver does would show it, and that's the only evidence of it.

**MMIO.** QEMU's transport is the legacy interface unless given `-global virtio-mmio.force-legacy=false`,
which `VIRTIO_MMIO_ARGS` in the registry adds for tests that ask. A legacy device is refused with `-95`,
which is tested, rather than ignored. On `qemu_arm64`, `virt` also has a virtio network interface of its own on
PCI, unless told `-nic none`, so a test of a missing one has to say that.

**Testing frames for real.** `-netdev hubport` joins two `virtio-net` devices through QEMU's network layer,
with no host network involved, and each frame is checked byte for byte at the other end, in both directions, at
the largest and smallest sizes, and many times the number of buffers.

What that can't see is anything both directions get wrong alike. With `VIRTIO_F_VERSION_1` lost, QEMU takes the header
to be 10 bytes rather than 12, and the frames still arrive perfect, each with two extra zeros on the wire that nothing
looks at. So features actually accepted are checked against the model, and what's on the wire itself isn't checked.

### 7.17 Shell, settings and NVS

Zephyr has `subsys/shell`, `subsys/settings`, `subsys/fs/nvs`, `subsys/storage/flash_map` and
`subsys/console`. All of this is off by default, and what's pure logic is in `kcore`, tested on the host.

**Serial input.** `Uart` has `poll_in` and `rx_interrupt`, in all five drivers and the simulator.
`CONFIG_CONSOLE_INPUT` connects the console's interrupt, which empties the port into a ring, and
`console::input` reads from that. Bytes that find it full are dropped and counted, keeping the first
that came.

| Board | UART | Line | How it's known to work |
|---|---|---|---|
| `qemu_riscv32/64` | NS16550, MMIO | PLIC 10 | Bytes from QEMU's stdin, with the interrupt counted |
| `qemu_arm64` | PL011 | SPI 1, line 33 | The same |
| `qemu_cortex_m3` | CMSDK | 0, which is receive; the devicetree had 1, which is transmit | The same |
| `qemu_x86_64` | NS16550, port I/O | IOAPIC pin 4 | The same |
| `native_sim` | stdin | 2, by polling the host | The same, under 50 seeds |

Nothing polls on any board. x86_64 got a minimal IOAPIC driver for this, `intc/ioapic.rs`, with a line
below the soft line being a pin. It only sets up edge-triggered, active-high pins, as ISA devices have, so
PCI's level-triggered ones still have nowhere to go.

The simulator asks the host about stdin every 32 preemption points, and when idle with nothing else
due, it blocks there. A timer due takes priority, as virtual time doesn't wait for anything, so a timeout
in a test on the simulator doesn't give a person or a runner any real time to answer. Only input from a
pipe is tested: a terminal stays in line mode, so a person gets the host's echo as well.

**Testing it.** `hermes_test(session = "file")` feeds an image's real stdin. Sends and expected lines
alternate, and the output goes through a small terminal first, so what's compared is what someone would
see, however it was drawn. Once anything's been sent, every line has to be accounted for, except `HERMES-*`.

```text
> kernel uptime            # sends this and a carriage return. `>|` sends without one
< hermes:~$ kernel uptime  # the next line is exactly this, which here is the echo
<~ uptime: \d+ ms          # the next line matches, all of it
<* found                   # lines go by until this one
<_ hermes:~$               # waits for the line still being written to be this
```

**The shell** runs on its own thread, at priority 20, below main. Commands are in a linker section:

```rust
fn greet(shell: &mut Shell, args: &[&str]) -> Result<(), i32> { ... }
hermes::shell_cmd!("net greet", usage = "<name>", args = 1..=1, help = "Says hello", handler = greet);
hermes::shell_group!("net", help = "The network");     // only for its help: the group exists anyway
```

A path's words are the whole hierarchy, so a subcommand needs nothing from its parent. Since the section
has no order and nothing's stored, `kcore::shell::command` walks the table for each lookup, with the word
after `after` as its position, so help comes out sorted with no memory. `kcore::shell::parse` takes `"..."`,
`'...'` and `\`, in place. `kcore::shell::editor` has arrows, Home, End, Delete, Ctrl-A/E/B/F/D/K/U/W/L/C/P/N,
history of what's run with the line being typed kept as a draft, and tab completion that adds what's
certain, then lists what's left. It treats input as hostile: any byte sequence just leaves a line of
printable ASCII, and anything else, including UTF-8, is dropped. These are held to a naive model under
random keys, and each to a model terminal that fails on any sequence it doesn't expect.

**Sharing the console.** The console has one path out now, and with the shell on, everything printed
goes between `Overlay::begin_output` and `end_output`, under the masked interrupts that printing always
had. So when anything is printed, the prompt and half-typed line come off the screen, the output goes out,
and once it's ended a line they go back with the cursor where it was. A key pressed while someone's
partial line is unfinished moves to a new line, as otherwise the echo would land in it. A command's output
goes out by the line, so nothing can get into it. `println!`, logging, user mode's writes and a driver's all
go this way. The cost is that each key's echo, including redrawing a recalled line, has interrupts masked
for as long as it takes to send, as any `println!` does.

**What's not protected.** There is no login. Whoever can reach the serial port can run every command in
the image, as the kernel. So `kernel reboot`, `fs write/rm/mkdir` and `module load/unload` each need a symbol
of their own, and are off even with the shell on. `module load` takes any file, and nothing checks who
built it (§7.9), so with that on, the serial port is a way to run code in the kernel. `device suspend` is on
with the shell, and can put anything to sleep that has a power callback. `fs cat` and file names have
control characters replaced, so that a file can't reprogram a terminal; but nothing limits how much anyone
can run or how long it takes, and there's no way to stop a command that's running.

| Command | Needs |
|---|---|
| `help` | The shell |
| `kernel threads`, `kernel uptime` | `CONFIG_SHELL_CMD_KERNEL`, on with the shell |
| `kernel heap` | and `CONFIG_HEAP` |
| `kernel reboot warm\|cold` | `CONFIG_SHELL_CMD_REBOOT`, by choice |
| `irq stats`, `telemetry dump` | `CONFIG_TELEMETRY` |
| `device list`, `device suspend\|resume` | `CONFIG_SHELL_CMD_DEVICE`; the last two also `CONFIG_PM` |
| `pm state` | `CONFIG_PM` |
| `log level` | `CONFIG_LOG` |
| `fs ls\|cat` | `CONFIG_FILE_SYSTEM` |
| `fs write\|rm\|mkdir` | `CONFIG_SHELL_CMD_FS_WRITE`, by choice |
| `module list` | `CONFIG_LOADER` |
| `module load\|unload` | `CONFIG_SHELL_CMD_MODULE_LOAD`, by choice |
| `service list` | `CONFIG_USERSPACE` |

**NVS.** `kcore::storage::nvs`, a store of `u16` keys to byte values over any `Flash`, on the plan of
Zephyr's: a ring of erase blocks, values growing up from a header and fixed-size slots growing down from the
end, the slot's checksum being the moment of commitment. Each piece of flash is programmed once between
erases, so it needs no overwriting, which some flash with error correction couldn't do. It keeps nothing in
RAM but where it's writing. A bitmap is lent to it, and limits which keys there can be: 8 KiB is all of them.

When the newest sector fills, the next is opened, what's live in the oldest is copied in, a `GcDone` slot
says so, and the oldest is erased. So each sector gets its turn, static values move along with the rest,
and erase counts stay within one of each other, which is tested. The store's module comment has a table of
what each moment of power loss leaves, and what mounting does about it. Here's what isn't in Zephyr's:

- A value is checked on reading, and copied as it stands, with its old checksum, by collection, so a value
  that's gone bad stays an error rather than becoming a good-looking wrong one.
- A torn slot gets a `Skip` written after it when writing next goes on. So a bad slot followed by a
  good one that isn't `Skip` can't have come from losing power, and it's reported as damage: a read that has
  to look past it gets `Corrupt`, since it might have held the newest value. Likewise a missing sector, by
  sequence numbers that have to be contiguous. Damage is forgotten when collection passes it, with what
  was older than it gone, because it can't be told apart from what's stale.
- A write leaves room for a deletion, so a store that's full can always get out of it. A write the store
  can't make after going round the ring is remembered, until something changes, so that retrying doesn't
  wear the flash out for nothing.

**How it's tested against losing power.** `PowerFlash` keeps to flash's rules, panics on anything being
programmed twice, and can die in any operation with none of it done, the first half, all but a torn last
unit with random bits, or all of it; or for an erase, part of it erased, or noise. A workload of 250 steps goes
round the ring several times. For each write and erase in it in turn, and each of those four ways:

1. Remount, and check everything promised is there and right. What was in flight has to be old or new, and
   it mustn't look like damage.
2. Remount again, and it mustn't have changed its mind.
3. Lose power again at every operation of the recovery, four ways, and check the same.
4. Go on, right round the ring, and check.
5. Lose power again at each operation of the next few writes, which is what reaches `Skip`, and check.

That's on 4 sectors written a byte or a word at a time, 3 sectors with 16-byte writes, and the fewest there
can be, 2. `bazel test //kernel/kcore:kcore_test --test_output=all --test_arg=--nocapture` prints the numbers. It's the fifth step's depth that makes this
worthwhile: the bug it found needed two losses of power in a row. Crashes one after another at random go
further, from a store well used. Damage is random bit flips, whole sectors of garbage and slots with good
checksums and mad contents, where whatever's read has to be something that key once held, or an error.

**Flash map.** `fixed-partitions` as Zephyr has it, with `label` and `read-only`, gives
`hermes_dt::flash_map::PARTITIONS`. Overlaps, part of an erase block, going past the end and a name used
twice stop the build. `flash_map::open` gives a `Partition`, in `kcore`, which is a `Flash` that can't reach
outside itself, and a device's operations take its lock, as a chip being programmed doesn't read as memory.
`hermes,sim-flash` is flash in RAM on every board, keeping to the rules, and with `retained`, in retained RAM.

**Settings.** `kcore::settings` for keys and storage forms, `settings` in the kernel for the rest:

```rust
hermes::settings_handler!("net", set = net_set, commit = net_commit, export = net_export);

settings::use_nvs("storage")?;                         // or use_file("/sd/SETTINGS.LOG")
settings::load()?;                                     // each to the handler with the longest name
settings::save_one("net/ip/addr", b"10.0.0.1")?;
```

On NVS a setting is one value, with its key in it, so saving can't come apart, and numbers are handed out by
walking what's there. A file is a log with a checksum on each record, rewritten when it's too long, and it's
only as safe as FAT: see §16. Handlers run under the lock, and calling back in gets `InHandler`.

**Does flash survive a reset under QEMU?** Yes, checked by `tests/services:settings_reset_pflash`, across two
warm resets and a cold one, on all three boards that have CFI flash. An SD card's file does too. The boards
with no flash QEMU can give, `qemu_x86_64`, `qemu_cortex_m3` and `native_sim`, are tested on flash in
retained RAM, which survives only the warm ones, and the test says so. None of this is a power cycle. QEMU's
reset leaves flash exactly as it was, so what losing power does to flash has only been tested on the
host's model of it.

### 7.18 Services and libraries

What Zephyr has in `subsys/` and `lib/` for applications to build on. Each is off by default in Kconfig,
or is plain code in `kcore` and free if not called.

| | Modelled on | Kconfig | Without threads | From user mode | From an interrupt handler |
|---|---|---|---|---|---|
| `hermes::zbus` | `subsys/zbus` | `ZBUS` | Not there | Publish and read by handle | With `NoWait`, which it's always taken as |
| `hermes::task_wdt` | `subsys/task_wdt` | `TASK_WDT` | Not there | No | `feed`, `delete` and callbacks |
| `hermes::smf` | `lib/smf` | Free | Yes | Not yet | It's plain code, so as the caller likes |
| `hermes::poll` | `kernel/poll.c` | `POLL` | Polled | No | With `NoWait`; signals can be raised |
| `hermes::buf` | `lib/utils/ring_buffer.c`, `lib/os/{spsc,mpsc}_pbuf.c` | Free | Yes | Plain code, in its own memory | Inside a `SpinLock` |
| `hermes::random` | `subsys/random` | Free | Yes | No | Yes |
| `hermes::crc` | `lib/crc` | Free | Yes | Not yet | Yes |
| `hermes::timing` | `subsys/timing` | Free | Yes | No | All but the first `frequency` |
| `hermes::cpu_load` | `lib/os/cpu_load` | `CPU_LOAD`, with `TELEMETRY` | Not there | No | Yes |
| `hermes::tracing` | A little of `subsys/tracing` | `TRACING` | Yes | No | Yes |

As in §7.11, rules are in `kcore`, each compared with a naive model under random operations, with
known-answer tests where a standard gives them, and blocking and hardware are in the kernel.

**zbus.** A channel is a static with a type, declared with `zbus_chan!`, naming its validator and observers.

```rust
hermes::zbus_chan!(pub ACCEL: Accel = Accel::ZERO,
    validator = in_range,
    observers = [&ON_ACCEL, &FILTER, &LOGGER],
    runtime = 1);
static ON_ACCEL: Listener<Accel> = Listener::new(|_, accel| LAST.store(accel.x)); // run by the publisher
static FILTER: Subscriber<4> = Subscriber::new();                                 // a thread is told which
static LOGGER: MsgSubscriber<Accel, 8> = MsgSubscriber::new();                    // a thread gets a copy

ACCEL.publish(&reading, Timeout::from_millis(10))?;
let latest = ACCEL.read(Timeout::Forever)?;
```

A publish validates, takes the channel's lock, copies the message and walks the observers: those declared,
in order, then those added since, oldest first. Listeners run right there, whichever thread or handler
it is, with the lock held, so they get the message as an argument and mustn't block. One observer with no
room, for as long as is left of the timeout, doesn't stop the rest, and the message still goes out, which
`ZbusError::Missed` reports. All as in Zephyr.

Three things differ, on purpose. *The lock is a `Mutex`*, so a thread waiting for a channel lends its
priority to whoever has it. Zephyr's priority boost is there to give the same protection, but it's set up
per channel and works out the highest priority of what might come. *A handler can't own a mutex*, but no
thread can run while it does, so for a handler a channel is free if no thread holds it, and otherwise
`Busy`. *Message subscribers have queues of their own*, rather than sharing a pool of clones, so that one
that's slow can't starve the others, and nothing's allocated. Its type `M` needs a `From<T>` for each
channel it observes, so a subscriber to several has an enum, and no bytes are reinterpreted.

**A publish from user mode** goes by `MemDomain::grant_zbus` and `sys::ZBUS_PUBLISH`, for types that are
`Pod`. The message is copied to the kernel stack first, so a validator sees what's going out. Observers run
in the kernel, on that thread's kernel stack, so a channel granted to user mode needs its listeners to fit
in `CONFIG_USER_KERNEL_STACK_SIZE`. Any `MsgQueue<T, N>` can be an observer, and can also be granted to the
domain, which is how a user thread gets messages. This is the first system call that holds a mutex across
something that can block, and `Thread::kill` could always stop a call partway through. So `kill` now lets go
of what a thread holds. A channel it held is left with the new message and some observers not told, which
is all right for a message any bytes will do for. A listener is another matter: whatever it was doing
stops, so a listener on a channel granted to a thread that can be killed shouldn't lock anything itself.

**The task watchdog** has channels, each with a handle, a deadline and a callback, in one table, and one
kernel timer set for the next deadline, which also takes one of `CONFIG_MAX_TIMERS`. A feed only moves its
deadline: if the timer goes off with nothing due, it looks and sets itself again. A missed channel gets its
callback, in the timer's interrupt, or without one a cold reset. It then stays quiet until it's fed or
deleted, and the others are still timed. Zephyr's timer stops at that point, until the next feed from any
channel. With a hardware watchdog behind it (`HwWatchdog`, passed to `init`), the timer feeds it every
`CONFIG_TASK_WDT_MIN_TIMEOUT` ms and tasks' feeds do too, unless a channel is late. So what resets the machine
when the timer itself has stopped, or when a callback does nothing about a late channel, is the hardware. A
handle has a generation in it, as a thread can outlive its channel, and feeding a dead one would otherwise
keep alive whoever got that slot next.

**State machines** are as in `kcore::smf`'s description, with Zephyr's execution order, its ancestor and
initial-transition options always on. A state is a static with functions in it, and `Smf<C>` holds the
machine and your context, so an action gets `&mut Smf<C>` and it's all safe code. The one difference is an
entry action that changes state partway down a chain of entries: Zephyr then goes on entering what's left of
the old target, and here that chain stops.

**Polling and the one-list rule.** §4 says a thread is on one wait list at most, since a list's links are an
array indexed by thread. So a polling thread is on no list: it blocks as a sleeping thread does, on its
timeout. What it's waiting for goes in a table of `CONFIG_POLL_MAX_REGISTERED` entries, shared by all
threads, each an object's address, a thread, and a mask. Objects need no new fields, and in the wrong
direction no pointer into a stack. A `give`, a `put` into a ring, an event post or a signal looks in the
table, only if it wasn't handed straight to a thread waiting directly, finds everyone it's enough for, and
removes all those threads' entries as it wakes them. It costs one comparison while no one's polling, and a
walk of the table with interrupts masked otherwise.

A wake means *look*, as nothing's handed over. So a timeout needs no special handling: the thread clears its
own entries when it runs, and until then a further wake finds it isn't blocked and does nothing. Nor do
direct waiters: they come first, as they always did. A thread woken for something that's already gone waits
again, for what's left of its time, where Zephyr comes back to report nothing. It can still lose a race
between returning and its `NoWait` take, so callers go round again, as in Zephyr. Having a registration for a
ring means that it was empty, and the first message into it takes the registration away, so a waiting writer
being let in by a `get` or a `purge` can't be something a poller has to hear about.

The table fills up only if too much is being polled at once, which is `PollError::TooMany` with nothing
changed, and it can be looked at without being waited on regardless. There's no system call for it, so
a thread in a poll can't be killed.

**Buffers.** `RingBuffer<N>` has `ring_buf`'s two ways in: copying, and claiming memory to work on in place.
`ItemRing<N>` is its item mode. `MpscPbuf<N>` holds packets all in one piece, in the order reserved,
which are filled in with nothing masked, so a handler can have its own go in the meantime, and only the
consumer waits for the oldest. `Mode::Overwrite` drops the oldest committed ones for room, unless something
in use is in the way, which it works out first so as to lose nothing for nothing. `SpscPbuf<N>` is that with
one reservation at a time. They all take `&mut self`, and `SpinLock<RingBuffer<N>>` does the masking, so
nothing here is lock-free, and `SpscPbuf` can't sit in memory shared with another core, as Zephyr's can.
`kcore::log::queue` keeps its bytes in a `RingBuffer` now, having had the same arithmetic. `sync::ring::Ring`
stays apart: it holds values of any type rather than bytes, including `MaybeUninit`.

**Random numbers.** `hermes::random::{u32, fill}` are xoshiro128++, **which isn't cryptographic**, as with the
few words it takes to recover the state, everything before and after can be worked out. That's the case
whatever seeds it. `set_seed_source` takes a function, and otherwise it's the cycle counter and the clock,
which on the simulator are the same each run. `seed_quality()` says which it got, and doesn't claim more.
Keys and nonces come from `hermes::crypto::rng` instead, with `CONFIG_CSPRNG` (§7.37), which refuses to give
anything without a real source.

**Timing.** `hermes::timing` reads `Arch::cycle_count`, and works out frequencies against the kernel's clock.
Cortex-M's counter is the DWT's `CYCCNT`, and QEMU's M3 hasn't got one: on it `DEMCR` and the DWT read as
zero and ignore writes, with no fault, which was checked rather than assumed. So `timing` looks at whether the
counter moves, and if it doesn't, uses SysTick, whose ticks and current count are also one clock
cycle apart. `Arch::cycle_count` itself stays zero on QEMU's M3.

**CPU load** is `kcore::cpu_load` over telemetry's count of the idle thread's ticks, so the rest is busy,
with interrupts counted as whoever they interrupted, and anything shorter than a tick unseen.

**Tracing** adds 12-byte records to a ring from the switch and interrupt paths, the newest pushing out
the oldest, with the time from `timing`. `Record::from_bytes` decodes them. Zephyr's CTF, with a decoder on the host and more of the
kernel hooked, came later: §7.76.

### 7.19 The M profile of 32-bit Arm

| Board | Rust target | QEMU machine | Memory protection | Timer | RAM |
|---|---|---|---|---|---|
| `qemu_cortex_m0` | `thumbv6m-none-eabi` | `microbit` | none | nRF51 TIMER0 | 16 KiB |
| `qemu_cortex_m3` | `thumbv7m-none-eabi` | `mps2-an385` | PMSAv7, 8 regions | SysTick, 25 MHz | 4 MiB |
| `qemu_cortex_m4` | `thumbv7em-none-eabi` | `mps2-an386` | PMSAv7, 8 regions | SysTick, 25 MHz | 4 MiB |
| `qemu_cortex_m4f` | `thumbv7em-none-eabihf` | `mps2-an386` | PMSAv7, 8 regions | SysTick, 25 MHz | 4 MiB |
| `qemu_cortex_m7` | `thumbv7em-none-eabi` | `mps2-an500` | PMSAv7, 16 regions | SysTick, 25 MHz | 4 MiB |
| `qemu_cortex_m33` | `thumbv8m.main-none-eabi` | `mps2-an505` | PMSAv8, 8 regions | SysTick, 20 MHz | 4 MiB |
| `qemu_cortex_m55` | `thumbv8m.main-none-eabi` | `mps3-an547` | PMSAv8, 16 regions | SysTick, 32 MHz | 4 MiB |

All of these are one port, `arch/arm32`, with the exception of Armv6-M, which has too little in
common with the others to share its assembly, and is in a file of its own. `arch/Kconfig` has a symbol
for each core and architecture, and the platform says which target that is, which is how the port's
own crate knows: it builds before any Kconfig is resolved. Boards are in `_ARM32_M_BOARDS`.

**Armv8-M stays in Secure state**, where it resets, with the SAU off and nothing Non-secure anywhere.
Everything is used at its Secure alias, the address with bit 28 set: the image at `0x10000000`, RAM at
`0x38000000` on the AN505 and `0x31000000` on the AN547, peripherals at `0x5...`. The MPCs and PPCs in
front of them reset to Secure only, so need no setting up, and every banked register the kernel
touches is the Secure one. The interrupts start at 32 on the AN505 and 33 on the AN547, and the vector
table has 128 lines, so 1 KiB alignment; `CONFIG_NUM_IRQS` has to be past the machine's last line, as
SysTick takes the kernel's last number, which is 129 on the AN547. The image has to fit in the 512 KiB ITCM on the AN547, where the CPU starts.

**The Armv8-M MPU** (`drivers/src/memprot/armv8m_mpu.rs`) takes one register per region, of any size to
32 bytes, so nothing is rounded up, unlike PMSAv7. Overlapping regions are a fault there, rather than
the higher one winning, which `RegionSet::add` already rules out for a domain.

**Stack limits.** On Armv8-M, `Arch::set_stack_limit` sets PSPLIM to a thread's stack, just above its
canary, on each switch, and running off it is a UsageFault there and then, rather than whatever it
goes on to break. User threads have none, as the MPU stops them on the user stack, and the same
register would have to serve the kernel stack too. MSPLIM is set to the boot stack, then the interrupt
stack. The switch frame itself is written by software, which the limit doesn't check, and is what the
canary is still for.

**Floating point**, on `qemu_cortex_m4f`, and on Armv8-M as `qemu_cortex_m33f` and `qemu_cortex_m55f` (§7.55), is the first thing here that's in the ABI, so a build
either has it or doesn't: FP is on from the first instruction of `_start`. A thread has an FP context
from its first FP instruction, for the rest of its life, which the hardware tracks in CONTROL.FPCA, and
which shows up to a handler as EXC_RETURN bit 4 being clear. The hardware's exception frame then
includes room for s0-s15 and FPSCR. They aren't written until something else uses the FPU: lazy
stacking. PendSV stores EXC_RETURN in the switch frame, and only if that says there's a context, saves
s16-s31, which is an FP instruction, so also gets the lazy half written. The reverse on the way in.
A thread without a context costs one word. And a thread that has none, following one that had, gets
all of the registers cleared, or it could read the other's by starting on floating point.

User mode changes this in two ways. A system call runs on the kernel stack in a thread that has to
stay a thread with an FP context, or a switch while it's there wouldn't save s16-s31 for it. So
`__svc_entry` makes up a frame there of the same kind as user mode's, holding zeroes, and the way back
drops any lazy state of the kernel's, and puts back EXC_RETURN from user mode's frame. The other is that
user mode never gets lazy stacking. FPCCR.LSPEN is off while a thread is in user mode: the
address it would write to later is user mode's own stack pointer at the time of the exception,
whose fault would come in whichever handler first used FP, with no way of pinning it on the thread,
and so would be fatal. Done at the moment of the exception, it's the usual fault of a user stack that
doesn't work. `tests/fpu` has all of this; the short stack cases are what fail without it.

**Armv6-M** has no BASEPRI, CBZ, IT, STMDB or MPU here, which only matters to the assembly, and no
configurable faults. Priority has 2 bits and the NVIC and SHPR are word access only (which works on
every other version as well, so `nvic.rs` is shared). There's no VTOR: the table has to be at 0, where the
linker script puts it. There's no user mode: with no memory protection in its devicetree, `SRAM_REGION_PERMISSIONS` is off, which leaves out memory protection and
`CONFIG_USERSPACE` with it. `core` has no read-modify-write atomics on this target, so
`hermes_arch_api::atomic` provides them, by masking interrupts, as traits to import where they're used
(`#[cfg(not(target_has_atomic = "ptr"))] use hermes_arch_api::atomic::*;`). `tests/kernel/atomics` tests
that for real, by having QEMU put each instruction in a block of its own, as it only looks for interrupts
between them: it fails without the masking, and passes on any host speed. Real nRF51s have no SysTick,
though QEMU's M0 does, so the timer is TIMER0, in `drivers/src/timer/nrf_timer.rs`. Kconfig's defaults
fit 16 KiB of RAM when `SMALL_RAM`, as `ARMV6_M_ARMV8_M_BASELINE` selects: stacks, 12 threads and 33 lines.

### 7.20 The A and R profiles of 32-bit Arm

`arch/arm32` has a module per profile. `cortex_ar.rs` is what A and R share, and `cortex_a.rs` and
`cortex_r.rs` are how each boots and resets.

| Board | Rust target | QEMU machine | Interrupts / timer | Console | Memory protection |
|---|---|---|---|---|---|
| `qemu_cortex_a15`, `qemu_cortex_a7` | `armv7a-none-eabi` | `virt,gic-version=2,highmem=off` | GICv2 / generic timer | PL011 | `memprot/armv7a_mmu.rs` |
| `qemu_cortex_a15f` | `armv7a-none-eabihf` | the same | the same | PL011 | the same |
| `qemu_cortex_a9` | `armv7a-none-eabi` | `vexpress-a9` | GICv1 / global timer | PL011 | the same |
| `qemu_cortex_r52` | `armv7r-none-eabi` | `mps3-an536` | GICv3 / generic timer | CMSDK UART | `memprot/pmsav8r_mpu.rs` |

**Arm state.** Both targets generate it, and nothing gains from Thumb here: vectors are Arm by default,
and modules are too, as `Machine::Arm` in `kcore::elf`, linked at zero like Thumb's. The build says
which it is with `--cfg=arm_state`, as stable Rust doesn't.

**Modes.** The kernel and its threads run in SVC mode, on `sp_svc`, like arm64's EL1h. IRQ goes straight
to the SVC stack with `srs`, so IRQ mode's stack isn't used. Handlers run on the interrupt stack, still
in SVC mode. A user thread runs in USR mode, with `sp_svc` at the top of its kernel stack, which is what
makes this the same as arm64: `set_kernel_stack` has nothing to do. `sp_usr` and `lr_usr` are saved in each
trap frame, as all user threads share them. Undefined instructions and aborts never return, so UND and ABT
have no stacks: they drop to SVC mode, on the thread's kernel stack from user mode, or the interrupt
stack from the kernel, and report.

**Floating point** is eager, and only with `eabihf`: d0-d7, d16-d31 and FPSCR in every trap frame, and d8-d15
and FPSCR at every switch. That costs 200 bytes of every thread's stack per trap in progress. A new user
thread starts with all of them clear. On soft-float boards the FPU stays off, and using it faults.

**The MMU** uses short-descriptor tables, as an A9 has nothing else, and they don't fit
`kcore::pagetable::Pool`: the root is 16 KiB of 32-bit entries, with 1 KiB tables below. So
`kcore::short_descriptor` is a second pool, with the same copy-on-write owners, and `memprot/mmu.rs` builds
maps through the `PageTables` trait, whichever it's using. Sections are 1 MiB, pages 4 KiB. PXN isn't used,
as an A9 hasn't got it: the kernel could execute what's user code, which it means to anyway. The window of
devices is the two `reg` entries of the MMU's node.

**Why the caches are on**, on a port that otherwise leaves them to someone else: with `SCTLR.C` clear, or the
MMU off, memory is non-cacheable or Strongly-ordered, and it's then Shareable whatever the tables say. An
exclusive access there depends on a global monitor in the system, which many don't have. So RAM is Normal
write-back and non-shareable, which needs only the CPU's own monitor, and which an A9 caches without
`ACTLR.SMP`. That in turn needs the data cache invalidated at boot, which an A9 doesn't do by itself, and page
tables cleaned to memory, since walks are set to not look in the caches. **QEMU can show none of this**: it
has no caches, and its exclusives always work. So all of it is unverified, as is `sync_icache` and the
`clrex` on each trap return and switch.

**GICv2** is `intc/gicv2.rs`, sharing `intc/gic.rs` with GICv3, and depending on no architecture. Its soft
line is an SPI named by the devicetree, as whether an SGI can be masked is up to the implementation, and on
QEMU it can't, which `irq_storm` found. An SPI's target comes from the GIC, which with one CPU changes nothing,
so nothing here has tested that either.

**The A9** has a global timer, 64 bits with a comparator, which is what a tickless kernel wants, rather than
the 32-bit private timer or an SP804. Its reset and power off go to the motherboard's system controller. Those
requests take effect later, so it waits on the status register, and only a refusal counts as failure.

**The R52** starts at EL2, in Hyp mode, and boots to EL1 after giving it the timer and implementation's
registers. Its MPU takes base and limit, so a region needs one register, but overlapping regions fault
any access to where they overlap: so all are turned off before any is turned on. The kernel runs by the
background region, so like Cortex-M it isn't protected from itself, and null is readable to it. `mps3-an536`
has no way to reset that could be found, so `Arch::reset` ends the image with a failure, and `tests/pm:reboot`
leaves it out.

Hardware testing is optional, at L3 (§10). Because all board facts live in the registry, a
physical board differs from a QEMU board only in its runner (flash and serial capture instead of
QEMU). The test format stays identical.

### 7.21 AArch64: exception levels, hard float and other machines

The kernel always runs at EL1, however the machine started it. One image works at any level, as
`_start` reads `CurrentEL` and leaves whatever it finds.

| Started at | Example board | Boot code does | Reset and power off |
|---|---|---|---|
| EL1 | `qemu_arm64` | Nothing extra | PSCI by `hvc`, answered by QEMU |
| EL2 | `qemu_arm64_el2` | `HCR_EL2.RW`, no FP or timer traps, `ICC_SRE_EL2` | PSCI by `smc`, answered by QEMU, as it says in its devicetree |
| EL3 | `qemu_arm64_el3` | Non-secure below, gives the GIC's lines to the non-secure world, on through EL2 if there is one | QEMU's PSCI is off (no `psci` node with `secure=on`): `smc` to a monitor of about 20 instructions left at EL3, which uses the machine's secure-only PL061, as TF-A would |
| EL3 or EL2 | `qemu_raspi3b` | As above, with no GIC | No PSCI: the BCM2835's power manager |

Without a monitor to answer at EL3, `reset` and `power_off` end the image with a failure, by
`Arch`'s rule against pretending.

**Hard float** is `qemu_arm64_fp`, on `aarch64-unknown-none`. The target's precompiled `core` uses vector
registers, and so does whatever else the compiler likes, so kernel code and interrupt handlers do
too: no code can be assumed to leave them alone.

- `CPACR_EL1.FPEN` is off until something uses FP, which traps to `__fp_take`.
- Thread-level code has its own save area, at the top of its kernel stack. A switch saves the owner's
  registers there, right away: nothing's owed to a thread once it's gone, whose stack may be reused.
- A user thread has a second area below that, so a system call's FP use is separate from user
  mode's, and `svc` keeps every FP register, as inline assembly thinks it does. Both areas start as
  zeros, and a thread only ever gets a whole area, so nothing gets to user mode from elsewhere.
- Interrupt handlers have no saved state. On first use they send the owner's registers to its area,
  and start from nothing: they can't be interrupted, and don't outlast their interrupt. To make that
  last true of what they call, a switch asked for during `hermes_irq_exit` is held back to the end
  of `__irq_entry`, where no Rust is left to have kept something in `d8`-`d15` across the switch.

Stacks are larger on that board by `FPU`, which an arm64 board with FP registers sets. Soft float boards leave the unit off, where
a thread using it faults.

**PAN isn't used**, deliberately: SCTLR has SPAN set everywhere. PSTATE.PAN makes the kernel fault on
anything EL0 can reach, and in a domain's map that's the image's code and read-only data
too, as user mode shares those (§7.8), and the kernel runs on that map in system calls. It would need a
kernel's view of each domain, entered on every trap, and system calls to access user memory
only through something that lifts PAN; that's something for a change to how maps are built.

**Other features of `-cpu max`** that could have got in the way, and don't: BTI needs a page's GP bit,
and PAuth SCTLR's enable bits, neither set. MTE needs `mte=on` for tags at all, and `TCF` is left
alone. FEAT_LPA2 needs `TCR.DS`. SVE and SME stay trapped, and in user mode end the thread like any
other fault; those instructions aren't in anything built here, as the targets don't enable them.

**`raspi3b`** has `intc/bcm2836.rs`, for the local controller and the BCM2835's behind it, as one driver:
local lines 0-11, and `32 + n` for peripherals. Neither has priorities. Its memory map doesn't suit the
boot code's first map, with RAM and devices in the same gigabyte, so that has 2 MiB blocks there, and
`mmio-window` says where devices are. QEMU starts all four CPUs on an ELF's entry, at EL3, and
with a raw image at 0x80000 starts the first at EL2 with the others in its own spin loop: the
boot code parks any that gets to `_start` other than the first, in `wfi`.

### 7.22 Caches

`hermes::cache` is modelled on Zephyr's `sys_cache_*`, by the same words, with "invalidate" for "invd". Nothing here's a
system call: it's the kernel's, and in user mode each that isn't for anyone faults (`tests/cache:user`). Under it is
`hermes_arch_api::cache::Cache`, implemented by each port with what its CPU can do, and nothing else: the walking of ranges,
partial lines, set and way iteration and DMA sequences are in `hermes_kcore::cache`, once, so they can be tested.

**What can't be proved here.** QEMU doesn't model a cache's contents, on any board: these instructions change nothing on it.
So no test on QEMU shows coherency, and none pretends to. A test bringing data round by DMA or by self-modifying code passes
there with every line of this deleted. What's proved, and by what:

| Claim | Evidence |
|---|---|
| Ranges, partial lines, sequences for each DMA direction, stale data, neighbours, set and way coverage, level order, reset garbage | The model in `kcore::cache::model`: a write-back cache with dirty lines, evictions, speculative loads and memory behind it. Each `wrong_*` test shows a wrong sequence going wrong on it, and there's a random workload |
| `hermes::cache` as a whole, down to a port's `Cache` | `tests/cache:sim_test_bed`, on `native_sim`, whose port is that same model, with a test bed for what the CPU and a device see |
| Each instruction runs at its level, without faulting, on each board | `tests/cache:cache`, on all 23 boards |
| It faults in user mode | `tests/cache:user` |
| What the CPU says is what's read | `tests/cache:cache`, by a table of what QEMU reports, worked out by hand from the raw registers |
| Enable bits go on and off, and as boot leaves them | `tests/cache:cache`, `:boot` and `:off`, reading SCTLR and CR0 itself, not through the port. M7 and M55: nothing to read, see below |
| The order of barriers, the order of boot's steps, `sync_icache` | Nothing can. These follow the architecture's manuals, and CMSIS on the M profile, by reading. Mutations of them survive, so there aren't any |

**Ports.**

| CPU | Line size from | Geometry from | Range ops | All | On and off | `sync_icache` |
|---|---|---|---|---|---|---|
| AArch64 | CTR_EL0 | CLIDR_EL1, CCSIDR_EL1, FEAT_CCIDX if ID_AA64MMFR2 says | `dc cvac/ivac/civac`, `ic ivau` | `dc csw/isw/cisw` by level, `ic iallu` | SCTLR_EL1.C, I | `dc cvau`, `dsb`, `ic ivau`, `dsb`, `isb`, each by its own line length, each left out if CTR's IDC, DIC say so |
| Armv7-A, Armv8-R | CTR | CLIDR, CCSIDR | DCCMVAC, DCIMVAC, DCCIMVAC, ICIMVAU, BPIALL | DCCSW, DCISW, DCCISW by level, ICIALLU | SCTLR.C, I | DCCMVAU, `dsb`, ICIMVAU, BPIALL, `dsb`, `isb` |
| M7, M55 | CTR | CCSIDR, whatever CLIDR says | SCB: DCCMVAC, DCIMVAC, DCCIMVAC, ICIMVAU | SCB: DCCSW, DCISW, DCCISW, ICIALLU | CCR.DC, IC, by `Cpu::init` | SCB: DCCMVAU, `dsb`, ICIMVAU, BPIALL, `dsb`, `isb` |
| M0, M3, M4, M33 | none: 0 | none | nothing | nothing | none: `None` | `dsb`, `isb` |
| x86-64 | CPUID.1 | CPUID leaf 4, or AMD's 0x8000001D | `clflushopt` or `clflush`, whatever's asked | `wbinvd`, whatever's asked | CR0.CD and NW, one bit for all caches | nothing but a compiler barrier: hardware notices, and the jump to it is what's asked for |
| RISC-V | `CONFIG_DCACHE_LINE_SIZE`, as nothing says | none | `cbo.clean/inval/flush` with `CONFIG_RISCV_ZICBOM`, or nothing | Zicbom through all of RAM, or nothing | no such thing: `None` | `fence.i` |
| `native_sim` | model: 64 | model: 16 sets, 2 ways | model | model, by set and way | model | nothing: this is a real host |

**Boot.** What a real CPU can have in its caches at reset isn't defined: lines may be marked valid and dirty, to be read as they
are and written back over memory, so caches are invalidated before they go on, with no exceptions for a CPU where it
happens by itself at reset, as that's optional on an R52 by a pin, and since a boot might not start at reset.

- AArch64 had none of this: `_start` turned M, C and I on with nothing invalidated. It now does SCTLR off, `ic iallu`,
  `tlbi vmalle1`, every data level to CLIDR's level of coherence, at EL1 however it got there.
- Armv7-A invalidated only level 1. It now does all levels to the level of coherence, by the same routine.
- Cortex-R52 relied on the core doing it. It now does SCTLR off, ICIALLU, BPIALL and all levels too.
- M7 and M55 had nothing. `Cpu::init` turns them on, by CMSIS's sequences, after `.data` and `.bss` have gone to memory directly.
- x86-64 took CR0's CD and NW as firmware left them. It now clears them: reset sets them, and SeaBIOS hides whether this works.

Everything here relies on a loader having written the image back to memory before entry, as every boot protocol says.

**Disabling.** A dirty line is the only true copy, so from the moment C clears until it's been written back, a load
reads something old, and a store is overwritten. The stack counts. So `data_disable` is one piece of inline assembly on Arm:
bit off, each set and way, with no load or store, and interrupts masked around it. `__dcache_by_set_way` is the routine
for that and for boot, in assembly, as these are the two places where Rust can't run. It's not from kcore, and
it isn't checked by anything but having run: a mistake there would show only on real hardware.

**Invalidating everything.** `data_invalidate_all` with caches on writes back too. Losing what's in them would lose every
thread's stack, so "invalidate" can't mean that, in a safe function. With them off, it's real.

**Line size at compile time.** `CONFIG_DCACHE_LINE_SIZE` is only an upper bound for alignment, and for what RISC-V has no way to
report. What's used for walking is what hardware says. A test on each board has the one no less than the other.

**DMA.** What the DMA layer needs:

- `dma_is_coherent()`: the board's `CONFIG_DMA_COHERENT`, on by default for x86-64, RISC-V, and with no data cache. `dma_needs_maintenance()`
  says whether the two below do anything here.
- `dma_sync_for_device(address, size, direction) -> Result<(), SharedCacheLine>` before giving it to a device.
- `unsafe dma_sync_for_cpu(address, size, direction) -> Result<(), SharedCacheLine>` when it's back, and before looking at it.
- `DmaAligned<T>`, `dma_align()`, `dma_range_is_exclusive()` for buffers that share no line.

| Direction | For the device | For the CPU |
|---|---|---|
| `ToDevice` | clean: what's only in the cache has to reach memory | nothing: the device hasn't changed it |
| `FromDevice` | clean and invalidate: nothing dirty can be evicted on top of what it writes, and what it doesn't get round to writing is what the CPU last wrote | invalidate: the CPU may load any line at any moment, so old contents can be back |
| `Bidirectional` | as `FromDevice` | as `FromDevice` |

**Partial lines.** `data_invalidate_range` takes any range. What it does at a line only partly in the range decides whether
a neighbour's data survives: it's cleaned and invalidated, and only lines wholly in the range are dropped. "Wholly" is by the write-back
granule (CTR's CWG), not the line, since with lines of 32 bytes and a level beyond with 64, dropping a line of the first drops a line of the second that has 32
more bytes of someone else's. Rounding out loses the neighbour. Rounding in leaves the range's ends stale. Both are tests of what goes wrong.

That keeps a neighbour's data, but can't make a transfer right. If a neighbour is used during it, the line's back in the
cache with the old contents of the buffer's part of it, and on leaving, one or the other gets overwritten. There's no sequence for that (`a_neighbour_written_during_the_transfer_can_not_come_out_right`).
So where a device writes the buffer and it isn't exclusive, `dma_sync_*` return `SharedCacheLine`, and do nothing, rather than corrupt data sometimes.

**Limits.**

- Nothing's been run on real hardware. Nothing about a real cache working has been shown outside of the model, and the model is what was understood of the architecture, not the architecture.
- QEMU's M7 and M55 have registers but no cache: CLIDR and CCSIDR read as 0, and CCR ignores DC and IC. So there, turning a cache on shows nothing, the geometry read is one line of 16 bytes, M7's CTR says lines of one word, and on those `data_is_enabled()` is `Some(false)`, as it should be if CCR says so. A test holds to that, so as to notice if QEMU changes. Real ones say otherwise.
- x86-64 on QEMU: the default CPU has neither CPUID leaf, so geometry is `None`, and `wbinvd` at CPL 3 doesn't fault on QEMU 10.1, as it should. It's left out of `tests/cache:user`. `Skylake-Server` and `EPYC` are tested for geometry and `clflushopt`.
- x86 has no invalidate-only by address: all three range functions are `clflush`, which writes back. That's no use for a non-coherent device, of which there are none in the design of x86-64. `clean` isn't `clwb`.
- `id_aa64mmfr2_el1.CCIDX` is 0 on every CPU QEMU has, including `max`, so that path in `__dcache_by_set_way` hasn't run. Its decoding has, in kcore.
- `CTR_EL0.IDC`, `DIC` are only set on `-cpu max`, so `sync_icache` skips `dc cvau` and `ic ivau` there and only there.
- Outer caches that aren't architected, such as a PL310 on an A9, aren't touched. `vexpress-a9` on QEMU doesn't have one to see.
- CPUs are one to a kernel, so `ic iallu`, set and way, `fence.i` and so on act on this CPU alone. Set and way maintenance is never right with other CPUs running on those caches.
- `CONFIG_DMA_COHERENT` is per board. A real board with some devices coherent and others not would need it per device, by the devicetree's `dma-coherent`, which this doesn't read. It's off by default on Arm boards with a cache, though QEMU can't tell the difference.
- Zicbom's block size is `CONFIG_DCACHE_LINE_SIZE`, and it's for a board to get that right. `CONFIG_RISCV_ZICBOM` on a core without it faults at the first maintenance, and nothing detects that. A core without it has no maintenance at all, and `-cpu rv64,zicbom=false` shows the rest of the API running without one (`tests/cache:no_zicbom_*`).
- Whole-cache operations on RISC-V go by address through the RAM the devicetree says there is, so anything cacheable elsewhere is missed, and on 64 MiB that's a million instructions.

### 7.23 Virtual memory by pages, demand paging, and RISC-V in supervisor mode

Everything in §7.8 is identity mapped, by maps that are built whole and swapped whole. This adds, for boards
with an MMU, memory that isn't: `hermes::mm`, in the spirit of Zephyr's `kernel/mmu.c` and `kernel/mm.h`, and on
top of it demand paging. `CONFIG_MM` and `CONFIG_DEMAND_PAGING` depend on an MMU driver, and Kconfig's check that what
was asked for took effect turns asking on an MPU board into a build error. All of it costs nothing when it's off.

**Windows.** The addresses are in a *window* above everything identity mapped: `CONFIG_MM_VIRT_BASE`, then
`CONFIG_MM_VIRT_PAGES` for the kernel, then `CONFIG_MM_USER_VIRT_PAGES` for domains. A window's tables hang off a
root of their own that no hardware is pointed at, and real roots get copies of its root entries, so:

- Each page has **one** entry, however many maps show it. That's where accessed and dirty bits land, so
  there's nothing to reconcile, and there's one thing to change.
- The tables outlive a rebuild of any real root, by being in owners of their own: a domain changing its regions
  or the kernel changing what it can run doesn't touch them.
- The kernel's part is on every map, as anything the kernel runs may reach it, on whatever domain's map is active.
- Each domain's part is on its own maps only, so another domain's pages aren't even there to protect.

Pure logic is in `kcore::pagetable::PageTables` (`prepare_window`, `share_window`, `read_page`, `write_page`), for
`Pool` and `ShortPool`, tested against a model. Tables below the window's first level go back to the pool when
they empty, and a driver hears of every write through `TableSink` as it happens, so a new table is visible to walks
before what links to it, which on Armv7-A means cleaning it (walks don't look in the cache, §7.20).

Runtime changes, by architecture:

| | Before replacing a live entry | Per page | When a table went too |
|---|---|---|---|
| arm64 | Just write it, for what the page allows and what's noted of its use. For another kind of memory, break-before-make: zero, `dsb ishst`, `tlbi vae1` (`vae1is` with SMP), `dsb`, `isb` (§7.80) | `tlbi vae1` | The same: all levels |
| Armv7-A | The same, with `TLBIMVA` and `BPIALL` (`TLBIMVAIS`, `BPIALLIS`), entries cleaned | `TLBIMVA` | Never goes: only one level below the root |
| x86_64 | Just write it | `invlpg` | `invlpg` includes the walk caches |
| Sv39/Sv32 | Just write it | `sfence.vma addr` | `sfence.vma`, as by address only promises leaves |

An invalid entry can be cached by a RISC-V implementation, so `sfence.vma` follows making a page valid as well.
Nothing uses ASIDs, and a change of root flushes everything, so an inactive map can't have stale entries.

**Frames and addresses.** `CONFIG_MM_FRAMES` frames come from the top of what would have been the heap, so
from what the devicetree and linker say is left of RAM. `kcore::vmem` has the allocators and the table of mappings.
Every mapping reserves a guard page each side, never mapped. Flags are `k_mem_map`'s: `RW`, `X`, `USER`, `UNINIT`, `LOCK`,
plus `DEVICE` for `map_phys`. Writable and executable at once is refused. `map_anon_for(domain, ...)` is what `USER` is for:
it also gives the domain a region, so system calls check it like any other memory, and `protect` keeps that in step. A
domain with mappings can't be destroyed. `mm::map_stack` makes a kernel thread's stack with guard pages.

A stack overflow can't be handled on the stack it overflowed, so each trap path looks first. arm64, Armv7-A and RISC-V compare the
fault's address with the stack pointer before touching the stack, in registers it has spare (`tpidr_el1` and `sp_el0`, a
scrap of stack for ABT mode, `sscratch`), and a hit goes straight to `hermes_fatal` on the interrupt stack. On x86_64 the
CPU pushes the frame itself: that double faults, and `#DF` has its own stack by the IST.

**Demand paging.** With `CONFIG_DEMAND_PAGING`, `map_anon` pages have no frames until touched. `kcore::paging::Pager` decides
everything under the kernel lock, and hands back what takes time as a step to do with the lock released.

| State | Means |
|---|---|
| `Fresh` | Mapped, holding nothing yet: zeros on first use, unless `UNINIT` |
| `Stored` | In the backing store |
| `Resident` | In a frame, with an entry |
| `PagingIn`, `PagingOut` | Busy: a frame set aside, no entry, one thread carrying it |

Eviction is `Nru` or `Lru`, behind `eviction::Eviction`, from accessed and dirty bits. NRU clears them every
`CONFIG_DEMAND_PAGING_NRU_PERIOD` evictions, rather than from a timer, as what it picks shouldn't depend on host speed. Stores are
behind `store::PageStore`: `RamStore`, and `DiskStore` over any `BlockDevice`. `map_anon` reserves a slot for each page up front, so
going out can't fail for room. A frame is also in the kernel's identity map, which is how it's read and written while
it has no other mapping, and how DMA can reach it.

**Accessed and dirty bits**, as `Format::page_entry` and `page_track` encode them:

| | Accessed | Dirty |
|---|---|---|
| x86_64 | A, by hardware | D, by hardware |
| arm64 with FEAT_HAFDBS (`qemu_arm64_max`) | AF, by hardware, with `TCR.HA` | DBM set and AP read-only, cleared by hardware, with `TCR.HD` |
| arm64 without (`qemu_arm64` and others) | AF clear faults | The same entry faults on writing |
| Armv7-A short descriptors | No such bit: an unused page's entry is invalid, so any access faults | Mapped read-only until written |
| Sv39, Sv32 | A clear: hardware sets it (Svadu) or it faults (Svade), and either's fine | D, the same |

A fault on a resident page rewrites the entry to say what happened. There's one path for all of these, and it doesn't
need to know why it was called. If the entry already says all that, it's a stale TLB entry, worth one flush; the second time in a row
for the same thread and address, on a CPU that has flushed since anything changed (§7.80), it's reported as the fault it must be,
rather than going on for ever.

**The hard cases**, and what deals with each:

- *A fault with other threads running.* Interrupts are on and the lock is let go for anything slow, so they run.
- *A page being paged in that another thread faults on.* It's busy, so that thread sleeps until something finishes, and looks again.
  One read serves both. The same for a page on its way out: that write can't be lost, as it lands on what comes back.
- *The unmap-write race.* A victim's entry is taken away first, with its TLB entry, in one hold of the lock, and the dirty
  bit comes from the entry as it was at that last moment. Only then does anything read the frame. A clean page's frame goes at
  once; a dirty one's is held until the store has it.
- *Pinned pages and page tables.* Neither is ever a candidate. Tables aren't in frames at all, but in their static pool. A pin takes a
  page in and marks it accessed and dirty, so that it can't fault even for that, and `protect` marks one that becomes writable the same;
  the policy doesn't even clear bits on pinned pages.
  The last frame can't be pinned.
- *Faults from user mode, and during a system call.* From user mode it's the same path, held to what its mapping allows. In a
  system call a kernel-mode fault works like any other, where the kernel's copying with interrupts on. Where it copies with
  them masked (message queues, zbus, console output, futexes) it pins the buffer first, for just that long, or a user
  pointer could panic the kernel. The futex lets go of its pin before it sleeps.
- *Faults that can't wait.* With interrupts masked or in a handler, it panics, saying so, if the page is paging's at all.
- *Reentrancy from a store's drivers.* A thread moving a page that faults on a paged page would be waiting for itself. It's refused
  with a panic.
- *Killing a thread mid-page.* `thread::kill` stops a thread wherever it is, which can't be while it's moving a page or holding one of those pins:
  nothing else could finish that. It waits for it to be done.

Stacks need room for all this: `CONFIG_USER_KERNEL_STACK_SIZE` defaults higher with paging on, and kernel threads
that may fault need the same in their own stacks. At least two frames per thread that could be faulting together is needed for a
copy across a page boundary to get anywhere. Message-passing IPC doesn't take window addresses, returning `BadAddress`: the copy is
from one domain's memory to another's under the lock, on just one of their maps.

**RISC-V in supervisor mode** is `CONFIG_RISCV_S_MODE`, selected by the `riscv,sv` memprot node, on `qemu_riscv64_sv39` and
`qemu_riscv32_sv32`. The others stay as they are, in machine mode with PMP: they share the trap path, by constants
for the CSRs. `-bios none` still applies: the image starts in machine mode, and a shim of about 60 instructions gives supervisor
mode all of memory by PMP, delegates what it can with `medeleg` and `mideleg`, and `mret`s.

- The timer: machine mode's interrupt can't be delegated. `ecall` zero sets `mtimecmp` and turns on its interrupt, which when it
  fires raises the supervisor timer interrupt and turns itself off.
- Leaving: `ecall` one writes to the test device, for exit, reset and power off.
- PLIC: context 1 rather than 0. The soft line is `sip.SSIP`, and `mtime` is still read directly.
- `sstatus.SUM` is on all the time: only a window's user pages have U set on the map the kernel runs on.

Supervisor mode can never run code on a page with U set. A domain's map shows the image to user mode, whose threads are in
there, and the kernel runs its code on that map on every other port (§7.8). So here each domain has two maps: user mode's, and a
root for the kernel with the kernel's map and that domain's window. A trap from user mode arrives on user mode's map, in
`.text.trap_page`, which that map alone keeps from user mode, then loads the kernel's root straight after saving the first
registers, and goes back the same way. Nothing uses ASIDs, so that's a TLB flush each way, which QEMU can't show the cost of.

**PAN on arm64 is still off.** Reasons in §7.21 stand: the kernel runs on a domain's map, in which what it reads of the image is
reachable from EL0. RISC-V's two maps per domain would fix that, but with a root switch and TLB flush per trap and per return, for
protection against the kernel's own stray accesses on one CPU feature of one board, and every user copy needs a window as well
(`SUM` is on here, too). That's a change for its own sake, and it hasn't been made.

**Tests.** `kernel/kcore`: random changes to windows against a model on each format; Sv39 and Sv32 against an independent walk by
the privileged spec; threads interleaved at every point a real one can block, with contents carried through frames and a store,
on both tracking styles and both policies. `tests/mm`, on every MMU board: `mapping`, `paging` (and `paging_nru` on four),
`paging_user`, `paging_ram_disk`, `tracking`, the `guard_*` and `refuse_*` images that end in a named panic; `paging_disk` on real
virtio disks on four boards; `tracking_svade` with QEMU told to fault for A and D.

### 7.24 DMA

`hermes::dma` is Zephyr's `include/zephyr/drivers/dma.h`, as a trait and a safe layer above it. `dma_config`,
`dma_block_config` chains, `dma_start`, `dma_stop`, `dma_suspend`, `dma_resume`, `dma_reload`,
`dma_get_status`, `dma_request_channel` and `dma_release_channel` are methods of `DmaController`, found by a devicetree label:
`hermes::dma::get("dma0")`. Its callback is told `Event::Block`, `Event::Complete` or `Event::Error`, from the
interrupt. Nothing's compiled unless a board enables a node, which none does by default, as the overlays in `tests/dma` do.

Where things are: `hermes_kcore::dma` has what's pure, tested on the host: configurations and their validation
against what a controller says it can do, `ChannelSet`, `ChannelCore`, what goes next on a channel, the words of each
controller's registers and descriptors, and the PL330 assembler. `kcore` can't have `unsafe`, so the trait is in
`hermes_drivers::dma`, along with `Controller`, which is what's the same for every controller on top of a small
`Hardware` trait each driver implements. `hermes::dma` in the kernel has `Channel`, `Transfer` and `Scope`.

| Controller | Binding | Board | Channels | Chain | Errors that get to a callback, on QEMU |
|---|---|---|---|---|---|
| Software, a thread | `hermes,dma-emul` | Every board | As configured | A block at a time | By asking; a null address |
| ARM PL081 | `arm,pl08x` | `qemu_cortex_m33` | 4 controllers of 2 | Linked list items | None. Its model has no way |
| ARM PL330 | `arm,pl330` | `qemu_zynq_a9` | 8 | One program | A program's fault: abort line, with the channel's fault type |
| Xilinx ZDMA | `xlnx,zynqmp-dma-1.0` | `qemu_zcu102` | 2 controllers of 8 | Linear descriptors | A misaligned descriptor list, by asking |
| SiFive PDMA | `sifive,fu540-c000-pdma` | `qemu_sifive_u` | 4 | A block at a time, from the interrupt | Read and write sizes that differ |
| QEMU `edu` | `hermes,edu-pci` | `qemu_x86_64`, with `-device edu` | 1 | A block at a time, from the interrupt | None. Its model has no way |

**What `edu` is.** It's QEMU's device for teaching people to write drivers, and not a part you can buy. It's in here because it's
a real bus master, on PCI's bus mastering, with a real interrupt: it's MSI, sent to the LAPIC, on a line of its own. INTx isn't
routed. It does one thing, moving at most 4096 bytes between memory and a buffer of its own, after 100 ms of virtual time, and nothing can stop it. There's no memory-to-memory, and it has 28 bits of address.

**Ownership.** A device writes where it's told. It stays valid until a device has finished, or a device writes on whatever's there
by then. In Rust that can't rest on a destructor, since `mem::forget` is safe. So there are two safe ways, for two kinds of buffer:

- `Channel::transfer(source, dest, options) -> Result<Transfer<S, D>, Refused<S, D>>` takes what it uses by value, of a type that's
  `'static`, whose memory doesn't move with it: `&'static mut [u8]`, `&'static mut DmaAligned<[u8; N]>`, and arrays of those for scatter
  gather. `wait` and `cancel` give it back, with the channel, in `Finished`. The CPU has no way to touch it before that.
  Dropping one stops the device and waits for it. Forgetting one means a device can go on writing on memory nobody else
  can reach: a leak, and sound.
- `Channel::scope`, as `std::thread::scope`, for what's borrowed, as on a stack. What's in there can be given anything that
  outlives the scope, and however its handles end, `scope` doesn't return until the device has stopped. `Channel::copy` is that, for one.

`Refused` hands everything back, with why. `PeripheralPort`, made by an `unsafe` constructor, stands in for a device's end of
a transfer. The raw way is still there, in `DmaController`: `configure` and `reload` are `unsafe`, for what they let a device do.

`DmaController::stop` is a request: only `Status::busy` going false says the device has really finished. Everything safe waits for that.
So a device that can't be stopped, like `edu`, keeps the buffer until it's finished what it was told, and the cancel takes that
long (`tests/dma:edu`). A callback's the same, as a software controller is on a thread which can be preempted between deciding to tell
someone something and telling them. `busy` counts that too.

Nothing's got a way round `Thread::kill` on a thread inside a `scope` or a `copy`. Its stack is then free for reuse with a device
perhaps still writing on it: don't. A panic ends the system, so it's no way out of one.

**Caches.** All of this goes through `hermes::cache`. A destination has to have its lines to itself, as no sequence can make it come
out right otherwise (§7.22), so `SharedCacheLine` refuses it, with nothing having been done, including no maintenance, so
that neighbouring dirty data stays where it is. `DmaAligned<[u8; N]>` is how not to be refused, when `N` is a multiple of a line: anything less
is refused too, since it's the range that's looked at. A source can share lines. What the sequence is:

| When | Source | Destination |
|---|---|---|
| Before starting | `dma_sync_for_device(ToDevice)` | Checked, then `dma_sync_for_device(FromDevice)` |
| After `busy` goes false, or a cancel, or an error | Nothing | `dma_sync_for_cpu(FromDevice)`, before the CPU has a way to look |

Descriptors and programs go through `hermes_dma_clean`, in memory of their own, as `hermes_drivers` is below `hermes::cache`.
What proves this is on `native_sim`, as QEMU can't: the simulated controller moves bytes in real memory, and the CPU's view goes through the
model in `kcore::cache::model`, so that a sync that's missing means wrong data (`tests/dma:sim_coherency`), and mutations show that each is needed. No
hardware's been involved.

**Addresses.** `hermes_drivers::dma::device_address` is the one place a CPU's address becomes a bus master's. It's the same number
today, on every board. When there's paging, that's what changes: a chain and each safe way go through it, and only what uses the raw interface has to care.

**Chains.** A controller with hardware chains is used for those, with `Notify::AtEnd`: linked list items, descriptors, or one program. With
`Notify::EachBlock` or `cyclic`, a chain goes a block at a time, from the interrupt, even there. A status bit can't count, if two blocks finish before
anyone looks, and on QEMU they always do: its PL081 does a whole chain in one write. That's also what lets a callback stop a chain between
blocks. `suspend` is at the next block, except on a chain that the hardware's running, where only a PL08x can pause.

**The PL330's programs** come from a real assembler, in `kcore::dma::pl330`, for every instruction in the TRM but `DMAGO`, which is two words for the debug registers.
`program` makes one from a chain: `DMAMOV`s, whole bursts in a loop with both counters if it takes them, the data units left over one at
a time, barriers, then `DMASEV`. It's tested by being run, on the host, by a small interpreter of what the TRM says, and on QEMU's model. A channel's event is its number.
A program that's too long is an error: 1024 bytes each, by `CONFIG_DMA_PL330_PROGRAM_SIZE`.

**Peripherals.** Nothing on QEMU connects a peripheral's request line to a DMA controller, on any board here. So the asynchronous UART and
the PL022's interrupt path (§7.32) don't use DMA, as that would be faking pacing. Exactly what was tried, by reading the models and running what could be:

| What | Finding |
|---|---|
| PL081 `flow` 1, 2 | `req_single` and `req_burst` are never set. Its soft-request registers aren't implemented, and it has no GPIO inputs. So it just sits, which `a_transfer_a_peripheral_paces_never_moves_as_nothing_asks_it_to` holds to. `flow` 4 and up is `hw_error`, which ends QEMU, so `configuration` doesn't make it |
| PL330 `DMAWFP`, `DMALDP`, `DMASTP` | Run, with its request lines not connected on a Zynq, so they're never asked to wait. A real transfer to and from the second Cadence UART's FIFO in loopback, which comes back right (`to_and_from_the_fifo_of_a_real_peripheral`). Unpaced, and limited to what fits the FIFO, 16 bytes on QEMU's model: past that, it's lost |
| ZDMA | Its `FCI` flow control is a register and nothing else. Mode with a fixed address writes a bus width at a time, not a data unit, so it's not offered |
| PDMA, `edu` | No such thing, on either |
| PL022 on MPS2, CMSDK UARTs, SiFive's UART and SPI | No request lines in their models |

**What QEMU's models do that real hardware doesn't.** None of these show a transfer in progress: PL081, PL330, ZDMA and PDMA do everything in the write that
starts it, and only `edu` and the simulated one take any time. So stopping in the middle is only tested on the software controller, and a chain between blocks,
from a callback, on each. Reading the models found these:

- PL081: a write to a channel's configuration runs it, and then returns without updating its interrupt lines. They only change at the next write to a register
  that's not a channel's. So the driver writes the global configuration again, which changes nothing on a real one. Without it, no interrupt, ever.
- PL081: never sets an error. A failed read isn't noticed, and whatever's in a local variable is written.
- PL081: when it loads a linked item, it looks at the interrupt bit of the new one, not the one it's finished. It makes no difference here, with only the last having it.
- MPS2's MSC: a Non-secure master's blocked as it should be, but `SECRESPCFG` doesn't reach it: `armsse` copies the pointer for that forward at realize, before the
  machine has connected it. So it's always read as zero and written nowhere, and neither its interrupt nor an error ever happen. A test holds to that.
- PL330: no bus fault is ever reported. `DMALD` with a `B` suffix does nothing unless a peripheral has asked, so this uses the unconditional one. `FTR` holds, and `DMAKILL` is the only way out.
- Cadence UART: FIFOs of 16 bytes, for a real one's 64.
- ZDMA: `DMA_DONE` is set at every source descriptor, not the last. It doesn't matter with everything done at once.
- PDMA: `RUN` stays set after an error, until the interrupt clears it.
- SiFive's PLIC model only takes a rising edge as pending, so a `DONE` left set doesn't storm as a level would. A test looks at the register instead.
- Cyclic with no pacing: each round's interrupt comes straight after the last's on a model that does it at once, so that nothing else ever runs, unless a callback stops it.

**Virtio and non-coherent boards.** Virtio's rings and buffers are ordinary cacheable statics, and there was no maintenance for them at all, on `qemu_arm64`
and the others where `dma_is_coherent()` is false. A real non-coherent device would have seen stale rings. What a device writes also shared lines with what the CPU writes, the used
ring with the available ring, and a disk request's status byte with its header, and no sequence fixes that. So now everything shared goes on lines of its own, by `queue::LINE`, 128
bytes, and `Memory` cleans after each store and forgets before each load, by `hermes::cache`, which does nothing where nothing's needed. There are no non-cacheable mappings to
use, in any MMU driver. QEMU can't show any of this working. kcore has a test for the layout. It costs a line's worth of
memory here and there, and a few cache instructions per look at a ring. SD's SDHCI driver only does programmed I/O, so it has no DMA to get wrong.

**New boards.**

| Board | Machine | What's different | Limits |
|---|---|---|---|
| `qemu_zynq_a9` | `xilinx-zynq-a9`, 256 MiB | An A9 with a GICv1, Cadence UART, reset through the SLCR | QEMU's PL310 is there and does nothing. It starts in Secure state, with no change from the other A9 |
| `qemu_zcu102` | `xlnx-zcu102`, 256 MiB | An A53 at EL1, with no `secure=` or `virtualization=`, GICv2, Cadence UART | QEMU answers no PSCI. `CONFIG_ARM64_NO_FIRMWARE` ends by semihosting, and it can't reset. Three other A53s are powered off |
| `qemu_arm64_gicv2` | `virt` | As `qemu_arm64`, with a GICv2 | |
| `qemu_sifive_u` | `sifive_u`, `-bios none -smp 2` | The first U54, hart 1, with the E51 parked at boot, as both start at the same place. PLIC context 1, CLINT by hart. SiFive UART | Eight PMP entries, which the PMP driver now handles, with regions that meet sharing one. Domains with many separate regions are refused, so `tests/user` and `tests/user_sync` don't run there. Ends by semihosting, and resets by GPIO pin 10, both of which QEMU gives it |

**Limits.**

- Nothing's been run on real hardware. `H` and `A` on a PL081 are untested, as QEMU's model never has anything active. A real PL330's `DMAWFP` paces, and the program for it has never been paced.
- `wait` looks once a tick. An interrupt could wake it, at the cost of something for each `Transfer` to wait on.
- Address widths: PL081 and PL330 are 32 bits, `edu` is 28. `Capabilities::check` refuses more.
- The software controller's callbacks are from its thread, which is what Zephyr's does, and so it needs threads. It's for testing.
- Every controller but the PDMA takes the same data unit and burst each way (`equal_sizes`). The PDMA takes different ones because that's how its model's one failure is reached: what real hardware does with them, its manual doesn't say.

### 7.25 Several CPUs

`CONFIG_SMP` has every CPU run threads, at the same time. `CONFIG_MP_MAX_NUM_CPUS` says how many, and the
machine has to have them. Boards are `qemu_arm64_smp` (PSCI, GICv3), `qemu_riscv64_smp` (harts waiting at
reset, the CLINT), `qemu_x86_64_smp` (a way in from real mode, local APICs) and `qemu_cortex_a15_smp` (PSCI, GICv2),
each with `-smp 4` and one host thread per CPU: `-accel tcg,thread=multi`. A GICv2's soft line with SMP is an SGI rather
than an SPI, as an SPI is one line for all CPUs: so there it can't be masked.

```rust
WORKER.set_cpu_mask(hermes::smp::cpu_bit(1));   // with CONFIG_SCHED_CPU_MASK
WORKER.start();
hermes::thread::set_current_cpu_mask(hermes::smp::ALL_CPUS);
println!("on CPU {} of {}", hermes::smp::current_cpu(), hermes::smp::online_cpus());
OTHER.abort();                                  // and it's off whatever CPU it was on
```

**One lock.** `KernelGuard` was already the only way to reach kernel state, so that's where the spinlock went:
one lock, for all of it, taken inside itself as it always could be, with a count per CPU of how deep. Zephyr has
a lock per object, on top of one for the scheduler, and gets more parallelism in the kernel for it. What
this gets is that everything from semaphores to `zbus` to the filesystem table is correct on several CPUs without
having been changed, because a `Token` still means what it did. Threads run in parallel; kernel calls take turns. The lock
only gets to be held across anything long if it already held interrupts off for that long.

**A switch keeps the lock.** A thread that's blocking is in the scheduler's lists, or on a wait list, before it's
off the CPU. If another CPU could take it then, two CPUs would be on one stack. So the lock stays held all the
way across `hermes_switch`, and it's the thread coming in that lets go of it, as its guards go. That's
also why nothing else is needed about being woken just before the switch, or about `Exited` being seen too early.
What's on the stack is what each thread's guards are, so the count goes with the thread: `hermes_pick_switch` saves
the one going, and loads the one coming. A new thread comes in holding one with no guard, for `hermes_thread_main` to
let go of. So a reschedule has to be made with the lock held, which is an assertion.

**Choosing.** A running thread stays in the scheduler's structure, as it does on one CPU. `kcore::smp::decide` is
the whole policy: the first thread in the scheduler's order that may run here and isn't running elsewhere,
through `Scheduler::first_where`; and a thread with a CPU only gives way to something that outranks it, as
`Scheduler::outranks` says, or if it blocked, yielded, or ended. Equals don't preempt, whatever order they're in; slices do
that. So migration isn't a mechanism: a thread that's lost its CPU is just first on some other CPU's list. An idle thread
is the last resort of all, even under `SCHED_FIFO`, which has it in line like the rest. This is tested against a naive
model of each scheduler under random operations, with the promise checked after every one: once everyone has
looked again, nothing waits behind a worse thread anywhere it may run, unless that thread can't be preempted.

**Telling each other.** All of `choices_changed` comes down to one flag, and one place: as the outermost guard goes,
`before_unlock` asks `kcore::smp::cpus_to_kick` which CPUs would now choose differently, and interrupts those. Doing this
at one choke point means no path through the kernel can forget to: waking, priority inheritance, a mask changing,
a thread ending, or a thread that's just lost its CPU, which is what gets it to the idle one. An IPI's handler does nothing
at all, as the way out of any interrupt is where a CPU looks again. It's never waited for, so holding the lock while
sending it can't deadlock. Idle gives up the lock with interrupts still masked and waits, so one that arrives after that ends
the wait. Without slices or anything else going on, other CPUs have no timer, so nothing but one of these can wake them.

**One timer, on the first CPU.** The timeout queue is global. Only CPU 0 takes the timer interrupt and programs the
timer, whichever kind it is. Another CPU that needs an alarm sooner than what's set asks CPU 0, by IPI. CPU 0 charges
each CPU's thread for its slice, from its `SliceClock`, as a single scheduler-wide slice would have them paying for
each other. Device interrupts stay with CPU 0 too: GICv3 by the reset value of its routing registers, RISC-V by the
PLIC's single context in the devicetree. On x86 a line goes to whichever CPU connected it, which is CPU 0 for everything
connected during boot. Any handler can run on any CPU, as `irq::dispatch` takes the lock.

**Per CPU.** `Arch::cpu_id` is a constant 0 unless a port says otherwise, so `kernel.cpus` is an array of one
with no cost. Its answer is only good with interrupts masked, which is why `in_isr` and `assert_no_spinlock_held`
now mask them for a moment: a run that hit this panicked with "sleep in an interrupt handler" one time in twenty,
having moved between the two steps. Arm64 has `MPIDR`, RISC-V `mhartid`. x86 has `str`, as each CPU's TSS has a
selector of its own, which user mode can't change as it could the base of `gs`. The interrupt stacks are an array too,
indexed in each port's assembly.

**Secondary CPUs** are started by the main thread, one at a time, before `POST_KERNEL`, so nothing later has to
think about them coming up. Each has its first thread picked from `hermes_secondary_main`, whose stack is abandoned,
and there's an idle thread for each, in the slot with that CPU's number, which is what pins it. Each one
loads the kernel's map, on arm64 and x86: until then it's on the boot map, which keeps nothing from anything.

**Ending a thread on another CPU.** `Thread::abort`, modelled on `k_thread_abort`, does what `kill` does for a
user thread, and an IPI gets it off the CPU at once. It can only be interrupted where interrupts are on, so
never inside the kernel or a `SpinLock`. Until its CPU has left, it's still on its stack, so `is_finished` and
`end` say no, `start` waits, and `abort` doesn't return. That goes for the CPU asking as well, on one CPU too:
an interrupt can end the thread it came in on, and on Cortex-M, where the switch is an exception any interrupt
goes before, it can find one that ended itself and hasn't been switched away from. A handler that starts again
what has finished does so on a later interrupt then. One that ends a thread and starts it in the same breath
can't wait for it, so `start` panics: the thread it came in on only leaves after it, and for one on another
CPU, that CPU can be in a handler waiting for this one's. Zephyr has no `k_thread_create` in an interrupt at
all; its `k_thread_abort` there spins for another CPU, and has a way out of two of them waiting for each
other, and not of three. A thread finishing by itself can't be seen until it's gone: it takes the lock before
saying so, and keeps it through the switch. Only on one CPU could those be two steps. Work's `cancel_sync`
needed no change: it was already waiting on kernel state for a handler to end, wherever that's running.

**Spinlocks.** `SpinLock` spins for real, and `CONFIG_TICKET_SPINLOCKS` has both it and the kernel lock serve CPUs
in the order they asked. The two kinds of lock itself are in `kcore::spin`, where a test can hammer them with host threads.
Tickets hand the lock to a particular CPU, so on a host short of CPUs, every hand-off can be waiting for a host thread that
isn't running: `tests/smp` takes many times as long with them under load, which is what they cost, and why they're not the
default. Nothing in the kernel takes a `SpinLock`, so there's no order to get wrong there, but something that takes the kernel lock
(any kernel call) while holding one, against another CPU doing the opposite, deadlocks. The two `IrqCell`s
in the drivers had only needed masking, so they have a flag of their own now, which goes last in any such order.

**What it costs when it's off.** `CONFIG_MP_MAX_NUM_CPUS` is 1 without SMP, and that's a compile error otherwise. The lock is
`#[cfg]`ed out, `cpu_id` is 0, and arrays are of one. Text in `threads` on four boards is the same size, to the page, as before
this; data is eight bytes more.

**Not with SMP.** Kconfig refuses these, and since `kconfiggen` is strict, asking for one on an SMP board is a build error:

| | Why |
|---|---|
| `MM`, `DEMAND_PAGING` | The window's tables are edited in place, under entries other CPUs' MMUs are setting accessed and dirty bits in, and each change needs a shootdown: see §7.60. `USERSPACE` was here too, until §7.60. |
| `PM` | Idle holds the lock while it runs devices' callbacks, and system states mean every CPU. |
| `FPU` on arm64 | `__fp_state` is one set of registers. |
| `FPU` on 32-bit Arm | Not tried, so not allowed. |
| `FPU` on RISC-V | Nothing is shared, as FS is each hart's and the frames each thread's, but no board has both, so not tried, so not allowed (§7.55). |
| The Cortex-A9 and Zynq | `CPU_ON` isn't there to start the others: no PSCI, and each needs its own way, with no timer for all of them. |
| `RISCV_S_MODE` | It's `mhartid` that says which hart this is, and the shim has one stack. |
| `CPU_LOAD`, `TELEMETRY` | They account all of time to one current thread. |
| `WORKQUEUE_WORK_TIMEOUT` with `DEMAND_PAGING`, with or without SMP | Ending a thread waits for a page it has on its way, which the timer's interrupt can't. |

**Ending a thread on another CPU** (`Thread::abort`, a module's unload, a work item over its time) can find it spinning for
the kernel lock with interrupts masked, so that it gets the lock before the interrupt telling it. The outermost hold of the
lock therefore checks, from a thread, whether its thread has been ended, and switches away for good: whatever kernel call it
was about to make on itself never happens. One holding a spinlock goes on until it lets go of the last, never
switched away meanwhile, with whatever it would do to itself undone. `tests/smp:kill` and `tests/smp:work_timeout` hold every SMP board to it, the
latter with items making kernel calls. See §7.70.

**Testing.** `tests/smp` runs on each board, and repeats under `--runs_per_test`. Most of its cases hang if what they test
is broken, and none goes by how long anything took but `alarm`, which uses a majority of samples. Being masked and still seeing
another's counter go up is what proves two threads run at the same instant; a count kept with separate reads and writes is what
proves the locks. The arch conformance suite and shared interrupts run with all four CPUs. The tests of threads, sync primitives,
work queues and the other schedulers go by which thread runs before which, which isn't so with several, so they run with
`CONFIG_MP_MAX_NUM_CPUS=1` on the same kernel: the `*_one_cpu` targets. What QEMU can't show: real cache behaviour and
shareability (on TCG, memory is just coherent), `CPUECTLR.SMPEN` on a Cortex-A53, which real hardware needs and this doesn't set, and
timing of an IPI. All four boards run; `kcore::smp` is modelled as well.

### 7.26 More architectures, and how Rust gets to them

Four more ports, and three more boards on ports there were. All four architectures stay on the stable
compiler, 1.99.1, and everything that was on prebuilt `core` still is.

| Board | Machine | Rust target | Linker | Interrupts, timer | Console | Ends by | State |
|---|---|---|---|---|---|---|---|
| `qemu_malta` | `malta -cpu 24Kc` | `mipsel-unknown-none`, `core` from source | LLD | CP0 lines, count and compare | FPGA's NS16550, as words, on the third serial port | UHI semihosting; resets by FPGA | runs |
| `qemu_leon3` | `leon3_generic` | `sparc-unknown-none-elf`, for a `leon3`, soft float, `core` from source | GNU ld | IRQMP, GPTIMER | APBUART | `ta 0` with traps off, which QEMU counts as shutting down; no reset | runs |
| `qemu_x86` | `q35 -cpu qemu32` | `i586-unknown-linux-gnu`, prebuilt `core` | LLD | LAPIC and I/O APIC, LAPIC timer | NS16550 by port I/O | as `qemu_x86_64`, resets too | runs |
| `qemu_xtensa` | `sim -cpu dc233c` | `xtensa-esp32-none-elf`, generic CPU, call0 ABI, `core` from source | Espressif's GNU ld | CPU's lines, CCOUNT and CCOMPARE0 | `simcall`: output only | `simcall`; no reset | runs |
| `qemu_cortex_a72` | `raspi4b` | as `qemu_arm64` | | GIC-400, generic timer | PL011 | semihosting; resets by PM | runs |
| `qemu_riscv32e` | `virt -cpu rv32e,zicsr=true,zifencei=true,zicntr=true` | `riscv32e-unknown-none-elf`, `core` from source | LLD | as `qemu_riscv32` | as `qemu_riscv32` | as `qemu_riscv32` | runs |
| `qemu_riscv32_xip` | `sifive_e` | as `qemu_riscv32` | | PLIC, CLINT at 32768 Hz | SiFive UART | semihosting; no reset | runs |
| `qemu_versal` | `xlnx-versal-virt`, its two A72s, started at EL3 | as `qemu_arm64` | | GICv3, generic timer | PL011 | semihosting; no reset | runs |

`qemu_cortex_r5` is absent, and `docs/ZEPHYR_PORT.md` says what was tried. All of them pass `arch_conformance` and
the 30 or so other tests in `PORT_BOARDS` lists, which are threads, scheduling, sync, time, interrupts, heap, work
queues, device power and the meta-tests of failure. Not `user`, `memprot` or `loader`, as none has user mode.
Not `qemu_xtensa`'s console input, which has no interrupt, and it's in `NO_CONSOLE_IRQ_BOARDS`; the others
pass `//tests/services:serial`. `qemu_riscv32_xip` has no `serial` or DMA test, as neither fits in its RAM.
`qemu_versal` came later, for its CANFD controllers (§7.35), and is in the registry's arm64 boards, so it runs all 76
tests that name those; it's not in `RESET_PORT_BOARDS`, as with no firmware nothing answers a reset, as on `qemu_zcu102`.

**`core` from source.** The compiler has every backend here, `rust-src` has `core`, and nothing but the
compiler's checks for unstable features is in the way. `build/toolchains/core.bzl` runs the compiler directly, with
`RUSTC_BOOTSTRAP=1` in those compilations' environment and no others, on `core`, `compiler_builtins` and `alloc`
from a `rust-src` of the compiler's own version, by the flags a real build of them has. What comes out goes into
an ordinary `rust_toolchain`: from there on, nothing else is any different and no other crate has that variable.
It's built once per target, by a transition that takes the board out of its configuration, in 15 seconds or so.

**Assembly.** `asm!` and `global_asm!` are only stable for some architectures, and not MIPS, SPARC or Xtensa.
A port could have `RUSTC_BOOTSTRAP` as well, which would be the whole of its crate, or more. Instead,
`build/toolchains/asm.bzl` has the compiler's own copy of LLVM, as `llc`, assemble a file. So those three ports are
Rust and one file of `port.s`, and each register access is a call of a function in it. A call more in `irq_lock`
is the cost, and `syscall` in `hermes_arch_api` has nothing to call, as nothing's in user mode.

**Linking.** LLD has MIPS, and neither 32-bit SPARC, whose objects are `e_machine` 2, nor Xtensa, 94. SPARC takes
Fedora's `binutils-sparc64-linux-gnu`, with `-melf32_sparc`, which a repository rule fetches and unpacks itself (it needs `rpm2cpio`
and `cpio`). Fedora's Xtensa binutils can't do this: they're configured big-endian, and LLVM's backend only little-endian, and they
say so. So Xtensa takes Espressif's binary release, 89 MiB, told by `XTENSA_GNU_CONFIG` to be an ESP32, which only
matters to it for what instructions look like. LLVM's Xtensa has no `.word`. It has `.long`.

**32-bit x86 with no target of its own.** `rustc` has no bare-metal i686, and a target JSON needs `-Z`. But it has
`i586-unknown-linux-gnu`, with a real `rust-std`, of ELF objects for a Pentium, so with no SSE to look after.
What's Linux about it is its `cfg`, that `core` was compiled to unwind, and that it links by a C compiler. So `-Cpanic=abort`,
`-Crelocation-model=static`, `-Clinker=rust-lld`, a stub of `rust_eh_personality` and `_Unwind_Resume`, and `memcpy`
and the rest in the port, as `compiler_builtins` leaves those to libc there. `target_os` is `linux`, so code
looking at that for `none` won't find it. This has no custom flag or feature, so it's as stable as anything here. The catch
is that a Pentium's `f64` is in the x87's registers. So `hermes_switch` does `fnsave` and `frstor`, 108 bytes a thread, and
`//tests/arch_conformance:x87` holds it to that. Interrupt handlers can't use floating point, on this port only.

**MIPS.** Status and cause registers hold both an interrupt's mask and what's pending, so the trap path restores only IE.
Restoring the whole register would lose a line enabled in between. `wait` only wakes for an interrupt that can
be taken, and so interrupts have to be on first, with one possibly arriving before it starts. So anything interrupted between
`ei` and `wait` returns past the `wait`, and `idle_wait_returns_for_an_interrupt_already_pending` in the conformance suite
holds every port to that contract. The count is 32 bits at 160 MHz
and compare is an equality, so a time just missed is 26 seconds late: `set_compare` reads back and goes again.

**SPARC.** Register windows are the whole of it. A trap gets a window with `%l1` and `%l2` as its PC, which may be the invalid one.
`hermes_switch` puts every window but its own in memory, by going through them with `save`, and then finds a window that's invalid
above it, so the first `restore` brings back the rest, a frame at a time, from what they left on their stacks. `rett` can't take a
window underflow, so the interrupt path does that by hand. A thread comes back at the same window number, as one that's
between reading and writing the processor state, for its interrupt level, is about to write that back. LLVM's code has
no globals preserved across calls, so nor does the switch. The level in `%psr` is all that masks, leaving traps on,
which is what allows the first `save` after an interrupt to take an overflow.

**Xtensa.** LLVM's windowed ABI would be SPARC again, with a third register rotation scheme. Without the `windowed` feature
it's the call0 ABI, with `a12` to `a15` callee-saved, and `PS.WOE` stays clear. A choice with a cost: it isn't what
Zephyr or anyone else's Xtensa binary code uses, so this can't call them. It has nothing to call. Also: QEMU starts at the machine's ROM
whatever the ELF says, which has a section in `linker_common.ld` of its own, as it does for no other architecture. `ATOMCTL` as reset
leaves it takes `s32c1i` on uncached memory as an error. `SCOMPARE1` is a thread's to save. `esp32` as a CPU can't compile
`compiler_builtins` ("Cannot select" on a float's constant pool), so `generic`, with what a dc233c has listed by hand: `mul32high` isn't.

**RV32E and in place.** `arch/riscv` with `.if` around the registers it hasn't got. It has no atomic read-modify-write, so
`hermes_arch_api::atomic` does the same as for Armv6-M, by masking, which makes that for machine mode only, so there's no user mode.
`qemu_riscv32_xip` takes `CONFIG_SMALL_RAM`, what `ARMV6_M_ARMV8_M_BASELINE` used to imply, as a HiFive1 has 16 KiB.
QEMU refuses any other amount. Its timer is 32768 Hz, so its tick is 1024 Hz, to be a whole number of them.

**What QEMU can't show.** No caches on any of these (`CONFIG_NEW_ARCH_NO_CACHE`, for the tests that ask). QEMU has none to
model, real MIPS and LEON3 parts have them, and `Cache` here says there are none. So `CPU_HAS_DCACHE` isn't set and these
don't look after DMA or code they write, past `synci` and `flush` for the latter. Nothing here has been on real hardware, and on real
hardware a port would start from firmware's state or its own cache setup, which this doesn't. The rate of each timer that's new here
was checked once by hand, with 2-second sleeps against the host's clock: no test does that, as a stalled host would fail it.

**Limits.**

- No user mode, memory protection, loader or modules on `qemu_malta`, `qemu_leon3`, `qemu_x86`, `qemu_xtensa`,
  `qemu_riscv32e` or `qemu_riscv32_xip`. On the first and the fourth that'd be a TLB refilled by software. The LEON3 has
  an SRMMU, with tables of its own kind. 32-bit x86 needs 32-bit page tables and a TSS, with no way to deny execution
  without PAE. On RV32E, atomics mask interrupts, which user mode can't do. None is impossible, or simple, so they're left.
  32-bit x86 has all of them now, by PAE (§7.52), and Xtensa its memory protection and user mode, by its MMU, whose TLB the
  hardware refills from page tables after all (§7.59); not the loader or modules.
- `kcore::elf::Machine::native()` says x86-64 for these, which only matters for a loader they don't have. 32-bit x86 is `Machine::X86` now (§7.52).
- `Arch::reset` on `qemu_leon3`, `qemu_xtensa` and `qemu_riscv32_xip` ends the image as failed: the machines have nothing that resets them.
- `qemu_leon3`'s failure is QEMU aborting, by the CPU's error state, which is how it can end with anything but success. It says
  `qemu: fatal: Trap 0x81` and makes a core dump where the system's set up for that.
- `rustc` warns on `+soft-float` and the Xtensa features that it can't vouch for them, on each crate. It's only a warning
  while every crate and `core` agree, which the toolchain sees to.
- `power_off` on the machines without one, `qemu_malta`, `qemu_leon3` and `qemu_xtensa`, is asking QEMU to stop.

### 7.27 Networking

A port of Zephyr's `subsys/net`, written for Hermes: no C, no third-party stack, and no shape in common with Zephyr's apart from what the protocols dictate. `hermes::net` is all off by default, and an image with none of it has none of it.

**Where things are.** Everything that decides anything is in `kcore::net`, in safe code, with no allocator and no clock: `wire` (parsing and writing every header), `checksum`, `neighbour` (ARP's and NDP's table), `reassembly`, `tcp` (one connection's state machine), `datagram`, `dhcpv4`, and then `stack`, which is interfaces, routing, sockets and everything that joins those up, driven by one `Stack::poll(now, devices, buffers, budget)`. Above that are `dns`, `sntp`, `mqtt`, `coap`, `http`, `tftp` and `websocket`, which are only codecs. `kernel/src/net` holds one `Stack` behind a mutex and runs it on a thread, with `socket` and a client for each of those protocols on top.

So the whole of it runs on the host. `Stack` is generic over `Features`, whose constants fold away, and const generics for all its sizes, which is how Kconfig gets to change what's built: `kernel/src/net/mod.rs` makes both from `CONFIG_*`.

**One thread does everything.** Socket calls change what's in sockets and wake the thread, and only it touches devices. That makes the stack's own state simple, as nothing in it can wait: a datagram whose neighbour isn't known yet stays at the front of its socket's queue, and a TCP segment that can't go hasn't been sent, since sending is a look and then a commit. So there's no pool of packets to run out of, and no frame queues behind ARP. A socket's buffers are the only ones it has.

```rust
let interface = hermes::net::attach("eth0")?;                 // a device, by its label
interface.start_dhcp()?;
interface.wait_for_ipv4(Timeout::from_millis(5000))?;

let mut stream = TcpStream::connect(server, Timeout::from_millis(5000))?;
stream.write_all(b"hello", Timeout::Forever)?;
let count = stream.read(&mut buffer, Timeout::from_millis(100))?;  // Ok(0) is the end of the stream

let listener = TcpListener::bind(address, 2)?;
let (stream, peer) = listener.accept(Timeout::Forever)?;

let socket = UdpSocket::bind(address)?;
socket.send_to(b"hello", peer, Timeout::Forever)?;

// With CONFIG_POLL, a socket goes in `hermes::poll` with anything else.
let mut events = [socket.poll_event(READABLE), PollEvent::semaphore(&STOP)];
poll(&mut events, Timeout::Forever)?;
```

**Sockets are Rust-shaped.** There's no `socket()`, no file descriptors and no `zsock_*`. Each kind has its own type, which owns it and closes it when dropped, so a listener can't be read from, and what's configured out doesn't exist. Each has an `Event` that always says what could be done with it, which is what blocking calls wait on and what `hermes::poll` can too. It's updated with the stack locked, so finding nothing to read and then waiting can't miss anything arriving between the two.

**A flood can't take the CPU.** The thread takes at most `CONFIG_NET_RX_BUDGET` frames from each device each time round, and if there might be more, it sleeps for at least one whole tick longer than it was just busy. That caps it at half of the time however high its priority is, and however fast frames come. What doesn't get read waits in the device, whose queue fills, and then it's lost, as it should be. `tests/net/flood.rs` has a device with no end of valid frames, so that this can't be made to pass by the host being slow: if the thread doesn't rest, a lower priority thread never finishes and the run times out. Against real devices, a Python flood through `hostfwd` and one on QEMU's socket netdev are also seen not to starve anything, but those can't show that the pacing is what does it: a guest can outrun what reaches it, so it's only the device that never runs out that fails when the pacing is taken away.

**What it's tested against.** `tools/net_peer` is the far end: real sockets on the host's own TCP/IP stack, reached through QEMU's `-netdev user`, which turns 10.0.2.2 and `fec0::2` into the host's loopback, with nothing going near the outside world. Which port is the one thing an image can't know with tests running side by side, so it's in the low two bytes of its MAC address: `{peer_mac}` in `qemu_args`. The port QEMU forwards in with `hostfwd=tcp:127.0.0.1:0-:8080` is read from its monitor, so two tests can never want the same one. Both those are `net_peer = True` on `hermes_test`.

| Test | Boards | The far end |
|---|---|---|
| `kcore::net` | The host | Models: scripted segments, two `Tcb`s or `Stack`s with a network that loses, reorders, duplicates and corrupts between them, a reference for each stream and for reassembly, and noise and mutated frames for all the parsers |
| `//tests/net:slirp` | `qemu_x86_64`, `arm64`, `riscv32`, `riscv64` | QEMU's DHCP, ARP, NDP and ICMP. Slirp's TCP, with the host's behind it: a megabyte each way, with CRCs compared by both ends. Both directions at once, in by `hostfwd`, IPv6, and UDP fragmented both ways |
| `//tests/net:apps` | The same | Python's own HTTP server and client, slirp's own TFTP server, and small servers in `net_peer` for DNS, SNTP, MQTT, CoAP and WebSocket |
| `//tests/net:raw` | The same | `net_peer.RawPeer`, on a socket netdev: frames written by hand, ARP and ICMP checked with its own arithmetic, thousands of malformed frames, and a flood |
| `//tests/net:flood` | The same | A device in the image that never runs out |
| `//tests/net:loopback` | Those and `native_sim` | Itself, for blocking, timeouts, readiness, polling, and running out |
| `//tests/net:config` | `native_sim`, `qemu_riscv64` | What each option does, for `ci/config_matrix.sh` to run with each off |

What a slirp far end means: its TCP is in QEMU, derived from BSD's, and relays to a socket of the host's. So this stack has really talked to one that isn't its own, and the host's has had the bytes after that, but what's on the virtual wire was slirp's. Its options are few: in a capture of its IPv4 SYN-ACKs there's only a maximum segment size, so timestamps, selective acknowledgment and window scaling never get offered. It also won't drop or reorder, so that's for the models, and fast retransmit, zero windows and so on have only run on them. It doesn't fragment IPv6, so the IPv6 fragment code has only run against itself. `hostfwd` only carries TCP and UDP, so a ping to this end comes from `RawPeer`.

DNS isn't to slirp's own forwarder, which asks whatever servers the host is configured with, and that's not something a test can say anything about with no internet. It's slirp's address of 10.0.2.2 and `net_peer`'s server instead. What slirp gives through DHCP is checked as its address, 10.0.2.3.

**What testing found.** After retransmitting, a pure ACK has to carry the furthest sequence number sent, not the one it went back to. With both ends retransmitting at once, neither would look at the other's ACK, since it's before what they've had, and the connection would die: only a wire that loses things in both directions at once showed it. A shut window with data in flight mustn't count as lost, or a far end that's only slow gets dropped. Slirp with `ipv6=on` alone turns IPv4 off, which looks a lot like a broken DHCP client.

A UDP socket closed with datagrams still queued mustn't lose them: `send_to` taking one is a promise that it goes, as it is in Zephyr, whose packet is the interface's once it's sent, and in Linux. Closing used to free the slot, queue and all. With one CPU the stack's thread, at a higher priority, ran as soon as `send_to` woke it, so nothing was ever lost; with several, `samples/echo_server`'s UDP server could drop its socket after its last reply on one CPU before the thread got to it on another, and the client timed out on IPv6's last `goodbye`, 2 to 4 runs in 40 on `qemu_riscv64_smp`. A probe on close printed in every failing run and no other. Now the slot drains first, no longer the socket's and hearing nothing, unless a new socket needs it and there's no other (`a_datagram_queued_before_its_socket_closes_still_goes`).

A full list of out-of-order pieces mustn't stop the very next byte from being taken, or a connection stops for good. That one came from reading the code rather than from a failure: no transfer has been seen to hit it, and it has a test of its own.

**What each thing is, by the rules of `docs/ZEPHYR_PORT.md`.**

- *Runs*: Ethernet on `virtio-net` (PCI on all four boards, MMIO on `qemu_arm64` and `qemu_riscv64`), ARP, IPv4, ICMPv4, IPv4 fragments both ways, UDP, TCP, sockets and poll integration, loopback (with `native_sim`), IPv6, ICMPv6, NDP, SLAAC, duplicate address detection's success path, DHCPv4 (discover to bound, on slirp), DNS with CNAMEs, SNTP, MQTT 3.1.1 at QoS 0 and 1 with keep-alive, CoAP with retransmission, HTTP/1.1 client and server, TFTP both ways, WebSocket client.
- *Model*: TCP's loss, reordering, fast retransmit, congestion control, zero windows and challenge ACKs. DHCP's renewal, rebinding, expiry and NAK. Duplicate address detection failing, routers expiring. IPv6 fragments from anything but itself. Since §7.61 `Ethernet` runs on Intel's `e1000e` and `igb`, Cadence's GEM and SMSC's LAN9118 too, and on two of them at once.
- *Absent, of Zephyr's 1,281 Kconfig symbols and 260,000 lines of C in `subsys/net`*:
  - **L2**: all but Ethernet, PPP, which is §7.43's, and 802.15.4 with 6LoWPAN, §7.50's, with a native subset of Thread. Wi-Fi, CAN, OpenThread, virtual interfaces, LLDP, TSN, promiscuous mode, zero-copy. VLANs and a bridge are §7.75's. gPTP is §7.42's, on a device of its own.
  - **IP**: IPv4 autoconfiguration and address conflict detection, IPv6 privacy extensions, packet filters, traffic classes, DHCP's server, a shell. Forwarding, routes, NAT, PMTU discovery, `net_mgmt`'s address events and `conn_mgr` are §7.75's. IGMP, MLD and DHCPv6 are §7.66's.
  - **TCP**: selective acknowledgment, window scaling so windows stop at 64 KiB, timestamps and PAWS, keepalive, ECN. TIME-WAIT is 1.5 s rather than 2 MSL, as Zephyr's is by default, and a socket in it can be taken for a new connection if nothing else is free.
  - **Sockets**: a POSIX-shaped API in Rust (C has BSD sockets on these now: §7.46, with `poll`, `select` and `getaddrinfo` since §7.66), RSA and resumption in TLS, raw IP sockets, socketpair (packet sockets are §7.75's), socket services, offloading. TLS 1.3 is §7.37's, TLS 1.2 and DTLS 1.2 §7.69's. And **user mode**: none of this can be called from a user thread or a module.
  - **Protocols**: LwM2M's client is §7.43's, mDNS and DNS-SD are §7.66's, syslog and telnet §7.76's, and HTTP/2, an SSH server and WireGuard §7.79's. QUIC, an SSH client, FTP, SOCKS, RTP, MQTT-SN, OCPP, zperf, Prometheus, LLMNR, and every `net/lib` not named here. What's here has limits too: DNS has no cache or TCP fallback; MQTT has no QoS 2, MQTT 5, will or credentials, and TLS only as §7.37 has it; CoAP is a client with no block-wise transfer or Observe; HTTP/1.1 is one exchange per connection, with no chunked requests, and HTTPS only as a client; TFTP has no options, so 512-byte blocks, with block numbers wrapping for a file past 32 MiB, which no test has done; WebSocket's a client only.

**Limits.** The virtio driver polls, as all of virtio does, so the thread wakes every `CONFIG_NET_POLL_INTERVAL_MS` for as long as there's a device, and latency is about that, and what can come in is 8 frames per wake-up. §7.61's controllers interrupt as well, which wakes the thread at once, but it still looks every interval. `NET_MAX_CONTEXTS` sockets of each kind, each with its buffers all the time: with defaults that's about 130 KiB for TCP. Random numbers for sequence numbers, ports, DHCP and DNS IDs are `hermes::random`'s, which isn't cryptographic and is only as good as what seeded it, and a board with no entropy source seeds it with the clock: that's what RFC 6528 is meant to defend against, and without a real source it doesn't. Nothing here guards against an attacker who can see the traffic but TLS (§7.37), which is TCP only, and only for what's written to use it. A socket's `Event` is `FAILED` once and for ever, with what went wrong said by the next call. ICMP errors are never acted on, so a host saying a port is unreachable to UDP goes unheard, and TCP finds out by timing out. A neighbour that's stopped answering stays believed until its 60 s are up, as this has only "known" and "being asked", where RFC 4861 has reachability confirmation. Cortex-M0 can't have any of it, for want of both RAM and CAS. `native_sim` has only loopback, as it has no simulated Ethernet device, and a flood there would prove nothing, as time only passes when every thread is asleep.

### 7.28 More driver classes

The classes `docs/ZEPHYR_PORT.md` lists as having an emulator or a QEMU device, with a table there of what each has
and how far it's been shown to work. Each has the same shape as the classes of §7.14: a trait and all logic in
`kcore`, tested on the host against models written from datasheets; a driver in `drivers/src/<class>/` that opens its
registers; `hermes::<class>::get("label")`. There's a Kconfig option for each class and each driver, and every node is
`disabled` on a board unless a test's overlay wants it, so that nothing's paid for unless it's used. Parts on the simulated
I2C bus are *model*, and are not claimed to work on hardware.

```rust
let can = hermes::can::get("can0").unwrap();
can.set_bitrate(500_000)?;
can.add_rx_filter(Filter::exact(Id::Standard(0x123)), on_frame, 0)?;
can.start()?;
can.send(&Frame::data(Id::Standard(0x123), &[1, 2, 3])?)?;

let sensor = hermes::sensor::get("temp0").unwrap();
sensor.fetch()?;
let degrees = sensor.get(Channel::AmbientTemp)?;
```

**PCI Express.** `kcore::pcie` walks a hierarchy as firmware would: it numbers bridges, depth first, with a window onto what's
behind each, and sizes and places every region. `drivers::pcie` opens ECAM. `storage::pci` is still what the older drivers use, on bus
0 at function 0. The walk rewrites what firmware left, so it only happens with `hermes,enumerate` on the node, and those older drivers
then place theirs over it. Its test talks to `edu` behind a root port and behind a root port and a PCI bridge, whose registers can't
be faked by anything in between. It doesn't do hot plug, prefetchable bridge windows, or 64-bit bridge memory.

**CAN.** Classic frames here, and CAN FD's in §7.35. A `Controller` over a `CanChip` adds filters, which are all in software, as no controller's hardware
ones can say what's asked. Each thing done to a chip is one short step behind an `IrqCell`, with waiting for a frame to go between
steps, so that an interrupt can always get at it: a chip behind a `BusLock` had no way to take a frame out when a sender held it. On a
level-triggered line, that would have been a storm the sender never got back from. Sending is a blocking `send`, counted in looks at the chip
rather than time. A handler can reply from where it's called, and gets `Busy` if somebody else is mid-send.

| Found in QEMU's SJA1000 | So |
|---|---|
| Leaving reset mode has a test that can't be true, so filters are never loaded | Nothing notices: hardware filters are left open anyway |
| A remote frame asking for data is stored with that many bytes after it, and let go without them, so the next is read from the wrong place | Remote frames in its test ask for nothing. A real one stores none, and that's `kcore`'s model |
| Self reception isn't there at all | `Mode::Loopback` is only checked against the model |
| No frame ever goes unacknowledged | Taking back a frame, and bus-off, are only checked against the model |

| Found in QEMU's Xilinx CAN | So |
|---|---|
| The ID register goes on its bus as it is, untranslated | It only works among themselves, and frames aren't compatible with another kind of controller on the bus |
| Data bytes are the other way round from the manual, but the same way both ways | Only the model checks which way round they are |

Getting INTx from a card to a line was the board's job, as the walk doesn't do it: on `q35` it's `slot % 4 + 20`, past pin 20 which the HPET has, and on
`virt` `35 + slot % 4`, which their devicetrees say for fixed slots. Nothing yet routes one from `interrupt_pin` by itself.

**Sensors.** `fetch` takes a sample, and `get` says what it was, as Zephyr's, in millionths of the channel's unit. The bench sets what
QEMU's parts read, by QOM. What's not known from QEMU's models: a TMP421 keeps what it's told at the step below; a LSM303 magnetometer
keeps its temperature right justified, which the datasheet doesn't, and refuses a negative field as an unsigned number. So neither's asserted against
QEMU, and each is in `kcore`. BME280's compensation gets the datasheet's own example right, for temperature and pressure; humidity's checked by the same
formula worked in Python. Emulators are `sensor::emul`, on `hermes,sim-sensor-i2c`, through the real bit-banging.

**ADC, DAC and PWM.** QEMU's XADC holds what's written to its registers and converts nothing, so what its test shows is the interface: an answer
one command behind, which is easy to get wrong. A test puts values in through that interface itself. There's no DAC in QEMU to speak of.
SiFive's PWM has one period for its three channels, so changing one under another is refused. There's no output anywhere to look at, so a test
catches its compare going off and its counter going back, and since those run on QEMU's main thread, without a claim about when: only that
the counter hadn't reached it when it hadn't gone off.

**Mailbox and firmware.** One answer per request on the property channel, polled, so nothing's connected to its interrupt. A request is in a
buffer that the firmware answers in place. A real firmware leaves a tag it doesn't know unmarked, and QEMU's marks it with no length, so wanting an answer
covers both. `clock_control` for the Raspberry Pi is the firmware's: QEMU's own numbers for each, and it doesn't remember a rate it's told.

**Virtio's three.** `virtio-keyboard` is a queue of buffers for events, and needs a transport that can write configuration, which `Transport` now
can. Its config is `select` and `subselect`, then what those select. `virtio-gpu`'s 2D commands go between a resource in the host and this side's memory.
The bench has `screen`, which has QEMU's `screendump` read back a pixel and write it into the image's memory, so that its test sees what QEMU would
draw. `virtio-crypto`'s built-in backend says it can only do AES in CBC mode, and its test only asks that of it, against NIST's vectors, and every other
mode's refused for that. All three have only been run against QEMU: their protocols aren't in `kcore::virtio::model`, whose job is telling
lies, and only their encoding is host-tested, so they don't have the checks against a device that lies that disk and network have.

**What no test here can catch**, found by mutations surviving, and so taken out of the list. QEMU's GPU shows a transfer without a flush, as `screendump` reads
the surface itself, so that `RESOURCE_FLUSH` is sent and nothing shows it's needed. The firmware's mailbox reaches memory by any alias of an address, so `0xc000_0000` is from the
manual and unchecked. QEMU's crypto device goes by a session's direction and ignores a request's opcode, which only `kcore` checks, as it does the GEM's management enable, which QEMU doesn't require.

**Limits.** Gauges and chargers are I2C only, and polled, as the sensors here were until §7.33. `gpio-keys` doesn't debounce, as there's no clock this far down. LEDs and regulators have one
pin a device, and no delay after turning on. FPGAIO only remembers, so nothing's known about a light or a rail. A `can::send` to a bus nobody's on spins for a
million looks at it.

### 7.29 Libraries and more for threads

**Libraries.** `kcore` has more that's plain code, free unless called, so no Kconfig symbol: `base64`, `bitarray`, `cobs`, `getopt`, `hash`, `hash_map`, `hex`,
`json`, `min_heap`, `modbus`, `rb`, `timeutil`, `utf8`, `uuid` and `winstream`. As in §7.18, each is compared with a naive model under random operations, with
known answers where a standard gives any, and fed nonsense without being allowed to panic. `tests/kernel/objects:libs` runs one answer for each on
each CPU, with threads and without, since all that's left to go wrong there is 32-bit arithmetic and soft float, in a `timeutil` that needs `i128`, and a `json` that
parses `f64`.

The shapes differ from Zephyr's where Rust does. `json` is a `Reader` and a `Writer`. Zephyr fills a struct by a table of field descriptors, which Rust could do only with a proc macro,
and §3 has none of those. `getopt` is an iterator, so `optarg` and `optopt` aren't globals, and a shell command can use it without having a program name.
`rb::RbTree<K, V, N>` is an array with `u16` links, not intrusive, as the borrow checker has views on links inside other people's data, and it doesn't recurse. `hash_map` moves
entries back on removal, so there are no tombstones to slow it down over time, where Zephyr's `oa_lp` has them. `timeutil`'s skew is an integer in parts per billion, as a board may have no FPU.

**Objects, all in `tests/libs`.** FIFOs and LIFOs (`sync::fifo`), mailboxes (`sync::Mailbox`), block pools (`mem_blocks`), on-off services (`onoff`), `notify`, and an object
list (`obj_core`). Then what can be asked about a thread (`thread::name`, `stack_info`, `stack_unused`, `runtime_stats`), a value per thread (`thread::local::ThreadLocal`), threads from the heap
(`thread::dynamic`), and refusing a mutex wait that could never end (`CONFIG_MUTEX_DEADLOCK_DETECT`).

**Slices that aren't all the same.** `CONFIG_TIMESLICE_PRIORITY` exempts the urgent, and `CONFIG_TIMESLICE_PER_THREAD` gives a thread or a level its own length and a thread a function to call as
its slice ends. With SMP too since §7.70, each CPU charging its own thread's own length. A thread's slice starts over each time it gets the CPU back, as Zephyr's
does, so **a more urgent thread that wakes more often than the slice is long stops those below it from ever taking turns**. Their tests found that the hard way: `join` looks once a tick, so workers below main never gave way.

**Things to do to a thread.** `Thread::set_priority` changes a thread's own priority, by `base_priority` and `pi::propagate`, so lowering a thread that's holding a mutex someone's waiting on
leaves it with what it inherits until it lets go. `Thread::suspend` takes a thread that could run out of the run queue. A thread waiting for something stays on that list, finishes
its wait by whatever ends it, keeps what it was handed, and only then stops: so `State::Suspended` is only for threads that have nothing to wait for but a `resume`. A thread running on another CPU
is reached by the interrupt that goes with the kernel lock, and `suspend` doesn't return until it's off that CPU, unless called from a handler, or unless someone's resumed it meanwhile. `tests/smp:suspend` holds
that to a count that mustn't move. `wakeup` ends a `sleep`, and it's the same for a poll, which goes back to look. It doesn't touch a thread waiting for something in particular, as that would look like having got it.

**The priority work queue.** `p4wq!` declares a pool of named threads and a fixed heap of items, each with a priority and an optional deadline. An idle worker waits at priority 0, so it takes the next
and it's then at that item's priority until it's done, so that it can be preempted by what's more urgent, and not by what isn't. Once all the workers are busy, items wait, in order. One finishing goes
straight on to the most urgent left, before anything else below it runs.

**ISO-TP and Modbus.** `isotp` is on the loopback CAN controller, two threads in one image, so it's only ever met itself. `net::modbus` is Modbus TCP on the sockets of §7.27, behind `CONFIG_MODBUS`, with both ends in
one image. `kcore::modbus` has the specification's worked examples and RTU's CRCs. RTU had nothing on a serial line to talk to when this was written. Since then `MODBUS_SERIAL` puts it on one, with its 3.5-character gap, and it has met pymodbus both ways round, as Modbus TCP has: §7.82 and §7.42.

**How this came to be here.** Most of this section's work was done twice, without either knowing, and the two were reconciled at the merge: where both had something, the one with the stronger tests stayed.

### 7.30 Samples, run as tests

Samples were built for every board and never run, so nothing said they still worked. Now `hermes_sample` makes each one a test as
well as an image, on every board it can run on, and `samples/README.md` lists them. A sample has no test lines: it's held to a
transcript, a regular expression a line, which has to match the whole of a line of its output or the end of one, as firmware may not
have finished its own, in order with anything between. Only what has to come in that order goes in one, as threads print as they go. It
has to end as a test does, too, by `hermes::exit`, which drains the console first, as the SiFive UART loses its last bytes otherwise.

Most run on all 42 boards. A board is left out only for what it lacks, such as RAM, user mode, a console interrupt, or several CPUs,
and each `BUILD.bazel` says which. `app_store` is the one for loadable modules: a JSON manifest, packages loaded from files on a RAM disk or
on an SD card the host fills by `disk_put_files`, an app restarted after a crash, and a service replaced by its next version while an app
is using it, with nothing lost. The store freezes the old version, copies out what it holds, and adds it to the new one, so that a change
that reaches the new one first still counts.

`ci/lint.sh` lints them too, as each is built for the simulator, for its first QEMU board, and for Cortex-M0, where it runs there. A
sample's binary is only reached through its images, so `bazel build --config=lint //samples/...` alone checks none of it.

What they found: networking didn't compile on boards without compare-and-swap, as `net` asked `hermes_arch_api::atomic` for a type
that's only `core`'s, and the samples now run on RV32E. Raising a line twice before its handler runs is one interrupt, which is right, and
`samples/modules` had counted on two. The log has no hexdump, so `samples/logging` formats its own.

### 7.31 Time finer than a tick, tickless on every timer, and latency measured

**Ticks and microseconds.** Time is still kept in ticks, `CONFIG_SYS_CLOCK_TICKS_PER_SEC` a second, 1,000 by default
(1,024 on `qemu_riscv32_xip`), and every timeout and sleep is a whole number of them. That stays the default because
dozens of tests and every other branch count in ticks a millisecond each; raising it would change what `Timeout::Ticks(n)`
and a slice of `TIMESLICE_TICKS` mean everywhere at once. What's new is that a finer tick costs nothing while nothing's due,
as Zephyr found when it raised its own default with `TICKLESS_KERNEL`: so an image that wants microseconds asks for them,
as `tests/timing/micros.conf` and `samples/control_loop` do with 100,000, ten microseconds a tick. Every conversion between
a timer's counts and ticks is exact, by `kcore::clock::{scale_down, scale_up}`, whatever the two rates, and a deadline is
rounded so it's never early: there was integer division by `CLOCK_FREQUENCY / TICK_HZ` in every driver before, which is
wrong for any rate it doesn't divide.

| API | What it is |
|---|---|
| `Timeout::from_micros`, `from_ticks`, `from_duration`, `From<Duration>` | As `from_millis`, rounded up to whole ticks |
| `time::sleep_us`, `sleep_for(Duration)` | Measured from now on the timer's counter, so never short, and less than a tick long |
| `time::sleep_until(tick)`, also `thread::sleep_until` | By when, not how long: Zephyr's `K_TIMEOUT_ABS_TICKS`. A loop over deadlines doesn't drift |
| `sync::Timer::start_us`, `start_ticks` | As `start`, which now calls `start_ticks` |
| `time::cycles`, `cycles_per_sec`, `cycles_at_tick`, `cycles_to_micros`, `uptime_micros`, `uptime` | The system timer's own counter, which ticks are counted from: Zephyr's `k_cycle_get_64` |
| `time::busy_wait_us`, `busy_wait(Duration)` | Zephyr's `k_busy_wait`, on that counter. Masked or in a handler too, for as long as the timer can count without its interrupt |
| `time::timer_interrupts` | How many there have been, which is how being tickless is shown |

A sleep in milliseconds or ticks counts whole ticks from the start of the current one, as it always has, so it can be short
by up to a tick, which only a microsecond's measure can see; `sleep_us` is measured from the counter instead. Zephyr adds a
tick to every relative timeout to get the same; changing `sleep` here would have changed every test that counts its ticks.

**Tickless, on every timer.** `Timer` gained `cycles()` and `frequency()`, and every driver now has a one-shot alarm, so
`MAX_ALARM_TICKS`, which made one-shot timers wake every 100 ms, is gone: each driver keeps whatever interrupts its own
counter needs to keep count, and the kernel asks for nothing else. `CONFIG_TICKLESS_KERNEL` (on) is the choice: without it,
the kernel asks for an interrupt every tick, as a periodic timer would give it, which `tests/timing:tickful` checks.
Nothing else needed one, but the time slice: it was armed even while an idle thread ran, which `tests/timing:tickless`
found at once as 100 interrupts in an idle second. Now it's only armed while some CPU runs a thread, and leaving an idle
thread rearms it.

| Timer | How | An idle second, on QEMU |
|---|---|---|
| SysTick | A 24-bit down counter that reloads itself. `kcore::clock::Reloading` adds up the counts across reloads, as Zephyr's `cortex_m_systick` does, and sets the length of the *next* period for an alarm after the coming reload, which costs nothing, or restarts the counter for one before it, which loses the restart's few counts. The period after each alarm is the interval between the last two asked for, so a periodic tick settles into reloading by itself, with no restarts | 4: two of its own, every 2^24 counts, two thirds of a second at 25 MHz |
| LAPIC | Its timer only counts down, and each CPU has its own, so the clock is the TSC and the LAPIC a one-shot alarm, converted from the TSC's counts. The TSC's rate is measured against the LAPIC at boot, between the narrowest-bracketed readings of its count near the start and end of 2 ms: 3.79996 GHz on this host, the same to a few parts per million every run. The simple way, from first to last, was out by 1.5% under load, and every sleep woke early and again. TCG has no TSC-deadline mode (it's in QEMU's list of what TCG lacks) | 2 |
| nRF51 TIMER | Free-running at 16 MHz for 32 bits, read by capturing into CC[1], CC[0] the alarm, wraps counted by `kcore::clock::Extend32` | 2 |
| Generic timer, CLINT, A9 global | 64-bit compare, as before, now with exact conversions | 1 |
| MIPS and Xtensa compare, GPTIMER | 32-bit, wraps counted, as before | 1 or 2 |
| `native_sim` | Virtual time, as before | 2 |

`tests/timing:tickless` holds every board, SMP ones too, to at most 4 in an idle second, and a short sleep or timeout to 3.

**What QEMU did to SysTick.** Its counter holds at zero, rather than for one count, for QEMU's shortest period, 10
microseconds, after a write of the current value, and reads as zero past its end until its timer's callback runs, then
reloads counting from when it should have. Both are modelled in `kcore::clock`'s tests, and the clock waits for a restart
to load. On the host's time, QEMU can also be held up for longer than anything allows between reading the clock and
writing the next period's length, so that the reload comes first: the alarm then waited for a whole 2^24-count period,
and the clock lost one, which showed as a median half a second late in `latency_realtime` and never under `-icount`. Now
the counter's read again after the write, and if it reloaded meanwhile, the length it took is the one that fits the time
since, and the alarm is set again.

Held up for a whole period between seeing a reload by the counter going up and clearing the flag it set, as
`micros_qemu_cortex_m7` was once in 20 runs under load, the clearing took the next reload's flag too, and the clock went
back by a period from what it had just read: 1,704 counts there. Zephyr's `elapsed()` clears it the same way, which on
hardware is a few cycles against a period of at least 1,024 counts. Now the counter's read again after the clearing, and
gone up is a reload counted then. Setting an alarm clears a flag the same way, but reads nothing before it to go back
from, so a reload lost there is only time behind, by less than the hold-up, as any reload unseen is. `kcore`'s
`alarms_set_again_and_again_while_held_up_never_take_it_back` is the test's pattern on the model, with hold-ups; it
went back in its first 10 seeds before, and keeps to 3,000 now.

`ci/mutation_test.py` has 24 mutations of all this, under `timebase:`, and one under `clock:`, and each is caught.
Two were taken out: rounding a
generic timer's deadline down only costs an interrupt, as the kernel never wakes anything early, and nothing could show
the wait for SysTick to load after a restart, as QEMU's window is ten microseconds without `-icount` and one count with
it, too short for a read to land in. That wait is `DownCounter::restart`'s contract, which the model in `kcore` keeps.

**Nesting** (§7.1) was Cortex-M's only, and `tests/timing:nesting` checks every port against what it is now: a handler at
the least urgent priority spins across a timer deadline, and the timer's handler gets in on Cortex-M, and wherever
`NESTED_INTERRUPTS` is on (§7.63).

**Latency**, measured by `tests/timing:latency` on the system timer's counter, under `-icount shift=4,sleep=off`, so that
the numbers are QEMU's instructions at 16 ns each, the same every run, and not a real CPU's: QEMU isn't cycle-accurate,
and nothing here has run on hardware. Microseconds, the median of 64, with the most in brackets:

| Board | Raise to handler | Raise to woken thread | Deadline to thread | Periodic jitter | A count, ns |
|---|---|---|---|---|---|
| `native_sim` | 0.0 (1000) | 0.0 (1000) | 0.0 (1000) | 0.0 (0) | 1000000 |
| `qemu_arm64` | 1.8 (2) | 10.6 (11) | 14.8 (15) | 0.0 (0) | 16 |
| `qemu_arm64_el2` | 1.8 (2) | 10.6 (11) | 14.8 (15) | 0.0 (0) | 16 |
| `qemu_arm64_el3` | 1.8 (2) | 10.6 (11) | 14.8 (15) | 0.0 (0) | 16 |
| `qemu_arm64_fp` | 1.9 (2) | 11.1 (11) | 15.3 (15) | 0.0 (0) | 16 |
| `qemu_arm64_gicv2` | 1.9 (2) | 10.6 (11) | 14.8 (15) | 0.0 (0) | 16 |
| `qemu_arm64_max` | 1.8 (2) | 10.6 (11) | 14.8 (15) | 0.0 (0) | 1 |
| `qemu_cortex_a15` | 1.9 (2) | 15.3 (15) | 38.6 (39) | 0.0 (0) | 16 |
| `qemu_cortex_a15f` | 1.9 (2) | 15.4 (37) | 38.8 (39) | 0.0 (0) | 16 |
| `qemu_cortex_a57` | 1.8 (2) | 10.6 (11) | 14.8 (15) | 0.0 (0) | 16 |
| `qemu_cortex_a7` | 1.9 (2) | 15.3 (15) | 38.6 (39) | 0.0 (0) | 16 |
| `qemu_cortex_a72` | 1.9 (2) | 10.8 (11) | 15.0 (15) | 0.0 (0) | 16 |
| `qemu_cortex_a76` | 1.8 (2) | 10.6 (11) | 14.8 (15) | 0.0 (0) | 16 |
| `qemu_cortex_a9` | 1.9 (2) | 15.5 (37) | 39.4 (40) | 0.0 (0) | 10 |
| `qemu_cortex_m0` | 2.8 (3) | 19.9 (20) | 101.9 (102) | 0.0 (0) | 63 |
| `qemu_cortex_m3` | 2.7 (3) | 14.6 (15) | 32.7 (33) | 0.0 (0) | 40 |
| `qemu_cortex_m33` | 2.7 (3) | 15.6 (16) | 33.7 (34) | 0.0 (0) | 50 |
| `qemu_cortex_m4` | 2.7 (3) | 15.5 (15) | 33.6 (34) | 0.0 (0) | 40 |
| `qemu_cortex_m4f` | 2.6 (3) | 15.5 (16) | 33.7 (34) | 0.0 (0) | 40 |
| `qemu_cortex_m55` | 2.7 (3) | 15.6 (16) | 33.8 (34) | 0.0 (0) | 32 |
| `qemu_cortex_m7` | 2.7 (3) | 15.5 (15) | 33.6 (34) | 0.0 (0) | 40 |
| `qemu_cortex_r52` | 1.8 (2) | 15.1 (37) | 38.5 (39) | 0.0 (0) | 16 |
| `qemu_leon3` | 4.0 (5) | 25.0 (25) | 45.0 (46) | 0.0 (1) | 1000 |
| `qemu_malta` | 5.7 (6) | 22.3 (48) | 43.1 (43) | 0.0 (6) | 7 |
| `qemu_raspi3b` | 2.0 (2) | 10.9 (11) | 15.0 (15) | 0.0 (0) | 16 |
| `qemu_riscv32` | 2.9 (3) | 14.6 (15) | 30.1 (30) | 0.0 (0) | 100 |
| `qemu_riscv32_sv32` | 2.9 (3) | 14.6 (15) | 31.6 (32) | 0.1 (0) | 100 |
| `qemu_riscv32_xip` | 0.0 (31) | 0.0 (31) | 30.5 (31) | 0.0 (31) | 30518 |
| `qemu_riscv32e` | 2.8 (3) | 25.9 (26) | 113.7 (115) | 0.1 (0) | 100 |
| `qemu_riscv64` | 2.8 (3) | 12.5 (13) | 17.7 (18) | 0.1 (0) | 100 |
| `qemu_riscv64_sv39` | 2.8 (3) | 12.5 (12) | 19.3 (19) | 0.0 (0) | 100 |
| `qemu_sifive_u` | 3.0 (3) | 13.0 (13) | 18.0 (18) | 0.0 (1) | 1000 |
| `qemu_x86` | 1.8 (2) | 15.0 (40) | 50.0 (50) | 0.0 (0) | 1 |
| `qemu_x86_64` | 1.9 (2) | 11.2 (11) | 22.4 (22) | 0.0 (0) | 2 |
| `qemu_xtensa` | 6.0 (6) | 25.2 (60) | 58.3 (58) | 0.0 (0) | 100 |
| `qemu_zcu102` | 1.9 (2) | 10.8 (11) | 15.0 (15) | 0.0 (0) | 16 |
| `qemu_zynq_a9` | 1.9 (2) | 15.5 (37) | 39.4 (40) | 0.0 (0) | 10 |

On `qemu_riscv32_xip` a count is 30.5 µs, so all of it is under one, and on `native_sim` a count is a tick. Under
`-icount` a periodic timer has no jitter at all, as the guest's time only moves with its instructions and each period runs
the same ones: the realtime runs are where jitter shows, and it's the host's. The gates are on the median, at 2 ms, there to
catch an interrupt that waits for the next tick, not to say how fast anything is; what's strict is that a thread never
wakes before its deadline. `latency_realtime` runs the same on the host's time, SMP boards too, where the medians are
tens to hundreds of microseconds and the most can be milliseconds, whatever the host is doing.

`samples/control_loop` is the same thing as an application: a PI loop every 500 microseconds, at 100,000 ticks a second,
preempting a busy thread, which prints its wake-up lateness and period jitter on every board.

**What isn't done.** Ticks still default to a millisecond. QEMU's nRF51 TIMER throws away what's left of a count each time
it's touched, so that clock runs slow by about half a count a reading on QEMU only. No port nests interrupts but Cortex-M.
The latency gates of §11.3 run as tests, but nothing keeps results per commit.
### 7.32 Interrupt-driven and asynchronous I/O, and RTIO

Until this, every serial byte out and every bus transfer was polled: a thread doing I/O spun, and nothing below it ran. What's
here is Zephyr's `uart_irq_*` and asynchronous UART API, a PL022 whose transactions are moved by its interrupt, and RTIO, with
iodevs for UARTs, I2C and SPI.

```rust
hermes::rtio_define!(R, sqes = 8, cqes = 16, pool = 8 * 16);
hermes::rtio_uart_iodev!(SERIAL, hermes::uart::ConsoleDevice, &hermes::uart::CONSOLE, Some(20_000));
static SENSOR: hermes::rtio::I2cIodev = hermes::rtio::I2cIodev::new("i2c0", 0x48);

R.prepare(Sqe::tiny_write(&SENSOR, &[0x00]).unwrap().transaction())?;   // one transfer: the register,
R.prepare(Sqe::read(&SENSOR, value).chained())?;                        // then its value, with a repeated START,
R.prepare(Sqe::write(SERIAL.tx(), b"read it\n"))?;                       // then a line, only if that worked
R.submit(3, Timeout::Forever)?;
let stream = R.prepare(Sqe::read_multishot(SERIAL.rx(), 1, 16))?;      // and what's typed, for ever, into the pool
```

**Where things are.** As everywhere else, the decisions are in `kcore`, in safe code, against models: `kcore::uart` is receiving
into the caller's buffers with a swap and an idle timeout, and sending from one; `kcore::rtio` is the executor; `kcore::spi::pl022::pump`
is one step of a transaction from its interrupt. Drivers get `UartIrq`, Zephyr's FIFO-level interface, and the PL022 a job cell for its
handler. The kernel has `hermes::uart`, `hermes::rtio` and the iodevs.

| Zephyr | Hermes | Kconfig | Label | Against |
|---|---|---|---|---|
| `uart_irq_*`, `uart_irq_callback_set` | `UartIrq`, `Port::irq_driven` | `UART_INTERRUPT_DRIVEN` | *runs* | A handler of a test's own, echoing lines, and under the asynchronous API, on 30 boards |
| `uart_tx`, `uart_tx_abort`, `uart_rx_enable`, `uart_rx_buf_rsp`, `uart_rx_disable`, `uart_callback_set` | `Port::tx`, `tx_abort`, `rx_enable`, `rx_buf_rsp`, `rx_disable`, `set_callback` | `UART_ASYNC_API` | *runs* | PL011, NS16550 by memory and by port, CMSDK, SiFive and Cadence, as each board's console, with the runner writing down the line |
| `spi_pl022` with `CONFIG_SPI_PL022_INTERRUPT` | The same | `SPI_PL022_INTERRUPT` | *runs* | QEMU's PL022 on MPS2, in loopback and with its NOR chips |
| `subsys/rtio`: queues, chains, transactions, priorities, the mempool, multishot, cancelling | `kcore::rtio`, `hermes::rtio` | `RTIO` | *runs* | 39 boards, over the simulated buses |
| `rtio_workq`, `i2c_rtio_default`, `spi_rtio` | The RTIO worker; `I2cIodev`, `SpiIodev` | `RTIO_WORKQ` | *runs* | QEMU's SBCon with its TMP105 and AT24, and its PL022 in loopback, polled and by interrupt, on `qemu_cortex_m3`; the simulated buses everywhere |
| A UART's RTIO iodev | `rtio_uart_iodev!` | `RTIO` and `UART_ASYNC_API` | *runs* | 22 consoles, and `samples/serial_rtio` |
| `uart_async` over DMA | | | *absent* | Nothing on QEMU paces a UART's DMA: see §7.24 |
| Interrupt-driven I2C | | | *absent* | No I2C controller here interrupts a CPU: below |

**Receiving.** A caller gives a buffer, and the next when asked, by `RxBufRequest`. A full one is said, handed back and swapped for
the next, and what's arrived in one that isn't full is said when the line's been quiet for the timeout given. With no next buffer
given in time, receiving stops: the rest stay in the UART, and QEMU's models hold back what's still to come rather than lose it, as
a UART with flow control would. That's tested, and so is a flood of 1,000 bytes at whatever rate the runner can write them, into
16-byte buffers, with not a byte lost, which the console's own input, with its ring, drops 744 of. A byte the UART reports an
error with is dropped, and receiving stops, saying why: PL011's data register, a 16550's line status and Cadence's status say it.
QEMU never reports one, so that's *model*.

**Where callbacks run, and the bug that decided it.** Events go to the callback with the kernel lock held, as a timer's expiry
does, from the handler, the idle timer, or the call that caused them. Without that, `rx_enable` looking for bytes that came while
the interrupt was off, and the handler doing the same, interleaved what they said: on every PL011 board, `0123456789012345671890...`.
A callback can call the port, as the borrow of its state ends before it's called.

**What each UART's model needed.** A CMSDK UART's transmit status says the buffer's emptied only if its interrupt was on as the byte
went, and it stays up, line and all, until it's cleared, enabled or not, so disabling one clears it too; its receive status is the
same, so `rx_enable` looks at once for what came while it was off. A 16550's FIFO is cleared as it's turned on, which loses what came
before a port is first taken. SiFive's QEMU model raises its transmit interrupt whenever it's enabled, full or not, so its handler runs
over and over while the queue drains on QEMU's timer. QEMU's PL011 has no receive timeout, so its FIFOs stay off, and each byte
is an interrupt. A PC's console is on the IOAPIC's edge-triggered pin 4, as before.

**The PL022.** A thread's transaction is a job in a cell the handler shares. The caller puts the first FIFO's worth in, which sets the
interrupt off, and sleeps on a word of the driver's, by a futex the kernel gives drivers through `hermes_bus_block`. Each interrupt takes
what's arrived and sends no more than keeps eight frames on their way, asking for room to send while there's something to send, and
otherwise frames arriving or sitting there; the last one wakes the caller. A handler, or an image with no threads, polls as before. A
timeout takes the job out of the cell first, so that no handler can touch the caller's buffers once it's returned. The host model now
raises the receive and timeout interrupts as well, and `pump` is held to never overrunning and to ending with everything masked.

**What QEMU can't show.** A transaction that takes time someone else can use. QEMU's PL022 moves each frame inside the write that sends
it, so the next interrupt is due as soon as the last returns, and a 1,000-byte transaction is over before anything else runs. The same is
true of its ICH9 SMBus and of every UART's transmitter. Only receiving waits for something real, the runner's end of the line, and that's
where "a lower-priority thread ran while this one waited" is held to: `tests/drivers/uart` and `tests/rtio:uart` count a background
thread's loops across the wait. With a 2 ms idle timeout, a read could end at the next tick, before the background thread got a turn,
so those use 20 ms.

**I2C.** The SBCon on MPS2 has no interrupt at all: it's two lines, bit-banged. The ICH9 SMBus raises one, as PCI INTx, which isn't routed
here (§16, devices); its model also finishes a transaction inside the write that starts it. So no I2C transfer waits for an interrupt, on
any board, and that's said rather than faked.

**RTIO.** `kcore::rtio::Rtio` is the executor, over a buffer type the kernel picks: `&'static mut [u8]` to read into and `&'static [u8]` to
write from, moved into a request and handed back by its completion, as DMA's are (§7.24). A context is slots of requests, each with a
generation, so a handle to one that's finished refers to nothing; units of one or more requests joined as a transaction; chains of units;
and a completion queue.

- A unit goes to its iodev whole, one unit per iodev per context at a time, the most urgent first and in order among equals. A failed
  unit fails its first request with the error and the rest of it and its chain as `Canceled`, without starting them, as Zephyr's documentation
  says, and each still completes, with its buffers.
- Pooled reads are given a run of the pool's blocks when they start: the most asked for that fits in one run, and at least the least. A
  completion holds it until it's released, which in the kernel is when the `PoolRead` drops.
- Multishot reads start again as each finishes, until they fail or are cancelled. Running out of pool is a failure, as in Zephyr: a reader
  that falls behind sees the stream stop with `NoMemory`, rather than data dropped unseen. The completion queue should have room for that
  last one, or it's lost too, and counted as an overflow.
- Cancelling marks a request, and its unit. What hasn't started finishes as cancelled, taking its chain with it, whether its iodev is free or
  not. What has is told, through `Iodev::cancel`: the UART's stops a read at once, with what it has.
- Callback, delay and nop are the executor's own. A delay is a kernel timer per context, with a slot per request.

`hermes::rtio::Rtio` holds that behind the kernel lock and runs one loop per context that starts what's ready, run by whoever submits or
completes, which can be a handler, so an iodev's `submit` mustn't block. Waiting is on a futex word that counts completions. The I2C and
SPI iodevs run on one worker thread, as their drivers block: an I2C unit is one transfer, with a message per request; an SPI unit is one
controller transaction, a transceive or up to two writes and a read, as no controller here can hold a chip selected between its own
transactions. The UART's needs no thread: the asynchronous UART's handler finishes a request and starts the next. As a context gives an
iodev one unit at a time, a read waiting for input would hold back a write from the same context, so `SERIAL.rx()` and `SERIAL.tx()` are the
two directions as iodevs of their own. The sample found that.

**Found by mutation tests surviving.** Reading on past a buffer swap before telling the callback: with 16-byte buffers no burst
filled more than one, so a case of 4-byte ones was added, which a FIFO's burst fills several of. A wake that never came at the end of a
PL022 transaction: its caller slept 10 ms at a time and looked, which hid it, so it now sleeps once, and a test holds a transaction to well
under its timeout. Even so, QEMU can't show a lost wake, as its PL022's transaction is always over before the caller gets to sleep: that
mutation still survives, so it isn't in the list, and that the wake comes is untested. An I2C transaction split into one transfer for each request: the simulated EEPROM answers both alike, so the test counts
STOPs on its wires. A flag asking the pump to go round again: it couldn't matter, as the pump's last look and its stopping are under one
lock, so it's gone. Callbacks told with the lock let go don't make a mutation that puts back what the bug was, so the test that found it is
what holds to it.

**The seam for streaming sensors.** A sensor's FIFO is an `Iodev` that takes a multishot pooled read: in `submit`, `Context::pool_buf` says where
to put a round, and from the interrupt that says it's done, `set_filled` and `complete` finish it. The executor starts the next round with new
memory. A reader takes each completion with `consume_block`, decodes the `PoolRead`, and drops it; `Rtio::cancel` ends the stream, and the
iodev's `cancel` is where to stop the hardware. Nothing here depends on the sensor class, and nothing in it on this.

| Test | Boards | What |
|---|---|---|
| `//kernel/kcore:kcore_test`, `rtio::`, `uart::`, `spi::pl022::` | Host | Chains, transactions, priorities, pools, multishot, cancelling, stale handles, refusals, overflow, and 300 seeds of random chains and transactions against what the rules say; receiving under 500 seeds of random arrival, interrupts, late buffers and stops, with nothing lost or said twice; the PL022 by interrupt against a slow line |
| `//tests/drivers/uart:async_api` | 22 | Sending by interrupt; a short line said by the idle timeout; a long one through many buffers with a background thread running meanwhile; 1,000 bytes at full rate, all kept; buffers smaller than a burst, each swapped in time; stopping; running out of buffers, and the rest kept until there's another |
| `//tests/drivers/uart:irq_driven` | 22 | A handler of the test's own that empties and fills the FIFOs, echoing each line; handing the port back |
| `//tests/rtio:rtio` | 39, all with threads | The executor's own operations and delay; I2C transactions as one transfer; a failure cancelling its chain; SPI as one transaction, and what isn't refused; pooled reads; a stream that outruns its reader stopping with `NoMemory`; cancelling before a turn; refusals; timeouts |
| `//tests/rtio:uart` | 22 | Writing; reading to a quiet line with a background thread running; a multishot stream of 40 bytes through 16-byte rounds, and cancelling it while it waits; a write chained after a read |
| `//tests/rtio:qemu_buses`, `qemu_buses_by_interrupt` | `qemu_cortex_m3` | The I2C iodev over QEMU's SBCon, a TMP105's register written and read back as one transfer, an AT24 by a chain, nobody answering; the SPI iodev over the PL022 in loopback |
| `//tests/drivers/spi:pl022_irq`, `pl022_by_interrupt`, `nor_pl022_by_interrupt` | `qemu_cortex_m3` | The interrupt doing the work, a FIFO at a time; the existing suites again with it on, including QEMU's NOR chips |
| `//samples/serial_rtio` | 22 | A line service: a multishot read into the pool, and each line back in capitals |

**Limits.**

- One `Port` is made, for the console. A second UART of a kind with `UartIrq` takes a `uart_port!` of its own, with its node's lines, which
  no board here has had to do. The console's own output is polled, and comes out mixed with an asynchronous send, so don't print meanwhile.
- No DMA for any of it. §7.24 has why: no QEMU model here connects a request line, and the PL330 that reached a Cadence UART's FIFO on
  `qemu_zynq_a9` is unpaced, so it would only be the CPU's interrupt pacing a DMA, which is more machinery to send 16 bytes than writing them.
- Timers count milliseconds, so an idle timeout is at least one tick, and rounded up to them.
- A transmit is done when the last byte's gone into the UART, not out of it. There's no transmit timeout, as nothing here has flow control.
- `I2cIodev` and `SpiIodev` have run over QEMU's SBCon and PL022 and the simulated buses, and not the ICH9, which can only do SMBus's shapes
  of transfer. QEMU's chips answer a repeated START and a STOP then a START alike, so only the simulated bus, which counts STOPs, shows a
  transaction is one transfer.
- One worker thread for every blocking iodev, so a slow bus holds back the others. A full worker queue fails a unit with `NoMemory`.
- RTIO from user mode, and `RTIO_OP_AWAIT`, I3C and `RTIO_OP_I2C_RECOVER`/`CONFIGURE`, aren't here.
- Under the full suite at once, the SiFive UART has once lost the end of a run's last line after a pass, as §7.30 says it can.
### 7.33 Sensors that interrupt, batch, and fuse

What low-power devices, drones and headsets want of a sensor past `fetch` and `get`: to sleep until the part has something,
to take a FIFO's worth in one go with the time of each sample, to have the IMU on SPI, and an attitude out of it. All of it is
*model*: the parts are emulators by the same hand, on simulated buses, on every board.

```rust
static IMU: Stream = Stream::new();
imu.set_attribute(Channel::AccelXyz, Attribute::FifoWatermark, SensorValue::whole(13))?;
IMU.start(imu, Trigger::new(TriggerKind::FifoWatermark, Channel::AccelXyz))?;
loop {
    let length = IMU.next(imu, &mut buffer, Timeout::Forever)?;      // asleep until the interrupt
    read::for_each_frame(imu.decoder().unwrap(), &buffer[..length], Channel::GyroXyz, |frame| ...)?;
}
```

**Triggers.** As Zephyr's `sensor_trigger_set`: `Sensor::trigger_set(trigger, Some(sink))`, with kinds for data ready, a threshold,
motion, a FIFO's watermark and its being full. The part's INT1 goes to a GPIO pin, by `irq-gpio-path` and `irq-pin` in its node,
set to interrupt on the way up. The handler notes the time and sets the sensor's bit in `drivers::sensor::trigger`, and one work item
on the system queue, for every sensor, sees to each bit raised: it asks the part what it was, which clears what it latched, and
tells each `TriggerSink` that wanted that kind, in the work queue's thread, where it can use the bus. That's Zephyr's
`CONFIG_*_TRIGGER_GLOBAL_THREAD`, without the per-driver choice of a thread of its own. Edge, not level: what each part latches
keeps the line up until it's been seen to, and seeing to it, or reading the data for data ready, brings it down for the next. A
sink that never reads after data ready hears no more, as in Zephyr. `CONFIG_SENSOR_TRIGGER` builds this, off by default on the two boards with
16 KiB of RAM, where its work item and table alone took `tests/dma:emul` past what fits, and `CONFIG_SENSOR_TRIGGER_SLOTS`
is how many sensors can have it. `hermes::sensor::Stream` is a sink with a semaphore, so a thread can sleep in `next` and then read.

**Reading now, decoding later.** As Zephyr's `sensor_read` and its decoders, `Sensor::read` copies what the part has, raw, into the
caller's buffer behind a 24-byte header: which part, the settings its values depend on, how many samples, when the newest was taken,
and the period. With the FIFO on, that's all of it, in one burst on the LIS3DH and a word at a time on the LSM6DSO; without, the
latest sample. A part's `Decoder`, a static, makes `Frame`s of a channel from it, each with its own timestamp, and refuses another
part's buffer or one cut short. The newest sample is timed by the interrupt, if one came since the last read: it came at the
watermark, so the newest is a period on for each sample past it. Without one, it's as of the read. The rest are a period apart
before it. That's no better than the kernel's tick, and `hermes_sensor_now_ns` in `hermes::sensor` is where a finer clock goes.

**The seam for RTIO.** The buffer is the whole contract between reading and decoding. An RTIO backend would be another way to fill
it: a chain of bus operations that does what `RegisterPart::read_raw` does, completing into the same layout, with `read::newest_at`
for the time. Decoders wouldn't change, and nor would anything above them. Today `read` runs the bus in the caller's thread, and
there's no `SENSOR_STREAM` submission that completes on each trigger; `Stream` is what stands in for it.

**On either bus.** `kcore::sensor::transport` has `Transport`, a part's registers wherever they are, and `RegisterPart`, a part written
over it. `Style` says how an access starts: ST's older parts ask for the pointer to move on by a bit, on I2C the top one of the
register and on SPI the one under the read bit; the LSM6DSO's and Bosch's move on by themselves, and Bosch's are written with the read
bit clear. The BME280, LIS3DH and LSM6DSO are `RegisterPart`s, and `drivers::sensor::wired` puts each on whatever its node is under,
which it finds by asking the parent for an I2C bus and then an SPI controller. On SPI, mode 3 at `spi-max-frequency`, with a chip select
on a GPIO pin. `OnI2c` makes a `RegisterPart` a `SensorPart` again, for what wants the older trait.

**The parts.** The LIS3DH gains its 32-sample FIFO, in stream mode; a threshold on any axis's magnitude, latched until it's asked
about; and its rate. The LSM6DSO, from ST's DS12140, is an accelerometer and a gyroscope with a FIFO of tagged words, continuous,
both at one rate, and its die's temperature, without its own timestamps in the FIFO or its motion, tap and tilt engines. Its emulator
has 64 words where the part has far more. Where an emulator chose what a datasheet left open, its module says.

**The simulated buses.** `hermes,sim-sensor-spi` has a BME280, a LIS3DH and an LSM6DSO on chip selects 0 to 2, which are pins of a GPIO
port the drivers move and the controller looks at: none active answers with nothing, and more than one is counted as a violation, as is a
mode or speed the parts can't take. Both simulated buses drive their parts' interrupt lines onto a simulated port, after every
transaction and everything done to a model. **A simulated port calls back there and then, in the thread that moved the line**, not
in an interrupt handler. The driver's half that runs there does only what a handler could, so this shows the deferral works, not that it
works from a real interrupt. No QEMU board can show that: QEMU's sensor models that have an alert line, such as its TMP105, can't have
it wired to a GPIO controller from the command line, so it's *absent* on QEMU.

**Fusion.** `kcore::sensor::fusion` is quaternions and Madgwick's filter in its six-axis form, in `f32`, with its own square root and
trigonometry, as `core` has none. Integration at a fixed rate is exact for a rate held over the step, by the exponential, rather than
first order, and its tests hold it to a constant rate's angle at any step size, a varying one's integral converging with the square of
the step, and the order of turns about different axes. The filter's tests fly a body turning about all three axes from a wrong start,
with a gyroscope that reads high and noise on both, and hold roll and pitch to within 2 degrees after it settles; the gyroscope alone drifts
more than 20. Yaw has nothing to correct it without a magnetometer, which isn't in yet. Zephyr's sensing subsystem, its sensor manager and
virtual sensors, isn't here.

**The sample.** `samples/attitude` is the whole path on 39 boards: the LSM6DSO batching at 104 Hz, its watermark interrupt waking the
sensor thread through the work queue, a batch read and decoded, and the filter stepped once a sample. A thread playing the world turns the
model and feeds it what a real one would measure.
### 7.34 Audio and signal processing

Zephyr's I2S class, its audio codec properties, and the signal processing that `subsys/dsp` hands to CMSIS-DSP, written
here from the virtio specification's §5.14, Zephyr's documented behaviour and the textbook formulas.

```rust
let sound = hermes::audio::get("sound0").unwrap();
sound.configure(Direction::Tx, &Config { format: Format::S16, channels: 2, rate: 48_000, block_size: 1920, timeout_ms: 100, blocks: 4 })?;
sound.write(&block)?;                                   // copied into a slot, waiting for one if all are full
sound.trigger(Direction::Tx, Trigger::Start)?;
sound.set_property(Property::OutputVolume(-12), Channel::All)?;   // half decibels
sound.apply_properties();
sound.drain(Direction::Tx, 1000)?;                      // Ready once the last block is gone
let (least, mean, most) = sound.latency_us(Direction::Tx);
```

**Where things are.** `kcore::audio` has the types, `Stream`, which is Zephyr's state machine per direction (NotReady, Ready,
Running, Stopping, Error, and which of Start, Stop, Drain, Drop and Prepare each allows), the `I2s` trait drivers implement, a codec
in software, and the emulator. `kcore::virtio::snd` is the virtio protocol and the driver's logic, against a model of the device in its
tests, on both transports. `drivers::audio` has the two drivers behind `IrqCell`s, and `hermes::audio` the waiting. A driver never waits:
a block with nowhere to go is `Full`, and the kernel waits on a semaphore that the device's interrupt gives, or for a device with none, a
kernel timer every block's time. `CONFIG_I2S`, `CONFIG_I2S_EMUL` and `CONFIG_I2S_VIRTIO` follow the devicetree, and need threads.

**Blocks and slots.** Zephyr hands a driver blocks from a memory slab and gets them back. Here a block is copied into one of the
device's slots, which are that slab: everything virtio does goes through its shared memory anyway (§7.16), and a caller's buffer is free
as soon as `write` returns. `Config::blocks` is the slab's size, how many may be queued, and so the latency a writer chooses. Running out
while running is an underrun and receiving with nowhere for the next is an overrun, as Zephyr has them: each is counted and puts the
direction in Error, until `Prepare` or `Drop`.

**Virtio's sound device.** Four queues: commands, polled from the thread that asks, as they're answered at once and are the only thing an
interrupt can't do; events; and a queue each way, which interrupt. This is the first virtio driver here to wait for interrupts, so the
transports gained `take_interrupt`: MMIO's status and acknowledge registers, and PCI's ISR byte, which is now found among the capabilities.
An MMIO slot's line is in the devicetree. PCI's INTx routing is the machine's, and the slot is QEMU's command line, so an image says it with a
`hermes,virtio-pci-intx` node: slot 6 at the I/O APIC's pin 22 on `q35`, slot 2 at SPI 5 on `virt`, and slot 2 at the PLIC's 34 on RISC-V's.
The line is shared, and the driver claims it only when the device says it was its. A block is a header naming the stream, the samples, and a
status on a line of its own; captured samples and their status are one writable buffer. `Stop` is `PCM_STOP`, and a drain finishing in an
interrupt leaves the device's stream running with nothing to play, which the next command from a thread stops. `Drop` and `Prepare` are
`STOP`, `RELEASE`, which has the device hand back all it holds, and `SET_PARAMS` and `PREPARE` again.

What the device means by done: QEMU gives a buffer back once it has copied it into its audio backend, not once it's been heard. So a test that
ends straight after a drain loses the end of its recording: it waits 300 ms first. Latency here is from `write` to that.

**What runs, and against what.**

| What | Against | How it's checked |
|---|---|---|
| Playing, on both transports, by interrupt | `virtio-sound-device` on `qemu_arm64`, `qemu_riscv32`, `qemu_riscv64`; `virtio-sound-pci` on those and `qemu_x86_64` | QEMU records it with `-audiodev wav`. `tools/qemu_runner/audio_check.py`, on the host, finds five tones in order and at their lengths by Goertzel, and the whole exactly 48,000 samples long, with no step between samples bigger than the highest tone can make: no block lost, repeated or replaced by silence |
| Capturing | QEMU's `-audiodev none`, which captures silence at the rate of its clock | 50 blocks of 10 ms in 417 to 495 ms, all zero, none overrun. No backend here can put a signal into capture: `wav` has no input, and the rest need a sound server. What's captured is only *model*, by the emulator's loopback and `kcore`'s model |
| The class, states, waiting, codec | `hermes,i2s-emul` on all 44 boards | A hash of what it played, against what was written; the loopback; timeouts |
| Jacks and channel maps | `kcore`'s model only | QEMU's device has none to report by default |

**Latency, as QEMU does it.** `tests/drivers/audio:latency_*` play a tone for 500 ms at each period and depth against `-audiodev none`, and print
what they find. These are QEMU's numbers, on a host running other things, with a load of 70 on 24 cores when these were taken, and say nothing
about a real device. Mean latency is the depth times the period, less a little: 18 ms for two of 10 ms, 36 ms for four, 69 to 74 ms for eight.
The shortest period that played 500 ms without running out:

| | 2 deep | 4 deep |
|---|---|---|
| `q35`, PCI, QEMU's audio timer at its default 10 ms | 20 ms | 5 ms |
| `virt`, arm64, MMIO, 10 ms timer | 20 ms | 10 ms |
| `q35`, PCI, `timer-period=1000` | 2 ms | 1 ms |

QEMU takes from the queue each time its audio timer fires, so the depth times the period has to be more than its timer's period, with room
for the host's delays: that's what the table shows, and why only ten milliseconds four deep is held to anything by a test.

**The codec.** Neither device has a codec to send volume to: QEMU's virtio device implements no controls. So `audio::codec::SoftCodec`, one in
each driver, scales samples as they're copied in or out, in Q15, by Zephyr's properties: set, then applied together.

**DSP.** `kcore::dsp`, re-exported as `hermes::dsp`: Q15 and Q31 that saturate and round to nearest, FIR filters, biquads in cascades with
the cookbook's designs, a real FFT by a complex one of half the size, Goertzel, a mixer, a linear rate converter, an oscillator on a table of
1024 sines, and an envelope. Each comes in fixed point, for what has no FPU, and `f32`. `core` has no `sin`, `exp` or `sqrt`, so `dsp::math`
has them as `const fn`, which makes the tables in flash at compile time. Error bounds are in each module's documentation, and the host tests
hold them against NumPy's values and the definitions in `f64`: a FIR exact to half a step; a Q31 biquad within 10⁻⁶ of full scale over 4000
samples of noise; a Q31 FFT of 64 points within 8 steps of Q31 per stage of exact, over `N`; the oscillator within 1.5 steps of a sine. There's no
`CONFIG_DSP`: it's plain code, free unless called, as §7.29's libraries are.

**The sample.** `samples/synth` plays an arpeggio through an envelope, a fourth-order low-pass and the device's volume, and listens to each
note on the way out with Goertzel and an FFT, in fixed point: on virtio's device on the four boards that have it, and the emulator, at 8 kHz in
mono, on the other 37.

**Mutations.** `ci/mutation_test.py audio: dsp:` has 31, and none survives. One did at first: an MMIO interrupt never acknowledged went unseen
on `qemu_riscv64`, as QEMU's PLIC only takes a rising edge as pending (§7.24), so the line held high raised nothing more and the test still
passed. On `virt`'s GIC it's a level, and comes again and again, so the tone test now holds the interrupts to four a block, and that mutation
is run on arm64.

**Limits.** One stream each way, 8 slots of at most 4096 bytes, 16 or 32-bit signed samples. No DMIC class, as QEMU has nothing that captures,
and no I2S controller of any SoC, as QEMU models none that does anything. Nothing has been heard on hardware.
### 7.35 Automotive: CAN FD, ISO-TP's 2016 edition, UDS, J1939 and LIN

CAN FD in the class of §7.28, a board with real CAN FD controllers, and the protocols a vehicle's ECUs speak
over them. Everything that decides anything is in `kcore`, with time passed in as milliseconds, and tested on the
host; the kernel has the controllers, the threads and the clock.

```rust
let can = hermes::can::get("can0").unwrap();
can.set_fd_mode(true)?;                       // CONFIG_CAN_FD_MODE, or Unsupported
can.set_bitrate(500_000)?;
can.set_bitrate_data(2_000_000)?;
can.start()?;
can.send(&Frame::fd(Id::Standard(0x123), &[0; 64])?.with_brs()?)?;

let open = CHANNEL.open_with(can, Id::Standard(0x7e0), Id::Standard(0x7e8), isotp::Options::FD)?;
let client = uds::Client::new(&open);
client.session(Session::Extended)?;
client.unlock(1, &key)?;
client.download(0x0800_0000, &firmware)?;
```

**CAN FD.** A `Frame` holds up to 64 bytes, at a length a data length code says (`dlc_to_len`, `len_to_dlc` and
`fd_len_at_least` for padding), with bit rate switching and the error state indicator, as Zephyr's `CAN_FRAME_FDF`,
`BRS` and `ESI`. A controller has `capabilities`, a data phase's timing (`set_timing_data`, `set_bitrate_data`, worked
out as the nominal phase's is) and `set_fd_mode`, Zephyr's `CAN_MODE_FD`: without it a CAN FD frame is refused by `send`,
and one received goes to nobody. All of it's additive: every call there was is as it was, the new trait methods have
defaults, and `MAX_DATA` is still 8, with `MAX_FD_DATA` beside it. `CONFIG_CAN_FD_MODE` is what lets a controller go into FD
mode at all, and what makes ISO-TP's queues hold 64 bytes a frame rather than 8. The cost that's paid either way is a `Frame`
of 72 bytes where it was 14.

**Timestamps.** With `CONFIG_CAN_RX_TIMESTAMP`, `Frame::timestamp` is when it came, by a free-running 16-bit count: the
controller's own, where it has one, as Versal's does, and otherwise the kernel's ticks as the frame's taken out. As in Zephyr,
what a count is depends on the controller. When a frame came isn't what it is, so two frames that differ only in that compare
equal. Without the option it's 0.

**Frames in the order they came.** A controller's frames were taken out by its interrupt and by `send` and `poll` on a thread,
and the interrupt could take the next frame and hand it on while the thread was holding the one before. A transport
protocol then sees a gap. Linux's J1939 on the other end (below) saw one in two runs of six, mid-transfer on Versal, whose FIFO
can't have overflowed, and this is what fits. A drain from a thread now masks interrupts until it's done, and a handler that
sends from inside one leaves what's come meanwhile to it; no run has seen a gap since.

**`qemu_versal`.** QEMU's `xlnx-versal-virt`: two Cortex-A72s with a GICv3, a PL011, and two CANFD controllers, which
`-machine canbus0=,canbus1=` put on a `can-bus`. Given an ELF, QEMU starts the first CPU at EL3 with no PSCI, which the
port leaves for EL1 as on `virt,secure=on`, and the second powered off. Its addresses and lines are from the devicetree
QEMU makes for it, by `-machine dumpdtb=`. It's in the registry with the other arm64 boards (§7.26).

**Xilinx's CANFD**, from AMD's PG223 and the Versal TRM, checked against QEMU's model, `xlnx-versal-canfd`. One transmit
buffer, as frames go one at a time, its ready request bit down again meaning it's gone, and its cancel request for
taking it back. One acceptance filter, left open, as `FilterTable` decides: with none on, this controller keeps nothing at
all. The receive FIFO's read index moves on by writing its increment bit. Interrupts are for frames received, the FIFO
overflowing and bus-off, and a frame's received flag is cleared before the FIFO's looked at, so that one arriving after
it's been seen empty raises it again.

| Found in QEMU's CANFD | So |
|---|---|
| A frame goes as its ready request's written, and nothing on the bus can refuse it | Taking one back, and a frame nobody acknowledges, are only checked against the model |
| The error counters, error states, bus-off and the error status register never change | `state` and bus-off are *model* |
| Its timestamp counts its 24 MHz reference clock, and wraps every 2.7 ms | The test of it allows for that; what a real part counts isn't claimed |
| It ignores both phases' timing, and has no transmitter delay compensation, which this doesn't set | Timing goes in as PG223's registers say, unchecked by anything but the model |
| The error state indicator can't be sent, as a real one sets it by its own state | ESI is only received, and only checked against the model |
| RX FIFO 1, mailbox mode and the TX event FIFO are there | Unused |

**ISO-TP, 2016.** `Sender::with_frame_len` and `Channel::open_with(.., Options)`: frames of any CAN FD length, a single
frame past 8 bytes saying its length after a zero, a first frame saying a length past 4095 in 32 bits, and frames padded
with 0xcc to a length a code says. A receiver takes both editions, learns the sender's frame length from its first frame,
and refuses what the standard does, such as an escape that needed none, or a consecutive frame that isn't as long as the
first and isn't the last. `Channel::open` is the 2004 edition as it was, to 4095 bytes.

**UDS**, ISO 14229-1, `kcore::can::uds` and `hermes::uds` behind `CONFIG_UDS`. A server has the default, programming and
extended sessions, with S3, and DiagnosticSessionControl, ECUReset, ReadDataByIdentifier (several at once),
WriteDataByIdentifier, SecurityAccess, RoutineControl, TesterPresent, RequestDownload, TransferData and RequestTransferExit,
with their negative responses and suppressing positive ones. What it serves is an `Application`'s, which says
`Progress::Pending` for what takes a while: the server answers 0x78 and asks again with the same request, saying 0x78 again
well inside P2*. Security access is a `SecurityAlgorithm`'s seeds and keys, with three attempts and then ten seconds of
refusing seeds; `XorAlgorithm` is an example that protects nothing, for a crypto library's to replace. A new session
locks it again, and leaving for the default ends any download. Downloads count their blocks round from 255 to 0, and a
block sent again, as when an answer went missing, is answered and not written twice. `FlashDownload` puts one in a
flash partition, erasing a block a call so that the tester's told 0x78 while it goes. A `Client` is the tester, waiting P2
and then P2* through each 0x78. Physical addressing only.

**J1939**, SAE J1939-21 and -81, `kcore::can::j1939` and `hermes::j1939` behind `CONFIG_J1939`. PGNs in 29-bit identifiers,
PDU1 and PDU2; NAMEs; claiming an address, which stands after 250 ms unchallenged, is given up to a lower NAME and
another taken from the self-configurable range 128 to 247, or else "cannot claim" sent after a delay from the NAME;
requests for claims answered; and the transport protocol, a broadcast (BAM) 50 ms a packet and RTS/CTS to one node,
with end of message acknowledgement, aborts, and T1 to T4. A `Node` belongs to the thread that polls it, takes messages
of up to its `N` bytes (1785 by default, about 5.5 KiB of buffers on that thread's stack), and hands on only the PGNs it's
asked to keep to. `set_packets_per_cts` asks for fewer at once, for a controller whose FIFO holds few.

**LIN**, `kcore::lin`: protected identifiers, classic and enhanced checksums, a master that runs a schedule table,
refusing a slot too short for its frame by the specification's 1.4 times, and slaves that publish and subscribe, over a
`LinUart` that sends and detects a break. Zephyr has a LIN controller class, `drivers/lin.h`; this is the protocol above
one, and there's no LIN bus to run it on here, so it's *model*.

**A stranger on the bus.** `can_peer` on a `hermes_test` moves the run into a user and network namespace of its own,
where a vcan interface needs no privileges, joins QEMU's bus to it by `can-host-socketcan`, and runs a Python script
on it with Linux's own sockets: raw CAN, `CAN_ISOTP` and `CAN_J1939`. Nothing leaves the namespace, so runs side by side
don't hear each other. `tests/net/linux_peer.py` is Linux's ISO-TP sending messages from 7 to 8000 bytes for the image
to echo back reversed, in CAN FD frames and classic ones, then a UDS tester over it, then Linux's J1939 sending 1000 bytes
by RTS/CTS to the image's node and taking a BAM and RTS/CTS back.

What Linux showed, beyond the ordering above: QEMU hands on in a burst whatever came while it was held up, however far apart
it was sent, so separation times don't help, and a block can't be more than the controller's FIFO holds. That's five
classic frames in an SJA1000's 64 bytes, so the Kvaser run asks for blocks of 4, by ISO-TP's block size and J1939's packets
per CTS.

| Test | Boards | Against |
|---|---|---|
| `kcore::can`, `isotp`, `uds`, `j1939`, `lin` | The host | ISO 11898-1's lengths, the standards' layouts and LIN 2.1's worked checksum; a model of PG223; nodes on a simulated bus, with frames lost; nonsense |
| `//tests/drivers/can:loopback_fd` | `ALL_BOARDS` | The loopback controller in FD mode, with timestamps |
| `//tests/drivers/can:xlnx_canfd` | `qemu_versal` | QEMU's two CANFD controllers on one bus: every test of a controller of §7.28, and CAN FD's frames, data phase, loopback and timestamps |
| `//tests/net:isotp_fd`, `uds`, `j1939` | `ALL_BOARDS` | Themselves, through the loopback controller |
| `//tests/net:isotp_fd_canfd`, `uds_canfd`, `j1939_canfd` | `qemu_versal` | Themselves, between the two controllers, with CAN FD frames but for J1939 |
| `//tests/net:linux_can_canfd`, `linux_can_kvaser` | `qemu_versal`, `qemu_x86_64` | Linux's ISO-TP and J1939, and a UDS tester of this repository's on Linux's ISO-TP |
| `//samples/can_ecu` | 40 by loopback; Versal, ZynqMP, `q35` and `virt` on two controllers | Itself |

**What each thing is.** *Runs*: CAN FD on the loopback controller and on QEMU's CANFD, timestamps, ISO-TP's 2016 edition
against itself and against Linux's, J1939's claiming and transport protocol against itself and Linux's transport protocol, the
UDS server against a tester of this repository's on Linux's ISO-TP and on its own. *Model*: CANFD's bus errors, error states,
bus-off and taking a frame back, its ESI, and its timing on a real bus; LIN, all of it; UDS's client against any server but
this one. *Absent*: UDS's functional addressing, upload, ReadMemoryByAddress, DTC services and the rest of ISO 14229's
services; J1939's extended transport protocol past 1785 bytes, commanded addresses and NAME management, and diagnostic
messages beyond sending a DM1 as bytes; CAN FD on the SJA1000 and Xilinx's classic controller, which can't; hardware filters,
on every controller.

**Limits.** `can_peer` needs `unshare`, and a kernel that makes a vcan interface in a user namespace without root, as
this host's does; one that won't fails those two tests, saying so. The UDS client's buffers are about 2.5 KiB, so the sample isn't on the two boards with 16 KiB
of RAM. A J1939 node's thread needs its stack to have room for it.
### 7.36 Flight: what a drone's flight controller needs

The drivers and protocols between a flight controller and what's around it: its receiver, its ESCs, its GNSS, its
ground station and the rest of its CAN bus, and what it does when one of them goes. The attitude estimate and the IMU
that it comes from are §7.28's sensors' business, and aren't here, so nothing here closes a control loop. As elsewhere,
the protocols are in `kcore`, a byte or a frame at a time, and tested on the host; what's in the kernel gives them a
clock, a line or a bus.

| What | Where | Label | Against |
|---|---|---|---|
| PWM capture | `kcore::pwm::capture`, the `Pwm` trait, `hermes::pwm::capture_cycles` | *model* | The emulator, fed edges or its own output. No timer in QEMU captures an input |
| Quadrature decoder | `kcore::qdec`, `hermes::qdec`, `hermes,qdec-emul` | *model* | The emulator's lines, moved by the test |
| SBUS, CRSF | `kcore::rc`, `hermes::rc` | *runs*, against generated frames | Streams from `tools/flight_frames/rc_frames.py`, fed down the console by the host, on 39 boards |
| PPM | `kcore::rc::ppm` | *model* | PWM capture's periods, on the emulator |
| OneShot125, OneShot42, Multishot, PWM | `kcore::esc::analog`, `hermes::esc::AnalogEsc` | *runs*, in its interface | QEMU's SiFive PWM's registers; the emulator elsewhere |
| DShot150/300/600, bidirectional | `kcore::esc::dshot` | *model* | The handbook's example and a model of the line |
| GNSS | `kcore::gnss`, `hermes::gnss` | *runs*, against published sentences and pyubx2's frames | And a generated stream down the console, on 37 boards |
| MAVLink 2 | `kcore::mavlink`, `tools/mavgen` | *runs*, against pymavlink and a Python station | pymavlink 2.4.50's frames on 41 boards; a station in `tools/net_peer` over slirp on 4 |
| DroneCAN | `kcore::can::dronecan`, `hermes::dronecan` | *runs*, against itself | pydronecan 1.0.27's frames on the host; two nodes on `can_loopback` on 39 boards and on QEMU's SJA1000 pair |
| Failsafe | `kcore::failsafe`, `hermes::failsafe` | *runs* | The kernel's clock and a task watchdog channel, on every board |

**Feeding a line.** None of QEMU's UARTs can be told a frame's timing, and the receivers' and GNSS's streams aren't
text that a session could describe. So `hermes_test` and `hermes_sample` take `feed`: files sent whole to the image's
console input each time it prints `HERMES-FEED`. Every byte value comes through as it was sent on the 39 boards whose
console has an interrupt (`tests/flight:feed`). There's no UART class for a second port yet, which the asynchronous I/O work
is to bring, so receivers and GNSS read the console's input, and keep to parsers fed a byte at a time so that moving them
is a change of where bytes come from. On the simulator a stream has to fit the console's buffer, as it all comes at once,
and waits for it are forever, as virtual time can otherwise run past a wait's end before the host has sent anything.

**Receivers.** SBUS has no checksum: a frame is a `0x0f`, its footer (SBUS2's four as well as `0x00`) and four flag bits that are
always clear, and a frame refused starts the search again at the next `0x0f` in what was taken in, since the gap between frames
that really marks one isn't seen from a byte stream. The frame-lost and failsafe flags come through, and failsafe is a lost link
whatever the frames say. CRSF has a CRC-8 with polynomial 0xd5, and a refusal gives up only its address byte. Channels are TBS's
scale, 172 to 1811 for 988 to 2012 us. Telemetry back to a receiver is encoded, GPS, battery, attitude and flight mode, with the
flight controller's address first, as Betaflight sends it. What the line is, 100000 baud 8E2 inverted or 420000 8N1, is the
UART's, and nothing here or in QEMU has shown it. PPM believes a channel count after three frames in a row, after Betaflight.

**ESCs.** A DShot frame is 11 bits of value, a telemetry bit and a CRC of the nibbles, inverted for bidirectional DShot. Its bits are
compares of a timer's PWM channel at three quarters and three eighths of a bit, moved by DMA a bit at a time, and `burst_buffer`
interleaves several motors for one timer's DMA burst, with two zero compares after each frame. A bidirectional ESC's answer is 21
bits of GCR at 5/4 the rate, decoded from the times of its edges as a capture would give them, to the eRPM period or extended
telemetry by its prefix. No timer here has DMA to its compares, so DShot is a model, held to "DSHOT - the missing handbook"'s worked
example and a model of the line in both directions. The analog protocols are pulse widths on any `Pwm`; a rate is refused if it leaves
less than a fiftieth of the longest pulse between pulses.

**Failsafe.** After Betaflight's two stages: a hold, sticks level and throttle at a hover, then a landing at a lower throttle, then
stop. A link counts as back only after `recover_ms` of good frames, and a landing doesn't come back. A late control loop stops the
motors at once, from its task watchdog channel's interrupt, which calls the application's function to drive them, so a loop that's
stopped altogether still stops them. A stop lasts until a disarm and an arm with all well. GNSS loss counts only for a mode that says
it needs GNSS.

**GNSS.** `kcore::gnss` is Zephyr's `gnss` data in its units, as integers, with NMEA 0183 and u-blox UBX parsers, and a `Receiver` that
takes both on one line as a u-blox sends them, keeping UBX payloads, which can hold anything, away from the NMEA parser. NMEA's
checksum is required, a sentence is 82 characters at most, and a GSV set out of order is thrown away. A fix is told of once a GGA and
an RMC of the same time have both come, where Zephyr's driver publishes at each RMC with the last GGA. NAV-PVT is a fix only with
gnssFixOK, and its PDOP stands in for HDOP, which it doesn't carry. `hermes::gnss` sets the fix rate by CFG-RATE and waits for the ACK,
writing wherever the caller says. Host tests use the NMEA examples everyone quotes, u-blox's own, and frames from pyubx2 1.4.1, made once
in a scratch environment and kept as bytes.

**MAVLink.** MAVLink 2 from its specification: frames read from a byte stream that may hold anything else, version 1's read too, version 2
written with trailing zeros left off and extensions read back as zero, CRC-16/MCRF4XX with each message's CRC_EXTRA, loss counted by
sequence for each system and component, and signing, with replays refused, by a SHA-256 of its own until kcore has a cryptography
library. A message whose CRC_EXTRA isn't known can't be checked, so it's refused unless a router asks for it. The messages are generated
by `tools/mavgen` from MAVLink's own XML for them, kept in `tools/mavgen/messages.xml`, and a test regenerates them and holds CRC_EXTRA,
lengths and field order to pymavlink's. Frames pymavlink 2.4.50 made are read, and made again byte for byte, on all 41 boards. A ground
station in Python in `tools/net_peer` answers a vehicle's heartbeat over QEMU's slirp, asks for a position by COMMAND_LONG, lists and sets
parameters, and sends a heartbeat with a wrong signature and a replay, which the vehicle refuses. There's no serial transport or routing.

**DroneCAN.** UAVCAN v0: the 29-bit identifiers of messages, anonymous messages and services, the tail byte, transfers split into frames
with the CRC, seeded by the type's 64-bit signature, first, and a receiver that refuses a wrong toggle, another transfer's ID part way
through, a frame with no start, a transfer slower than 2 s, a CRC that disagrees and services for other nodes. The encoding is libcanard's.
NodeStatus, GetNodeInfo and ESC RawCommand are held byte for byte to pydronecan 1.0.27's frames. A `Node` is on a classic CAN controller by
one extended filter whose callback only queues frames, and whoever calls `spin` does the rest. Both ends of every bus test are this image's.

**The sample.** `samples/flight_controller` puts it together on 37 boards: CRSF fed by the host, one frame each 20 ms time round, a quad X
mixer straight from the sticks, DShot600 burst buffers, CRSF and MAVLink telemetry read back by a station's parser, a GNSS fix from NMEA,
and the failsafe holding, landing and stopping when the frames end.

**Found.** A decoder's rpm was worked out in 128-bit arithmetic at first, and on Xtensa it came out as zero while every other
board was right; in 64 bits it's right there too. That wasn't looked into further. MAVLink's on-target test had never seen a wrong
signature on SPARC until a mutation survived; a forged GetNodeInfo answer was taken until another did. Two of the receivers'
checks were the same: PPM's range for a channel was only tested by a glitch that also changed the channel count, which refuses
a frame anyway, and CRSF's bound on a length only ever held frames up, as a full buffer gets past any length in the end.
### 7.37 Cryptography, TLS and signed modules

Hermes had a virtio-crypto driver that did AES-CBC and nothing else in software: no hash, no MAC, no curve, a `random` that says
it isn't cryptographic, no TLS, and modules that were trusted for being loadable. Now there's all four of those.

| | Where | Kconfig | Against |
|---|---|---|---|
| SHA-256/384/512, HMAC, HKDF, AES-128/256-GCM, ChaCha20-Poly1305, X25519, Ed25519, ECDSA P-256 verification | `hermes::crypto::*`, from `hermes_crypto` | None: plain code, free if not called | FIPS 180-4 and NIST's SHAVS, RFC 4231, RFC 5869, NIST's GCMVS, RFC 8439, RFC 7748, RFC 8032, RFC 6979 |
| A CSPRNG: HMAC-DRBG with SHA-256 | `hermes::crypto::rng` | `CSPRNG`, `CSPRNG_RESEED_INTERVAL`, `TEST_RANDOM_GENERATOR` | NIST's DRBGVS, then virtio-rng |
| TLS 1.3, client and server | `hermes_crypto::tls`, and `hermes::net::tls::TlsStream` on TCP | `NET_TLS`, `NET_TLS_SERVER`, three buffer sizes | RFC 8448's trace, then OpenSSL 3.5.9 |
| HTTPS, and MQTT over TLS | `http::request_tls`, `mqtt::Client::connect_tls` | `NET_TLS` with `HTTP_CLIENT`; `MQTT_LIB_TLS` | Python's HTTP server and the peer's broker, on OpenSSL |
| Signed modules | `loader::load`, `tools/module_sign`, `hermes_module` | `MODULE_SIG`, `MODULE_SIG_FORCE`, `MODULE_SIG_KEY` | Itself: images signed at build time, and changed |

**Written here, or brought in.** Constant time is the hard part of cryptography, and the part a review is for: field arithmetic for
two curves, AES without tables, GHASH without branches. So the primitives are RustCrypto's (`sha2` 0.11, `hmac` 0.13, `hkdf` 0.13,
`aes-gcm` 0.11, `chacha20poly1305` 0.11, `p256` 0.14 with `ecdsa` 0.17) and dalek's (`curve25519-dalek` 5, `x25519-dalek` 3,
`ed25519-dalek` 3), which are what Rust's ecosystem uses, rather than a fourth implementation by the same hand as everything else.
What no crate does the way Hermes wants is written here: HMAC-DRBG, a DER and X.509 reader, TLS 1.3 itself, and the module trailer.
rustls was the other candidate for TLS: it needs `alloc` throughout, a provider for its primitives, and much more than an MCU wants.

**How they're brought in.** There was no Rust crate in the build until now, and `crate_universe` would mean its generated
`select()`s for target triples, which don't know `riscv64imac`, SPARC, MIPS or Xtensa. So it's done by hand, but not typed by hand:
`third_party/rust/Cargo.toml` says what's wanted with default features off, cargo resolves it into `Cargo.lock`, and `generate.py`
turns `cargo metadata` and the lock into `BUILD.crates.bazel`, a `rust_library` for each of the 47 crates, and `crates.lock.bzl`,
each crate's version and SHA-256. One repository rule fetches each `.crate` from crates.io and checks it, which is three lines of
`MODULE.bazel`. Build scripts are replaced by the cfgs they'd have set, and every crate gets the flag for its portable backend
(`sha2_backend="soft"`, `aes_backend="soft"`, `polyval_backend="soft"`, `chacha20_backend="soft"`, `poly1305_backend="soft"`, dalek's
`serial`): kernel threads don't save vector registers, x86_64's target has no SSE to use, and the portable backends are the ones that
are constant time on every target. So `cpufeatures` isn't built at all. Everything builds on all fourteen targets, with one exception
made: LLVM's Xtensa backend runs out of registers in dalek's field arithmetic at `-O1` and above ("cannot scavenge register without
an emergency spill slot"), so dalek is built at `-Os` there.

**What's constant time, and what's been checked.** Nothing here has been checked for timing: no test measures it, and no one has read
the generated code for these targets. What can be said is what the code is written to do.

- *Constant time by design*: SHA-2 (no data-dependent branches or indices), HMAC and the comparison of tags, which is `subtle`'s;
  AES, which is RustCrypto's fixsliced software AES with no tables; GHASH, whose portable POLYVAL multiplies without branching on
  data; ChaCha20 and Poly1305; X25519's Montgomery ladder and Ed25519's signing, in dalek's serial backend; HMAC-DRBG, which is only
  HMAC; the TLS Finished and record tags, compared with `ct::eq`. RustCrypto's AES, AES-GCM and ChaCha20-Poly1305 crates say they've had
  one audit by NCC Group, of earlier versions, with no significant findings. dalek says its logic is constant time and that it believes
  that survives compilation on x86_64; nothing's known of the 32-bit targets, Xtensa at `-Os` included.
- *Not constant time, by design*: Ed25519 and P-256 verification, which work on nothing secret. `p256` and `ecdsa` say their arithmetic
  and ECDSA have never been independently audited. X.509 and DER parsing, the handshake's state machine, and where a record's padding
  ends, all of which are on public data or, for padding, what RFC 8446 accepts as a length leak.
- *Wiped*: X25519 secrets, Ed25519 signing keys (dalek's own), the DRBG's state, handshake and application secrets once they're done
  with, and the keys derived for records. AEAD round keys inside RustCrypto's types are left as they are, with no `zeroize` feature.
  Nothing stops a secret being copied by the compiler first: that's the usual limit of wiping in Rust.

**The CSPRNG** takes 48 bytes of `entropy0` the first time it's asked: 256 bits of entropy and a 128-bit nonce, as SP 800-90A allows
from the same source. Then every `CONFIG_CSPRNG_RESEED_INTERVAL` requests, 4096 by default, it takes 32 more, and `reseed()` does
the same at once. Each request also mixes in the cycle counter and the clock, which aren't entropy, only something to make two images
seeded alike differ. It's as good as the device: virtio-rng is QEMU reading the host's `/dev/urandom`. With no device it refuses with
`NoEntropy`, rather than fall back on the clock as `hermes::random` does, so a board with no source has no TLS. The simulator's
entropy is SplitMix64 from a fixed seed, the same on every run, which is worth nothing as entropy; the CSPRNG refuses it unless
`CONFIG_TEST_RANDOM_GENERATOR` says otherwise, which is Zephyr's name for the same thing. It holds a mutex, so it's only for threads,
and it isn't reseeded on a fork or a resume from suspend, as neither exists here. `hermes::random` stays as it was, for jitter and the
like, and still isn't cryptographic.

**TLS 1.3** is sans-I/O: bytes from the network go in, bytes for it come out, application data in between. That's why it runs on the
host in full, and why `TlsStream` is only a loop over `TcpStream`. A connection's three buffers are the caller's, and anything that's
`AsMut<[u8]>`: `TlsStream` puts them on the heap, sized by `NET_TLS_IN_BUFFER` (a whole record, 16 645 bytes, by default),
`NET_TLS_OUT_BUFFER` and `NET_TLS_HANDSHAKE_BUFFER`, so a connection is about 25 KiB. What's supported:

- TLS 1.3 only (TLS 1.2 and DTLS 1.2 came later, §7.69), with TLS_AES_128_GCM_SHA256 and TLS_CHACHA20_POLY1305_SHA256, and X25519. Not TLS_AES_256_GCM_SHA384, no other group,
  no HelloRetryRequest, so a server that wants another group fails the handshake, and a client with no X25519 key is refused.
- The server's chain checked against anchors the application gives it, as DER: Ed25519 and ECDSA P-256 with SHA-256 or SHA-384.
  **No RSA**, which most of the public web still has somewhere in its chains, and no P-384, which Let's Encrypt's ECDSA root is. So
  this is for servers whose certificates a project issues itself. Names by `subjectAltName` only; validity checked only if the
  configuration has the time, which only the application can know, by SNTP or a clock; no revocation of any kind.
- CertificateVerify by Ed25519 or ECDSA P-256 with SHA-256. A server asking for a client certificate gets an empty one: there's no
  client authentication. No resumption, PSK or 0-RTT: tickets are read and dropped. No ALPN, OCSP stapling or record size limit.
- KeyUpdate both ways, close_notify, and every alert RFC 8446 asks for. A plaintext alert during the handshake is heard, as a peer
  that fails before it has keys can't say why any other way.
- The server has one Ed25519 key and its chain, ignores what it doesn't do (PSK, early data, SNI), sends a ChangeCipherSpec to a
  client in middlebox compatibility mode, and no tickets. `CONFIG_NET_TLS_SERVER` decides if it's built at all: `Connection` has a
  const parameter that takes the server's half of the handshake out of an image that can't reach it.

On the host, the key schedule and record protection are held to RFC 8448 §3 secret by secret and record by record, generated from
the RFC's text, as the vectors are. Then the two ends are put against each other: both suites, the server's preference, no suite in
common, an untrusted CA, the wrong name, an impostor's key, every bit of the server's flight flipped in turn, a bad Finished, pieces
of one byte, 40 KB of data, key updates both ways, a handshake message too big for its buffer, and garbage. In images,
`//tests/net:tls` runs on the four boards with virtio-net, against `tools/net_peer/tls_peer.py`: Python's `ssl`, which is OpenSSL
3.5.9 here. Each service there has its own certificate from `tools/net_peer/certs/make.sh`, which OpenSSL made and agrees about:

| Case | OpenSSL's end | What happens |
|---|---|---|
| Each suite in turn, 20 KB echoed | An Ed25519 chain | Connects, and OpenSSL's `tls-last` says the same suite |
| A P-256 chain with an intermediate signed with SHA-384 | Sends both | Connects |
| An expired certificate | Valid in 2020 | Refused with the time from the peer, and taken without it |
| A CA nobody trusts, the wrong name | | Refused, and OpenSSL logs `unknown ca`, `bad certificate` |
| An RSA leaf | | OpenSSL gives up first: no RSA scheme was offered, so it has nothing to sign with |
| TLS 1.2 only | | Refused, `protocol_version` |
| Asks for a client certificate | `CERT_OPTIONAL` | Gets none, and carries on |
| KeyUpdate, asking OpenSSL to update too, three times | | Both keep talking |
| HTTPS: GET plain, chunked and 100 KB, and a POST | Python's HTTP server on TLS | As over plain HTTP |
| MQTT: subscribe, publish at QoS 1, receive | The peer's broker on TLS | As over TCP |
| OpenSSL as the client, 30 KB echoed | `tls-connect`, through `hostfwd` | Connects, and verifies the image's chain and CertificateVerify |

A handshake with OpenSSL took 48 to 149 ms there, wall time under QEMU's TCG on a host that was heavily loaded by other builds at
the time, so it says little. On the Cortex-M boards there's no network, so `//tests/crypto:handshake` runs both ends in memory with
fixed randoms and `-icount shift=0`, where QEMU's clock counts instructions, a nanosecond each. Those counts don't depend on the
host's load, and on an in-order core like an M3 they're near cycles, though QEMU knows nothing of wait states or of the M3's
two-cycle loads, so a real part will take longer:

| Board | Client's handshake | Server's | 1 KiB each way, AES-GCM / ChaCha20-Poly1305 | Three P-256 verifications |
|---|---|---|---|---|
| `qemu_cortex_m3` (and M33, M55, alike) | 6.4 M instructions (1.4 M of it the ClientHello's X25519) | 4.6 M | 0.94 M / 0.20 M | 19.9 M |
| `qemu_cortex_m4` | 7.1 M | 5.1 M | 0.94 M / 0.21 M | 17.4 M |
| `qemu_riscv32` | 12.5 M | 8.9 M | 1.09 M / 0.29 M | 26.9 M |
| `qemu_arm64` | 2.6 M | 2.0 M | 0.43 M / 0.18 M | 5.9 M |

That's an Ed25519 chain of one certificate. A P-256 chain with an intermediate, as most servers have, costs the client three P-256
verifications more, which is three times its whole handshake again: at 64 MHz, a tenth of a second for Ed25519 and four tenths
for P-256. AES is the slow AEAD here, as fixsliced software AES is.

Code, on `qemu_cortex_m3`, by `tests/crypto:size_*`, images of nothing, of a client, and of a client and server, whose text the
linker rounds to 4 KiB: a client adds about 164 KiB of text and 12 KiB of read-only data, and a server 20 KiB more of text. That's
a lot for a small part. It's built at `-O3` like everything else, with P-256's generic big-integer arithmetic and dalek without
its tables; trying `-Os` for these crates, and leaving P-256 out where it isn't needed, are the obvious next steps, and neither
has been tried. RAM is the 25 KiB of buffers per connection, and about 10 KiB of stack for a handshake.

**Signed modules.** `hermes_module` signs every module as it's built: `<name>` is signed, and `<name>_unsigned` is the same without.
`tools/module_sign` is a host binary on `hermes_crypto::module_sig`, the same code the loader checks with, so the two can't disagree.
The signature is Ed25519, over a 32-byte context string and SHA-512 of the ELF image, in an 80-byte trailer after it: the signature,
the image's length, a version and `HERMESIG`. A kernel without `CONFIG_MODULE_SIG` never sees the trailer, as an ELF image is found by
its headers, and all of the loader's tests pass with every module signed. With it, `loader::load` checks first, before a byte of
the image is parsed: a module signed by another key, or changed anywhere, or with a trailer from another image, is `BadSignature`;
one with no trailer is `Unsigned` if `CONFIG_MODULE_SIG_FORCE` is set, and loads otherwise. That's the one way in, so it covers
modules embedded and started at boot, loaded from files, and the shell's `module load`. `CONFIG_MODULE_SIG_KEY` is the public key, as
hex, checked at compile time. The default is `tools/module_sign/dev_key.hex`'s, which is in the tree for anyone to sign with: a
product sets `--//tools/module_sign:key` to its own and the symbol to match. There's no revocation, no expiry, no second key, and
no rollback protection: an old module, properly signed, loads as well as a new one. A signature says who built a module, not that it's
any good; and a driver is still as trusted as the kernel, once it's loaded.

**The threat model, then.** Against someone on the network: confidentiality and integrity of TLS connections to servers whose
chains end at an anchor in the image, with the caveats above about time, revocation and RSA. Against someone who can hand the loader
an image: with `MODULE_SIG_FORCE`, nothing loads that the key's holder didn't sign. Not covered: anyone who can read memory or
attach a debugger, which reads every key; timing or power measured on the device, which nothing here has been checked against;
faults injected into a signature check; the build machine, which holds the signing key; and anything that shares the CPU's caches
with TLS on a board that has them. `p256` and `ecdsa` are unaudited, and verification isn't constant time, as it needn't be. Nothing
has run on hardware, and on QEMU, virtio-rng is the host's `/dev/urandom`, which says nothing of a real board's source.

### 7.38 A bootloader, updates and MCUmgr

Hermes had no bootloader, so an image was whatever QEMU's `-kernel` loaded, and nothing could replace it in the field. Now
there's MCUboot's job done by a Hermes image, the application's side of it, and MCUmgr to send it new images.

| | Where | Kconfig | Against |
|---|---|---|---|
| MCUboot's image format: header, protected and unprotected TLVs, Ed25519 over SHA-256 | `hermes_dfu::image`, `tools/image_sign` | None: plain code | MCUboot's imgtool 2.1.0: the same bytes, each verifying the other's |
| Trailers, swap types, swap through scratch with a log, recovery | `hermes_dfu::{trailer, swap}` | | Itself, on the host, with power lost at every operation twice; then QEMU killed mid-swap |
| The bootloader | `boot/mcuboot`, `hermes::dfu::bootloader` | `MCUBOOT`, `MCUBOOT_DOWNGRADE_PREVENTION`, `BOOT_SIGNATURE_PUBLIC_KEY` | Images from image_sign and from imgtool, on three boards |
| The application's side | `hermes::dfu::{mcuboot, flash_img, stream_flash}` | `BOOTLOADER_MCUBOOT`, `IMG_MANAGER`, `STREAM_FLASH` | The bootloader |
| MCUmgr: image and OS groups, over the console and UDP | `hermes_dfu::{cbor, smp, mgmt}`, `hermes::mcumgr` | `MCUMGR`, `MCUMGR_GRP_IMG`, `MCUMGR_GRP_OS`, `MCUMGR_TRANSPORT_UART`, `MCUMGR_TRANSPORT_UDP`, `MCUMGR_TRANSPORT_NETBUF_SIZE` | `tools/mcumgr`, a client written from Zephyr's SMP documentation on Python's standard library |

**Where it runs.** QEMU's `virt` machines have CFI flash kept in a file, which is what a bootloader needs: something that outlives
QEMU, so that the runner can kill it and start it again on the same flash. So `qemu_arm64`, `qemu_riscv32` and `qemu_riscv64`
(`BOOT_BOARDS` in `build/boot.bzl`) have MCUboot's partitions in their devicetrees, with Zephyr's names: `image-0` and `image-1`
of 4 MiB each and `image-scratch` of three sectors, all of 256 KiB, past where tests put a filesystem. The other boards don't have it:
`q35`'s flash is its firmware's, the MPS2 and MPS3 machines' "flash" is RAM to QEMU with no command set, and the rest have no flash
QEMU can keep. `qemu_arm64_smp` has the same flash, but starting an image from a bootloader with four CPUs means parking three and
handing them over, which isn't done: *absent*. Nothing has run on hardware.

**The bootloader is in RAM, and so is what it starts.** MCUboot normally sits in flash at the reset vector and runs the
application in place. Every Hermes image is linked to run from the bottom of RAM, so the bootloader uses MCUboot's `RAM_LOAD`
mode: it copies the image's body to its `ih_load_addr` and starts it there. The bootloader itself runs from `mcuboot_ram`, 8 MiB
at 48 MiB into RAM, chosen as its `hermes,sram` by `boot/mcuboot/mcuboot.overlay`, and may load into `mcuboot_load`, the 48 MiB
below, which its overlay enables and its MMU then maps (`MmuHardware::EXTRA_RAM`). QEMU loads the bootloader's ELF with `-kernel`
and puts it back at every reset, which is what ROM does; on RISC-V, whose `virt` with `-bios none` starts at the bottom of RAM,
the loader device puts the program counter at the bootloader's entry at each reset instead. The image it starts is the same image
`hermes_image` builds for the board, unchanged: `_start` is at its load address, so the entry is the load address.

Starting it is `Arch::boot_image`, a new method with a default that fails. On AArch64 the timers are stopped, the data cache is
turned off and cleaned and invalidated by set and way, then the MMU and instruction cache go off, the TLBs and instruction cache are
invalidated, and it branches: where `_start` expects to be after reset. On RISC-V in machine mode, interrupts off, `fence.i`, the hart
in a0. The kernel's `boot::chain_load` first empties the console and disables every interrupt line. QEMU models no caches, so the
cache maintenance has only been read against the architecture's manual, as in §7.22; RISC-V in supervisor mode can't do it at all.

**The format** is MCUboot's, so that imgtool's images boot and image_sign's verify with imgtool: a 32-byte header (magic
0x96f3b83d, load address, header size, protected TLV size, image size, flags, version as major, minor, revision and build), the
image, a protected TLV area (0x6908) if there's a security counter, then the TLVs (0x6907): `SHA256` of everything before them,
`KEYHASH`, SHA-256 of the Ed25519 key as DER SubjectPublicKeyInfo, and `ED25519`, the signature of the digest, which is how
imgtool's `sign_digest` and MCUboot's `bootutil_verify_sig` do Ed25519. Only `RAM_LOAD`, unencrypted, bootable images are taken.
Every length is checked against the slot before it's used, and a signature only counts after the key it's by has been named by
`KEYHASH` or `PUBKEY`, as in MCUboot. The bootloader hashes the body from RAM, after copying it, so what's checked is what runs.
`tools/image_sign` takes a board's ELF file, lays out its loadable segments from the lowest physical address, and signs it with
`hermes_dfu::image::sign`, the code the bootloader checks with; `--pad` and `--confirm` make a whole slot with the trailer as
imgtool's do. `hermes_signed_image` in `build/boot.bzl` runs it; the key is `--//tools/image_sign:key`, by default the public
`tools/image_sign/dev_key.hex`, with `BOOT_SIGNATURE_PUBLIC_KEY` to match.

| imgtool 2.1.0 against image_sign (`tests/boot:imgtool_test`) | |
|---|---|
| Same key, version, header size and input, with and without a security counter, `--pad`, `--confirm` | The same bytes, on images for all three boards |
| Each one's image verified by the other | Accepted |
| A bit changed in the header, the image or the signature | Refused by both. imgtool's `verify` doesn't look at `KEYHASH`; image_sign's does |
| Signed by another key, from imgtool's `keygen` | Refused by both |
| Signed by imgtool, booted (`tests/boot:imgtool_images`) | Swapped as a test, confirmed, then another for good, and imgtool verifies what's in the primary afterwards |

**The trailer** is MCUboot's, at the end of each slot with an alignment of 8: magic in the last 16 bytes, then `image_ok`,
`copy_done` and `swap_info` 8 bytes apart. The decision is MCUboot's `boot_swap_type` table: the secondary's magic with `image_ok`
unset is a test, with it set a permanent swap; the primary's magic with `copy_done` set and `image_ok` unset is a revert; anything else
is nothing. `hermes::dfu::mcuboot` has Zephyr's `boot_request_upgrade`, `boot_write_img_confirmed`, `boot_is_img_confirmed`,
`mcuboot_swap_type`, `boot_read_bank_header` and `boot_erase_img_bank`, which write the same bytes.

**The swap differs from MCUboot's in one thing: where it keeps its progress.** MCUboot's swap-using-scratch keeps a status area
in the trailers, moving it into the scratch area while the sector that holds it is being swapped, which is the hardest part of
MCUboot to get right. Here the slots' last sector holds the trailer alone, so an image can have all the others, and the progress
is a log in the scratch partition, whose first sector is the scratch and whose other two take turns holding the log. A swap is
3 steps a sector, each starting by erasing where it writes: the secondary's sector into scratch, the primary's into the secondary,
scratch into the primary; then the secondary's trailer erased, and then the primary's erased and written with magic, `image_ok` for a
permanent swap or a revert, and `copy_done` last. Each step only reads what nothing since has written, so it can be done again from
the top as often as power fails during it. The log is a header (sequence number, swap type, sector count) and an entry per step
once it's done, each with a CRC and the sequence number, programmed once onto erased flash; an entry cut short is passed over and
the next goes after it. A new swap erases the log sector that doesn't hold the latest log, so the latest is never the one being
erased, and an erase cut short can only leave an older log, or noise, which its CRCs refuse. MCUboot's behaviour is kept where it
shows: after a test swap the primary's trailer says to revert, so a reset before the new image confirms itself goes back, even if
the reset came before it ever ran.

**How that's been shown.** On the host, `//kernel/dfu:dfu_test` swaps through flash that loses power, the same model as NVS's (§7.17)
with the three partitions sharing one supply: at every write and erase of a test swap, a permanent one and a revert, each cut four
ways (nothing done, half, all but a torn last unit, all of it but unreported; an erase half done or noise), and then at every operation
of the recovery the same ways again, 14,000 boots for the test swap alone. After each, the next boot has to run the right image,
signed, with both slots holding the two images byte for byte and the trailers as they should be. That found a test's mistake, not the
swap's: a cut after the last step's log entry has finished the swap, and the next boot reverts. On QEMU, `tests/boot` runs scenarios
in `tools/qemu_runner/boot_bench.py`, which keeps the flash in a file across runs of QEMU and cuts the power by killing it:

| Scenario (each on the three boards) | What's shown |
|---|---|
| `test_revert` | A test swap asked for by the host's trailer, the new image unconfirmed, the next boot reverting it; asked for by the application, confirmed, and staying; a permanent one staying unconfirmed. The slots read back byte for byte from the file afterwards |
| `power_cut` | QEMU killed after each step's line, then resumed: it says where it was, never before that step, and every one of the 8 cuts landed mid-swap. Twice, in the swap and in its recovery; at random moments; during a revert. Each time the right image runs and both slots hold both images exactly |
| `refusals` | Nothing in flash; a stranger's key; a bit changed in the image, the signature, the version; an image whose load address is the bootloader's own RAM; and as secondaries, damaged, a stranger's, a bad signature, an older version: each refused, the secondary erased, the primary run. The application won't ask for a damaged image |
| `downgrade_allowed` | The bootloader built without `MCUBOOT_DOWNGRADE_PREVENTION` takes the older image `refusals` refuses |
| `imgtool_images` | imgtool's images, as above |
| `smp_udp_test` | MCUmgr over UDP, below |

`ci/mutation_test.py boot: mcumgr:` breaks each protection in turn: 24 mutations, all caught. One survived at first, a swap
step writing the primary without erasing it, against `test_revert` on QEMU: QEMU's CFI model stores what's programmed rather than
only clearing bits, so programming over old data can't be seen there. It's caught by the host's model, which refuses to program
anything twice, and that's the test it's held to now. The same goes for CFI's buffered writes, which QEMU's model takes a buffer at a
time where a part may be stricter about alignment and timing than it.

**MCUmgr.** SMP is an 8-byte header and a CBOR map. `hermes_dfu::cbor` writes definite lengths and reads anything well-formed,
held to RFC 8949's Appendix A; `hermes_dfu::smp` has the header and the serial framing (length, packet and CRC-16/XMODEM in base64,
lines of at most 127 bytes starting 0x06 0x09 or 0x04 0x14); `hermes_dfu::mgmt` has Zephyr's image group (state read and write, upload,
erase) and OS group (echo, reset, parameters), with Zephyr's `MGMT_ERR` numbers in `{"rc": n}` under both versions of SMP. An upload
erases the secondary's trailer, then streams into the slot through `stream_flash`, which erases each sector before its first write;
at the end the whole file's SHA-256 is compared with the `sha` sent, if one was, and the image's own hash TLV is checked, and
either failing erases the image's first sector and answers `ECORRUPT`. Uploading over, or erasing, the secondary while a revert is
pending is refused with `EBADSTATE`, as it holds what the next boot goes back to. `MCUMGR_TRANSPORT_UART` answers on the console,
which SMP shares with text, each side picking out the lines that start with SMP's markers; `MCUMGR_TRANSPORT_UDP` takes a packet a
datagram on port 1337. `samples/dfu` is an update end to end on the console: 1.1.0 uploaded, tested, reset into, confirmed; 1.2.0
tested, never confirmed, and reverted, with an upload over 1.1.0 refused meanwhile. `tests/boot:smp_udp_test` does the refusals over UDP,
with QEMU forwarding a host port to the guest's DHCP address: unknown group, unknown hash, testing what's running, an upload that's not
an image, one whose SHA-256 is wrong, erasing the revert's image.

The client on the other end, `tools/mcumgr`, is from Zephyr's SMP documentation and RFC 8949 on Python's standard library, with its
own tests against the RFC's appendix, and works as a command-line tool against a pty or UDP. It's by the same hand as the server, which
has since met smpclient as well, a client that isn't: §7.82. The server has never met Zephyr's own, `mcumgr`.

**What isn't here.** Swap using move, overwrite-only, direct-XIP and multi-image are *absent*: one image, swapped through scratch,
and run from RAM. Encrypted images, ECDSA and RSA signatures, `SEC_CNT` enforcement (it's carried and hashed, not compared),
hardware rollback counters, measured boot and the shared-data boot record are *absent*. MCUmgr's filesystem, shell, statistics and
settings groups came with §7.76, SMP over DTLS with §7.69, and DFU over USB with §7.77. Image slot info, SMP over Bluetooth or shell,
and `"err"` group errors are *absent*. The threat model is §7.37's, plus: anyone who can write flash can't make the bootloader run
what the key's holder didn't sign, or an older version with `MCUBOOT_DOWNGRADE_PREVENTION`; they can always erase it, and nothing here
stops a debugger, a fault injected into the check, or the build machine.

### 7.39 Field reliability: core dumps, retention, littlefs and ZMS

A device in the field that crashes should say why, keep what it needs across the reset that follows, and not lose its files or
its settings when the power goes in the middle of writing them. Hermes had a fatal error that printed a cause and a PC, a block of
retained RAM with a boot count and reason (§7.15), FAT, which doesn't survive losing power, and NVS. Now it has these:

| | Where | Kconfig | Against |
|---|---|---|---|
| Core dumps, in Zephyr's format, to the console or a flash partition | `hermes::coredump`, `hermes_kcore::coredump`, each port's fatal path | `DEBUG_COREDUMP`, `DEBUG_COREDUMP_BACKEND_LOGGING`, `DEBUG_COREDUMP_BACKEND_FLASH_PARTITION`, `DEBUG_COREDUMP_MEMORY_DUMP_MIN`, `DEBUG_COREDUMP_MEMORY_DUMP_LINKER_RAM`, `DEBUG_COREDUMP_THREAD_STACK_TOP_LIMIT_FOR_CURRENT` | Zephyr's own `coredump_serial_log_parser.py`, its parser and GDB stubs, and GDB through its `coredump_gdbserver.py` |
| What to do after a fatal error | `hermes::on_fatal_error` | None | Rebooting from it, on 25 boards |
| Retained memory, as a class | `hermes::boot::retained_mem` | `RETAINED_MEM`, on by default | As before, in `tests/pm:reboot` |
| Retention areas, and the boot mode | `hermes::retention`, `hermes::retention::boot_mode`, `hermes_kcore::retention` | `RETENTION`, `RETENTION_BOOT_MODE`, and `zephyr,retention`, `zephyr,retained-ram` and `zephyr,boot-mode` in the devicetree | Real resets on QEMU, the image's own and QEMU's `system_reset` |
| littlefs | see below | `FILE_SYSTEM_LITTLEFS`, `FILE_SYSTEM_LITTLEFS_BLOCK_CYCLES` | littlefs's C, 2.11, as `littlefs-python` 0.19 |
| ZMS, and settings on it | see below | `ZMS`, `SETTINGS_ZMS` | Itself, losing power at every operation |
| Losing power on QEMU | `power_cuts` in `hermes_test`, `tools/qemu_runner/power_cut.py` | None | QEMU killed while it writes to a flash image that outlives it |

**Core dumps are Zephyr's, byte for byte**, so that Zephyr's tools are what they're held to, being by other hands than the code that
makes them: a header of `"ZE"`, version 2, the target code and pointer size and the reason; an architecture block of the registers,
laid out as Zephyr's `arch_coredump_info_dump` lays them out for the target; and memory blocks of a start, an end and the bytes. On
the console it's `#CD:BEGIN#`, lines of `#CD:` and hex, and `#CD:END#`, which `coredump_serial_log_parser.py` reads, and
`coredump_gdbserver.py` serves that to GDB with the image. Zephyr's `scripts/coredump` is in `third_party/zephyr_coredump`,
unchanged, under its Apache-2.0 licence.

The registers are the hard part, as a fatal error reached `hermes_fatal` with a cause and a PC, and nothing else. Each port that
can now saves every register on its way there, before any Rust runs, into a static the kernel reads, in the order of Zephyr's
block for it:

| Port | Zephyr's target and block | Saved from |
|---|---|---|
| RISC-V, 32 and 64 bits, machine and supervisor mode | `RISC_V`, version 3 or 4: x0 to x31 and the PC | The trap frame for what the entry saved, and s1 to s11 as they still are |
| AArch64 | `ARM64`, version 2: x0 to x18, LR, SPSR, ELR, FP and SP | All of them as they are on entry to `__fatal_entry`, with x0 kept in `TPIDRRO_EL0` meanwhile |
| x86_64 | `X86_64`, version 1, with `CONFIG_EXCEPTION_DEBUG`'s callee-saved registers | The trap frame, and rbp and r12 to r15 as they are |
| Armv7-M and later | `ARM_CORTEX_M`, version 2: the hardware's frame, SP, r4 to r11 | The frame on MSP or PSP; SP from where the frame ends, past the FPU's 18 words if it stacked them and the word it may have added to align |

Armv6-M, RV32E, 32-bit x86 and Xtensa followed, in §7.54. The others save nothing, and a dump from them would have no
registers: 32-bit Arm's A and R profiles, for which Zephyr has no target code, and MIPS and SPARC, for which it has none
either. Kconfig says which with
`ARCH_SUPPORTS_COREDUMP`, which `DEBUG_COREDUMP` needs. A fault that a page fault handler couldn't resolve, on AArch64 with
paging, reaches `hermes_fatal` another way, without its registers. On a machine with several CPUs the static is shared, and a
second CPU faulting at the same moment would overwrite the first.

A panic has no registers, as Zephyr's `k_panic()` has no exception frame either, and its header gives `K_ERR_KERNEL_PANIC`. A CPU
exception's gives `K_ERR_CPU_EXCEPTION`. Either way the memory is the top of the stack in use, from the stack pointer up, as far as
`DEBUG_COREDUMP_THREAD_STACK_TOP_LIMIT_FOR_CURRENT` bytes (1 KiB) or the end of RAM, with `MEMORY_DUMP_MIN`; or all of `.data`,
`.bss` and the boot and interrupt stacks, where every static thread's stack is, with `MEMORY_DUMP_LINKER_RAM`, Zephyr's default and
this one's; and in both, what `coredump::add_region` was given. The stack pointer's from the dumped registers, or for a panic, where
the panic handler is. A dump is taken once a boot, from the panic handler that every fatal error ends in, with interrupts masked.

**The flash backend** writes to the partition with the node label `coredump_partition`, as Zephyr's does. It erases the partition, streams
the dump into it a write unit at a time, and only then writes a header of its own at the partition's end: `"CD"`, a version, the
length, a CRC-32 of the dump, and a CRC-32 of the header. Zephyr's header is at the start, with a 16-bit sum of the bytes; this keeps
the idea and is stricter about it, as losing power in the middle of a dump is just when one is wanted. So a dump that was cut short,
didn't fit, or met a flash error is never found, and `kcore`'s tests cut the power at every write and erase of one to see that it
isn't. `coredump::stored` has Zephyr's queries and commands as functions: `find`, `verify`, `copy`, `print`, which prints it as the
console would have had it, `invalidate`, which programs the header to zeroes, and `erase`. The flash is used without its lock once a
fatal error has begun, as whoever held the lock then won't let go. On QEMU's CFI flash that's its real commands, with interrupts
masked as the fault left them; on every other board it's flash simulated in retained RAM (§7.17), which a warm reset leaves alone.

**`on_fatal_error`** is Zephyr's `k_sys_fatal_error_handler`: what to do once the error's been reported and the dump taken, instead of
ending the image. An application reboots from it, as `samples/crash_report` does.

**What it's held to.** `tests/coredump:fault` faults on purpose, in a thread, with registers it set by hand at an instruction that isn't
one, at a symbol of its own, `hermes_coredump_fault_here`. Before faulting it prints what the dump has to show: those registers, the
stack pointer, that the PC is that symbol, the bytes of a marker on its stack at an address one register holds, and the bytes of a
region it added. The runner's `coredump_check.py` then has three readers agree with all of it: `tools/coredump`'s decoder, written from
the format's description; Zephyr's serial log parser, which has to make the same bytes of the console, and Zephyr's parser and GDB stub,
whose registers are Zephyr's reading of the block; and GDB itself, through `coredump_gdbserver.py --pipe`, whose `info registers` and
`x` have to say the same. GDB also unwinds the stack, through `fault` and `faults` to `hermes_thread_main`, from what's in the dump and
the image. That's 8 boards for the console: `qemu_riscv32`, `qemu_riscv64`, `qemu_riscv64_sv39`, `qemu_arm64`, `qemu_x86_64`,
`qemu_cortex_m3`, `qemu_cortex_m33` and `qemu_cortex_m4f`; `fault_single` on three with no threads, so the boot stack; and
`fault_linker_ram` on two, with all of RAM. `stored_retained` keeps the dump in flash in retained RAM on the same 8 boards, reboots
from the fatal error handler, and prints it from the next boot, which is held to the same expectations; `stored_pflash` does the same
on the CFI flash of `qemu_arm64`, `qemu_riscv32` and `qemu_riscv64`. GDB is the host's, Fedora's 17.2, which has all of these targets.

**Retention, as Zephyr has it.** `hermes::boot`'s retained block has the boot count and reason, and the application's share of the rest,
which is Zephyr's `retained_mem` class under another name: `RETAINED_MEM` is a symbol for it now, on by default, which flash in retained
RAM and retention need. A `zephyr,retention` node is an area in that share, laid out as Zephyr's `subsys/retention` lays it out: a
prefix, the data, and a checksum of the data, CRC-8 with polynomial 0x12, CRC-16/ITU-T or CRC-32 as its size of 1, 2 or 4 says, each
from zero. It's valid when the prefix is there and the checksum matches, and one with neither can't say, which `is_valid` returns as
`NotSupported`, Zephyr's `-ENOTSUP`. Writing puts the data down, then the prefix, then the checksum, so a reset in between leaves
one that isn't valid. The boot mode is the first byte of the area that `zephyr,boot-mode` chooses, as in Zephyr's `bootmode.c`, with
`check`, `set` and `clear`; a bootloader would read it, and there's no bootloader here, so it's for an application's own boots. Areas
are in the devicetree under a `zephyr,retained-ram` node, whose own `reg` means nothing, as the memory is always the retained block.
Offsets are in the application's share, which flash in retained RAM also starts at, so an overlay puts areas after it.

`tests/retention:retention` writes an area and sets the boot mode, reboots, finds both, damages the area behind its back and sees it
noticed, then has QEMU's monitor `system_reset` the machine, as a reset button would, which the image doesn't see coming, and finds
both again, with the reason `Unexplained` and `hwinfo::reset_cause()` `Unknown`. QEMU's log of CPU resets is the witness that both
resets happened. That's 32 boards: every QEMU board that can reset itself. `external` does only the second on Cortex-R52, RV32 in
place, Xtensa, ZynqMP and Versal, which can't reset themselves, and shows that their RAM survives one from outside. On LEON3, QEMU
crashes when asked for qtest, which the bench needs, so that's untested there.

**`hwinfo`'s reset cause** is still what retained RAM and a watchdog's own flag say (§7.15): no machine Hermes runs on has a reset
cause register that QEMU models, so `PowerOn`, `Software`, `Watchdog` and `Unknown` are all it can tell, and a reset button or
`system_reset` is `Unknown`. A cold boot is told from a warm one by whether the block's checksum holds, which is a model of power
failing that QEMU never gives: its resets never lose RAM, so `SoftwareCold` and `Damaged` are only ever seen because the image wiped
or damaged the block itself, as `tests/pm:reboot` does.

**littlefs** is littlefs's own on-disk format, version 2.1, as littlefs 2.11 writes it, in `kcore::fs::littlefs`, written from littlefs's
`SPEC.md`, `DESIGN.md` and `lfs.c`. Everything about files and directories is in metadata pairs, two erase blocks each logging commits,
the one with the newer revision count current; a commit is XOR-chained tags and their data, ended by a CRC, and littlefs 2.1's forward
CRC of what follows says whether a block may be appended to. A full block is compacted into its pair's other block, and a pair too full
for that is split, onto the list of tails every pair is on. Files of up to `inline_max` bytes are in their directory's pair; bigger ones
are CTZ skip lists, written copy-on-write, so new contents become a file's only in the commit that points at them. A rename between
directories notes the entry to delete in the global state in the same commit that adds it to the new directory, and anything that
changes the list of pairs notes it may leave an orphan; mounting, or the first write after, finishes either. A pair whose revision count
reaches a multiple of `FILE_SYSTEM_LITTLEFS_BLOCK_CYCLES` moves to fresh blocks, and data blocks are allocated in a sweep across the
device from a random start, so wear spreads over all of it. There's no allocation in kcore: open files have slots, each with a cache.

`hermes::littlefs` mounts a flash partition at `/name`, formatting it if asked, with one lock over its volumes, as `hermes::fs` has over
FAT's, beside which they sit with a table of their own rather than in it. A file's changes are kept by syncing or closing it, as one
commit; until then, losing power leaves it as it was.

What it's held to is the C library, littlefs 2.11, through `littlefs-python` 0.19.0 from PyPI, in `third_party/python`, which is
a stranger to this code. `tools/littlefs_peer` is a host tool over kcore, and its test has each side make an image by a random workload,
directories, inline and multi-block files, appends, writes in the middle, truncation, removes and renames within and between
directories, for the other to read, and then write more, for the first to read back: 150 operations each way in five geometries, 512-byte
blocks programmed by 4 and 16, 4 KiB by 4 and 1, and QEMU's 256 KiB by 4. The C side runs with `block_cycles` of 5, so that it moves
pairs and grows the superblock's chain, which this has to follow. A littlefs 2.0 image that C made is read, written to and upgraded to
2.1. On QEMU's CFI flash, `tests/littlefs:pflash`'s `disk_peer` has littlefs's C put files on the partition before the run, among them
600 KB across three blocks, and check after it what the guest did, a rename between directories, a remove and an append among them.

One difference from C was found and kept: while a rename between directories is half done, with the power gone between its two commits,
C hides the entry *after* the moved one until the next write, which cutting C's own writes reproduces; this hides only the moved
entry. The format is the same either way. Left out: setting or reading user attributes (those C wrote are kept), relocating bad blocks
(a program that reads back wrong is an error), littlefs 1, `lfs_fs_grow` and `lfs_fs_gc`, and an open directory handle, as listing is a
callback over a snapshot.

On the host, every program and erase of a 26-step workload is cut in turn, the four ways NVS's tests cut (§7.17), on 512-byte blocks
and on 256-byte blocks with `block_cycles` of 2, so that pairs move during it: 423 operations, 1,692 crashes, 866 more in the first write
after recovering, and 4,250 remounts, each of which has to show the tree from before the step that was cut or after it, with no move or
orphan left over once it's written to again. A model, wear across every block, a bit flipped in metadata only ever rolling the tree back,
and a cut during format, as well. On QEMU, `tests/littlefs:power_cut` is killed 10 times mid-write on each of the three CFI flash boards,
and all 30 cuts landed while it was writing; afterwards littlefs's C finds the flash consistent. `retained` keeps files on flash in
retained RAM through two real warm resets on the first six boards, where a write never synced isn't there afterwards.

**ZMS** is Zephyr Memory Storage's layout, as `zms_priv.h` and `zms.c` have it with 32-bit IDs, in `kcore::storage::zms`, over the
same `Flash` trait as NVS. A partition is a ring of sectors; in each, 16-byte allocation table entries grow down from the end and data
grows up from the start. An entry is a CRC-8 (polynomial 7, seed 0xff) over the rest, a cycle count, a length, the ID, and eight
bytes: the value itself if it's that short, or its offset and CRC-32. A sector's last entry, its *empty* entry, carries its erase count
and ZMS's version and magic; the one before, its *close* entry, says where its last entry is; a *GC done* entry says a garbage
collection finished. An entry whose cycle count isn't its sector's is left from before, which is how ZMS reuses a sector without
erasing it on memory written in place, RRAM and the like, which `Options::needs_erase` says. Writing puts the data down, then its
entry, whose CRC is the moment of commitment; a full sector is closed, the next opened, the oldest's live entries copied into it, GC
done written and the oldest erased. Data CRCs are always on, as with `ZMS_DATA_CRC`, writing what's there already writes nothing,
as with `ZMS_NO_DOUBLE_WRITE`, and there's no lookup cache, so a read walks the log.

What it's held to is itself: there's no other implementation of ZMS on the host, and nothing that reads its flash but Zephyr. On the
host, every write and erase of a workload is cut in turn, four ways (none of it, half, all but a torn last unit with random bits, all
of it), in five geometries, among them memory written in place: about 1,600 operations, 6,300 crashes, 87,700 more cuts during the
recovery that follows them and 105,000 remounts, each held to what had been promised. A model, wear across sectors, cycle counts
wrapping past 256, and damage, bit by bit, as well. What those cuts found where this follows Zephyr's description of recovery is in
the module's documentation, each with a mutation: recovery that starts one entry too low, data whose entry never got written being
programmed over again, a close entry torn by the power going, which on NOR flash can't be written a second time, a sector left without
its empty entry, and a CRC-8 alone being too little to believe an entry by, so an entry also has to have its unused bytes zero and its
data below it. Those are differences from Zephyr's code as read, not found by running Zephyr's, which nothing here does.

**Settings on ZMS**, with `SETTINGS_ZMS`, are `settings_zms.c`'s: MurmurHash3 of a key, seed 0, as Zephyr's `sys_hash32`, gives the IDs
of its name and its value; up to 16 keys whose hashes collide take the next IDs; and a list of names, linked through ZMS entries of
their own, lets `load` find them all, which it repairs if a deletion was cut short, and from which it drops entries half made. An empty
value is a deletion, as in Zephyr, where NVS keeps one. `settings::use_zms(partition)` chooses it.

On QEMU: `tests/zms:zms` and `settings_zms` on all six of the first boards, in flash simulated in RAM; `settings_reset_zms_retained`
across real warm resets, on flash in retained RAM; `pflash_zms` and `settings_reset_zms_pflash` on the CFI flash of `qemu_arm64`,
`qemu_riscv32` and `qemu_riscv64`, by its real commands. And `power_cut` there, below.

**Losing power on QEMU.** A test with `power_cuts = N` is run N + 1 times on one flash image: the runner kills QEMU with SIGKILL at a
moment after the image prints `HERMES-POWER-CUT-WINDOW`, chosen from a fixed seed, uniformly in the two seconds after, and the last
run is left alone to be judged. Each boot first checks what the last left: every key holds a whole old or new value, never a mix. QEMU's
CFI flash writes each command's effect to the image's file as it happens, so what's in the file when it's killed is what the flash
held at that moment, to the word. A cut only counts if it came before the image said `HERMES-POWER-CUT-DONE`, and most have to, or the
test fails. That's coarser than the host's tests, which cut inside a write; it's the real driver and the real image, and a flash that
was never told the power would go. For ZMS, each boot fills its open sector nearly full first, so that a cut can land in a sector's
closing and a garbage collection, and all 6 cuts on each of the three boards landed while it was writing.

**Mutations.** `ci/mutation_test.py reliability:` has one for each protection, 55 in all, six of them §7.54's: for core dumps, each CRC of a stored dump, the
erase before one, a dump too big or a write that failed never getting a header, a register of each port's in the wrong place or left out,
Cortex-M's frame with the FPU's words and with the word of alignment, the stack dumped from the wrong place, and a fault taken for a
panic; for retention, the prefix, the checksum, its polynomial, and the boot mode believed from an area that isn't valid; for ZMS and
its settings, the 19 in its documentation; for littlefs, 13. Two survived their first run, and found the tests' gaps they were for: a
failed write that wasn't the power going could still have been followed by a header, and no test had made a Cortex-M fault on a stack
the hardware had to align. littlefs's forward CRC check, its orphan fix and its finishing of a half-done move, and five of ZMS's, were
also found by mutations first. One of littlefs's was dropped as uncatchable: perturbing the valid bit of the next commit changes nothing,
as this only appends to flash it has checked is erased.

**What isn't here.** No thread metadata block in a dump, no `MEMORY_DUMP_THREADS`, and no snapshots of other CPUs, so GDB sees the one
thread that faulted; no in-memory, UDP or shell backend for dumps; no `blinfo`, as there's no MCUboot; no hardware reset cause; ZMS's
64-bit IDs and lookup cache. Nothing here has run on hardware, and QEMU's flash never fails, wears out or loses power in the middle of a
word, which only the host's models do.

### 7.40 TrustZone-M: a Secure image, and the kernel in Non-secure state

`qemu_cortex_m33` stays in Secure state with nothing partitioned, so everything can reach everything. Now there's
`qemu_cortex_m33_ns`: the same AN505, with the kernel in Non-secure state and a small Secure image beside it that owns
the rest, and serves PSA's Crypto, Internal Trusted Storage, Protected Storage and Initial Attestation APIs to it.

| | Where | Kconfig | Against |
|---|---|---|---|
| What the two images share: the table of calls, what the answers mean, TT | `hermes_tz::{abi, cmse}`, in `arch/arm32/tz` | `ARM_TRUSTZONE_M`, chosen by either of the next two | Both images, built apart |
| The Secure image: SAU, MPCs, PPCs, the security controller, interrupts, BXNS, faults | `boards/qemu_cortex_m33_ns/secure`, on `hermes_tz::secure` | `TRUSTED_EXECUTION_SECURE`, from its `secure.conf` | QEMU's `mps2-an505`, each address checked in the guest |
| The kernel in Non-secure state: EXC_RETURN per thread | `arch/arm32/src/cortex_m.rs` | `TRUSTED_EXECUTION_NONSECURE`, from the board's defconfig | `arch_conformance` and `stack_limit` in Non-secure state |
| Calls into the Secure image from threads | `hermes::tz`, on `hermes_tz::nonsecure` | `ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS`, on by default | `tests/trustzone:calls` and `calls_locked` |
| PSA's secure services, their logic | `hermes_psa`, in `kernel/psa`: no Kconfig, no unsafe | | 20 host tests |
| The services in the Secure image: buffers checked and copied, stores placed, images measured, entropy | `boards/qemu_cortex_m33_ns/secure/services.rs` | `TFM_PARTITION_CRYPTO`, `_INTERNAL_TRUSTED_STORAGE`, `_PROTECTED_STORAGE`, `_INITIAL_ATTESTATION` | `tests/trustzone:psa_crypto`, `psa_storage`, `psa_persist` |
| PSA's APIs from Non-secure state | `hermes::psa::{crypto, its, ps, initial_attestation}` | `PSA_CRYPTO_CLIENT`, `SECURE_STORAGE`, and the partitions' | the same, `attestation_host` on the host, and `samples/psa` |

**The layout**, from Arm's AN505 application note, with each address confirmed in the guest before it's used: the
security controller's peripheral ID says part 0x852 at 0x5008_0000, each MPC's says 0x860 at 0x5800_7000, 0x5800_8000 and
0x5800_9000, and an MPC's own BLK_MAX and BLK_CFG have to multiply out to the size AN505 gives its SSRAM, or the Secure
image stops. QEMU's MPCs have 1 KiB blocks, so SSRAM1's LUT is 128 words and the others' 64.

| | Secure | Non-secure |
|---|---|---|
| Code, SSRAM1 (4 MiB) | lower half at 0x1000_0000; the last 4 KiB of it the veneers, at 0x101f_f000 | upper half at 0x0020_0000 |
| Data, SSRAM2 and SSRAM3 (2 MiB each) | SSRAM2 at 0x3800_0000 | SSRAM3 at 0x2820_0000 |
| Peripherals | everything but what's given away, the MPCs and the security controller always | the devicetree's enabled devices: UART0 at 0x4020_0000 |
| Interrupts | 9 and 10, the MPCs' and PPCs' combined lines | every other line, by ITNS |
| BusFault, HardFault, NMI; SecureFault | all of them: AIRCR.BFHFNMINS clear | MemManage and UsageFault, which are banked |

The Secure image is built against the Non-secure board's devicetree, so that one file says what's given away: its chosen
flash and SRAM, its enabled devices, and `secure_flash`, `secure_calls` and `secure_sram`, which the image compares with
its linker script at boot. A device in the Non-secure peripheral window that isn't in the image's table of AN505's PPC
ports stops the boot, rather than being left out silently.

**Three layers, each tried where it's the one that decides.** What's Secure is the more secure of what the SoC's IDAU and
the SAU say, and then the MPC or PPC behind the address has its own say. The IDAU here is fixed: bit 28 set is Secure,
and 0x1xxx_xxxx is Non-secure callable only if the security controller's NSCCFG says so, which it has to, or every
veneer is an INVEP. The SAU opens the Non-secure image's code exactly, both expansion SSRAMs' Non-secure window
(0x2800_0000 to 0x283f_ffff), the whole peripheral window (0x4000_0000 to 0x4fff_ffff), as TF-M does on this board, and
the veneers as Non-secure callable. Within those windows, the MPCs give away SSRAM1's upper half and SSRAM3, and the
PPCs give away UART0. `tests/trustzone:isolation` reaches for each:

| A Non-secure thread reads or writes | Refused by | Reported to the Secure image as |
|---|---|---|
| Secure RAM at its Secure alias, 0x3800_0000 | the IDAU | SecureFault, SFSR.AUVIOL |
| The Secure image's code at its Non-secure alias, 0x0000_0000 | the SAU | SecureFault, SFSR.AUVIOL |
| Secure RAM at its Non-secure alias, SSRAM2's first and last block | SSRAM2's MPC | BusFault, PRECISERR, BFAR the address |
| UART1 at its Secure alias, 0x5020_1000 | the IDAU | SecureFault, SFSR.AUVIOL |
| UART1 at its Non-secure alias, 0x4020_1000 | APB expansion PPC 1 | its interrupt, SECPPCINTSTAT bit 5 |

A fault from Non-secure state that the Secure image wasn't told to expect stops the machine with a line saying what
and where. To be expected, the Non-secure side calls `tz::expect_fault()` first; the Secure image then records the
fault, steps the stacked PC over the instruction, by its first halfword's width, and goes back. That's a test's
convenience, not a recovery policy: a product's Secure image would end the Non-secure one. The test asks for the record
with `tz::last_fault()`. Its own memory and console, with an expectation set, raise nothing.

Two things QEMU 10.1 does that a real SSE-200 wouldn't, both found in the guest. Its PPCs read as zero and ignore
writes even with SECRESPCFG asking for bus errors, though the register reads back set and its line reaches each PPC;
so the PPC layer is reported here by its interrupt, which QEMU does raise. And SECPPCINTCLR clears only the security
controller's copy of the status, then drives each PPC's clear line from that copy, now clear, so the PPC's interrupt
stays up for ever: the handler writes nothing twice before writing the bits, which clears them on QEMU and does nothing
on hardware. Its MPCs, the other way, answer a bus error whether or not CTRL.SEC_RESP is set, which a mutation that
left it clear showed; the Secure image sets it anyway, as on hardware that's what makes them fault.

**Calls.** The veneers are written in assembly: stable Rust refuses `extern "C-cmse-nonsecure-entry"`. Each is an SG and
a `b.w`, 8 bytes, at the table's base plus eight times its number in `hermes_tz::abi::Call`, alone in `.gnu.sgstubs`,
which the linker script puts in the 4 KiB the SAU marks callable, so no other word there can be taken for an SG. Each
goes to an entry that calls the Rust function, clears r2, r3, r12 and the flags, so that nothing of the Secure image's
leaves in them, and returns by BXNS. Every call is `fn(u32, u32, u32) -> u64`. There are seven: `Version`, `CounterAdd`
(which reads, spins, then writes, so two calls inside at once lose an addition, and counts them), `WaitFlag` (polls a
Non-secure word), `ExpectFault`, `LastFault`, `Overlaps`, and `Psa`, for the services below. A pointer from Non-secure state is checked twice before
it's read: TTA says what the SAU, the IDAU and the Non-secure MPU allow Non-secure state at both ends, but TT knows
nothing of the SoC's MPCs, so the word has to be in the memory the image gave away, too. Without that, the Secure image
would read SSRAM2's Non-secure alias for a caller and take the bus error itself, which a mutation showed. The table's
address reaches the kernel by the devicetree, and the version call checks it's the table this kernel was built for.

**Calls from several threads**, which is what Zephyr's `ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS` is about. Secure
thread mode runs on PSP_S, a 64 KiB stack set up before BXNS, and its handlers on MSP_S. A Non-secure interrupt during a
call stacks the Secure context on PSP_S, and its handler gets an EXC_RETURN with S set. If the kernel then switches
threads, the one it switched out has to go back by that EXC_RETURN, to Secure state, so with
`TRUSTED_EXECUTION_NONSECURE` every thread keeps its own EXC_RETURN in its switch frame, as with an FPU, and a new thread
starts with 0xffff_ffbc, Non-secure thread mode on PSP. Without the symbol `cortex_m.rs` builds exactly as before. But
PSP_S is one stack: a second thread calling in while the first is preempted there would push its frames below the
first's stacked state, and whichever came back first would unstack the other's. So `hermes::tz` lets one thread in at a
time:

- With `ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS`, the default, by a mutex, which has priority inheritance. The thread
  inside can be preempted, by a more urgent one that doesn't call in, and comes back to Secure state.
  `calls:a_thread_inside_the_secure_image_and_what_runs_meanwhile` has the Secure image poll a flag that only a more
  urgent thread sets, 20 ms later, so it returns at all only because the caller was switched out in Secure state and
  back.
- Without, by the scheduler lock. Interrupts are still taken, and PendSV, finding nothing it may switch to, goes back to
  Secure state by the hardware's own EXC_RETURN. The same test then finds the flag never set while it was inside, and
  the setter run after.

Both run `calls_from_several_threads_are_one_at_a_time`: three threads at three priorities add 150 times each, with
30,000 spins inside and a millisecond's sleep after, so that one waking finds another inside, and the counter has to come
out exact with no overlap counted. An interrupt handler is refused, as it would be on the same stack, and so is user
mode, which has no system call for it. Calls only ever take the Non-secure caller's word for what it's owed: there's no
client identity, so PSA's services below see every Non-secure caller as FF-M's client -1.

**The runner** starts the Secure image as `-kernel`, and loads the board's image with `-device loader,file=`, which puts
its ELF's segments in place and leaves the CPU alone; `--image` stays the Non-secure ELF, for decoding the log. A
board's `secure_image` in `build/registry.bzl` is what does it, for tests, images and samples alike. `qemu_cortex_m33_ns`
is in `TRUSTZONE_NS_BOARDS` and not in `EVERY_BOARD`, so nothing runs on it unless it asks to. Loading before reset
works because QEMU's MPCs treat a transaction with unspecified attributes, as the loader's are, as Secure, and
everything is Secure out of reset.

What's tried: the eight cases of `isolation`, the four of `calls` and of `calls_locked`, the arch conformance suite and
the stack limit test in Non-secure state, and 11 mutations in `ci/mutation_test.py`, `trustzone:`, each of which fails a
test: the SAU and MPCs left as they reset, the SAU opening all of SSRAM1, an MPC giving away a block of SSRAM2, the
PPC giving away UART1, no PPC interrupt, NSCCFG left clear, a pointer read unchecked, a pointer checked by TT alone, a
thread switched out in a Secure call going back as if it weren't, and calls not one at a time, under each lock. Not done:
the Non-secure MPU is the kernel's as before, and isn't set by the Secure image; there's no FPU on this board, so
nothing about the FP context across states (CPACR_NS, NSACR, lazy stacking's Secure half) is tried; nothing of the
SysTick but the Non-secure one; and no hardware: this has run only on QEMU's model of the AN505.

**PSA's secure services.** The Secure image serves four of PSA's APIs to the Non-secure kernel, in FF-M's *SFN*
model rather than IPC: a call runs the service's function on the caller's own thread, on PSP_S, and returns, with no
partition threads and no messages, as the Secure image has no scheduler to run them. That's FF-M's isolation level 1:
the services are one image, apart from Non-secure state but not from each other. The logic is `hermes_psa`, plain
code over memory it's handed, with no Kconfig and no unsafe code, so its 20 tests run on the host; the Secure image's
`services.rs` is what it can't do itself.

*The call.* `Call::Psa` takes three words, as FF-M's `psa_call` does: a control word with the service, the function and
the number of buffers each way (up to four), then the addresses of the `in` and `out` arrays of `IoVec`, 32-bit base and
length. It answers a PSA status, PSA's own codes, with FF-M's `PROGRAMMER_ERROR` for a malformed call and
`CONNECTION_REFUSED` for a service that isn't built. The Secure image takes one call at a time by a flag of its own,
whatever the Non-secure side promises, and answers `CONNECTION_BUSY` to a second. It reads each array once, into
Secure memory, so that what's checked is what's used, and checks it, then every buffer in it, with step 1's check:
TTA at both ends, for writing too if it's an `out`, and inside the memory it gave away. Each `in` is copied into
Secure memory before the service sees it, each `out` is filled in Secure memory and copied out after, with its length
written back into its `IoVec`, and all of it is zeroed after. A buffer is 1 KiB at most. Protected Storage's medium
isn't memory given away, so it's no buffer either.

*Crypto*, on kernel/crypto's primitives (§7.37), with keys by ID. Volatile keys get IDs from PSA's vendor range and
live in the service; persistent ones are the caller's ID from the user range, kept in ITS, and survive a reset.
Operations: import, generate, destroy, get attributes, export, export the public key; sign and verify, message or
hash, with ECDSA on P-256 and SHA-256 (`k` from RFC 6979, by p256's signer and a small wrapper beside
`kernel/crypto/src/p256.rs`, for either `ECDSA` or `DETERMINISTIC_ECDSA`) and with Ed25519 (`PURE_EDDSA`); AEAD with
AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305; SHA-256, -384 and -512; and `generate_random`. A key's policy is its
usage flags and its one algorithm, checked on every use. No key with a secret in it is made with `EXPORT`, so
`export_key` gives out public keys alone, and a key pair's public half comes out by `export_public_key`. Not here: key
derivation, MACs, unauthenticated ciphers, multipart operations, copying keys, RSA, and any curve but these two.

*Internal Trusted Storage* is the last 64 KiB of SSRAM2, `tfm_its_partition`, at its Secure alias: the linker script
reserves it outside every section, so neither QEMU's loader nor the startup's zeroing touches it, and SSRAM2's MPC
keeps it Secure. A SHA-256 over the store says whether what's there is a store, as after power-on it's whatever RAM
held; if it isn't, the store starts empty, with a new hardware unique key from the generator. 48 items of up to 512
bytes, each with an owner, so the Non-secure client's UIDs, persistent keys and PS's counters can't name each other's.
`WRITE_ONCE` is kept; PSA's other two flags are taken and have nothing to do here, as ITS is neither readable nor
replayable from outside.

*Protected Storage* is the last 64 KiB of SSRAM3, `tfm_ps_partition`, given to Non-secure state as external flash
would be reachable, so that only cryptography protects it. A slot is a header (magic, flags, UID, length, counter),
a nonce, a tag and the data, sealed with AES-256-GCM under a key HKDF derives from the HUK in Secure state, a fresh
random nonce each write, the header as additional data. The counter is the store's generation at the write, which
only rises, and ITS keeps the counter and flags each item must have. A slot that doesn't authenticate is
`INVALID_SIGNATURE`; one that does but is older than ITS says, or that ITS says exists but can't be found, is
`DATA_CORRUPT`. ITS is written before the slot, so a write cut short leaves an item refused as old, not an old copy
believed.

*Initial Attestation* answers a token for a challenge of 32, 48 or 64 bytes: an EAT as COSE_Sign1 (RFC 9052 §4.2,
tag 18) with ES256, `{1: -7}` as the protected header and nothing unprotected, signed over the `Signature1` structure.
The claims are the PSA token's, profile `PSA_2_0_0`, with the keys TF-M uses for it: the nonce (10), the instance ID
(256: 0x01 and SHA-256 of the IAK's public key), the profile (265), the client ID (2394, -1), the security lifecycle
(2395), the implementation ID (2396), the boot seed (2397: 32 random bytes per boot), and the software components
(2399): `SPE`, SHA-256 of the Secure image's code and initialized data, which is also the implementation ID, and
`NSPE`, SHA-256 of the whole 2 MiB of the Non-secure image's code memory, both measured at boot before the MPCs give
any of it away. `tests/trustzone:attestation_host` is a `py_test` that runs the image, gives it a random challenge on
its console, and checks the token with `attestation_check.py`: CBOR from RFC 8949, COSE_Sign1 from RFC 9052 and ECDSA
on P-256 from FIPS 186-5, all in plain Python, as the tests' Python 3.13 has no `cbor2` or `cryptography`, and a
self-test against RFC 6979's signature of "sample" so that a verifier refusing everything can't pass. The signature has
to verify with the IAK's public key, which the checker holds and doesn't take from the device; the nonce has to be
the challenge; the instance ID the key's; the `NSPE` measurement the hash of what QEMU's loader put there, computed
from the ELF's segments on the host; and every byte of the token flipped by 0x01 and by 0x80, 936 tokens, has to fail.

| What | Label | Why |
|---|---|---|
| The call, its checks, Crypto, ITS and PS from Non-secure state | *runs* | `psa_crypto`, 11 cases, and `psa_storage`, 6, on QEMU's AN505 |
| Persistence of keys and items across a reset that keeps power | *runs* | `psa_persist`: a real reset by `sys_reboot`, counted in QEMU's log, with the Secure image starting again and keeping its store |
| Persistence across power off, or a QEMU restart | *model* | The AN505 under QEMU has no non-volatile memory: SSRAM is gone when QEMU stops. A host file by semihosting would persist, but the Non-secure image could open it by semihosting as well, so it'd be persistence with no isolation |
| Entropy | *model* | The AN505 has no TRNG. The Secure image reads 48 bytes of the host's `/dev/urandom` by semihosting at boot to seed its HMAC-DRBG, which the Non-secure side could do too |
| The HUK | *model* | No fuse: it's made with the store, from that entropy, and lives in ITS |
| The IAK | *model* | A development key built into the Secure image, SHA-256 of a fixed string, the same in every image, as TF-M's development builds have one; a product's would be provisioned. The lifecycle is "unknown", and each component's signer ID is zeros, as nothing is signed at boot |
| Attestation tokens | *runs*, verified independently | `attestation_host`, on the host |

Kconfig, with Zephyr's and TF-M's names, as the same board configuration builds both images. In the Secure image,
`TFM_PARTITION_CRYPTO`, `TFM_PARTITION_INTERNAL_TRUSTED_STORAGE`, `TFM_PARTITION_PROTECTED_STORAGE` (which needs ITS) and
`TFM_PARTITION_INITIAL_ATTESTATION` each gate that service's arm of the dispatch, so that without it, it isn't built,
`hermes_psa` being generic over PS's medium and so compiled only where it's called, and calls are refused; without ITS
there are no persistent keys. In the Non-secure image, `PSA_CRYPTO_CLIENT` builds `hermes::psa::crypto`, and
`SECURE_STORAGE` with each storage partition `hermes::psa::its` and `ps`, and attestation's partition its client.
Zephyr's own `SECURE_STORAGE` implements ITS and PS in the same image, for boards without TF-M; here the name means the
API, served by the Secure image, as with TF-M.

What's tried: `psa_crypto`, `psa_storage`, `psa_persist`, `attestation_host`, `samples/psa`, and 14 mutations in
`ci/mutation_test.py`, `psa:`, each of which fails one of them: a key with a secret exported, or made exportable, or used
beyond its usage; buffers written or read for the caller unchecked, the arrays of them unchecked, or buffers checked by
TT alone; ITS kept where Non-secure state can reach it; PS believing a slot that doesn't authenticate, or forgetting its rollback
counter; ITS forgotten at every reset; and attestation signing the payload rather than `Signature1`, ignoring the
challenge, or measuring half the Non-secure image. The arrays of buffers needed a case of their own: `psa_crypto` stores
a good `IoVec` as an ITS item and names it as the `out` array, which unchecked would have the Secure image fill a buffer
and write its length into ITS. And the mutation giving ITS's blocks to Non-secure state was at first caught only
because the Secure image then faulted on its own store, as the MPC refuses its Secure alias too; it's now ITS moved to
its Non-secure alias as well, which works, and `psa_storage` reading it is what fails. Not done: TF-M itself, MCUboot and a measured or secure boot, client identities beyond
"Non-secure", IPC, PSA's Firmware Update API, and isolation of the services from each other.

### 7.41 Industrial fieldbuses: CANopen and an EtherCAT master

A CANopen node, CiA 301, on the CAN controllers of §7.28 and §7.35, and an EtherCAT master, ETG.1000, on a network interface
of its own. As in §7.35, everything that decides anything is in `kcore`, with time passed in, and tested on the host; the kernel
has the controller, the interface and the clock.

```rust
static INBOX: Inbox = Inbox::new();
let mut node: Node = Node::new(&INBOX, can::get("can0").unwrap());
node.open(include_str!("node.eds"), 5, Options { storage: true, block_size: 16 })?;
node.start()?;                                         // what's stored, then its boot-up message
node.poll(100, &mut |core, event| { /* Event::Rpdo(0), Event::Sync(_), ... */ })?;

let mut master = hermes::ethercat::open("eth0")?;
master.scan()?;                                        // positions, station addresses, EEPROMs
master.request(State::PreOp)?;
master.configure()?;                                   // sync managers and FMMUs, one image
master.request(State::SafeOp)?;
master.setup_clocks()?;
let cycle = master.cycle(&outputs, &mut inputs)?;      // one LRW, held to its working counter
```

**The dictionary is the EDS.** CiA 306's electronic data sheet is what a master's given to know a node by, so here it's also
what the node's dictionary is read from, at `open`: one description, which `kcore`'s tests, the board tests, `samples/canopen` and
python-canopen on the far end all read, `kernel/kcore/src/can/canopen/node.eds`. `od::Dictionary` takes its sections for variables
and for arrays' and records' members, with their types (BOOLEAN, the 8, 16, 32 and 64-bit integers, REAL32, strings and domains), access, defaults
with `$NODEID` in them, PDO mapping and 32-bit limits, into fixed tables of `E` entries and `B` bytes, sorted for finding by halves.
A string has the room its default takes; a domain the room its `HermesCapacity` says, a key of this repository's that other tools
pass over. Writes from the bus are held to access, length and limits with CiA 301's abort codes. Defaults are read again from the
text when they're needed, by a reset or by storing, so there's no second copy of the values. A node is several KiB, so it's made
empty and filled where it is: built by value and returned, its copies overran a thread's 16 KiB stack on RISC-V and Cortex-M3 as it opened.

**The node.** `kcore::can::canopen::Node` has NMT's states and commands, broadcast or to its ID; its boot-up message; heartbeats
at 0x1017's period, sent in every state but initialising; 0x1016's consumers, each watched from its first heartbeat, a silence of
its time an EMCY 0x8130 and an event, and its return the EMCY that says the errors are over; node guarding's answer, with its toggle.
The SDO server does expedited and segmented transfers both ways, and block transfers both ways with CiA 301's CRC, the block size it
asks for set by the application, out-of-order segments acknowledged to the last good one and sent again, and the timeout, toggle,
length, sequence and CRC aborts. It answers a write to 0x1010 or 0x1011 only once the kernel's stored or forgotten the values,
with 0x08000020 if that failed. PDOs are read from 0x1400 to 0x1BFF, four each way: TPDOs every n-th SYNC, with a start value
against the SYNC's counter; acyclic on the next SYNC once triggered; and event driven, on the application's trigger, when a value
mapped into them changes, and by event timer, each held to its inhibit time. RPDOs are taken at once or at the next SYNC, a short one
refused with EMCY 0x8210 until a whole one comes, and one that doesn't come within its event timer is EMCY 0x8250. SYNC is consumed,
or produced by 0x1005's bit 30 at 0x1006's period with 0x1019's counter, a producer's own PDOs answering it. EMCY keeps the error
register, the history in 0x1003, which writing 0 empties, and 0x1015's inhibit time. A master's changes are held to CiA 301's rules:
a PDO's COB-ID, inhibit time and SYNC start value change only with it invalid, its mapping only with it invalid and sub-index 0 at 0,
each entry has to be there, be mappable, be the length it says and be readable for a TPDO or writable for an RPDO, and no more than
8 bytes; 0x1016 can't watch one node twice; remote frame transmission types, 252 and 253, are refused.

**Storing.** With `CONFIG_CANOPEN_STORAGE`, "save" written to 0x1010's subindex 1 to 4 saves the writable values of all of the
dictionary, its communication area, its application area or its manufacturer's, through the settings subsystem of §7.17, each as
`canopen/iiii/ss`, and deletes those back at their default, so that only what's changed is kept; domains aren't, as they're data.
"load" to 0x1011 forgets them, which takes effect at the next reset, as CiA 301 says. At start and at each NMT reset, the defaults
over the reset's range come back and then whatever's stored. Without the symbol, both are refused, and read 0, "doesn't".

**A stranger on the bus.** `tests/canopen:python_canopen_*` run python-canopen 2.4.1, on python-can 4.6.1 and Linux's own CAN
stack, as the master, through `can_peer` and `can-host-socketcan` as in §7.35, with both from PyPI by `rules_python`, pinned by
hash. The runner gives peer scripts its own imports for that. `tests/canopen/master.py` loads the node's EDS, and uses python-canopen's
own SDO client, with its block transfers, its PDO configuration, which reads every PDO's parameters and writes a new mapping in its
own order, its NMT master, its EMCY consumer, and `store` and `restore` with resets between. It checks every answer and abort, and
the node checks the process data it's sent. It runs on Versal's CANFD in classic mode and on a Kvaser PCIcan on `q35` and on `virt`.

What it showed: a node is too big to build by value on a 16 KiB stack, as above; a controller whose FIFO holds five classic frames,
the SJA1000, needs a block size of 4 when python-canopen sends a block, for the reason §7.35 found with ISO-TP; and on ZynqMP's
Xilinx CAN, with `can-host-socketcan` on its bus, not one frame went either way in 25 seconds, though its two controllers hear each
other, which `samples/canopen` shows. That board is left out of the stranger's tests for it.

**EtherCAT.** `kcore::ethercat::frame` builds and reads frames of EtherType 0x88A4 with any of ETG.1000.4's fifteen commands,
several datagrams to a frame. `Master` is over a `Link` that sends and takes raw frames, which `hermes::ethercat` makes of an
`Ethernet` device with no network stack between, behind `CONFIG_ETHERCAT`. `scan` counts the slaves by a broadcast read's working
counter, sends them all to INIT with their FMMUs and sync managers cleared, gives each a station address by its auto-increment
position, and reads its SII EEPROM through 0x0502: the configuration area, refused if its CRC-8 is wrong, the identity, and the
strings, general and SyncM categories, for its name and its process data. `request` asks for a state of ETG.1000.6's and waits for
each slave to be in it; each that refuses has its error acknowledged, and the first refusal, with its AL status code, is the error.
`configure` lays the outputs out and then the inputs in one logical image and maps each slave's into it by an FMMU to the right
sync manager. `cycle` exchanges the whole image by one LRW, and takes the inputs only when the working counter is what the slaves
add up to, one for each that's read and two for each that's written; otherwise they're left as they were, and the cycle says so.
`setup_clocks`, for slaves that have distributed clocks, latches every receive time by a broadcast write to 0x0900, works out each
one's delay from the first by halving the difference of their loops, and its offset from the first's time at the same frame, writes
both, and sends the reference's time round by FRMW; each cycle's frame then carries another. It assumes a line, with the last slave's
second port closed and nothing branching. A master sends from its interface's address with the second bit clear, as the first slave
sets that bit on each frame's way back, and so an answer is told from a frame that went nowhere.

**The slaves are a simulator.** There's no EtherCAT slave here, and no third-party slave to run, so `tools/ethercat_sim` is this
repository's own: three slaves written from ETG.1000.3, .4 and .6 and ETG.2010, as this reads them, on the far end of QEMU's `-netdev
socket` by `frame_peer`, which hands a Python script a listening socket QEMU connects to. They're a digital output module, a digital
input module wired to its outputs, and an analogue module that answers its setpoint inverted and counts, each with an ESC's
registers, an SII image of its own with its checksum and categories, the state machine's checks of sync managers and FMMUs before
SAFEOP and of outputs before OP, every addressing mode and working counter, and a 64-bit clock at an offset of its own, 500 ns a hop
along the line. At the 200th frame of process data it breaks the line after the second slave for 20 frames, and at the end it fails
the run if the line never reached OP or if a clock is more than 100 ns from the reference's. It has a test of its own against
frames written out by hand, `//tools/ethercat_sim:ethercat_sim_test`. That's all it is: it shows the master doing what the
specification says to slaves doing what this reading of it says, and nothing about a real ESC's timing, its errata, or anything a
second reading would have read differently.

| Test | Boards | Against |
|---|---|---|
| `kcore::can::canopen` | The host | CiA 301's frame layouts written out by hand; the EDS; a client of its own; nonsense |
| `//tests/canopen:loopback` | 40 | A master of kcore's on the loopback controller, storage on NVS in RAM across resets |
| `//tests/canopen:python_canopen_*` | `qemu_versal`, `qemu_x86_64`, `qemu_arm64` | python-canopen 2.4.1 on Linux's CAN stack |
| `//samples/canopen` | 40 by loopback; Versal, ZynqMP, `q35` and `virt` on two controllers | Itself |
| `kcore::ethercat` | The host | ETG.1000.4's layouts and ETG.2010's checksum by hand; a model of a line's clocks |
| `//tools/ethercat_sim:ethercat_sim_test` | The host | Frames written out by hand |
| `//tests/ethercat:master`, `master_mmio`, `//samples/ethercat` | The four with virtio-net, and its MMIO transport on two | `tools/ethercat_sim` |

**What each thing is.** *Runs*: the CANopen node against python-canopen, NMT, heartbeats both ways, SDO of every kind, PDOs on SYNC
and on events, EMCY, and storing through the settings subsystem; the EtherCAT master against the simulator, which is ours, so
its label says so. *Model*, or on the host only: node guarding, as QEMU's controllers don't do remote frames right (§7.28); producing SYNC,
its counter and start values, TPDOs' inhibit times and RPDOs' event timers, which only `kcore`'s tests have; everything EtherCAT that the simulator models and no real
slave has been seen to agree with. *Absent*: LSS (CiA 305), the TIME object, SDO clients beyond expedited and segmented, dynamic
PDO mapping beyond four each way, multiple SDO servers, CiA 302's NMT master and boot-up; and for EtherCAT, mailboxes and so CoE,
FoE, EoE and SoE, slaves with mailboxes at all, which need SM0 and SM1 for PREOP, topologies other than a line, redundancy, DC's
SYNC0 and SYNC1 signals and drift compensation over time, hot connect, and a cycle paced by anything but the caller.

**Limits.** A node takes about 9 KiB, built in place, and its thread's stack has to have room for it: the samples and tests give it
48 KiB, and leave out the two boards with 16 KiB of RAM. `can_peer` needs what §7.35 says it needs. The master's 50 ms timeout and
three tries are generous for QEMU and slow for a real line; a cycle is as regular as its caller's thread is.

### 7.42 Industrial networking: PTP, gPTP, OPC UA, and Modbus TCP against strangers

What a controller on a factory network is asked to speak: precise time, IEEE 1588's PTP and its 802.1AS profile gPTP; OPC UA, which
is how SCADA and MES software reads and sets a machine; and Modbus TCP, which is older than both and everywhere. Modbus was here
already (§7.29) but had only met itself. Each is now run against an implementation nobody here wrote, over a real link.

| | Where | Kconfig | Against |
|---|---|---|---|
| PTP: an ordinary clock, slave and master, BMCA, E2E and P2P delay, a PI servo | `kcore::ptp`, `hermes::ptp` | `PTP`, `PTP_UDP_IPv4_PROTOCOL`, `NET_L2_PTP`, `PTP_POLL_INTERVAL_US`, `PTP_THREAD_PRIORITY`, `PTP_STACK_SIZE` | linuxptp 4.2's `ptp4l`, built from its source, as grandmaster and then as slave; frames it sent, on the host |
| gPTP, IEEE 802.1AS-2020 on full-duplex Ethernet | the same, with `Config::GPTP` | `NET_GPTP` | `ptp4l` with linuxptp's own `gPTP.cfg`, but for one threshold |
| A PTP clock | `hermes::ptp_clock` | `PTP_CLOCK` | What the servo makes of it, and `ptp4l`'s measure of it |
| An OPC UA server, after the Micro Embedded Device Server profile | `kcore::opcua`, `hermes::opcua` | `OPCUA_SERVER`, `OPCUA_MAX_NODES` | asyncua 2.1.0's client (FreeOpcUa), on QEMU and on the host; a whole session it had, replayed |
| Modbus TCP, client and server | `kcore::modbus`, `net::modbus`, as before | `MODBUS` | pymodbus 3.16.2, as client and as server |

**The far end.** Slirp can't carry any of this: PTP is multicast, gPTP isn't IP at all, and a host program behind `hostfwd` can't use
ports below 1024 or timestamp anything. So `tap_peer` on `hermes_test` and `hermes_sample` does as the CAN peer of §7.35 does: the run
moves into a user and network namespace of its own, makes `tap0` there with no privileges, gives Linux 192.0.2.1/24 on it, and
QEMU's network is `-netdev tap,ifname=tap0`. The image takes 192.0.2.2. The peer is any program, run on Linux's own stack at the far
end: here, a script that runs `ptp4l` with the right configuration, asyncua's client, or pymodbus. In the namespace it's root, so
`ptp4l` can open raw sockets and bind 319 and 320, and nothing it does reaches the host: `ptp4l` can't adjust the host's clock from
there, and is never asked to. Runs side by side can't see each other's frames. The tap device has software timestamps, transmit and
receive, as `ethtool -T` says, which is what `ptp4l -S` uses. Three things only running it found: `/sys/class/net` is the host's
namespace's, so the peer asks `ip link` whether QEMU has the tap open; Unix sockets' paths are 108 bytes at most, and Bazel's
temporary directories are longer, so `ptp4l`'s management sockets are under `/tmp`, which Bazel's sandbox makes the run's own; and
veth leaves UDP's checksum for hardware to finish, so frames captured there have it wrong, which the tests' copies of them fix.

linuxptp is fetched as its 4.2 tarball from SourceForge, checked by SHA-256, and built by `rules_cc` with the defines its makefile's
`incdefs.sh` gives on Linux 5 and later: `@linuxptp//:ptp4l`, in about six seconds. asyncua and pymodbus come from PyPI through
`rules_python`'s `pip.parse`, pinned by hash in `third_party/python/requirements.txt` with what they need: cryptography and its cffi
among asyncua's, which have wheels. Nothing on the host is used but QEMU, `ip` and `unshare`.

#### PTP

**Where things are.** `kcore::ptp` decides everything, with no clock and no device: `message` reads and writes every message IEEE
1588-2019 §13 has that an ordinary clock uses, with 802.1AS's Follow_Up information and path trace TLVs; `bmca` is §9.3.4's
comparison of data sets, figures 34 and 35, and §9.3.3's recommended state; `port` is one port's states and timers, the delay
request-response mechanism and the peer delay mechanism, with gPTP's rules on top; `servo` is linuxptp's PI servo; `clock` is the
clock it steers; `transport` puts messages in Ethernet frames by annex E's EtherType or in UDP over IPv4 by annex C. The port is told
the local time each message came in and each event message went, and that's all it knows of time. `hermes::ptp` holds it, on a
thread of its own, and steers `hermes::ptp_clock`.

```rust
ptp_clock::rate_adjust(150_000.0);                 // parts per billion, as a crystal might be off
ptp::start("eth0", Transport::UdpIpv4(Ipv4Addr::new(192, 0, 2, 2)), Config::DEFAULT)?;
let status = ptp::status().unwrap();               // state, offset, path delay, frequency, grandmaster
while let Some(event) = ptp::take_event() { ... } // LISTENING to UNCALIBRATED, following ..., stepped by ...
let now: i64 = ptp_clock::now();                   // PTP's time, nanoseconds from its epoch
```

**The device is the port's.** PTP's thread is the only thing that takes frames from its Ethernet device, looking every
`CONFIG_PTP_POLL_INTERVAL_US`, 50 by default, which with 100,000 ticks a second (§7.31) it can. It isn't shared with the IP stack
of §7.27, as a frame one takes is gone from the other: an image with both needs two devices, which since §7.61 it can have (one
virtio-net and one of Intel's, say), but no image has run PTP and the IP stack side by side yet, so that's *absent*. In UDP, the port writes and reads its own IPv4 and UDP headers, with `kcore::net::wire`'s code: everything goes to
224.0.1.129 or 224.0.0.107, with a TTL of 1, so it needs no ARP and no routing. Joining multicast groups, IGMP, isn't needed on a link
with no switch that snoops, and isn't done.

**Timestamps are software's.** A frame's arrival is the local time the thread finds it, which is up to the poll interval late, plus
however long QEMU took to hand it from the tap to the virtio queue; an event message's departure is the local time just before it's
handed to the device. Linux's are the tap driver's software timestamps. As for hardware: QEMU 10.1's `e1000e` and `igb` have a
SYSTIM clock and TIMINCA (`e1000x_set_timinca` and `e1000x_timestamp` are among its trace events), and `e1000e` says it has no
transmit timestamping (`e1000e_wrn_no_ts_support`). §7.61 has drivers for both, the 82576's SYSTIM as the clock this steers and
its timestamps where QEMU makes them; SYSTIM is QEMU's virtual clock, which is the host's, so a "hardware" timestamp there is QEMU's
device model's, not a PHY's.

**Local time is the system timer's counter**, in nanoseconds, from `time::cycles`. **PTP's time** is
`kcore::ptp::clock::SoftClock`: a line through local time, with an offset that can be set or stepped and a rate, in parts per
trillion, that can be slewed, rebased at each change so that the time never jumps for it. That's what `hermes::ptp_clock` is, after
Zephyr's `ptp_clock` class (`get`, `set`, `adjust`, `rate_adjust`), as the one PTP clock a software stack has. Kernel time, in
ticks, is never touched: sleeps and timeouts don't jump when PTP steps, and nothing yet sleeps until a PTP time.

**The servo** is linuxptp's `pi.c`, with its defaults for hardware timestamps (`kp` 0.7 and `ki` 0.3 a second, scaled by the
interval to the powers −0.3 and 0.4) and for software (0.1 and 0.001), a first step past 20 µs, and 500 ppm at most. It works out the
frequency from samples over a first wait of 0.016/`ki` seconds, then steps once, then runs proportional and integral terms on each
offset. Where linuxptp estimates from the first sample of that wait and the last, this fits a line to all of them by least squares
and steps by where the line is at the end: with two samples it's the same, and with software timestamps on QEMU, where one sample can
be hundreds of microseconds out, the first runs started tens of ppm wrong, and the slave spent twenty seconds working it off. A clock
that loses its master holds to the servo's integral, not its last output, which has the last sample's noise in it times `kp`: that
was 11 ppm of drift in holdover until it changed. Offsets only count once three delays have been measured, as one delay is too few
to step by. The sample's constants are 0.2 and 0.005, between linuxptp's two sets: its set for software timestamps waits 40 s
before it does anything at a Sync interval of 125 ms.

**The port.** LISTENING until a master qualifies, by two Announces within four intervals (§9.3.2.4.4), or until its own Announce
receipt timeout runs out, three intervals, when it's the grandmaster: there's no PRE_MASTER, as an ordinary clock's one port can't be
anyone's master but the grandmaster's. A better master makes it UNCALIBRATED, and the servo's first lock SLAVE. As master: Announce,
two-step Sync and Follow_Up at their intervals, and a Delay_Resp to every Delay_Req. As slave: a Delay_Req every
`logMinDelayReqInterval` the master's Delay_Resp says, corrections taken off both ways, and the median of the last eight delays.
P2P: Pdelay_Req every interval in every state, Pdelay_Resp and Pdelay_Resp_Follow_Up to anyone's, the neighbour's rate ratio from
the oldest and newest of the last eight exchanges, and the link delay by 802.1AS's `(r(t4 − t1) − (t3 − t2))/2`. gPTP adds:
`majorSdoId` 1, everything to 01-80-C2-00-00-0E, a Follow_Up information TLV on every Follow_Up and a path trace on every Announce,
Announces from a path that's been through this clock refused, and nothing sent to or heard from a neighbour that isn't `asCapable`:
one whose delay is under the threshold, that's answered twice, and that hasn't missed more than three answers. A grandmaster that
started as a slave goes on saying what its master said of UTC and the timescale, as a clock in holdover would: before that, it said
PTP's timescale where `ptp4l`'s software clock had said otherwise, and the second `ptp4l` found it 37 s out.

**Against ptp4l.** `samples/ptp` is the test, on the four boards with virtio-net: `ptp` in UDP over IPv4 with E2E, and `gptp` with
802.1AS's profile. The image's clock starts 150 ppm fast, on purpose: QEMU's guest clock is the host's, so there'd be no frequency to
find otherwise. `tools/indnet_peer/ptp_peer.py` runs `ptp4l -S` as a grandmaster that can't be anything else (`serverOnly`, priority1
100), with Sync and Delay_Req at eight a second and Announce at one. The image follows it, steps, locks, and holds within 200 µs
for five seconds. Then that `ptp4l` goes, and another starts that's only a slave (`clientOnly`, `free_running`, so it measures
without moving the host's clock, and `freq_est_interval` −3, so it says so at every Sync). The image's Announces stop being
answered, it takes over as grandmaster, and the second `ptp4l` follows it and says how far the image's clock is from the host's: an
independent measure of what the image's servo did, by the clock the first `ptp4l` served. Both ends' timestamps are software's,
and everything is on one host, under load from other builds, so these numbers are QEMU's and the host's, not anything a board
would do:

| Board | Profile | 150 ppm found as | `ptp4l`'s offset of the image's clock, median | Worst | Path delay, median |
|---|---|---|---|---|---|
| `qemu_arm64` | UDP, E2E | +150.9 ppm | +1.2 µs | +239 µs | 70 µs |
| `qemu_arm64` | gPTP | +147.8 ppm | −75.0 µs | −123 µs | 80 µs |
| `qemu_riscv32` | UDP, E2E | +151.3 ppm | +26.7 µs | +55 µs | 51 µs |
| `qemu_riscv32` | gPTP | +148.2 ppm | −7.6 µs | +23 µs | 61 µs |
| `qemu_riscv64` | UDP, E2E | +155.1 ppm | +55.3 µs | +110 µs | 63 µs |
| `qemu_riscv64` | gPTP | +152.6 ppm | +25.8 µs | +98 µs | 68 µs |
| `qemu_x86_64` | UDP, E2E | +145.7 ppm | −20.8 µs | +1.05 ms | 63 µs |
| `qemu_x86_64` | gPTP | +148.7 ppm | +30.3 µs | +92 µs | 44 µs |

That's the median of the 56 or 57 offsets `ptp4l` took in each run, after its first eight, and the worst of them; the peer fails a run whose median is past 1 ms. An earlier run on the same boards had medians from +2 to −120 µs, and frequencies from 117 to 155 ppm; the frequency is what the
servo's integral found of the 150 ppm, and what's left over is the host's clock against the counter the guest was given, which is
a few ppm and differs between runs. The path delays are mostly QEMU's. Three things came from the first runs: linuxptp 4.2 sends zero in every message's controlField, which 1588-2019 has only for version 1's
sake, so now so does this; the timescale in holdover, above; and the holdover rate.

**On the host,** `kcore::ptp`'s tests read what `ptp4l` sent, captured on a veth pair in a namespace: Announce, Sync and Follow_Up by
UDP and on Ethernet, and gPTP's Pdelay_Req, Pdelay_Resp, Pdelay_Resp_Follow_Up, Announce with its path trace, Sync, and Follow_Up with
its TLV, between two `ptp4l`s. Each is read as it was meant and written back byte for byte. Then clocks on a simulated wire, whose
local clocks run at different rates from different times: a slave follows by E2E to within the simulation's step and finds its
rate, and takes over when its master goes; three equal clocks settle on the lowest identity after the listening interval; a master
with up to 200 µs of jitter on each message is followed to within 50 µs, and held to its rate in holdover; gPTP measures the link,
its rate and its neighbour; a neighbour too far, or gone silent, isn't `asCapable`; E2E and P2P don't mix. And by hand: transparent
clocks' corrections on Sync, Follow_Up and Delay_Resp, a two-step Sync with no origin of its own, a neighbour 100 ppm fast that takes
10 ms to answer, figures 34 and 35 case by case, and the servo's arithmetic against linuxptp's.

**What's *model* or *absent*.**

- *Model*: transparent clocks, by corrections in hand-written messages; a neighbour on a clock of its own rate; jitter, loss of a
  master, three clocks at once. Each is only on the simulated wire.
- *Absent*: boundary clocks and transparent clocks of its own (one port only); unicast negotiation and hybrid E2E; one-step
  clocks as master (it reads one-step Syncs, but sends two-step); PTP over IPv6 (`PTP_UDP_IPv6_PROTOCOL`); management messages and
  `pmc`; signaling; alternate timescales and leap seconds acted on; IGMP; PTP and the IP stack on one device; hardware timestamps,
  as above; 802.1AS's multiple domains, `gmTimeBaseIndicator` changes, and its `syncReceiptTimeout`; Zephyr's `ptp_clock` for any
  hardware; PTP time as a timeout. `PTP_CLOCK_TYPE_BC` and the rest of Zephyr's PTP options aren't here.

#### OPC UA

`kcore::opcua` is a server for one connection: UA TCP's Hello and Acknowledge, a secure channel with SecurityPolicy None, opened and
renewed, sessions, and Part 4's services, with UA Binary from Part 6. It's sans-I/O, as TLS is: a whole message goes in with the time,
and what goes back comes out. Every message is one chunk: the Acknowledge says so, with a MaxChunkCount of 1 and 8 KiB buffers, so
there's no reassembly and no buffer past 16 KiB. `hermes::opcua` holds one server, made in place in its static, accepts one
connection at a time on TCP, and looks at subscriptions between messages.

```rust
opcua::init(config, "urn:my:plant", "urn:my:app", |space| {
    let tank = space.add_folder(&NodeId::numeric(0, ids::OBJECTS_FOLDER), 1, Key::String("Tank"), "Tank").unwrap();
    space.add_variable(&NodeId::string(1, "Tank"), 1, Key::String("Tank.Level"), "Level", Stored::Double(0.0), false).unwrap();
});
opcua::with_space(|space, now| space.set(level, Stored::Double(42.0), now));
opcua::serve(4840, |ended| true)?;           // on a thread of its own
while let Some(event) = opcua::take_event() { /* activated, subscribed, written, closed */ }
```

| The Micro Embedded Device Server profile (Part 7) | Here |
|---|---|
| UA-TCP, UA-SC, UA Binary; SecurityPolicy None | Yes; one chunk to a message |
| Core Server Facet: GetEndpoints, FindServers, sessions, Browse, BrowseNext, TranslateBrowsePathsToNodeIds, Read | Yes; one continuation point, and RegisterNodes isn't here |
| Attribute Write | Value only, of the variable's own type, as Part 4 §5.10.4 has it: an Int64 for a Double is refused |
| Embedded DataChange Subscription Server Facet | Two subscriptions, eight items in each, four Publish requests queued, keep-alives and lifetimes, sampling at the publishing interval, and a DataChangeFilter only without a deadband |
| At least two sessions at once | *Absent*: one connection, one session on it |
| The server's own nodes: Server, ServerStatus and its State, CurrentTime and StartTime, NamespaceArray, ServerArray, ServiceLevel | Yes, worked out when they're read. ServerCapabilities, the type tree and the rest of namespace 0 aren't here: a browse names type definitions, which can't be read |

An address space is a table of objects and variables of fixed size, `OPCUA_MAX_NODES`: namespace 0's twelve, and namespace 1's. Its
references are a tree's: each node's from its parent, by Organizes, HasComponent or HasProperty, and its HasTypeDefinition. A browse
filters by direction, reference type with its subtypes, and node class. Variables hold Boolean, Byte, Int32, UInt32, Int64, Float,
Double, DateTime or a String of up to 32 bytes; a write of another type is BadTypeMismatch and one too long BadOutOfRange. The
application sets values, and hears what clients did, in order, by `take_event`. Times are `ptp_clock`'s with `PTP_CLOCK`, and
otherwise time since boot from 1970, as an image knows no date.

**Against asyncua.** `samples/opcua_server` is a heated tank at `opc.tcp://192.0.2.2:4840`, on the four boards with virtio-net,
and `tools/indnet_peer/opcua_peer.py` is asyncua's `Client`: it connects, reads the endpoints and the namespace array, reads the
server's state as its own watchdog does, browses Objects and the plant, follows a browse path, reads values and attributes (data type,
display name, node class, access level, type definition, the parent by an inverse browse), writes the setpoint and is refused an
Int64 for it, a write to the temperature, and a read of a node that isn't there. It subscribes to the temperature and the heater at
100 ms and watches the tank warm to the new setpoint, with 30 notifications in 3 s on QEMU, then sets the mode to manual and watches it
cool, deletes the subscription, puts things back, and closes the session and the channel. The image says what it saw the client do, in
order, and ends. The same client runs against `tools/opcua_host`, the same server and plant on the host's TCP, as
`//tools/indnet_peer:opcua_host_test`, in six seconds. asyncua was what was found to differ: none of what it does failed against this,
the first time; the one thing it says is that the subscription's lifetime and keep-alive were revised down from what it asked for.

**On the host,** a whole session asyncua had with the host's server, 53 messages captured between the two, is replayed against a
server with the same seed and checked: every answer of the type asked for and Good, the writes' six results, the one unknown read,
and what the application's told. Then requests changed from those or written here: another session's token, a session used before
it's activated, a user name for an anonymous token, another policy, another channel or token, a message before the channel's open, a
second Hello, a renewed channel with both tokens, attributes Part 3 has and hasn't for each node class, a browse two at a time with
BrowseNext, a used continuation point, browse paths across namespaces, writes of every kind refused, a subscription's first values,
then only what's changed, acknowledgements, a keep-alive and a lifetime running out, the limits on subscriptions, a session timing
out, and 300 runs of the session with bits flipped, lengths cut and bytes changed.

**Not here.** Security policies other than None, so nothing is signed or encrypted, and nothing about certificates; user names and
X.509 identities; more than one connection or session; chunking; events, alarms and conditions; methods; history; queues of more than
one value per item; deadbands; RegisterNodes; Republish, which says BadMessageNotAvailable; transferring subscriptions; discovery
servers; PubSub. OPC UA isn't in Zephyr, so `OPCUA_SERVER` is Hermes's name.

#### Modbus TCP

The gap was the far end. `//samples/modbus:modbus_pymodbus` is a PLC that pymodbus's client reads and writes by function codes 1
to 6, 15 and 16, and is refused by with exceptions 3 for a setpoint out of range, 2 for registers past the end, across it and
read-only, and 1 for function 7, which the PLC hasn't got. Then the image's client reads input registers, holding registers, coils
and discrete inputs from pymodbus's server, writes a register, three registers and a coil, which pymodbus checks with its own
client, and is refused a register past the end. The client gained the function codes it hadn't had for that, held on the host to
the standard's own examples for coils, discrete inputs, input registers and single writes. Modbus TCP is *runs*, against pymodbus,
on four boards, and so is RTU since §7.82, on three.

**What mutations found.** `ci/mutation_test.py` has 49 mutations under `ptp:`, `gptp:`, `opcua:` and `modbus:`, and one of the
tap peer, and each is caught. Only one survived the first time: BMCA's comparison with
steps removed two or more apart was taken out, and the tests still passed, as every case of it had the topology branch give the
same winner by another name. Now a further clock that came through the receiver is among them. Some had needed tests written for them
first, by hand, as the simulated wire never does them: corrections, a two-step Sync's rough origin, the neighbour's rate, the
servo's integral, the rate and timescale held in holdover. The
kernel's own mutations, a departure never told to the port and subscriptions never sampled, are caught by the samples on QEMU, and
a client coil written as 0x00ff by pymodbus's server refusing it.

### 7.43 Cellular and constrained-IoT device management: PPP, the modem subsystem and LwM2M

A device on a cellular modem gets to the network the way Zephyr's `modem_cellular` takes it: AT commands on a UART to
learn what the modem is and to register, 3GPP TS 27.010's multiplexer splitting the line into channels, a PDP context
and `ATD*99***1#` on one of them, and PPP over the data call, which is a network interface like any other. What it
then usually talks is OMA's LwM2M, to a management server that reads, writes, executes and observes its objects.

**Where things are.** As with networking (§7.27), everything that decides anything is in kcore, in safe code with no
clock or device: `kcore::net::ppp` (RFC 1662's framing and FCS in `hdlc`, RFC 1661's automaton in `fsm`, LCP, PAP,
CHAP with its own MD5, IPCP), `kcore::modem::chat` and `kcore::modem::cmux`, and `kcore::lwm2m` (TLV, SenML-JSON,
plain text and link format in `content`, the objects in `objects`, the client in `client`, which is CoAP as bytes
over §7.27's codec). The kernel holds and waits: `hermes::modem::pipe` is a byte stream to a modem;
`hermes::modem::uart` is the board's modem UART as one, by its receive interrupt into a ring; `hermes::modem::cmux`
is a thread that reads the line and gives each channel a pipe of its own; `hermes::modem::chat` runs a script on a
pipe in the caller's thread; `hermes::modem::cellular` puts them together; `hermes::net::ppp` is a thread running
PPP on any pipe; and `hermes::net::lwm2m` runs the client on a UDP socket in the caller's thread.

```rust
let modem = hermes::modem::cellular::bring_up(&Config { apn: "internet", ..Config::default() })?;
// modem.interface is up, with the address IPCP gave: sockets reach the network through it.
let mut client = lwm2m::Client::new(server, "node-1", objects)?;
client.start();
loop {
    match client.step(Timeout::from_millis(1000))? {
        Some(Event::Executed(path)) if path == lwm2m::REBOOT => break,
        _ => client.set_temperature(read_sensor()),
    }
}
```

**PPP is an L2 with no addresses.** The stack (§7.27) had only Ethernet. It now has point-to-point interfaces,
`Stack::add_point_to_point`: what's sent on one is the IP packet with nothing in front, nothing is resolved, and
everything routed to it goes to the far end, as IPCP's address comes with a prefix of 32 and the far end as gateway.
IPv6 doesn't start on one, as IPV6CP isn't here. The PPP thread hands the stack packets through a queue, the stack's
thread sends with the link's lock, and the PPP thread tells the interface its address only after letting go of its
own lock, as the two threads take them in opposite orders. LCP's packets always go with every control character
escaped and nothing compressed, whatever was agreed, as RFC 1662 §7 says; the map this end asked for is what it then
drops bare control characters by, so that's followed as soon as it's acked.

**The modem's line.** Boards get `chosen { hermes,modem-uart }`, a second UART that is QEMU's second `-serial`: COM2
on `qemu_x86_64`'s q35, the second PL011 `virt` makes when given two, and UART 1 of `qemu_cortex_m3`'s AN385.
`MODEM_BACKEND_UART` is that UART driven by its interrupts; the CMSDK UART's one-byte buffer means QEMU holds back
what the guest hasn't taken, so nothing's lost to it, only slowed. A channel and the line are both pipes, so chat and
PPP don't know which they're on. A pipe's reader has to be one thread: CMUX stops reading the line when it's closed
down, and PPP its pipe when it's stopped, as otherwise each eats the AT replies of the next bring-up, which is how
`shut_down_and_up_again` failed first.

**LwM2M's lifetime.** A server forgets a client that hasn't updated within its lifetime, so the Update goes 10 s
early, or halfway through a lifetime under 20 s. A Write of the Server object's lifetime sends an Update with the new
`lt` at once; an Update answered 4.04 registers again. A Write to an instance is all or nothing: it's written to a
copy of the objects, which replaces them only if every resource took it. Security is neither registered nor readable:
4.01. Observations notify on change, no sooner than `pmin` after the last, and at `pmax` regardless, with pmin and
pmax from Write-Attributes on the path or what's above it, or else the Server object's defaults. Notifications are
non-confirmable; a Reset to one cancels its observation. A confirmable request sent again gets the same answer again,
not the same thing done twice.

**What it's tested against.** pppd is on the host, but it needs `/dev/ppp`, which is root's alone: in a user
namespace it gets "Couldn't open the /dev/ppp device: Permission denied", and with `noauth` outside one it refuses to
run unprivileged at all. So the far end of PPP and the modem are ours, in Python, written from the RFCs and 3GPP's
specifications rather than from this code: `tools/modem_peer/ppp.py` is the network's end, the authenticator and
the end with the addresses, with an IPv4 host of its own behind it, and `tools/modem_peer/modem.py` is a modem's
command interpreter and multiplexer, as the responder. Their own framing is checked against the specifications'
numbers in `modem_peer_test`, and they reach the guest through the runner's new serial peers:
`tools/qemu_runner/serial_peer.py` runs a test's script beside QEMU on a Unix socket for `-serial unix:`, and judges
the run by what the script says when told to stop. LwM2M's far end is not ours: it's Eclipse Leshan's demo server,
2.0.0-M18, fetched as a jar with its sha256 by `http_file` and run on the host's Java, and driven by its REST API
from `tools/modem_peer/lwm2m_checks.py`.

| Test | Boards | The far end |
|---|---|---|
| `kcore::net::ppp`, `kcore::modem`, `kcore::lwm2m` (`kcore_cellular_test`, 64 cases) | The host | Packets and frames written out by hand from the RFCs' and 27.010's layouts; the frames every 27.010 trace starts with, byte for byte; RFC 1321's MD5 suite; LwM2M's TLV example; a CoAP server in the test |
| `//tests/cellular:ppp` | `qemu_x86_64`, `qemu_arm64`, `qemu_cortex_m3` | Our Python PPP on the modem UART: LCP with ACCM 0 and magic numbers, CHAP-MD5, IPCP by Nak with a DNS server, a ping, UDP echo of every byte value and of 1400 bytes, LCP echoes both ways, one frame with a bad FCS that must go unanswered, then Terminate and up again |
| `//tests/cellular:modem` | The same | Our modem simulator: AT identity and registration, CMUX with MSC both ways and one frame with a bad FCS, a PDP context, the dial, PPP with PAP, then UDP and CoAP to the far end; shut down by Terminate and CLD, and brought up again |
| `//tests/cellular:lwm2m`, `samples/lwm2m_client` | `qemu_x86_64`, `qemu_arm64`, `qemu_riscv64`, by slirp | Leshan: registration, reads in text, TLV and SenML-JSON, Security refused, a write in TLV read back, Discover, Write-Attributes, Observe with three notifications of changing values, cancelled, a new lifetime and its Update, the next Update before it runs out, and Reboot executed, which de-registers |
| `samples/cellular` | `qemu_x86_64`, `qemu_arm64`, `qemu_cortex_m3` | All of it: our modem simulator and PPP, with UDP to the PPP peer's port 5683 relayed to Leshan on the host, which does what it does in the row above. So a Cortex-M3 with no Ethernet is managed by Leshan through a modem |

**What testing found.** IPCP gives the address by Nak, and IMSI only with the radio on: our modem refused `AT+CIMI`
before `AT+CFUN=1`, as real ones do, and the driver asked in the other order. ktest's cases run in the order the
linker leaves them, not as written, so a case that stopped the link ran before the ping. Two readers of one pipe, as
above. Leshan 2.0.0-M18 binds its CoAP-over-TLS endpoint with its TCP endpoint's port when given an address, so it's
given only a port; and its event stream says nothing unless asked for `text/event-stream`. In 27.010's basic option,
DLCI 62 as a response is an address byte that is the flag, so DLCIs stop at 61, as the specification reserves the
rest.

**What each thing is, by the rules of `docs/ZEPHYR_PORT.md`.**

- *Runs*: PPP's framing, LCP, PAP, CHAP-MD5 and IPCP with DNS, as a client, against our own Python peer; the modem
  UART on three boards; chat scripts, CMUX and the cellular driver against our own modem simulator; LwM2M 1.1's
  registration, Update and De-register, Read, Write, Execute, Discover, Write-Attributes and Observe, in TLV,
  SenML-JSON and text, with objects 0, 1, 3 and 3303, against Leshan, by slirp and through the modem.
- *Model*: none of it is a model of a device: the modem is simulated, and labelled as ours wherever it's used. What
  the simulator doesn't do, no test does: real modems' URCs at odd moments, their quirks, power and reset lines.
- *Absent*: LwM2M's security modes other than NoSec, and a PSK by DTLS since §7.69; bootstrap; queue mode, SMS binding, Send,
  composite operations, Create and Delete; LwM2M-JSON, CBOR and SenML-CBOR; block-wise transfer, so a read must fit
  in one datagram of 1152 bytes; PPP as the end that authenticates, PPP's server side, IPV6CP, Van Jacobson
  compression, multilink, callback, LCP's Max-Failure; CMUX's advanced option, flow control by FCon and FCoff, and
  PN negotiation; modem power, reset and ring lines; GNSS, SMS and every vendor's modem driver; the modem shell.

**Mutations.** 47 in `ci/mutation_test.py`, under `cellular:`: PPP's FCS and its map both ways, the automaton
opening on one Ack, renegotiation, the restart counter and Terminate-Ack, an Ack of something else, magic loopback,
echoes, IPv4 before IPCP, PAP skipped, CHAP's identifier, the address from IPCP's Nak; the stack's point-to-point
routes; chat's aborts, timeouts and wildcards; CMUX's FCS and what it covers, MSC, SABM's retries, closed channels,
and both pipes' readers; LwM2M's lifetime, its Update, Security, all-or-nothing writes, duplicates, pmin and pmax,
Observe's sequence and Reset, CoAP's back-off, TLV's signs and lengths, SenML's base name. All 47 are caught. One survived at first: a
confirmable request sent again and done again, as the test's request was the Registration Update Trigger, which only
sets a flag that's as set twice as once; it's now Reboot, whose second delivery mustn't reach the application.

### 7.44 A USB host: xHCI, enumeration, and disks, keyboards and serial ports

Hermes had no USB at all. Now it has Zephyr's host role, `usb/host` and `uhc`: an xHCI controller on PCI, devices on its
root ports and behind hubs given an address and a configuration, and class drivers that make a USB stick a disk for FAT, a
keyboard an input device and a USB serial adapter a UART. The other end of everything is QEMU's own device models, which
were written by other people from the same specifications: `qemu-xhci` and `nec-usb-xhci`, `usb-storage`, `usb-kbd`,
`usb-serial` and `usb-hub`. The device side, Zephyr's `usb/device_next` and `udc`, is §7.64's, and a Hermes device there, in
another QEMU behind `usb-redir`, is what this host's CDC ACM class runs against.

| | Where | Kconfig | Against |
|---|---|---|---|
| xHCI: registers, command ring, event ring on interrupter 0, slots, contexts, a transfer ring per endpoint | `hermes_kcore::usb::xhci`, `hermes_drivers::usb::xhci` | `UHC_DRIVER`, `UHC_XHCI` | `qemu-xhci` and `nec-usb-xhci` on q35, arm64's `virt` and riscv64's `virt` |
| Descriptors, enumeration, class matching | `hermes_kcore::usb::{desc, enumerate}`, `hermes::usb` | `USB_HOST_STACK` | Every QEMU device above; malformed descriptors on the host |
| Mass storage: Bulk-Only Transport, SCSI's INQUIRY, TEST UNIT READY, REQUEST SENSE, READ CAPACITY(10), READ(10), WRITE(10) | `hermes_kcore::usb::msc`, `hermes::usb::UsbDisk` | `USBH_MSC_CLASS` | `usb-storage` holding FAT that `mkfs.fat` and `mtools` made, checked by `mtools` and `fsck.fat` after; a disk on the host that gets each step wrong |
| A keyboard's boot protocol, as input events | `hermes_kcore::usb::hid`, `hermes::usb::UsbKeyboard` | `USBH_HID` | `usb-kbd` at high and full speed, keys pressed by the monitor's `sendkey` |
| FTDI's FT232 | `hermes_kcore::usb::serial`, `hermes::usb::UsbSerial` | `USBH_FTDI` | `usb-serial` with its chardev a socket to `tools/qemu_runner/echo_peer.py` |
| CDC ACM | the same | `USBH_CDC_ACM` | A device on the host only: QEMU has no CDC ACM device |
| Hubs | `hermes_kcore::usb::hub`, `hermes::usb` | `USBH_HUB` | `usb-hub`, with a keyboard and a stick behind it |
| `usb list` | `hermes::usb` | `USBH_SHELL` | `samples/usb_shell`'s session |

Each symbol builds what it names and nothing else does: without `USBH_MSC_CLASS` there's no `UsbDisk` and a stick is
listed as a device with no driver, and so on for each class, which `ci/lint.sh` builds both ways on the three boards. The
controller's node is `usb0`, `hermes,xhci-pci`, disabled in each board's devicetree for an overlay to enable, with where
to place its registers and its interrupt. Zephyr has no xHCI driver and so no symbol for one; `UHC_XHCI` is this one's.

**The controller.** It's found on bus 0 by its PCI ID, Red Hat's `1b36:000d` or NEC's `1033:0194`, its first region placed
at the devicetree's `bar-address` and bus mastering turned on. Everything it shares with the CPU is one static block of
288 KiB, aligned to 64 KiB so that no TRB's buffer can cross the boundary xHCI forbids: the DCBAA, the event ring's segment
table, up to four scratchpad pages, a command ring and an event ring of 256 TRBs, an input context, and for each of 8 slots
an output context, four transfer rings of 64 TRBs and a buffer for each, 2 KiB for EP0 and 8 KiB for the others. Every
transfer goes through its endpoint's buffer, so what a caller hands over can be anywhere, at the cost of a copy, and a
bigger bulk transfer is several TDs. Contexts are 32 or 64 bytes as `HCCPARAMS1.CSZ` says. Starting it is the
specification's order: halt, `HCRST`, `MaxSlotsEn`, `DCBAAP`, `CRCR` with the ring's cycle state, then `ERSTSZ`, `ERDP` and
`ERSTBA`, low halves before high as QEMU takes a register when its high half's written, `IMAN`, and `RS`.

**Interrupts.** On q35 interrupter 0 is a message to the local APIC: by MSI on `nec-usb-xhci`, and by entry 0 of the MSI-X
table on `qemu-xhci`, which has MSI turned off. On `virt` it's INTx, which the machine routes by slot: QEMU's command line
puts the controller at slot 2, whose INTA is the GIC's SPI 5 on arm64 and the PLIC's source 34 on riscv64, as the devicetree
node says. The handler clears `IMAN.IP` and `USBSTS.EINT` and gives a semaphore. QEMU clears `IP` itself when it sends a
message, so with MSI or MSI-X a handler can't tell the interrupt was its own by `IP`, and doesn't try: a message is never
shared. Whoever's waiting on the controller sleeps on that semaphore for a tick at most between looks at the event ring,
and with no interrupt connected yields instead. `tests/usb:storage` counts the interrupts a read takes, on each board.

**Rings and cycle bits.** A producer ring is written TRB by TRB with the producer's cycle bit, the control word last after a
barrier; at its last slot a link TRB back to the start, with Toggle Cycle, and chained if the TD before it is, so a TD can
go round the end. The event ring is read while the cycle bit of the next event is the consumer's, which flips each time
round, and `ERDP` is written after each batch with `EHB` to clear it, without which QEMU raises no more interrupts. Each TD
remembers its TRBs' addresses, and an event that names none of them is passed over, so a late event for a TD that was
taken back can't finish the next.

**Devices.** A device found on a root port is reset if it's on a USB 2 port, which USB 3 ports do for themselves; then
Enable Slot, Address Device with the slot's speed and root port and EP0 at the packet size its speed starts with, and for
low and full speed the first 8 bytes of the device descriptor and Evaluate Context if EP0's packets are bigger. Then the
descriptors and strings, the class, Configure Endpoint with a context for each endpoint the class driver uses, and
SET_CONFIGURATION. Periodic endpoints' intervals are converted: frames at low and full speed to the nearest power of two
below in microframes, an exponent at high speed. `qemu-xhci` puts its four USB 3 ports first, so a USB 2 device on what
QEMU's command line calls port 1 is port 5, and `usb-storage` is a super speed device on a USB 3 port.

**Transfers.** A control transfer is a setup stage with its 8 bytes in the TRB, a data stage with Interrupt on Short Packet,
and a status stage the other way with Interrupt on Completion; how much came is the length asked for less the residue of a
short packet's event. A bulk or interrupt transfer is a Normal TRB with both. When a transfer ends in an error the
endpoint's state is read from the output context: if it's halted, Reset Endpoint, then Set TR Dequeue Pointer to the next
TRB on the ring with its cycle state. A STALL on EP0 is a request refused, after which EP0 goes on, which
`tests/usb:storage` asks for with a descriptor type no device has; a STALL on a bulk endpoint is the class driver's to
clear with CLEAR_FEATURE(ENDPOINT_HALT), which `Pipes::clear_halt` does along with the controller's side. A transfer that
takes too long is taken back by Stop Endpoint and Set TR Dequeue Pointer, which only `hermes_kcore::usb::xhci::model` shows:
QEMU's devices answer. That's a controller on the host, written from the specification, with one device on a port, which
follows rings by cycle bits and links, halts an endpoint on a STALL, fills its event ring if `ERDP` isn't moved, takes
`PED` written as a one to disable the port, and can report a stopped TD late.

**Plugged in and out.** There's no thread of the stack's own. Each call that wants a device takes the controller, takes
its events, and looks at the ports a Port Status Change event has named since, or every port the first time: a port that's
connected and unknown is set up, a known one that's gone or changed is detached, its slot disabled and given back, with
everything behind it if it's a hub. Change bits are cleared by writing them back, keeping `PP`, `PIC` and the wake bits as
they are and never writing `PED`, which would disable the port; QEMU sends no new event while a change bit is still set.
A port whose device couldn't be set up isn't tried again until it's plugged in again. `tests/usb:hotplug` plugs keyboards
in and out with the monitor's `device_add` and `device_del`, 12 times running so that slots have to be given back, on both
of QEMU's controllers and all three boards.

**Hubs.** A hub's descriptor is read before Configure Endpoint, which says it's a hub and how many ports it has; its ports
are powered, and looked at by GET_STATUS on each when a rescan comes, rather than through its status change endpoint. A
device on one is reset by SET_FEATURE(PORT_RESET), and addressed by its route string, the hub's with the port in the next
four bits, and the hub's root port. QEMU's `usb-hub` is a full speed hub, so nothing behind it is faster and no
transaction translator is needed; the TT fields of a slot context are never written, so a full or low speed device behind
a high speed hub is *absent*, as QEMU has no high speed hub to show it on.

**Classes.** Mass storage is Bulk-Only Transport: a 31-byte CBW, the data, and a 13-byte CSW, which is believed only if it's
valid and meaningful as section 6.3 has it, its size, signature, the CBW's tag, a status of 0 or 1 and a residue no more
than was asked for. A STALL in the data stage is cleared and the CSW still read; a STALLed CSW is cleared and read once
more; anything else wrong, a CBW refused, a CSW not valid or a phase error, is reset recovery: Bulk-Only Mass Storage
Reset and both endpoints' halts cleared. Starting a disk is GET MAX LUN, which a device with one may STALL, INQUIRY, TEST
UNIT READY until it is, with REQUEST SENSE between, as a device just attached says it's been reset, then READ
CAPACITY(10). READ(10) and WRITE(10) go 128 blocks at a time. Only LUN 0, 512-byte blocks and 2 TiB are used. A keyboard is
put in the boot protocol with SET_PROTOCOL, and SET_IDLE 0 so it reports only on a change, and each 8-byte report is compared
with the last: releases, then presses, modifiers as their own keys, then `EV_SYN`, in Linux's codes as virtio's keyboard
gives them, with a report of rollover ignored. Its interrupt endpoint always has a TD waiting, which the next look finishes.
`hermes::input::get("usbkbd0")` finds it. An FT232 is reset, given 115200 8N1 by FTDI's divisor encoding, DTR and RTS and a
latency of 1 ms, and the two status bytes that start each packet it sends are taken out. CDC ACM is SET_LINE_CODING and
SET_CONTROL_LINE_STATE, then the data interface's two bulk endpoints. A serial port is `hermes_drivers::serial::Uart` and has
`write`, `read` with a timeout and `try_read`.

| What | Label | How it's shown |
|---|---|---|
| xHCI on q35, arm64's and riscv64's `virt`: rings, events, slots, contexts, control, bulk and interrupt transfers | *runs* | Every test below, with `qemu-xhci`; hot-plugging with `nec-usb-xhci` too |
| MSI-X, MSI and INTx | *runs* | `qemu-xhci`'s MSI-X and `nec-usb-xhci`'s MSI on q35, INTx at slot 2 on both `virt`s |
| Ring wrap | *runs* | 600 no-ops round the command ring, 50 key presses round an interrupt endpoint's ring, more than its 256 events round the event ring |
| STALL on EP0, and going on after it | *runs* | `usb-storage` refusing a descriptor type |
| Port status changes, hot-plug and unplug | *runs* | `device_add` and `device_del`, at the root and behind a hub |
| Hubs | *runs* | `usb-hub` with a keyboard and a stick behind it, and a keyboard plugged into it |
| Mass storage | *runs* | `usb-storage` at super speed on a root port and full speed behind the hub, FAT read and written and checked by the host's tools |
| Each way BOT can go wrong, and its recovery | *model* | QEMU's `usb-storage` never does: a disk on the host with a CSW with the wrong signature, tag, size or residue, a phase error, a STALLed data stage or CSW, and a failed command |
| Boot keyboard | *runs* | `usb-kbd` at high speed on three boards and full speed on one, `sendkey` from the monitor |
| FTDI serial | *runs* | `usb-serial`, lines both ways against a peer on the host, one of 2000 bytes across more than 30 packets, and a byte at a time |
| CDC ACM | *runs* | Against §7.64's Hermes device in another machine, through QEMU's `usb-redir`: QEMU has no CDC ACM function of its own. Reads are whole packets, 512 bytes at high speed, since that device showed 64 was babble |
| A transfer taken back after a timeout | *model* | Against `usb::xhci::model` on the host, whose device NAKs for longer than anyone waits: nothing QEMU has holds a transfer up |
| Isochronous endpoints, streams, USB 3 hubs, a TT, several configurations or alternate settings, suspend and resume, several controllers, more than 8 devices | *absent* | |
| EHCI, OHCI and UHCI, which QEMU also has | *absent* | xHCI takes every speed |
| The device side, `udc` | *runs* | §7.64, against this host through QEMU's `usb-redir`. DFU over USB is still *absent* |

What's tried: `tests/usb:storage`, `keyboard`, `keyboard_full_speed`, `hotplug`, `hotplug_nec`, `serial` and `hub`, 19 runs
on the three boards; `samples/usb_host` and `samples/usb_shell` on the same three; `//kernel/kcore:kcore_usb_test`, 44
cases on the host, 7 of them against the model; and 42 mutations in `ci/mutation_test.py`, `usb:`, each of which fails one of
those, 20 of them on QEMU. Seven survived at first, and what they found was mostly how forgiving QEMU is. It follows a link
TRB without Toggle Cycle into last time round's TRBs, which on a keyboard's ring are the same as the new ones, so it's a bulk
OUT ring, whose TDs differ, that shows it. It takes an endpoint's direction from its context's type rather than its index,
ignores `PED` written as a one, and clears a port's change bits itself whenever a device comes or goes, so those are held to
the host's model and the contexts' own tests, and whether a rescan clears the change bits it's seen isn't shown at all. A
stale event can't come from QEMU, which says a TD's stopped before the command that stopped it completes, so the model can
say so late. A data stage's STALL left uncleared was put right by the CSW's retry, so the fake disk now counts the STALLs it
gives; and a key let go as another's pressed needed `sendkey a-b`, as `sendkey` otherwise never holds two.

### 7.45 Graphics and HMI: a GUI library, on QEMU's displays, with golden images

Zephyr's GUI is LVGL, a C library it builds as a module over its display and input classes. Hermes has its own, in Rust, as plain
code: `kernel/gui`, the crate `hermes_gui`. LVGL's C through Bazel for all thirteen targets, five of them with `core` built from
source and two linked by GNU ld, wasn't worth what it would cost, and a Rust API can be shaped as the rest of Hermes is. It does
what LVGL is for, in fewer widgets, and none of LVGL's code or API.

```rust
let display = gui::Display::get("display_bochs").unwrap();          // the devicetree's label
let mut screen: Screen<24> = Screen::new(320, 240, Theme::DARK);
let column = screen.add(Kind::Container, None, Place::at(0, 0, Size::Pct(100), Size::Pct(100)))?;
screen.set_flex(column, Flex::column().gap(6).cross(Align::Stretch));
let plus = screen.add(Kind::button("+"), Some(column), Place::sized(Size::Px(40), Size::Px(28)))?;
let reading = screen.add(Kind::big_label("21.5°C"), Some(column), Place::CONTENT)?;
let mut keys: Group<4> = Group::new();
keys.add(&mut screen, plus)?;
let mut tablet = gui::Indev::get("input0", Calibration::qemu(320, 240)).unwrap();
loop {
    tablet.poll(|input| keys.input(&mut screen, input));               // pointer to the screen, keys through the group
    while let Some((id, event)) = screen.next_event() { /* Clicked, ValueChanged, Focused... */ }
    gui::refresh(&display, &mut screen)?;                               // animations to the kernel's clock; what's dirty drawn
    hermes::thread::sleep(10);
}
```

**Where things are.** `hermes_gui` has no Kconfig, no allocation, no `unsafe` and no floating point, so all of it runs in host tests,
and every target draws the same pixels, which is what lets one golden image hold on all of them. `hermes::gui` (`CONFIG_GUI`, which
needs `DISPLAY`) is what's not plain code: a display by its label, one buffer of `CONFIG_GUI_BUFFER_SIZE` bytes that drawing goes
through, the kernel's clock for animations, and input devices' events turned into the GUI's input. `drivers::display::bochs`
(`CONFIG_DISPLAY_BOCHS`) is a second display driver beside virtio's GPU (§7.28). `tools/qemu_runner` gained QMP and a screen
compared with a reference, `tests/gui` runs it all on QEMU, and `samples/thermostat` is an HMI on it.

**Rendering.** A `DrawBuf` is some rows of the screen in a display's own format: RGB565, ARGB8888, XRGB8888 (blue first, as virtio's
GPU has it) or one bit a pixel, white for 1, as Zephyr's `MONO01`. It says which part of the screen its bytes are, and has a clip
inside that, which every write goes through: nothing outside the clip is ever touched, and a widget is drawn with the clip narrowed to
its area and every parent's. A change to a widget marks where it was and, once laid out again, where it is; `DirtyAreas` keeps eight
rectangles and joins two whenever one rectangle around both is no bigger than the two, as LVGL's `lv_inv_area` does, and when all eight
are taken, a new one goes into whichever it makes least bigger. `Screen::render` draws each dirty rectangle in strips of as many rows
as fit in the caller's buffer and hands each strip to `flush`, which `hermes::gui` sends to the display's `write`. So a screen needs no
framebuffer in RAM: 20 KiB by default, 32 rows of 320 in RGB565. A monochrome strip is widened to whole bytes.

**Drawing.** Rounded rectangles with borders, lines of any width with round ends, text and images, all anti-aliased by coverage: a pixel
on an edge is sampled at 4 by 4 points, in eighths of a pixel, and blended by how many are inside, in integers that round exactly (a
product divided by 255 rounds to nearest for every pair of bytes, which a test checks). Only edge pixels are sampled; inside and outside,
rows are filled or skipped. Images are RGB565, ARGB8888, or an 8-bit mask drawn in a colour, as C arrays in flash would hold them;
the sample's sun is one the compiler makes. The fonts are DejaVu Sans at 14 pixels, all of ASCII and `°`, and DejaVu Sans Bold at 28 for
readings, at 4 bits of coverage a pixel: 3.3 and 2.6 KiB of bitmap. `tools/gui_font/make_font.py` makes them with FreeType through Pillow,
from the fonts' Bitstream Vera licence, which is beside them, and its output is checked in rather than made by Bazel, as that would
need Pillow and the font on every machine that builds, and another FreeType hints differently and would change every golden image.
No kerning, one line to a label.

**Widgets, layout, styles.** Container, label, button, slider, checkbox, bar, list, chart and image, each with what it holds in a
`Kind`: text of up to 31 bytes, values, a list's rows as `&'static str`s, a chart's last 32 points. A widget is at a place in its parent,
or the parent lays its children out as flexbox does: a row or column, a gap, alignment along it (start, centre, end, space between, space
evenly) and across it (start, centre, end, stretch), and sizes in pixels, the content's own, a percentage, or a weighted share of
what's left. A `Theme` gives every widget a style by its kind (light, dark, and black on white for monochrome), and a style of its own
replaces that; a state changes it: pressed darkens, disabled fades, focused puts the theme's focus colour on the border.

**Input and focus.** `Screen::pointer` takes where the pointer is and whether it's pressed. A press goes to the topmost widget that
takes input whose area, clipped by its parents, has the point: a disabled one takes it and does nothing. A slider follows the pointer
while it's held, even off it, a list chooses the row pressed, and a release on the widget pressed is a click, on a checkbox a toggle;
off it, nothing. Keys go to what has focus: Enter clicks, arrows move a slider by its step or a list's choice. A `Group` is LVGL's
focus group: its members in order, and Tab and Shift-Tab move focus through them, skipping what's disabled or hidden, round from the
last to the first unless it says not to. Clicking a member focuses it too. A screen can have several groups, and whichever the keypad's
input goes through decides. `Decoder` turns Linux's and virtio's events into all this: a tablet's absolute axes, a mouse's relative
ones, `BTN_LEFT` or `BTN_TOUCH`, and keys, a report counting at its `EV_SYN`.

**Animation.** A slider's or bar's value, or a widget's place, from one value to another over a time, linearly, easing in, out or both,
or in one step at the end, and back and forth for ever if asked. `Screen::tick` steps them to a time in milliseconds, which
`hermes::gui::refresh` takes from the kernel's clock. The thermostat's heater bar moves to its new power this way.

**Displays.** Virtio's GPU, as §7.28 has it, in XRGB8888, with its scanout set to the screen's size by `xres` and `yres`. And
`bochs-display`, new here: QEMU's display with Bochs' VBE registers in memory at 0x500 of its second region and a linear framebuffer in
its first, no VGA and no BIOS. The driver finds it on bus 0, places both regions where the devicetree says, sets the mode to the
node's size and depth, 16 bits for RGB565 or 32, checks what the device says it took, and copies pixels straight into video memory,
each as one aligned store, since on Arm it's device memory. There's nothing to flush: QEMU looks at the framebuffer when it refreshes.
QEMU's standard VGA has the same registers and IDs, so the driver should drive it too, but that hasn't been tried. Blanking is
`NotSupported`: turning the mode off is all the device has, and QEMU then shows no screen at all. Its node is on `qemu_arm64` and
`qemu_x86_64`, disabled; x86_64's page tables map its windows when it's on.

**Golden images.** `kernel/gui/golden` has seven PPMs, 320 by 240: the widgets in the light theme in XRGB8888, in the dark one in
RGB565, and in monochrome; the thermostat as it starts and after its user, in RGB565 and XRGB8888. The host's test draws each as a
display would get it, a strip at a time into a panel in memory, and holds it to its reference pixel for pixel, with no tolerance; one that
differs is written to the test's outputs to look at and, if the change is meant, to copy over. Around them: strips of 1, 7 and 33 rows
draw what the whole screen does in every format; after a change, redrawing only what's dirty gives what redrawing everything does,
half way through an animation and at its end; a press redraws only its button.

On QEMU, the bench's new `golden` asks QEMU for `screendump` by QMP and counts the pixels that differ from the reference, from the top
left; the image is told the count and asserts it's 0, and a screen that differs is a problem for the run whatever the image makes of it,
and is kept in the test's outputs. RGB565 is compared after QEMU's own widening to eight bits, which repeats each channel's top bits in
its bottom ones, as pixman does: `Color::from_rgb565` does the same, so the 565 references are exact too. Input is QMP's
`input-send-event`, which the human monitor has no command for: absolute moves and the left button for `virtio-tablet`, and keys by
QEMU's names for `virtio-keyboard`. The bench had qtest and the monitor (§7.14); QMP is a third socket beside them, given
`qmp_capabilities` at the start, its events passed over.

| Test | Boards and devices | How it's checked |
|---|---|---|
| `//kernel/gui:gui_test` | The host | Seven golden images; strips; dirty areas; clipping; layout; hit-testing; focus; animation; 51 cases |
| `//tests/gui:bochs_*` | `bochs-display` in RGB565 on `qemu_arm64` and `qemu_x86_64` | `screendump` held to the thermostat's references before and after a tablet's touches and a keyboard's keys, all by QMP; drawing in strips through the kernel's 20 KiB |
| `//tests/gui:virtio_gpu_pci_*` | `virtio-gpu-pci` in XRGB8888 on `qemu_arm64` and `qemu_x86_64` | The same |
| `//tests/gui:virtio_gpu_mmio_*` | `virtio-gpu-device` on `qemu_arm64` and `qemu_riscv64` | The same |
| `//samples/thermostat` | `bochs-display` on `qemu_arm64` and `qemu_x86_64`; `virtio-gpu-device` on `qemu_arm64` and `qemu_riscv64` | Its transcript, and the screen held to the same references by the bench, which is its operator |

The sample is an HMI with a bench for its user: under its test it asks the bench, by `hermes::test::bench_within`, to touch + twice,
Cool and Eco, and to press Tab three times and Right, and to check the screen before and after, then warms the room by what the heater
gives it. `bench_within` waits for a bench for at most a time, so run by hand, with no bench, the sample waits five seconds at each check,
does nothing by itself, and warms the room.

**What each thing is.** *Runs*: everything above on the two displays and their input, on `virt`, `q35` and RISC-V's `virt`, on both
virtio transports. *Model*, the host only: the monochrome and ARGB8888 formats, which no display QEMU has here takes; a mouse's relative
moves and Shift-Tab, which no test sends on QEMU; Calibration other than QEMU's 0 to 0x7fff, which a device's `ABS_INFO` would give, and
`Indev` doesn't read. *Absent*: touchscreen controllers, which QEMU doesn't have (virtio's tablet stands in for one); a display on any
other board; LVGL's other widgets (text areas and keyboards, tables, menus, tabs, arcs, spinners, rollers, dropdowns), scrolling,
grid layout, shadows, gradients, transforms, image decoders, bidirectional text and fonts at run time; and `video`.

**Mutations.** `ci/mutation_test.py gui:` has 22, of clipping, dirty areas, hit-testing and focus, five of them run on QEMU's displays,
and one of the bench's comparison. None survives. Two did at first. A widget's old place not redrawn when it changed went unseen, as
every change that moves one is redrawn by layout anyway, except hiding it: a test now hides one and holds what's redrawn to drawing it
all. And the tablet's range taken as twice what it is passed on QEMU, as the test worked out QMP's axis values with the same
`Calibration` it was testing: it now uses QEMU's own 0 to 0x7fff.

**Limits.** A screen holds a fixed number of widgets, `Screen<N>`, at most 255, each about 200 bytes, so the thermostat's 24 take about
5 KiB and its tests give the main thread 32 KiB of stack. Eight dirty rectangles, sixteen events waiting, eight animations. Rows of a
list don't scroll. `Indev` polls, as virtio's input is polled (§7.16). Nothing has been seen on a real panel.

### 7.46 C interoperability: a C toolchain per board, a C library, hermes.h, POSIX and CMSIS-RTOS v2

C, compiled for the board an image is for and linked into it, with a C library of Hermes' own, a C API over the kernel,
and a POSIX subset by Zephyr's option names. What C there is runs on Hermes threads, and third-party C that knows
nothing of Hermes runs unchanged: EEMBC's CoreMark, its own Linux port with pthreads, and 363 of the Open POSIX Test
Suite's conformance tests.

```python
hermes_sample(name = "c_hello", srcs = ["main.c"], boards = C_BOARDS, conf = "prj.conf", transcript = "transcript.txt")
hermes_test(name = "api", srcs = ["api_main.rs", "api.c"], ...)          # Rust and C in one image
hermes_sample(name = "coremark", srcs = [], c = {"deps": ["@coremark"]}, ...)
```

```c
#include <hermes.h>
#include <pthread.h>
hermes_thread_t t;
hermes_thread_create(&t, entry, arg, 2048, 5);          /* the kernel's dynamic threads */
hermes_mutex_lock(&mutex, 20);                          /* -EAGAIN at 20 ms */
const hermes_device_t *bus = hermes_device_get("i2c0");
hermes_i2c_reg_read_byte(bus, 0x48, 0, &value);         /* -ENXIO for nobody there */
pthread_create(&p, NULL, start, NULL);                  /* and the rest of POSIX's */
```

**The toolchain.** `build/toolchains/c` has a `cc_toolchain` for each CPU a board has: the host's clang, `--target=` the Rust
target's LLVM triple, and the flags that make its objects agree with that target's ABI, which were read off each
target's `--print target-spec-json`. RISC-V's `lp64` or `ilp32` or `ilp32e` with `medany` on RV64 and no small data,
which LLVM would otherwise put where the linker script has no `.srodata`; AArch64's `aapcs-soft` and no FP registers for
`aarch64-unknown-none-softfloat`; Armv7-A and Cortex-M4F's hard float where Rust's is; x86_64's kernel code model, no
red zone and LLVM's `soft-float` feature, which clang's driver has no flag for and Rust's target has, and long double as
double; MIPS's soft float, no `abicalls` and no small data. Its headers are Hermes' own, `lib/c/include`, and clang's
freestanding ones from its resource directory (`stddef.h`, `stdint.h`, `stdarg.h`, `float.h`, `limits.h`), with
`-nostdinc`: no host libc, no crt files, no compiler-rt and no linker. The runtime functions clang calls are Rust's
`compiler_builtins`, in every image already, and the image is linked by rust-lld as every image is.

A toolchain is only chosen with `//build/toolchains/c:enabled`, which `build/c.bzl`'s transition sets for the C an image
has and nothing else. rules_rust links a binary with a C toolchain when one resolves for it, which would change how every
image links; gated, an image is in the configuration it always was, and the C reaches it as a `CcInfo` in
`link_deps`, an archive on rust-lld's command line. `hermes_image`, `hermes_test` and `hermes_sample` take `.c` in `srcs`,
and `c = {"copts", "includes", "deps", "args"}` for the rest; an image that's all C gets a crate root that runs C's `main`
on the main thread with `args` as its `argv`, and ends the image with what it returns. An image can be part Rust, as
`tests/c:api` is, and calls `hermes_c::run_main` itself. `//lib/c:autoconf` makes `hermes/autoconf.h` from the image's
Kconfig, as Zephyr's is.

It isn't hermetic, and §11.4 says so: `build/toolchains/c/host_clang.bzl` finds `clang`, `llvm-ar` and `llvm-objcopy` on the
host's `PATH`, refuses a clang older than 18, and takes the resource directory clang reports. Downloading an LLVM release,
over a gigabyte, would make it so. Rust's own LLVM has no clang.

`C_BOARDS` is every board but three, which `C_UNSUPPORTED_BOARDS` names: 40 of 43. Not `native_sim`, whose image is a Linux
process linked with glibc, which has its own `malloc`, `printf` and `pthread_create` under the same names as the C library here.
Not `qemu_leon3`, linked by GNU ld in one pass, so the C archive's calls of the Rust it's linked with would need archives
grouped, which rustc doesn't do. Not `qemu_xtensa`: clang has no Xtensa.

**The ABI.** Every export of `lib/c/src` is `extern "C"`, by the name the header gives it, and not `pub`: C calls it, and Rust
doesn't. A callback C gives, a thread's entry, a timer's or a GPIO pin's, is a plain C function the kernel calls, on a thread
for threads and timers, in the port's interrupt for GPIO. Nothing unwinds: C here is compiled with no exceptions and no unwind
tables, and a Rust panic under a C call ends the image as any panic does, with `panic=abort` on every target. What the C types
are is a contract: a mutex, condition variable or semaphore is a C struct with a state word and room for the kernel's object,
which is used where it is, so there's no limit on how many there are and a zeroed one, as the static initializers make, is set
up at its first use under the kernel lock. `lib/c/src/sync.rs` refuses to compile if a kernel object outgrows its room, and
before `main` runs compares C's `sizeof`s with Rust's. Threads, timers, message queue descriptors and keys are handles: a
thread's is its slot in the kernel's table and how many threads that slot has had, so a handle to one that's been joined isn't
taken for the next in its slot.

Two targets needed more than flags. x86_64 here passes floating point in general registers, and so does clang's code for a
call, but its `va_arg` of a double reads where SSE registers would have been saved by a callee, which nothing saved: printf's
`%f` printed 0. `lib/c/include/stdarg.h`, which comes before clang's on the include path, makes `va_arg` of a double or long
double on x86_64 read the next general register's or stack slot's 64 bits, which is where the caller put them. A struct holding
a double still goes wrong through `...`. RV32E's `core` is built from source without f128, so `long double`, binary128 on
RISC-V, had no `__trunctfdf2` for printf's `%Lf`; `lib/c/libc/softfp.c` has one, for RV32E alone.

**The C library.** Hermes' own, rather than newlib's or picolibc's, because most of what a C library does here is the kernel's:
memory, threads, time, files and sockets are Rust, over the kernel, exported by name, and fetching a libc would mean
replacing its system layer anyway. What's left is C's own business and is in C, `lib/c/libc`: strings, conversions, `strtod`
(exact to 19 significant digits, within an ulp or so past that), heapsort for `qsort`, `sscanf`, the calendar in UTC, `getopt`,
`inet_pton` and `inet_ntop`, and stdio's streams on file descriptors. The printf family is eyalroz/printf 6.2.0 (MIT), fetched
with its sha256, as stable Rust can't define a variadic function or read a `va_list`; `vfprintf` on top of it gathers a call's
output into a buffer and writes it to the descriptor a buffer at a time, so a thread's line isn't split by another's. Its
two departures from glibc are kept and said: `%g` of exactly 1e-4 is `1e-04`, and `%f` of 1e9 or more is printed as `%e`.
`memcpy`, `memmove`, `memset` and `memcmp` are compiler_builtins', and `strlen` is the C library's, as compiler_builtins has it
on some targets and not others.

`malloc` is the kernel's heap, with a header before each block of where the kernel's allocation starts and how big C's was, which
`free` and `realloc` need; blocks are 16-aligned, and `aligned_alloc` and `posix_memalign` take more. `errno` is a word per slot
of the kernel's thread table, found by the calling thread's slot, and a thread C makes starts with it at 0. `exit` runs
`atexit`'s functions, which there are 32 of, and ends the image, success for 0. There's no environment, no locale but "C", no
wide characters, no `math.h` and no `setjmp`. C++ is §7.80's, on this.

**hermes.h.** The kernel's own, for C ported from Zephyr's `k_` and device APIs: dynamic threads with join timeouts and
priorities, the recursive priority-inheriting mutex, semaphores with a limit, condition variables, message queues of any message
size, timers whose expiry runs on a thread, uptime, cycles, sleeping and busy waiting, `printk` and the log, and devices by
devicetree label: GPIO with Zephyr's flags and interrupt callbacks, I2C, and the console's UART polled. Errors are negative
errnos, as Zephyr's are. A timer's expiry can't say which timer it was, as the kernel's take no argument, so every C timer has
the same one, which wakes one thread of the library's, which asks each timer how often it's expired since last asked, and runs
the callbacks. POSIX's `SIGEV_THREAD` timers are the same.

**POSIX.** By Zephyr's names, each compiling only its part, and `POSIX_API` selecting them all:

| Option | What | Semantics kept |
|---|---|---|
| `POSIX_THREADS` | Threads, attributes, mutexes, condition variables, keys, `pthread_once`, barriers, read-write locks, spin locks, priorities | Join and detach rules (ESRCH, EINVAL, EDEADLK), `pthread_exit` from any depth, NORMAL, ERRORCHECK and RECURSIVE mutexes, timed waits on either clock, reads that wait for writers of their priority or more |
| `POSIX_SEMAPHORES` | Unnamed and named semaphores | `sem_timedwait`'s deadline only looked at when it would wait, EOVERFLOW, O_EXCL, unlink with opens left |
| `POSIX_CLOCK` | `clock_gettime`, `settime`, `getres`, `nanosleep`, `clock_nanosleep`, `gettimeofday` | Never sleeping short; CLOCK_REALTIME from `rtc0` where there is one |
| `POSIX_TIMERS` | `timer_create` and the rest, `SIGEV_THREAD` and `SIGEV_NONE` | Overruns, `timer_gettime`'s time left, absolute times |
| `POSIX_MESSAGE_PASSING` | `mq_open` and the rest | Priority order, O_NONBLOCK per descriptor, EMSGSIZE both ways, unlink with opens left |
| `POSIX_FILE_SYSTEM` | `open`, `read`, `write`, `lseek`, `stat`, `mkdir`, `opendir`, `rename` and stdio's `fopen`, on §7.10's FAT | Lowest free descriptor, O_APPEND, O_EXCL, EISDIR, ENOTEMPTY |
| `NET_SOCKETS_POSIX_NAMES` | BSD sockets over §7.27's TCP and UDP, IPv4 and IPv6, on the same descriptors | A blocking call waits in 10 ms slices with the descriptor let go between, so a `recv` doesn't hold up a `send` on the same socket |

Not here, and so not declared, so a program that wants them doesn't compile rather than misbehaving: signals, processes
(`fork`, `wait`), cancellation, `PTHREAD_PRIO_PROTECT` (refused, as setting it), CPU-time clocks, `mq_notify`, `select` and `poll`,
`getaddrinfo`, shared memory and `mmap`. Every mutex inherits priority, as the kernel's does, whatever its protocol says. A
pthread's stack is from the heap, whatever `pthread_attr_setstack` gave. Files are FAT's, 8.3 and open once at a time.

**Third-party C that runs.** The Open POSIX Test Suite, from the Linux Test Project's 20250930 release, fetched with its
sha256. Its conformance directories for the interfaces lib/c has hold 600 programs, and 363 of them compile and pass, on all
five boards of `ALL_QEMU_BOARDS`, in eight images by area, `tests/c:opts_*`. 220 don't compile, for what isn't here, as
`tests/c/opts_cases.bzl` counts them by reason: 64 for signals, 64 for processes, 63 for cancellation, 17 for users and system
headers, 8 for mapped memory, and four others. 16 compile and are left out, each listed with why: two that use `sigaction`;
`PTHREAD_PRIO_PROTECT`, SCHED_SPORADIC, CPU-time clocks and CPU affinity, which aren't here; timers with no sigevent, which is
SIGALRM's; a time of day of 0 taken as not filled in, on boards without an RTC; and three whose own code is wrong for any
implementation that takes the latitude POSIX gives it. One only builds. Each program is compiled on its own with its `main`
renamed, and everything else in it made local by `llvm-objcopy`, so that several can be in one image without their globals
meeting; `tests/c/opts_runner.c` runs them one after another on threads of their own, takes `exit` as the end of that program
alone, waits for its threads, and puts back what a process's end would: its keys, timers and message queue descriptors.

EEMBC's CoreMark 1.01, its own Linux port, unchanged, with two contexts on pthreads, data from `malloc` and time from
`clock_gettime(CLOCK_REALTIME)`. `samples/coremark` is a run by its rules, ten seconds or more, ending "Correct operation
validated", on `ALL_QEMU_BOARDS`; `samples/coremark_crc` is 200 iterations on the 38 boards with a C toolchain and more than 16 KiB of RAM, too few for
CoreMark to call valid, and whose every CRC is still its known one and the final one what the host's own build of the same
CoreMark gives. That's every target's code generation and ABI, the heap, threads and the clock, held to numbers nobody here
chose. eyalroz/printf is third-party C too, and `tests/c:libc` holds it to what glibc prints, on all 40.

**CMSIS-RTOS v2.** `CMSIS_RTOS_V2`, as Zephyr names it: `cmsis_os2.h`, written from Arm's documentation by its names and
values, and `lib/c/libc/cmsis_os2.c`, in C over hermes.h. Threads with names, joinable or detached, priorities from `osPriorityIdle`
to `osPriorityRealtime7` spread over the kernel's, and thread flags; `osDelay` and `osDelayUntil` in ticks; timers, once and
periodic, on the timer thread; event flags; mutexes, recursive or refusing their owner a second time; semaphores; memory pools
of fixed blocks; message queues; and the kernel's state, lock, ticks and counter. Threads made before `osKernelStart` wait for it,
and `osKernelStart` doesn't return, as the API has it. What CMSIS keeps beside the kernel's objects, flags and a mutex's owner,
is under one mutex, with one condition variable every change of flags is broadcast on. Not from interrupt handlers, but
`osSemaphoreRelease`, which is the kernel's give; `osThreadTerminate`, `osThreadSuspend` and `osThreadResume` are `osError`, as
the kernel's dynamic threads can't be ended or stopped from outside; a message's priority isn't ordered by. `tests/c:cmsis` is a
CMSIS application as one is written, main starting the kernel, on `ALL_QEMU_BOARDS`.

**What was found.** clang knows `malloc`: a test that checked a huge allocation failed found it non-null, as an allocation
nothing uses is taken to have succeeded and removed, so the test keeps it in a volatile. Readers of a read-write lock first
waited behind any waiting writer, which the suite's priority tests showed POSIX doesn't allow; they wait now behind writers of
their own priority or more, on one condition variable, so that the most urgent wakes first. `pthread_getschedparam` said
SCHED_RR of every thread, whatever it was created with. The suite's `exit` from a helper thread of one program was taken for
the next program's, until the runner waited for each program's threads. The kernel gained `thread::exit`, for `pthread_exit`.

**What mutations found.** `ci/mutation_test.py` has 42 under `capi:`, one for each protection: join and detach rules,
stale handles, the order a thread and its record start in, POSIX's priorities, errno per thread and its reset, each mutex
type, unlocking another's, destroying a locked one, timed locks and waits, a condition variable's clock, nanosleep, hermes.h's
timeouts, message queues' order and sizes, timer overruns and time left, SIGEV_SIGNAL, keys' destructors, `pthread_once`,
policies, O_EXCL on names and files, readers and waiting writers, O_APPEND, the lowest descriptor, sockets' byte order,
`realloc`, `strtol`'s overflow, x86_64's `va_arg`, the ABI check, GPIO's active low, I2C's NACK, and CMSIS's start gate,
mutexes, flags, semaphores and pools. Each is caught. Five survived the first time, each a test that couldn't see it: the
kernel gives thread slots out in turn, so a stale handle and a slot's last errno were only met by going round all the slots,
which the tests now do; O_APPEND set by `fcntl` after `open`, which the kernel's own append doesn't follow; the first
descriptor's number; and an overflow past 64 bits, where `strtol` had only been given one past the type. One more, readers
let past a waiting writer, was only seen by the suite's priority tests as a pass either way, and `tests/c:posix` now has a
writer of the readers' own priority waiting.

**Limits.**

- The host's clang, and its version, decide what C compiles to: §11.4.
- Not on `native_sim`, `qemu_leon3` or `qemu_xtensa`, as above.
- A struct with a double in it through `...` on x86_64, as above.
- Sockets are only held to the kernel's own stack, over loopback, both ends in the image: *runs*, against itself.
- The suite's programs share one image, so what one leaves running, a thread blocked for good, is still there for the next.
- CMSIS-RTOS v2 is held to the API's documentation by tests of this repository's, not to Arm's validation suite: *runs*,
  against itself.

### 7.47 Renode, and the first real boards

Every board until now has been a QEMU machine, and QEMU models about 22 of Zephyr's boards. Renode, Antmicro's emulator,
models SoCs: an STM32F407's RCC, USARTs and timers at their addresses, an nRF52840's peripherals with their tasks and events,
an FE310's PRCI and UARTs. So an image built for a real board, at its addresses, with its drivers, runs there as built. This adds
Renode beside QEMU, and three real boards on it, each running the tests of what a port is responsible for.

| Board | SoC | Renode's platform | Timer | Console | Ends by | State |
|---|---|---|---|---|---|---|
| `stm32f4_disco` | STM32F407VG, Cortex-M4F, 1 MiB flash, 128 KiB SRAM | `stm32f4_discovery.repl` | SysTick, at the HSI's 16 MHz | USART2 on PA2 and PA3 | semihosting | runs |
| `nrf52840dk` | nRF52840, Cortex-M4F, 1 MiB flash, 256 KiB RAM | `nrf52840dk_nrf52840.repl` | RTC1, at 32768 Hz, as Zephyr's | UARTE0 on P0.06 and P0.08 | semihosting | runs |
| `hifive1_revb` | FE310-G002, E31, in place from 0x20010000, 16 KiB DTIM | `sifive-fe310.repl` | CLINT, mtime at 32768 Hz | UART0 | a finisher of the harness's | runs |

**Fetched, not installed.** Renode 1.17.0's portable package for Linux is an `http_archive` with its sha256 in `MODULE.bazel`, 63 MB,
and `third_party/renode` makes its launcher a target, with the rest of the package, less its tests, as its data. The package has
its own .NET 8 in it, so the host needs nothing: no Mono and no `dotnet`. The runner sets `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT`,
so it doesn't need the host's ICU either, and a `HOME` and `--config` of the run's own, as a test's home may not be writable.
`--disable-gui --plain --port -1` is headless, with no monitor on a port and none on stdin; the log goes to stdout.

**A board's platform.** `boards/<board>/renode.repl` is Renode's own description of the board, by `using`, with what Hermes needs
on top: SysTick at the rate the devicetree says, as Renode's NVIC has a rate of its own; the nRF52840's 3 bits of priority, which
Renode's NVIC would otherwise give all 8 of; mtime at 32768 Hz, where Renode's FE310 counts at 62 MHz; and a
`CPU.SemihostingHandler`. Each also replaces its `sysbus` `init`, which in Renode's tree starts with `ApplySVD @https://...`: it
fetches the chip's SVD from the network every time the machine is made, which a test can't, and it only names registers in
the log. The registry has the board's `emulator` as `renode`, its `renode_platform`, its `renode_console`, and `renode_commands`,
here only `cpu PerformanceInMips` at the clock it really has, 16 MHz and 64 MHz, rather than Renode's 100.

**A run, as QEMU's.** `tools/qemu_runner/renode_run.py` makes Renode look to the runner like QEMU with `-serial stdio`: the console's
bytes on stdout, stdin to it, and an exit status by how the image ended, so `hermes_test`, `hermes_sample` and `hermes_image`'s
`bazel run` work unchanged, and so does all of `qemu_runner`'s judging of a run: the test lines, transcripts, sessions and feeds.

1. It writes a script that makes the machine, loads the ELF, sets `SetGlobalAdvanceImmediately`, so idle time passes at once, as under
   QEMU's `-icount sleep=off`, puts the console UART on a pseudo-terminal by `CreateUartPtyTerminal`, and doesn't start it.
2. It opens the terminal raw. Then it makes a file that the script, in IronPython in Renode's monitor, has been waiting for,
   and the script starts the machine: so nothing the image prints comes before anyone is listening.
3. It reads Renode's log for the end. Renode never exits by itself, as QEMU does with semihosting: its `SemihostingHandler` logs
   `Program exited with reason ADP_Stopped_ApplicationExit(0x20026)`, and the machine stops, and Renode waits. Any other reason is
   failure, status 1. Renode has no semihosting for RISC-V, so the FE310's platform has a Python peripheral at 0x100000, where QEMU's
   `virt` has its finisher and where `arch/riscv` writes without `RISCV_SEMIHOSTING_EXIT`: 0x5555 is 0, and 0x3333 with a code above
   it is that code, as on QEMU. The FE310 has nothing there, so on the board itself that's a store that faults; on the boards with
   semihosting, `bkpt 0xab` with no debugger is a HardFault. Neither is a way to end on hardware, which ends by its test lines alone.
4. Once it's heard, it reads what's left on the terminal until it's been quiet for 200 ms, kills Renode, and exits with that status.
   Renode is started with `PR_SET_PDEATHSIG`, so when the runner kills this at a timeout, Renode goes too.

Renode's log is the test's `renode.log` among its outputs. Two things found on the way: Renode deletes directories named `renode-*`
in the temporary directory that it takes to be stale ones of its own, so a run's own directory there called that was deleted
under it, and its config lock with it; and with its monitor on a pipe rather than a terminal, its shell crashes on the first
control sequence, which is why the monitor's off and the script waits on a file.

**Drivers.** Each is written from the reference manual or product specification, and Zephyr's driver of the same name for its
behaviour.

- `serial/stm32_usart.rs` (`UART_STM32`): the F1, F2 and F4 USART, with one data register for both ways, which the F7 and later
  haven't, so it depends on `SOC_SERIES_STM32F4X`. Its divider comes from the bus's `clock-frequency` and `current-speed`. A byte
  that came with a parity, framing or noise error, or after an overrun, is read, which clears it, and dropped. `drain` waits for TC,
  as TXE only says the data register's free.
- `soc/stm32.rs` (`SOC_FAMILY_STM32`): RCC's clock gates and the GPIO ports' alternate functions, from a node's `clock-gate` and
  `pinmux`, which a driver asks for as it starts. That's Zephyr's `clock_control_on` and `pinctrl` in the least that does.
- `serial/nrf_uarte.rs` (`UART_NRFX_UARTE`): the UARTE by EasyDMA, which only reaches RAM, so each direction has a byte of RAM as
  its buffer. ENDRX says a byte is there, and starting the receiver again is what taking it does: what comes in between waits in its FIFO.
- `timer/nrf_rtc.rs` (`NRF_RTC_TIMER`): RTC1 as the system timer, as Zephyr has it on every nRF52, rather than SysTick, which stops
  in sleep. It's 24 bits at 32768 Hz, so it wraps every 512 seconds, and an alarm is never more than half of that ahead. A compare
  only fires on a match, and the specification says one written as N+1 while the counter's at N may not fire at all. Both rules
  are `kcore::clock`'s `update_narrow` and `compare_will_fire`, with host tests. The tick is 1024 Hz, 32 counts each.
- `soc/nrf.rs` (`SOC_FAMILY_NORDIC_NRF`): the LFCLK, started from its crystal on the DK (`CLOCK_CONTROL_NRF_K32SRC_XTAL`, Zephyr's
  name), and waited for, before the RTC counts.
- The FE310 needs nothing new: QEMU's `sifive_e` is a HiFive1 too, and its UART, CLINT and PLIC drivers are §7.26's.

**Kconfig.** A real board's defconfig sets its `BOARD_` symbol, which selects its SoC, which selects its core and what its
peripherals need: `BOARD_STM32F4_DISCO` selects `SOC_STM32F407XG`, which selects `CPU_CORTEX_M4`, `FPU` and `SOC_SERIES_STM32F4X`,
which selects `SOC_FAMILY_STM32`. `BOARD_NRF52840DK`, `SOC_NRF52840`, `SOC_SERIES_NRF52X` and `SOC_FAMILY_NORDIC_NRF` go the same
way; `BOARD_HIFIVE1_REVB` selects `SOC_SIFIVE_FREEDOM_FE310_G002`, which selects `SMALL_RAM`. All are in `boards/Kconfig`. QEMU's
machines have none: a QEMU machine isn't a SoC anyone makes, and what it is is its devicetree's.

**What runs where.** `RENODE_BOARDS` in the registry, kept out of `EVERY_BOARD` and `PORT_BOARDS`, so nothing builds for them that
doesn't name them. On all three: `smoke`; `arch_conformance`; the eight meta-tests of failure, as how a run ends is now the harness's
own; the kernel's `threads`, `slice`, the five of `sched`, `sync`, `sync_primitives`, `workq`, `irq_shared`, `irq_storm`, `single` and
`sync_single`; `timing`'s `tickless`, `tickful`, `latency`, `latency_realtime`, `micros`, `nesting`, `timer_limit` and `emulator_rate`;
`samples/hello_world`; and `samples/shell`, whose session goes in through Renode's terminal. On the two Cortex-M boards,
`irq_priority`, with 4 bits of priority and 3. That's 112 runs, and they pass. Not on them: the heap's tests, which want 1 MiB of RAM,
and `timing:long`, whose 5,000 seconds asleep take minutes even with idle time skipped, as Renode only advances by its quantum.

**Time against something else.** Every other test measures time with the clock it's testing, so a SysTick whose rate in the
devicetree is wrong, or an RTC's prescaler, passed them all, as mutations showed. `tests/timing:emulator_rate` reads Renode's own
elapsed time from a Python peripheral of the harness's at 0x101000, which the test's overlay names `hermes,emulator-clock` and
no board has, and holds a 2-second sleep by the kernel's clock to it, within 1%. Renode's time is what its peripherals count by,
so this is the board's crystal, as far as Renode goes. They agree to some 20 microseconds.

**What Renode can't show.** Renode's STM32 USART sends whatever its divider and whether or not it's clocked or has its pins, so the
divider, the clock gates and the pin muxing are written as the manual says and nothing here can tell if they're right; on the board
itself, a wrong one is no console at all. The same goes for the UARTE's BAUDRATE and PSEL, which Renode logs it ignores. Nothing
sends a byte with a line error, so their handling is unrun. There's no DWT on Renode's Cortex-M, so `cycles` is SysTick's or the
RTC's. Renode warns that PendSV's priority of 0xFF has bits the NVIC hasn't got, which is so, and harmless: the chip ignores them. Its RTC1 has
3 compares, where the nRF52840's has 4. The clocks are as reset leaves them: no PLL on the STM32F4, so 16 MHz rather than 168, and
the FE310's PRCI and UART divider as its bootloader leaves them. Interrupt and timer latency is in Renode's instructions, as it is in
QEMU's under `-icount`, not a chip's cycles.

**Next: Bluetooth LE and 802.15.4.** Both are done now, Bluetooth LE as §7.49 and 802.15.4 as §7.50, and what follows was their plan.
Renode's `NRF52840_Radio` models the nRF52's RADIO in its BLE 1M and IEEE 802.15.4 modes, and
Renode connects several machines' radios through a wireless medium: `emulation CreateBLEMedium "air"` or
`CreateIEEE802_15_4Medium`, `connector Connect sysbus.radio air`, and the medium's `SetRangeWirelessFunction` and each node's
`SetPosition` for who hears whom.
What wave 5 needs for that:

- A RADIO driver: packet pointers in RAM by EasyDMA, as the UARTE's, its tasks, events and SHORTS, its timing by TIMER0 and PPI, which
  Renode's platform has, and BLE's whitening and CRC set up as the link layer wants, or 802.15.4's CCA, energy detect and ACKs.
- Several machines in one run. The runner's one Renode would make a machine for each node, `mach create` for each with its own image,
  its console on its own terminal, and the run judged on all of them: a registry kind of its own, as `can_peer` and `tap_peer` are.
  Their time is kept in step by Renode's quantum, which then matters, `emulation SetGlobalQuantum`, and the radio's timing with it.
- A peer that isn't Hermes, as §7.42 held protocols to strangers: Zephyr's own BLE controller in another machine, or the frames
  Renode's `LogBLETraffic` and its Wireshark capture give, so that what goes over the air is held to more than a stack agreeing with itself.
- 802.15.4's stack on top, with Thread or Zigbee left for later still.

**What mutations found.** `ci/mutation_test.py renode:` has 18, and each is caught: the USART's receiver and its interrupt, the
UARTE's buffers, its interrupt and its receiver not started again, the RTC's interrupt, its prescaler, the N+2 rule and its 24-bit
wraps, the LFCLK never started, the NVIC's priorities below the nRF52's 3 bits, SysTick's and mtime's rates in the devicetree, and
the runner's hearing of each kind of end. Of the 21 first tried, five survived. Two were the gap `emulator_rate` now fills. Three are
Renode's and aren't kept, as no test on it can catch them: its USART sends with its transmitter off; an RTC compare event left set
raises no second interrupt, where on the chip it's a level and the handler would never stop; and the terminal keeps what the image
writes before anyone opens it, so starting only once the runner listens isn't shown to matter, though it's kept.

### 7.48 Architectures again: Lakemont, a hypervisor on RISC-V's H extension, Cortex-R5, and CPU frequency scaling

Two more boards, a kernel that partitions a hart between guests, a subsystem that can only be a model under QEMU,
and one board looked for again and still not there.

| Board | Machine | Rust target | What's new | State |
|---|---|---|---|---|
| `qemu_x86_lakemont` | `q35 -cpu pentium,+apic` | as `qemu_x86` | A Pentium's instruction set, which is what Lakemont's is | runs |
| `qemu_riscv64_hyp` | `virt -cpu rv64,h=true,sstc=true` | as `qemu_riscv64_sv39` | The kernel in HS-mode, with Sstc's `stimecmp`, and guests in VS-mode | runs |

**Lakemont.** QEMU has no Lakemont, and Zephyr's `qemu_x86_lakemont`, while it had one, ran on `qemu32,+nx,+pae`,
which is what `qemu_x86` runs on: so Zephyr's Lakemont board was its Atom board under another name, a Pentium Pro
with everything i686 added. Quark's Lakemont core is a Pentium's instruction set with a local APIC, and QEMU's
`pentium`, given `+apic`, is that: no CMOV, no FCOMI, no SYSENTER, no SSE. QEMU's decoder refuses an instruction whose
CPUID bit the CPU hasn't got, which `//tests/arch_conformance:i586` holds it to: a CMOV is a #UD, vector 6, on
`qemu_x86_lakemont`, and `i686` shows it running on `qemu_x86`. Without that, this board would show nothing the other
doesn't. It's in `_NEW_ARCH_BOARDS`, with `qemu_x86`'s lists (its UART's interrupt, `serial`, `x87`, core dumps), and
runs all 86 tests and samples `qemu_x86` does. One failed, and found something: crypto's known answers took a #UD
inside ChaCha20-Poly1305's tag check, from RustCrypto's `cmov` crate, whose x86 backend is CMOV by inline assembly,
whatever the target. Rust's `i586` target emits none, so every 32-bit x86 image had them only by that crate, and only
`qemu32`'s generosity let them run. `cmov` has no switch to its portable backend but `miri`, which changes nothing else
in it, so `third_party/rust/generate.py` gives it `--cfg=miri` on `@platforms//cpu:i386`. There's no `CPU_LAKEMONT`
symbol: nothing a Lakemont build would do differently from the Pentium build there already was, and a symbol that
changes nothing isn't added (rule 2 of `docs/ZEPHYR_PORT.md`).

**The hypervisor.** `RISCV_ISA_EXT_H`, set by `qemu_riscv64_hyp`'s defconfig, needs the kernel in supervisor mode (§7.23),
which with H is HS-mode. The shim hands guests' traps to the kernel too (`medeleg` bits 10, 20 to 23: a guest's ecall,
its guest-page faults and virtual instructions); without them, the first guest-page fault reaches the shim, which has
nothing to do with it but end the test as failed. `RISCV_ISA_EXT_SSTC`, which H selects, is because a guest's own
timer, `vstimecmp`, needs `menvcfg.STCE`, and with that set, `mip.STIP` is `stimecmp`'s and no longer the shim's to raise.
So the kernel sets its own `stimecmp` (`drivers/src/timer/clint.rs`), with no ecall, and the shim's timer path isn't used.

`kcore::riscv_gstage` is Sv39x4: 41-bit guest-physical addresses, a root of 2048 entries and 16 KiB, every leaf with
U set, as the G-stage takes every access as a user's, and A and D set, as nothing tracks them. It has the walk the hardware
does as well, which host tests hold the tables to, and which the hypervisor reads a guest's instruction by. `Claims`
is the rule that no two VMs have the same host bytes: `Vm::new` claims a VM's memory, refuses it if another VM has any of
it, and gives it back on drop. `hermes::hyp` is the rest:

```rust
let vm = Vm::new(1, &mut TABLES_A, &[
    Region { gpa: 0x8000_0000, host: code, size: 4096, perm: Perm::RX },
    Region { gpa: 0x8000_1000, host: data, size: 4096, perm: Perm::RW },
])?;
let mut vcpu = Vcpu::new(&vm, &LINES_A, 0x8000_0000, [scenario, arg, 0]);
loop {
    match vcpu.run() {
        Exit::Hypercall { function, args } => vcpu.set_result(answer(function, args)),
        Exit::GuestPageFault { fault, pc } => break, // at fault.gpa, for fault.access
        ...
    }
}
```

A vCPU is run by a thread of the kernel's: `run` turns the thread into the guest until the guest does something only
the caller can answer. `arch/riscv/src/hyp.rs`'s world switch keeps the kernel's callee-saved registers and `stvec`, points
`stvec` at its own way back, loads all 31 of the guest's registers and `sret`s with `hstatus.SPV`. Every trap from VS-mode
comes back there, and so does every interrupt of the host's, which while a guest runs is taken whatever `sstatus.SIE`
says: so the kernel's timer and devices interrupt a guest as they do a thread, `run` turns interrupts back on, the kernel
takes the interrupt, may switch threads, and the guest goes on when its thread does. `sscratch` is the kernel's zero
outside a guest and the guest's registers inside one, as nothing else traps in between. Guests are scheduled as their
threads are, by priority, and that's the partition: what's critical is a more urgent thread.

What's each guest's own is put back on every entry, from the vCPU and not from the hart: every VS CSR, `hvip`,
`vstimecmp` and `htimedelta` (so each guest's clock starts at zero), `hgatp` with its VMID, after which `hfence.gvma`.
`hideleg` gives guests their own three interrupts. Interrupts come by `Lines`: a software interrupt, pending until the
guest clears its `sip.SSIP`, which clears `hvip`'s bit, which is read back at exit; and an external one, level, held
until whatever stands for the guest's interrupt controller lowers it, here the guest's hypercall. `wfi` traps
(`hstatus.VTW`), and the vCPU's thread then waits on a semaphore until one of the guest's enabled interrupts is due: its
timer, by `vstimecmp` against its clock, or a line raised, which rings the semaphore. Without that, a guest waiting
would hold the hart, and nothing below it would ever run.

**What's tested.** `//tests/hyp` runs two guests, each the same 150 or so instructions copied into its own three pages
(code, read-execute; data and stack, read-write; one read-only), at the same guest-physical addresses, so neither runs
code the other or the host can reach. Ten cases: each guest runs and reads and writes its own memory; A's load, store and
jump to B's memory by B's host address each come back as a guest-page fault at that address, with B's word unchanged,
and B reads it; the G-stage holds each page to its permissions, including a page past the last; a VM given another's
memory is refused; a software interrupt sent to A isn't taken by B, run in between with every interrupt enabled; B
leaving with its software interrupt and its timer both pending in the hart's CSRs, as it has them masked, leaves A, run
next, with neither, and B then takes both; an external line raised from the host's timer interrupt reaches the guest no
more often than raised; a guest's timer at 2 ms periods, by its own clock, waiting by `wfi`. And mixed criticality: a
guest keeping a 1 ms period on a thread at priority 10, beside one counting for ever at 20, on one hart. The critical one
keeps all 50 periods, late by 0.8 ms at worst, as a waiting guest is woken by the host's 1 ms tick, and the other
counts some 20 million times in the time between. The test holds the lateness to two ticks and a half period, and
the other guest to having run. `qemu_riscv64_hyp` is in `_RISCV_BOARDS`, so it also runs the 91 tests and samples of
the other RISC-V boards in supervisor mode, on Sstc's timer.

**What isn't.** The guests aren't Hermes images. A Hermes image as a guest needs SBI, as the kernel in supervisor mode
asks its shim for what a guest would ask the hypervisor, and an image built for a guest-physical address of its own;
neither is hard, and neither is here. No VS-stage paging (`vsatp` stays off), so `htval` and `stval` say the same and
nothing tests that the address in a fault came from `htval`. One hart of guests: vCPUs can't be on two harts at once,
and the VMID's translations are fenced on each entry rather than per hart. No virtual PLIC or AIA's IMSIC, no device
pass-through, no IOMMU. A guest's `wfi` is woken at the host's tick, not at `vstimecmp` itself.

**Cortex-R5, again, and still absent.** With QEMU 10.1.5, as `docs/ZEPHYR_PORT.md` lists: zcu102's and Versal's R5Fs
are created with no interrupt line connected, their GICs being the A-profile CPUs' alone (`xlnx-zynqmp.c`,
`xlnx-versal.c`); `-machine none -cpu cortex-r5` is an R5 with nothing, and no GIC, timer or UART can be added there by
`-device`; `virt` and `mps3-an536` refuse an R5; and there's no Cortex-R4 or R7 in QEMU at all. The R52 of `mps3-an536`
runs already (`qemu_cortex_r52`), and it's Armv8-R with PMSAv8: an R5's MPU is PMSAv7's regions and sizes, so passing
there says nothing of an R5. Half an hour, and nothing to run.

**CPU frequency scaling.** Zephyr's `subsys/cpu_freq`: P-states in the devicetree (`hermes,pstate` here, with Zephyr's
`load-threshold` and a frequency), a policy that picks one every `CPU_FREQ_INTERVAL_MS`, and a driver that sets it.
`kcore::cpu_freq` has the policies, Zephyr's two: on demand, by the CPU's load since the last run (`cpu_load`, §7.13),
and pressure, by the share of the threads' weight that's ready, a thread at priority p weighing
`CPU_FREQ_POLICY_PRESSURE_LOWEST_PRIO + 1 - p`. Each takes the first state whose threshold it reaches, or the last,
slowest, one; Zephyr only says in a comment that thresholds must decrease, and here the devicetree's compiler refuses
any other order, and `cpu_freq::init` checks again. `Governor` asks the driver only for a change, as a PLL relocks each
time, and has a cap, where `CPU_FREQ_THERMAL_CAP` would put its limit, with no thermal sensor to drive it. The policy
runs from a kernel timer, so in interrupt context, as its driver's work is a few register writes.

The driver is the honest part. QEMU has no frequency to scale: its CPUs run as fast whatever any register says. The one
machine here with a clock register for the CPUs is `sifive_u`, whose PRCI QEMU keeps: `CPU_FREQ_PSTATE_SET_SOC` moves the
CPUs to the 33.33 MHz reference (`CORECLKSEL`), writes the core PLL's `COREPLLCFG0` with dividers that
`kcore::cpu_freq::fu540_pll` chose within the FU540 manual's limits (VCO 2.4 to 4.8 GHz, 7 to 200 MHz after the
reference divider, the filter range to match), waits for the lock, which QEMU always says it has, and moves them back.
That runs, against QEMU's model of the registers; what it does to the clock and to power is a model, and labelled so.
Elsewhere `CPU_FREQ_PSTATE_SET_STUB` remembers the frequency, as Zephyr's stub does. `//tests/cpu_freq` runs both
policies on five boards: busy goes to the fastest state, asleep to the slowest, half of each to the one between, a cap
holds it down; the pressure policy's measure matches the threads the kernel reports, falls when a more urgent thread
waits, and comes back when it ends. On `sifive_u` it reads the PLL's fields back from the PRCI.

**User mode on 32-bit x86, MIPS, SPARC or Xtensa.** Not cheap on any of them, so not done. The `user` and `memprot`
suites need memory protection per domain with no-execute, system calls, and a kernel stack per thread on the way in.
x86 needs 32-bit paging (and PAE for no-execute), a TSS and a gate; MIPS and Xtensa a TLB refilled by software; SPARC
the SRMMU's own tables. Each is a port's worth of memory protection, larger than everything else here. 32-bit x86 has it since, in §7.52,
and Xtensa in §7.59, whose MMU turned out to refill its TLB from tables by itself.

**Mutations.** 35 in `ci/mutation_test.py`, `archs2:`: G-stage leaves made writable, executable or not a user's, the
root indexed as Sv39's, the walk ignoring U or permissions, a mapping over a mapping, two VMs sharing memory by either
check, `hvip` or `vstimecmp` left as the last guest had them, a line not delegated or not routed, a guest's clock the
host's, `wfi` left to the guest, a waiting guest's timeout or wake condition, guests' traps left to the shim, the
kernel's timer through the shim under Sstc; thresholds reached only above, no state reached being the fastest, P-states
in any order in kcore or the devicetree, the driver asked every time, the cap ignored, the load not reset between runs,
pressure weighing all alike, counting the idle thread or ended threads, the PLL past its VCO or rounded up past its target, the
CPUs left on the reference, a divider field misplaced; and Lakemont's board a Pentium Pro, and `cmov` given CMOV again.
All 35 are caught. Three survived at first, and each was a gap: the devicetree's test had P-states out of order but
none equal, which a check of `>` for `>=` let through; the pressure policy's host test had nothing just past the lowest
priority counted; and the PLL's check of going over its target was dead code, as `divf` is rounded down, so it's gone,
and the mutation rounds `divf` up instead.

### 7.49 Bluetooth LE: a link layer on the nRF52840's radio, a host over HCI, and Zephyr's own on the other end

Zephyr's `subsys/bluetooth` is a host and a controller, with HCI between them. This is the same split: a link layer
on the nRF52840's RADIO, a controller that takes HCI's commands for it, and a host with GAP, L2CAP, ATT, GATT and SMP's
pairing over HCI, all in one image. It runs between nRF52840 DKs on Renode (§7.47), several machines in one run, and
the other end is Zephyr's own `central_hr` and `peripheral_hr`, controller and host, prebuilt for the nRF52840.

| What | Where | Against | State |
|---|---|---|---|
| Advertising, connectable or not, and scan responses | `ll.rs`, `nrf_radio.rs` | Zephyr's `central_hr`, scanning actively | runs |
| Scanning, passive and active, and initiating | the same | Zephyr's `peripheral_hr`, and Hermes's beacon | runs |
| A connection as master or slave | the same | each of Zephyr's | runs |
| Channel selection #1 and #2 | `chsel.rs` | Zephyr, either way, and `ble_air_check.py` | runs |
| SN, NESN, MD, flow control | `ll.rs` | Zephyr, and checked on air | runs; loss and bad CRCs *model* |
| Connection and channel map updates at their instants | `ll.rs` | Zephyr as master and as slave | runs; a map as slave between Hermes's |
| Supervision timeout | `ll.rs` | Hermes's peer's machine stopped | runs; 0x3E *model* |
| HCI, in-process | `hci.rs`, `controller.rs`, `host.rs` | itself | runs |
| L2CAP's fixed channels, LE signalling's parameter update | `l2cap.rs`, `host.rs` | Zephyr's request, and Zephyr's answer to ours | runs |
| ATT and a GATT server | `att.rs`, `gatt.rs` | Zephyr's GATT client | runs |
| A GATT client | `host.rs` | Zephyr's GATT server | runs; indications *model* |
| SMP, LE Secure Connections, Just Works | `smp.rs`, `kernel/crypto` | Zephyr's SMP, either end starting | runs to the LTK; encryption *absent* |

**The link layer** (`hermes_kcore::bluetooth::ll`) has no radio and no clock. A driver tells it what the radio did and
when, `transmitted`, `received`, `timed_out`, or that it's time, `wake`, and it answers with a `Step`: transmit at a time
on a channel and access address, listen from a time until an access address has to have come by a deadline, or nothing,
and when to wake it. Times are microseconds on a 32-bit clock, compared by their difference. So the same code is
driven by the nRF52840's interrupts, and on the host by `air.rs`, a simulated air of several link layers in virtual time,
where a receiver hears a packet that starts while it's ready on that channel, and a test can lose or corrupt any. One
state at a time: standby, advertising, scanning or initiating, or one connection.

- Advertising sends on each enabled channel, 37 first, listens at TIFS for SCAN_REQ or CONNECT_IND unless it's
  ADV_NONCONN_IND, answers a SCAN_REQ for it with SCAN_RSP, and every interval adds advDelay's 0 to 10 ms.
- Scanning listens through each window on the next channel; active scanning sends one SCAN_REQ to each scannable
  advertiser until it's had its SCAN_RSP. Initiating sends CONNECT_IND at TIFS after its peer's ADV_IND, if it fits in
  the window, with a random access address as 2.1.2 allows them, CRC init, hop of 5 to 16, a window of 2.5 ms at offset 0,
  and ChSel set if it has #2; the first packet goes 0.5 ms into the window.
- In a connection, the master sends at each anchor and the slave answers at TIFS, and they go on while either says MD
  and another exchange fits before the next event. The slave's anchor is the first packet it hears, whatever its CRC,
  and it opens its receiver early by both ends' drift since then, 50 ppm here and the master's SCA, plus 16 µs. Two bad
  CRCs in a row end an event. SN and NESN are 4.5.9's, and a PDU that can't be queued for the host isn't acknowledged,
  so it comes again: that's the flow control. A connection is lost after the supervision timeout with nothing heard,
  or after six events with nothing at all, 0x08 and 0x3E.
- Instants: an LL_CONNECTION_UPDATE_IND's new interval starts with a transmit window an old interval after the last old
  anchor, and an LL_CHANNEL_MAP_IND's map is used from its event on. A master sends either six events ahead, one at a
  time, from HCI's LE Connection Update and LE Set Host Channel Classification. An instant gone by drops the connection,
  0x28.
- Control PDUs answered: LL_FEATURE_REQ and LL_PERIPHERAL_FEATURE_REQ, LL_VERSION_IND, LL_PING_REQ, LL_TERMINATE_IND, and
  LL_UNKNOWN_RSP for anything else, LL_LENGTH_REQ, LL_CONNECTION_PARAM_REQ and LL_ENC_REQ among them. The features said
  are #2, if it's built, the peripheral-initiated feature exchange and LE Ping.

**The radio** (`drivers/src/bluetooth/nrf_radio.rs`, `BT_CTLR`) is the nRF52840's RADIO in BLE 1M, with the PDU in RAM
for EasyDMA as S0 of a byte, an 8-bit LENGTH and no S1, a 3-byte base address and its prefix, whitening by channel, and
BLE's CRC over the PDU from CONNECT_IND's CRC init. Its timing is TIMER0's at 1 MHz, through the PPI's fixed channels,
with no software between: CC0 enables the radio by channel 20 or 21, 40 µs early for the fast ramp-up; channel 22
disables a receiver at CC1 if no access address has come; 26 captures the address into CC1, which also stops that;
27 captures a packet's end into CC2, which an answer at TIFS is timed from. READY starts and END disables by SHORTS,
and ADDRESS starts an RSSI sample. All is done in the DISABLED interrupt, at the end of each packet or listen, and in
TIMER1's, which counts beside TIMER0 for the link layer's wake-ups, as TIMER0's four CCs are taken. A start asked for
too soon for its compare, which only fires on being reached, is started by hand and counted as late. The link layer's
seed is the RNG's, and the address is the FICR's DEVICEADDR as a random static one, as Zephyr makes it.

**What Renode's radio does.** Renode's `NRF52840_Radio`, read in its source for 1.17.0 and seen in what it carries:

- It delivers a frame to every radio on the sender's channel at the moment the sender starts, and its END comes
  `(header + payload + 4) × 8` µs later: 32 µs sooner than a real packet's. Ramp-up is instant, so every packet here starts
  40 µs before the time asked for. Zephyr's own answers at TIFS start 126 µs after Renode's END, by its capture; this
  link layer's 110. Receivers on both sides open early enough for either. TIFS is not faithful, and isn't checked.
- It computes no CRC and checks none: CRCSTATUS is always 1, and no CRC goes on the medium. Whitening is ignored too.
  So both are set up as the specification says and nothing here can tell if they're right: *model*. A bad CRC's handling
  is the simulated air's.
- It matches no access address: anything on the channel is received. And a radio that isn't listening keeps what comes
  on its channel and hands it over at its next START. A packet whose address came less than the preamble and access
  address after the receiver started can't have been heard, so the driver drops it and listens on; between packets it
  parks the radio on 2401 MHz, which is no channel, so nothing's queued. Neither matters on the chip.
- RSSI is always −10 dBm. There's no CCM, at 0x4000F000, so no encryption, Zephyr's either. DISABLED_TXEN and
  DISABLED_RXEN, the shorts a radio could turn round with, are unhandled, which is why the turnaround is by the PPI.

**HCI** (`hci.rs`, `controller.rs`) is the controller's side: commands taken apart and done by the link layer, its
reports made into events, and data both ways as ACL packets, in a queue of H4 packets a transport would carry. Here the
transport is a function call, so another controller, or this one on another chip, could stand in. It has Reset, the
event masks, the local version, features and address, LE Read Buffer Size (27 bytes, 4 packets), LE Set Random Address,
advertising's parameters, data, scan response and enable, scanning's, LE Create Connection and its cancel, Disconnect,
LE Connection Update, LE Set Host Channel Classification and LE Read Channel Map; LE Meta's Connection Complete,
Advertising Report, Connection Update Complete and Channel Selection Algorithm; and Number of Completed Packets. A
peripheral's controller refuses LE Connection Update, as that would need the parameters request procedure.

**The host** (`host.rs`) is a state machine with no threads: packets from the controller go in, packets for it come out,
and the application takes `HostEvent`s. It brings the controller up, gives commands one at a time as HCI's credits allow
and ACL packets as Number of Completed Packets does, and puts L2CAP frames back together. On its fixed channels:

- ATT (`att.rs`, `gatt.rs`): a GATT server laid out from a static description, each service's declaration then each
  characteristic's declaration, value and a CCCD if it notifies or indicates, from handle 1. It answers Exchange MTU (65
  here), Find Information, Find By Type Value, Read By Type, Read By Group Type, Read and Read Blob, Write and Write
  Command, and Handle Value Confirmation, with ATT's errors for a range that's backwards or starts at 0, a handle that
  isn't there, what the properties don't allow, a value longer than the characteristic takes, a CCCD bit its
  characteristic hasn't, and a PDU that's malformed; values longer than the MTU are cut to it. The client discovers
  primary services by UUID, characteristics and descriptors, each until Attribute Not Found or the end of the range,
  refusing a server's answer that doesn't move on; reads, writes, and writes CCCDs, and confirms indications.
- LE signalling (`l2cap.rs`): a peripheral asks for other parameters by Connection Parameter Update Request; a central
  takes any that are valid, answers, and has its controller move to them. Anything else is Command Rejected.
- SMP (`smp.rs`), with `BT_SMP`: below.

`hermes::bluetooth` (`kernel/src/bluetooth.rs`) runs the host on a thread of its own, `BT_RX_PRIO`, woken by the radio's
interrupts when the controller has news, so a GATT server answers whatever the application does. Calls hand the
controller their commands, which it answers at once, and a client's call waits for the server.

**SMP**: LE Secure Connections by Just Works, Vol 3 Part H, from either end: a central sends Pairing Request, a
peripheral Security Request, and a Security Request that crosses a Pairing Request is left be. Public keys are P-256,
from the RNG; the responder commits to its nonce by f4, both check each other's DHKey by f6 with f5's MacKey, and f5's
LTK is kept. f4, f5 and f6 are on `kernel/crypto`'s AES-CMAC, new here, on RustCrypto's AES, and its ECDH, new too, on
p256, which refuses a point not on the curve; a peer's key that's this end's own reflected is refused as well. Against
Zephyr's SMP it runs from either end: Zephyr checks this one's commitment and DHKey check, and this checks its. What
comes next, encryption by that LTK, isn't there: the link layer has no LL_ENC_REQ, Renode has no CCM for Zephyr's
controller either, and Zephyr's central's LL_ENC_REQ gets LL_UNKNOWN_RSP. No legacy pairing, passkey, numeric
comparison, OOB, bonding or key distribution. (§7.67 has encryption, a CCM for Renode, key distribution, bonding and
several connections now.)

**Several machines in one Renode** (`tools/qemu_runner/renode_air.py`, `build/air.bzl`). `hermes_air_test` takes a node
for each image, a `hermes_image` for the board or another ELF for it, and makes a machine for each in one Renode, its
radio on one `CreateBLEMedium`, its console on a terminal of its own, with time in step by `SetGlobalQuantum` at 10 µs, as
Renode's BLE medium wants, and idle time passing at once. Each node's judged: a test by its test lines and how it ended,
a sample by its transcript and how it ended, a stranger, an image that isn't Hermes's, by its transcript alone, as it
never ends. The run passes only if all do. A node's address is its FICR's, set by `ficr_address`'s monitor commands. When
one machine's image ends, by semihosting, only that machine stops: which is how a peer goes silent for the supervision
timeout's test. What the medium carries is captured, every frame as the sender handed it over, from a hook on the
medium's `FrameProcessed` in Renode's IronPython, and `ble_air_check.py` holds it to the Core Specification by its own
reading, nothing of Hermes's or Zephyr's: each connection's CONNECT_IND, that each event is on the channel #1 or #2 gives
it, through each update and channel map at its instant, which it reads off the air too, and both ends' SN and NESN. Every
`hermes_air_test` runs it. On Zephyr talking to Zephyr it finds nothing wrong, which is the check of the checker.

**The stranger.** Zephyr's `samples/bluetooth/central_hr` and `peripheral_hr`, v2.6.0, built for the nRF52840 by
Antmicro for Renode's own tests, are on dl.antmicro.com; `MODULE.bazel` fetches each as an `http_file` with its sha256.
`central_hr` scans actively for the Heart Rate service, connects, discovers the measurement and its CCCD, subscribes and
prints each notification; `peripheral_hr` advertises, is subscribed to, and notifies once a second. Each is Zephyr's
host and its controller, a link layer of Nordic's design that this one has never seen.

| Test | Nodes | What it shows |
|---|---|---|
| `samples/bluetooth/peripheral_hr:peripheral_hr_test` | Hermes's sensor, Zephyr's `central_hr` | Found by its advertising and SCAN_RSP, connected, discovered, subscribed, eight notifications; its L2CAP request taken by Zephyr's host, whose controller's update it follows at the instant; disconnected |
| `samples/bluetooth/central_hr:central_hr_test` | Hermes's central, Zephyr's `peripheral_hr` | MTU, discovery, a read, a refused write, a subscription, notifications; a channel map, Zephyr's L2CAP request taken, an update of its own; disconnected |
| `samples/bluetooth/central_hr:central_hr_hermes_test` | both Hermes's | The same of each, held to each transcript |
| `tests/bluetooth:csa1_test` | the sensor without #2, Zephyr's `central_hr` | Algorithm #1, all 185 events by `ble_air_check` |
| `tests/bluetooth:broadcast_test` | a beacon, a passive observer, Zephyr's `central_hr` | ADV_NONCONN_IND heard by both and asked nothing; connectable advertising not built |
| `tests/bluetooth:supervision_test` | two of Hermes's | The central's machine stops half a second in; the peripheral's 0x08 comes 1 s after the last packet |
| `tests/bluetooth:pairing_central_test`, `pairing_peripheral_test`, `pairing_test` | Hermes's against each of Zephyr's, and each other | LE Secure Connections from either end, to an LTK both checked |

Each runs in 5 to 13 seconds. On the host, `kernel/kcore:kcore_bluetooth_test` has 62 cases, the link layer's among them
against a simulated air that loses a third of what's sent and corrupts some, two whole stacks through the heart-rate
service's discovery and subscription there, and SMP against Appendix D's sample data; and
`tools/qemu_runner:ble_air_check_test` and `renode_air_test`.

**Kconfig**, Zephyr's names: `BT`; `BT_CTLR`, the link layer on the radio, which needs `nordic,nrf-radio` in the
devicetree; `BT_CTLR_CHAN_SEL_2`; `BT_BROADCASTER` for `advertise`, `BT_OBSERVER` for `scan`; `BT_PERIPHERAL`, which selects
the first, for connectable advertising and a peripheral's request for parameters; `BT_CENTRAL`, which selects the second,
for `connect`, a central's updates and channel map; `BT_GATT_CLIENT` for `hermes::bluetooth::client`; `BT_SMP` for `pair`;
and `BT_RX_STACK_SIZE`, `BT_RX_PRIO`. The nRF52840 DK's devicetree has the RADIO, with TIMER0, TIMER1, the PPI, the RNG,
the CLOCK and the FICR by phandle, those `reserved` as Zephyr has a peripheral another's driver owns.

**What mutations found.** `ci/mutation_test.py bluetooth:` has 33, each a protection broken: the CRC check, duplicates,
acknowledgements, flow control, the supervision timeout and its length, the six events to establish, CSA #1's hop and
remapping, CSA #2's last step and its negotiation, both instants, an instant gone by, the master's transmit window, the
receiver's rule against what came before it listened, in the link layer and in the driver, the END capture and the
receiver's deadline in the driver, a late answer at TIFS, ATT's range, value length, MTU and CCCD, L2CAP's frame length,
HCI's credits both ways, LE signalling's validation, SMP's commitment, DHKey check, reflected key, f5's key ID and f4's
order, and the air check's own CSA #2. Those both ends of Hermes's would get wrong alike, CSA #2, the instants, the
transmit window, f5 and f4, are tried against Zephyr, which is what catches them. All 33 are caught. Of
34 first tried, three survived. Two were tests' gaps, now filled: a channel map taken an event early went unseen whenever
that event's channel was in both maps, and Zephyr's slave missing one event doesn't drop it, so a test of the host's holds
every event's channel to the map changing at the instant exactly; and a CCCD's notification bit was only ever tried on a
characteristic that notifies. The third was the driver's own use of the rule against what came before the receiver
listened, which nothing on Renode can show, as the radio's parked between packets and nothing stale reaches it, which
each run's count of zero says; it isn't kept, and the link layer's rule is, caught on the host.

**Next: 802.15.4, Thread, and a USB device.** 802.15.4 and Thread are §7.50's now, which found the model as this says, and what follows was the plan. Renode's `NRF52840_Radio` is 802.15.4's radio as well, on
`CreateIEEE802_15_4Medium`, and the driver's shape would carry it, with the PPI's timing as here. But its model has less of
802.15.4 than of BLE: no CCASTART task, and the CCA shorts, `RXREADY_CCASTART` and `CCAIDLE_TXEN`, kept but never acted
on; no energy detection; and no FCS computed or checked, as it has no CRC for BLE. The same queue of what came while it
wasn't listening would want the same rule. Renode's own tests have OpenThread on Silicon Labs' SLTB004A and Contiki's RPL
on the CC2538, and nothing of 802.15.4 on the nRF52840, so its stranger would be one of those boards, as Zephyr's are for
BLE here, which `renode_air` could run beside an nRF52840 on one medium, once a node can have a platform of its own. The
nRF52840's USBD isn't in Renode 1.17.0's platform at all: a USB device on Renode would need another SoC's controller, or
this one written as a Python peripheral.

### 7.50 IEEE 802.15.4, 6LoWPAN and a native subset of Thread, between nRF52840s on Renode

§7.47 left 802.15.4 between nRF52 nodes for later. Here it is: the nRF52840's RADIO in its 802.15.4 mode, the MAC's
CSMA-CA, acknowledgements and retransmission, 6LoWPAN under the IPv6 stack, and enough of Thread for a child to attach to
a leader, all between two nRF52840 DKs that are machines of one Renode on its 802.15.4 medium. What goes over the air is
captured and held to decoders that aren't Hermes': scapy's, and pyca's AES-CCM.

| Layer | Where | Against | State |
|---|---|---|---|
| 802.15.4-2006 frames, FCS, addressing, PAN ID compression | `kcore::ieee802154::frame` | scapy 2.8.0's `Dot15d4FCS`, on the host and on every frame on the air | runs |
| Unslotted CSMA-CA, acknowledgements, retransmission, duplicates, frame filtering | `kcore::ieee802154::mac`, `hermes::net::ieee802154` | a scripted channel on the host; on Renode, the other node and a node that isn't there | runs, CCA *model* |
| The RADIO in IEEE 802.15.4 mode (`IEEE802154_NRF5`) | `drivers/src/ieee802154/nrf5.rs` | Renode 1.17.0's `NRF52840_Radio` | runs, with what Renode lacks below |
| RFC 6282's IPHC and NHC for UDP, with contexts | `kcore::net::sixlowpan::iphc` | scapy's IPHC both ways, on the host and on the air; frames scapy made, put on the air | runs |
| RFC 4944's fragments and reassembly | `kcore::net::sixlowpan::frag` | the air check's own reassembly, then scapy's IPHC | runs |
| UDP and CoAP between two nodes | `samples/lowpan` | the other node, and the air check | runs |
| Thread's keys, MLE's security, a child attaching to a leader | `kcore::net::thread`, `hermes::net::thread_native` | Python's `hmac` and pyca's AES-CCM, from Thread's description, on the host and on the air | runs, between two Hermes nodes |
| OpenThread | | | absent |
| USB's device side, `usb/device_next`, `udc` | | | absent: Renode 1.17.0's USBD has no OUT path, below |

**The radio.** `nordic,nrf-ieee802154` is a child of the RADIO's node, `nordic,nrf-radio`, as Zephyr's `nrf52840.dtsi` has
it, and disabled until an image's overlay enables it, so that Bluetooth LE's driver can have the RADIO otherwise; the
driver takes its registers and interrupt from the parent. MODE is `Ieee802154_250Kbit`; PCNF0 an 8-bit length, a 32-bit
zero preamble and the CRC counted in the length; CRCCNF two bytes from after the PHR, ITU-T's polynomial and nothing to
start with. EasyDMA reads and writes a buffer of the PHR and the PSDU, and SHORTS run RXREADY to START and END to DISABLE,
so DISABLED is the one interrupt that moves the driver on: a frame received is checked, queued, and acknowledged at once
from the interrupt if it asked to be and was for this device alone, as Nordic's driver does with TIFS; a frame sent that
wants an acknowledgement goes back to listening for it. The extended address is Nordic's OUI and the FICR's DEVICEID, as
Zephyr's driver makes it.

**What Renode's RADIO does and doesn't.** Read from renode-infrastructure at 066a7f1, the commit Renode 1.17.0 has, and
seen on it:

- It's BLE's model: MODE is only stored. A frame on the medium is the address BLE's mode would have, one byte with BALEN 0,
  then the PHR and MAXLEN bytes of PSDU, at 8 µs a byte rather than 802.15.4's 32. Two nodes agree, and the sniffer takes
  the first two bytes off.
- CRCSTATUS is always 1 and no CRC is worked out or checked. So the FCS is the driver's own, in software, on the way out
  and in: on the chip the RADIO's would be checked too. A frame with a bad FCS never happens between two Hermes nodes, so
  `samples/lowpan` has one injected (below).
- There's no CCA and no energy detection: TASKS_CCASTART and EDSTART aren't there, and CCAIDLE never comes. CCA here is
  carrier sense from the receiver, a frame's start (ADDRESS or FRAMESTART) to its END being a busy channel, which is CCA mode
  2's sense; CSMA-CA's backoffs and giving up are host-tested against a channel that's busy, as Renode's medium has no
  collisions to make one so. *model*.
- A frame arriving while the radio's receiving another is written over the first in RAM, as nothing moves the model out of
  RxIdle; frames coming at once from the sniffer are spaced for that. Acknowledgements are sent as soon as the interrupt
  runs, not aTurnaroundTime after: Renode has no RADIO timing to hold that to.
- The medium matches radios by `Channel`, which for this model is the BLE channel of FREQUENCY. Channel 26, 2480 MHz, is
  BLE's 39; the odd 802.15.4 channels aren't on BLE's grid and are all -1, so they'd hear each other.

**The MAC** is `kcore::ieee802154::mac::transmit` on a `Phy`: unslotted CSMA-CA with macMinBE 3, macMaxBE 5 and
macMaxCSMABackoffs 4, and up to macMaxFrameRetries, 3, more transmissions while no acknowledgement comes within
macAckWaitDuration, 864 µs, and a tick, as waits are in ticks. The receiving side is the third level of filtering, a frame
for another PAN or device dropped, broadcast never acknowledged, and a frame whose sequence number is the last from its
source acknowledged but not taken again. The kernel's `Phy` is the radio, the clock and `random`, seeded from the extended
address so that two nodes back off differently. Backoffs are in ticks, too, 1/1024 s, not unit backoff periods.

**6LoWPAN as an interface.** The stack has a third kind of interface now, `add_ip_interface`: its device sends and receives
bare IPv6, as PPP's does IPv4, but it has a link-local address and others beside it, every one usable at once, as there's no
neighbour discovery and so no duplicate address detection. `hermes::net::ieee802154` is that device: two queues of
datagrams and a thread that compresses, fragments and sends them by the MAC, and takes frames in, reassembles and
decompresses them. Where a datagram goes on the link is its destination's interface identifier read back into a
link-layer address, short for 0000:00ff:fe00:XXXX and extended otherwise, or broadcast for multicast, unless a datagram
from that address has come from somewhere else, which is remembered: RFC 6775 has no address resolution for hosts like
these. IPHC is all of RFC 6282's forms but the multicast ones by context, with any of 16 contexts; UDP's NHC with every
port form, and a checksum left out worked out again. A context an address names that isn't configured drops the packet.
Reassembly is bounded by its slots, each of the stack's MTU, 1500 bytes: a size bigger is never started, a fragment past
its datagram's size, not in eighths, or over another ends the datagram, as RFC 4944 §5.3 says, another size under the
same tag starts it again, and five seconds, Zephyr's default, is all a datagram has.

**Thread, natively.** Zephyr's Thread is OpenThread, which is C++. Hermes has a C toolchain on `agent/capi` (§7.46) from
the host's clang, with its own C library and no C++ library, and none of it is on this branch: OpenThread would need clang++
freestanding, mbedTLS, and OpenThread's platform layer of radio, alarms, entropy and settings over this radio. That's a
port of its own, so this is a native subset instead, in kcore, and labelled so: `NET_L2_THREAD`, not `NET_L2_OPENTHREAD`.

- Keys: Thread's KeyGen, HMAC-SHA256 under the network key of the key sequence and "Thread", the first half the MLE key and
  the second the MAC key, as OpenThread's `KeyManager::ComputeKeys`. Held to Python's `hmac` and to the keys Wireshark's
  Thread documentation gives for the example network key.
- MLE's security: security suite 0, an auxiliary header of level 5 with key ID mode 2, the key sequence as the key source,
  AES-CCM with a 4-byte MIC, the nonce the sender's extended address from its link-local address, the frame counter and the
  level, and the additional data both addresses and the auxiliary header, OpenThread's `AesCcmAuthData`. A message with a
  frame counter no higher than the last from its sender is a replay. AES-CCM is `hermes_crypto::ccm`, held to OpenSSL's
  through pyca and to 802.15.4-2006's Annex C vectors.
- Attach: the child sends Parent Request to ff02::2 with its challenge; the leader answers with Parent Response, its own
  challenge and the child's back; the child, if that's its own, sends Child ID Request answering the leader's; and the leader,
  if that's its, gives the child an RLOC16 of its own with a child ID, in Child ID Response. Both are given the same dataset,
  network key, PAN ID and mesh-local prefix, as OpenThread's `dataset` commands give it; the mesh-local prefix is context 0.
  Then the child's MAC short address is its RLOC16, and its routing locator an address of the interface.
- MLE runs in the link's own thread, on UDP port 19788 taken off before the stack sees it, as Zephyr's L2 for OpenThread runs
  OpenThread below the stack.
- Not here: routers other than the leader, and so the mesh, routing, REEDs, Link Request and Advertisement; MAC frame
  security, which Thread has on every data frame and this sends without; key rotation; child supervision, Child Update and
  timeouts; sleepy children; network data beyond context 0; commissioning, MeshCoP and DTLS; and everything above.

**Two machines in one Renode.** `tools/qemu_runner/renode_radio.py` is the least that runs two nodes, as §7.47 sketched:
`CreateIEEE802_15_4Medium`, a global quantum of 100 µs, which keeps a frame and its acknowledgement well inside
macAckWaitDuration, a machine per node from the same platform with its own image, and for each its FICR's DEVICEID set to
its number, so that each has an extended address of its own, f4ce36000000000N. Node 0's console is the run's; the others'
lines come between as `nodeN: ...`. A run ends when node 0 does. `hermes_test` and `hermes_sample` take `renode_peers`, other
images of the board, and `air_check`.

**The peer: what's on the air, decoded by strangers.** Of the two kinds of peer there could be:

1. Renode's own capture. Renode's `LogIEEE802_15_4Traffic` writes pcap only to a Wireshark it starts, and its frames from this
   RADIO would have BLE's address byte and the PHR in front. So the runner puts a SLIP radio of Renode's own,
   `CreateSlipRadio`, on the medium as a sniffer on the same channel, and writes what it hears as pcap, link type 195. Every
   frame of every run is then held to `tools/lowpan_peer/air_check.py`: scapy 2.8.0's `Dot15d4FCS` for the frame and the FCS,
   which scapy works out, every frame asking for an acknowledgement followed by it, RFC 4944's fragments put back together,
   scapy's `LoWPAN_IPHC` and `LoWPAN_NHC_UDP` for the headers, every UDP checksum, CoAP's GET and 2.05, four transmissions of
   the frame to a node that isn't there and no acknowledgement, and for Thread, each MLE message decrypted by pyca's AES-CCM
   under the key the check works out from the network key itself, in the attach's order. There's no `tshark` here, so scapy,
   pinned in `third_party/python` by its hash, is the stranger. Two things it doesn't do, which the check does from RFC 6282:
   it takes dispatch 0x7f for RFC 4944's ESC, though RFC 6282 made all of 011xxxxx IPHC and every MLE message is 0x7f; and
   it reads what's inline of an address compressed by a context but not the context, whose prefix the check puts on.
   `air_check_test` holds the check to captures scapy makes, good and bad.
2. A prebuilt Zephyr or OpenThread nRF52840 ELF from Renode's test assets as the other node. Renode's tests have none for
   802.15.4 on the nRF52840 (`tests/platforms/NRF52840.robot` runs Bluetooth samples on the same medium type), and a Zephyr
   one would need its RADIO's CCA, energy detection and TIMER-timed acknowledgements, which Renode's model hasn't got. Its
   CC2538 Contiki node is another SoC whose radio's `Channel` is an 802.15.4 number, never equal to this one's BLE number,
   so the medium would never connect the two. Not used.

And scapy as a sender: the sniffer also puts frames on the air that scapy made, when node 0 asks with a line on its
console. `samples/lowpan`'s client takes a UDP datagram compressed by scapy's IPHC from a node of scapy's, and drops the
same frame with its FCS changed, which nothing between two Hermes nodes on Renode would ever send. Renode's SLIP radio
passes on what's written to it with its END byte and without undoing SLIP's escapes, so such a frame can't have 0xC0 in it,
and its own CRC on what it sends out isn't zlib's CRC-32, so it isn't checked.

**Samples.** `samples/lowpan`, on two `nrf52840dk`s: the client sends the server 19 bytes of UDP, one frame each way,
then 300, four fragments each way, each echoed; makes a CoAP GET of `/lowpan`, which the server answers; takes scapy's
frames; and sends to a node that isn't there, whose frame goes out four times and is given up on. `samples/thread`: the
child attaches to the leader and echoes 37 bytes of UDP off its routing locator, compressed by context 0 to two bytes of
IPHC. Both pass, each in about 4 seconds, as Renode passes idle time at once.

**Kconfig**, in `kernel/Kconfig.lowpan`: `IEEE802154` (the class), `IEEE802154_NRF5`, `NET_L2_IEEE802154`, `NET_6LO`
(without it, RFC 4944's uncompressed IPv6 dispatch), `NET_L2_IEEE802154_FRAGMENT` (without it, no reassembly buffers and a
datagram bigger than a frame dropped), `NET_L2_IEEE802154_REASSEMBLY_SLOTS`, `NET_L2_IEEE802154_STACK_SIZE`,
`NET_CONFIG_IEEE802154_PAN_ID` and `_CHANNEL`, Zephyr's names; and `NET_L2_THREAD`, which isn't Zephyr's, as Zephyr's is
OpenThread's. No USB device symbol: there's nothing behind one.

**USB's device side, and why it's absent.** Renode 1.17.0 has a USB/IP server, `emulation CreateUSBIPServer`, which would
let a host enumerate an emulated device, and an nRF52840 USBD model, `NRF_USBD`. Read at 066a7f1:

- `NRF_USBD` isn't in Renode's `nrf52840.repl`, though a board's platform could add it at 0x40027000.
- It does EP0's SETUP stage by EP0SETUP and the IN data stage from EPIN0's EasyDMA, so a device descriptor could come from
  firmware. But SET_ADDRESS and SET_CONFIGURATION are answered by the model, and the configuration the host sees is one the
  model makes up, an interface of 8 IN and 8 OUT bulk endpoints, whatever the firmware's descriptors say. Every EPINn's
  data goes to the one bulk IN endpoint of that configuration.
- There's no OUT path at all: `EPOUT0` to `EPOUT8` are tagged flags, there's no TASKS_STARTEPOUT and no EPOUT[n].PTR or
  MAXCNT, and the data stage of a control OUT is the setup handler's argument, which it ignores. So nothing the host sends
  reaches the firmware: not CDC-ACM's bulk OUT, and not SET_LINE_CODING.
- The STM32F4's OTG_FS isn't in Renode's `stm32f4.repl` (only `Tag <0x50000010, 0x5000003f> "USB:RESET"`), and the 1.17.0
  package has no DesignWare OTG model to add: its `Infrastructure.dll` names `NRF_USBD` and no `DesignWare_USB_OTG` or
  `STM32_USB`.
- On the host, `vhci-hcd` is a module here but not loaded, and loading it and attaching through its sysfs take root.

A UDC driver could enumerate on that model, but a CDC-ACM device that can't be written to, under a configuration that isn't
its own, would be a test of Renode's shortcuts. So `usb/device_next`, `udc` and `UDC_NRF` stay *absent*.

**Overlap with Bluetooth LE.** The RADIO is one peripheral for both: this driver is only for the `nordic,nrf-ieee802154` node
and its own module, `drivers/src/ieee802154/`; the RADIO's node and its `nordic,nrf-radio` compatible are in the board's
devicetree for BLE's driver to bind. Nothing arbitrates the RADIO between them, as Zephyr's MPSL does, so `IEEE802154_NRF5` depends on `!BT_CTLR`. `renode_radio.py` is a runner of 802.15.4's own
beside `renode_run.py`, and §7.49's `renode_air.py` is BLE's: the two came at once, and folding them into one is left for later.

**Mutations.** `ci/mutation_test.py lowpan: thread:`, and `renode: radio` and `renode: sniffer`: 39 of them, for the FCS
(not checked, the wrong polynomial, an acknowledgement's taken with a bad one, the RADIO's software check gone, its length a
byte short), acknowledgements and retries (broadcast acknowledged, duplicates taken, no retransmission and one too few,
CSMA-CA never giving up, another PAN's frames taken, the RADIO never acknowledging or deaf to acknowledgements, on another
channel), IPHC's contexts (an unknown one read as zeros, any compressed against, no CID byte, Thread without context 0),
reassembly's bounds (past the end, not in eighths, a first fragment past the end, overlaps, too big, no timeout, another
size under a tag), MLE's security (the MIC, replays, the nonce's sender, the key sequence, the MAC key for the MLE key,
either side's challenge, the child's short address), AES-CCM's tag, the interface waiting on DAD, the sniffer's channel,
and the air check taking any FCS, no acknowledgement or any UDP checksum. All 39 are caught. Two survived at first, and
each was a gap: the reassembly test's fragment past the end wasn't in eighths either, so the other check caught it, and
a middle fragment moved past the end now is; and with no context for the mesh-local prefix the child's datagram went with
both prefixes inline and still arrived, so the air check now needs a datagram compressed by context 0 when it's given one.
The radio's own FCS check is only caught because of the frame scapy made with a bad one: between two nodes on Renode,
nothing else could have shown it.
### 7.51 Functional-safety evidence: requirements traced to tests, coverage, an unsafe budget, and a safety profile

What an assessor for IEC 61508, ISO 26262 or IEC 62304 asks of an RTOS is evidence: requirements, tests traced to them,
coverage, a coding standard with its deviations recorded, a safety manual, and a configuration the evidence is for. This is
that evidence for the kernel core, generated from the repository and checked by CI, so none of it can go stale without a test
failing. It is not a certification, and `docs/safety/SAFETY_MANUAL.md` says so first.

```
docs/safety/requirements/*.toml ──┐
// verifies: HRM-…  in tests ─────┼─ tools/safety/traceability.py ── docs/safety/TRACE_MATRIX.md
BUILD files, build/registry.bzl ──┤                                 (requirement → tests → targets → boards)
docs/safety/fmea.toml ────────────┤
ci/mutation_test.py ──────────────┘
kernel/kcore under bazel coverage ── tools/safety/coverage_gate.py ── docs/safety/coverage.toml thresholds
every crate's `unsafe` ───────────── tools/safety/unsafe_audit.py ─── docs/safety/unsafe_budget.toml
tests/safety/safety.conf ─────────── tests/safety: suites on it, and its images' symbols against a control
```

**Requirements.** Ten areas of the kernel core, from the scheduler to the watchdog, each a TOML file of requirements with
an ID (`HRM-SCHED-001`), a statement, a rationale and how it's verified (`test`, `mutation`, `analysis`, `inspection`). The
statements describe what the tests show, not what one would like to be true: a requirement no test verifies fails the check,
so writing one is a commitment to a test.

**Tags, not attributes.** A test says what it verifies with `// verifies: HRM-…` before its `fn`, inside `ktest!` or on a
kcore `#[test]`, or `//! verifies:` for an image that is one test as a whole, such as `tests/meta`'s. That ties a requirement
to a test case rather than to a target, which `hermes_test(requirements = …)` would; and a target's boards are worked out
from its BUILD file, so the matrix goes requirement → case → target → boards. `tools/safety/starlark.py` gets those by
running BUILD files as Python with every rule replaced by a recorder, after rewriting `d.keys()` and friends into lists as
Starlark has them; `build/registry.bzl` runs for real. It reads every package in the tree without failing, or the check
fails.

**What fails the trace.** A requirement with no test; a tag naming an unknown ID; a tagged file that no test target builds;
a requirement naming a target (`tests = […]`) no BUILD file makes; a requirement claiming `mutation` with no failure mode's
mutation caught by its tests; and the checked-in matrix differing from what the tool writes. The matrix is checked in, and
held to the tree by `//tools/safety:repo_test`, rather than built into `bazel-bin`, because what it's built from (every test
source and BUILD file) can't be declared as one target's inputs without an `exports_files` in every test package. The test
instead finds the workspace through its data's link back to `docs/safety`, and is tagged `external` so it runs every time
rather than pass from a cache keyed on inputs it doesn't declare. A matrix in review shows the change in coverage of the
requirements, too.

**Failure modes are the mutation suite as evidence.** `ci/mutation_test.py`, 1,749 entries before this, is the strongest
evidence here that the tests detect what they claim to: each entry is a failure put into the code, and the test that must
then fail. `docs/safety/fmea.toml` gives the kernel core's failure modes, each with its effect, severity, the requirements it
violates and the entries that inject it. The check holds each entry to exist by name and its test to be one that verifies a
requirement of the row, so a failure mode can't be shown detected by a test of something else. Writing it found gaps: no
entry broke the scheduler's choice of thread, the stack sentinel, a semaphore's limit, a mutex's owner check, the timeout
queue's order of equal deadlines, or the runner's checks for a case count and an end line. Seven `safety:` entries add them,
and each fails its test.

**Coverage.** rules_rust instruments with LLVM's `-C instrument-coverage` under `bazel coverage` as it is, for host tests:
`ci/coverage.sh` runs `//kernel/kcore:kcore_test` so and hands the LCOV report to `tools/safety/coverage_gate.py`, which
leaves out lines in `#[cfg(test)]` modules and test-only files (`sched/conformance.rs`), counts a generic's instantiations
once, and holds each safety-relevant module to `docs/safety/coverage.toml`. At this commit those modules have 91.1% of
their 1,102 lines run; the thresholds are 85% per module for lines, 75% for functions and 90% together, a little under what's
measured, to catch regressions. The table the gate prints lists the lines not run, and they are what only the kernel shell
calls: slice accessors, handle conversions for loaded code, `Default`s. Branch coverage and MC/DC are *absent*: stable
rustc emits regions and lines, and branches and MC/DC only under nightly's `-Z coverage-options`. Coverage of the kernel
shell and the ports is *absent* too: their images are built through the board transition by rules that give `bazel coverage`
nothing to instrument (built with `--collect_code_coverage`, a simulator image has no counters), the bare-metal targets have
no profiler runtime, and the simulator leaves by `_exit`, which writes no profile. `minicov` and a semihosting dump of the
counters would be the way, as an image of its own.

**Unsafe, as a deviation record.** `tools/safety/unsafe_audit.py` counts in each crate linked into an image, from its BUILD
file's sources with comments and literals taken out, `unsafe` blocks, `unsafe fn`, `impl`, `trait`, `extern` blocks and
`#[unsafe(…)]` attributes, and reports `asm!` beside them, as cargo-geiger would with no network. The budget in
`docs/safety/unsafe_budget.toml` is exact: over it fails, and so does under it, so the file always says what's there and a
new site is a visible change beside its `// SAFETY:` comment. 1,554 sites in 22 crates once every branch was merged, 306
of them in the kernel and 498 in `lib/c`, C's library, whose every entry point takes C's pointers; kcore's two are the `#[unsafe(link_section)]` in its exported `device!` macro, which expands in the crate using it.

**The safety profile.** `tests/safety/safety.conf` turns on what the requirements cover and off what they don't: no loader,
heap, storage, power management, work queues, logging, shell, networking, paging or SMP. `//tests/safety:sync` and
`:threads` run the kernel suites on it on four boards, one of each kind of protection and the simulator.
`profile_symbols_test` decodes the v0-mangled symbols of the profile's images with pyelftools and fails on any under a module
the profile turns off, or from `alloc`, and on a profile image missing the core's own modules; and it builds the same
application on the default configuration as a control, which has to show the modules it looks for, or the check proves
nothing. Building it found a dead-code warning: two timeout methods only work queues use, now under `CONFIG_WORKQUEUE`.

**The manual** is prose, but what it says about the tree is checked: `tools/safety/manual_check.py` holds its profile table
to the `.conf`, each symbol to a Kconfig definition, and each requirement ID it names to the requirements.

**The checks are checked.** Twelve more `safety:` entries in the mutation suite remove a requirement's only test, cite an
unknown ID, edit the matrix, name a missing mutation, pin a mutation on the wrong requirement, add an unsafe block, blind the
counter, the coverage threshold and the test-code filter, put the heap in the profile, and have the manual say it's on; each fails `repo_test`,
`safety_test` or `profile_symbols_test`. `ci/mutation_test.py safety:` runs them.

Limits: no hardware, so every *runs* here is QEMU's or the simulator's; timing measured under `-icount`; the tools are
unqualified, which §8 of the manual sets out with what would qualify each; and the requirements cover the kernel core only.

### 7.52 User mode, memory protection and demand paging on 32-bit x86

Item 2a of `docs/ARCH_ALIGNMENT.md`: what Zephyr's ia32 has by `X86_MMU`, on `qemu_x86` and `qemu_x86_lakemont`. Both
were in ring 0 with paging off (§7.26, §7.48); both now keep the kernel from itself and user threads from it, as
`qemu_x86_64` does, and page on demand.

| | State | Where |
|---|---|---|
| PAE page tables, NX and WP, for the kernel and each domain | *runs* | `drivers/src/memprot/ia32_paging.rs` |
| Ring 3, a TSS, `int 0x80` | *runs* | `arch/x86/src/lib.rs` |
| A double fault on a task of its own, so a kernel stack overflow onto a guard page is reported | *runs* | the same |
| `hermes::mm`, demand paging | *runs* | the generic `memprot/mmu.rs` and `hermes::mm`, through this port's page faults |
| Loaded modules, `kcore::elf::Machine::X86` | *runs* | `kernel/kcore/src/elf.rs`, `build/module.bzl` |
| 32-bit paging without PAE, Zephyr's `X86_PAE=n` | *absent* | no NX there, and every CPU here has PAE |

**Kconfig and the devicetree.** `X86_MMU` in `arch/x86/Kconfig` now `depends on (X86_64 &&
DT_HAS_INTEL_X86_64_PAGING_ENABLED) || (!X86_64 && DT_HAS_INTEL_IA32_PAGING_ENABLED)`, and selects what it did:
`CPU_HAS_MMU`, `MMU`, `ARCH_HAS_USERSPACE`, `ARCH_HAS_DEMAND_PAGING`. The boards' `chosen { hermes,memprot }` is a node
of `intel,ia32-paging`. Zephyr has `X86_PAE` too, default y; with only PAE here it would change nothing, so it isn't
added (rule 2 of `docs/ZEPHYR_PORT.md`). Nothing else is new: `MM_VIRT_BASE` gets a 32-bit default.

**The tables.** PAE has the long mode's 64-bit entries, so its leaves are bit for bit `x86_64_paging`'s, NX included,
in three levels: a root of four entries of 1 GiB, then 2 MiB blocks and 4 KiB pages. The root's entries are unlike
any other format's here: they hold no permissions, and the bits that would be are reserved, so a root entry made like
the others makes the `mov cr3` fault. `kcore::pagetable::Format` got `table_entry_at(phys, level)`, by default
`table_entry`, which PAE overrides at level 0. The CPU reads those four entries only when CR3 is written, so when a
domain's window is given its root entry, which can be on the root in use, `tables_changed` writes CR3 again. A root
entry being 1 GiB, the window is at 1 GiB for the kernel and 2 GiB for domains (`MM_VIRT_BASE` 0x40000000), clear of RAM
below and the APICs at the top. Paging starts off on this port, so `init` sets CR4.PAE and EFER.NXE, builds the
kernel's map, loads it and only then sets CR0.PG and WP, on a map that's the identity for everything the kernel uses.

**Ring 3.** The GDT gains flat user code and data at DPL 3, a TSS whose ESP0 is the thread's kernel stack, set at each
switch to a user thread, with no I/O map, and IOPL 0, so `in`, `out`, `cli` and `sti` are #GP in user mode. 32-bit
segments still mean something, so the trap path saves DS and ES and loads the kernel's before any C, and puts them back.
`int 0x80` is the only gate at DPL 3; the timer's `int 0x20` from user mode is a #GP, as `//tests/user` checks. A system
call's number is in EAX and its four arguments in ECX, EDX, EBX and EDI: Rust's `asm!` can't name ESI or EBP on this
target, as LLVM may want them. The result is EAX. `enter_user` writes the argument on the user stack under a return
address of 0, as the C ABI on i386 has it, with the stack aligned to 16 at the argument.

**Double faults.** A kernel thread's stack running onto its guard page faults, and with no change of privilege the CPU
pushes that fault's frame on the same stack, which faults again: a double fault, and its frame would be a triple fault
and a reset. x86_64 has an IST stack for that; 32-bit x86 has task gates, so vector 8 switches to a second TSS with its
own stack, which reports the EIP the first TSS was left at. A task switch loads CR3 from the TSS, so `ia32_paging`'s
`set_root` tells the arch crate each root it loads (`hermes_arch::set_fault_root`). `//tests/mm:guard_stack` shows
cause 0x8 on both boards.

**Lakemont.** A Pentium has no PAE and no NX; Quark's core has both (its XD bit is on Intel's product sheet for the Quark
SoC X1000), so `qemu_x86_lakemont` runs on `pentium,+apic,+pae,+nx`, still refusing i686's instructions, which
`//tests/arch_conformance:i586` still shows. `qemu_x86` adds `+nx` to `qemu32`, as Zephyr's `qemu_x86` does.

**Modules.** User mode on a board brings the loader's tests with it. `kcore::elf` had no i386; `Machine::X86` is
`EM_386`, 32-bit and REL, with `R_386_RELATIVE`, `R_386_32`, `GLOB_DAT` and `JUMP_SLOT`, and a module links with
`--no-pie`, as on x86_64, since the i586 Linux target asks for a PIE and LLD won't have both that and `-shared`.

**Tests.** `IA32_PAGING_BOARDS` in `build/registry.bzl` takes both boards out of the boards with no user mode and into
`MMU_BOARDS`, which puts them in `tests/user`, `user_sync`, `memprot`, `mm`, `loader`, `cache:user` and
`arch_conformance:syscall_interrupts`, and in the samples that load modules. The tests' own assembly got its 32-bit
lines: a system call on a wild stack, `mov cr0` from user mode, and `mov eax, 42; ret` as code to map. `loader`'s own
timeout went from 60 s to 120 s, as this Pentium takes 45 s over it where x86_64 takes 13.

All 238 tests and samples on the two boards pass with paging on, which every image of theirs now has, including
`user` (31 cases), `user_sync`, the four of `memprot`, the 14 of `mm` the boards are in, `loader`'s five and
`cache:user`; so do the 1,717 of `tests/user`, `mm`, `memprot`, `user_sync`, `arch_conformance`, `kernel`, `loader`,
`cache`, kcore's host tests and `tools/safety` on every board. Paging's own tests run on the PAE format through the
generic `mmu.rs`; `Pae` has no host test of its own, as `Paging4` hasn't.

**Mutations.** Eleven `ia32:` entries in `ci/mutation_test.py`, each caught: user code writable from ring 3, kernel data
with the U/S bit set, user data executable (on `qemu_x86_lakemont`), kernel data executable, kernel code writable, WP
left off, `invlpg` left out, IOPL 3 for user mode, every gate open to ring 3, a user fault taken for the kernel's, and
no task gate for a double fault. `archs2: lakemont: a pentium pro` now swaps in `qemu32,+nx`. A twelfth, CR3 not
written again after a domain's window gets its root entry, survived: no test prepares a window for the domain that's
active, so it isn't in the list, and the reload stays as what the architecture asks for.

**Limits.**
- No PAE-less paging, and so no board without PAE can have any of this.
- The x87 isn't saved on a trap, as before for interrupts: kernel code reached by a system call mustn't use floating
  point, or a user thread's x87 state would be the kernel's afterwards.
- No SMEP or SMAP: a Pentium and `qemu32` have neither, and the kernel's checks of user addresses are in software, as on
  every other port (see Limits of user mode above).
- No SMP, as before on this port, so `USERSPACE` with `SMP` (2i) doesn't arise here. Core dumps (§7.54) are taken of kernel
  faults only: a user fault kills its thread, and a page fault that paging resolves returns.

### 7.53 Stack guards by the memory protection: Armv7-M's MPU, and RISC-V's PMP in machine mode

Item 2c of `docs/ARCH_ALIGNMENT.md`. Before this, `HW_STACK_PROTECTION` meant Armv8-M's PSPLIM, and a kernel thread
running off its stack anywhere else went on writing below it, into whatever was there, until `STACK_SENTINEL` found the
canary gone at the next switch, if the kernel lasted that long. Now the memory protection guards the bottom of the
running thread's stack on Armv7-M and on RISC-V in machine mode, as Zephyr's `MPU_STACK_GUARD` and `PMP_STACK_GUARD` do.

| | Symbol | How | Boards it runs on |
|---|---|---|---|
| Armv8-M | `BUILTIN_STACK_GUARD` | PSPLIM at each switch, MSPLIM at boot, as before | `qemu_cortex_m33`, `m33_ns`, `m55` |
| Armv7-M | `MPU_STACK_GUARD` | the MPU's highest region, no access, moved at each switch | `qemu_cortex_m3`, `m4`, `m4f`, `m7` |
| RISC-V, machine mode | `PMP_STACK_GUARD` | PMP entries 0 and 1, with `mstatus.MPRV` set and MPP user mode | `qemu_riscv32`, `riscv64`, `riscv64_smp`, `sifive_u` |

**Kconfig, as Zephyr's.** `HW_STACK_PROTECTION` still `depends on ARCH_HAS_STACK_PROTECTION`, which `CPU_CORTEX_M` now
selects `if (ARM_MPU && !ARMV8_M_MAINLINE) || CPU_CORTEX_M_HAS_SPLIM`, and `RISCV_PMP` `if !RISCV_S_MODE`. On Arm, Zephyr's
hidden `ARM_STACK_PROTECTION` (in `arch/arm32/Kconfig`) is `default y if HW_STACK_PROTECTION`, implies
`BUILTIN_STACK_GUARD` where there are limit registers, and otherwise selects `MPU_STACK_GUARD` (`Kconfig.mpu`); the
PSPLIM code is now under `BUILTIN_STACK_GUARD`, so the two are never both on. `MPU_STACK_GUARD_MIN_SIZE_FLOAT`, 128, is
the guard's size with `FPU`. On RISC-V, `PMP_STACK_GUARD` is `def_bool y` on `RISCV_PMP && HW_STACK_PROTECTION`, in
machine mode, with `PMP_STACK_GUARD_MIN_SIZE`. Both guards select `THREAD_STACK_INFO`, as Zephyr's do, and need
`MULTITHREADING`.

**One hook, in the memory protection.** `MemProtect` has `STACK_GUARD_SIZE` and `set_stack_guard(start)`, which
`hermes_pick_switch` calls beside the port's `set_stack_limit`, with the guard's start for a kernel thread and 0 for a
user thread or a thread without a stack of its own. The guard is inside the thread's stack, at the first multiple of its
size above the canary, so a stack loses up to twice the guard to it; `stack_unused` doesn't count that part, and doesn't
read it either, as the current thread can't. A stack too small to keep as much again above the guard gets none. Zephyr
adds the guard to the stack object instead; Hermes's `Stack<N>` is a byte array with no alignment, used by threads,
dynamic threads and POSIX's alike, and growing it would change every stack's size.

**Armv7-M.** The guard is region `REGIONS - 1`, the highest, which wins where regions overlap: no access for privileged
code too, `XN`, over the guard's 32 bytes, the smallest region and the 8 words an exception stacks, or 128 with an FP
context, whose frame is 26 words and an alignment word, so no part of a frame stacked at the guard lands below it. It's
also a domain's last region: the guard borrows it while a kernel thread runs, keeping what the domain had there aside, and
gives it back for a user thread, so a domain still has all eight. That's how Zephyr comes out too, whose supervisor threads
run with no domain regions at all, only the guard's, and its user threads with theirs; and the loader's modules, which
need all eight on an M3, fit as before (`tests/loader` found it, when the guard first took one away for good). A thread that reaches the guard takes MemManage, exception 4, often a stacking
error, with its frame in the guard; the kernel's fatal path turns the MPU off before reading that frame, as reading it
would fault again in the handler, then in HardFault, and lock the core up.

**RISC-V.** Machine mode isn't held to PMP entries that aren't locked, and a locked one can't be moved until reset. So,
as Zephyr's: entry 0 is the guard, a naturally aligned power of two with no permissions, entry 1 all of memory with every
permission, and while a kernel thread runs, `mstatus.MPRV` is set with MPP user mode, so its loads and stores are checked
as user mode's would be, by those two, which decide every access as they come first, whatever domain is still loaded
behind them. A trap sets MPP to machine mode, so handlers run unchecked under MPRV; the trap frame's `mstatus` puts it
back, and an `mret` to machine mode leaves MPP user mode again by itself, so a preempted kernel thread resumes guarded.
The two are borrowed from the loaded domain, as Armv7-M's region is: for a user thread the domain gets them back, with
MPRV clear, as an `mret` to user mode would leave it anyway, and while the guard has them `activate` and `deactivate`
keep the domain's aside, as a kernel thread can change the domain that's loaded. So domains keep all 16 entries on
`virt` and all 8 on a U54, which `tests/loader`'s modules need there. A whole-cache operation goes over all of RAM, the
guard included, and Zicbom's `cbo.*` are held to PMP as stores are, so on a Zicbom board the kernel's `data_all` runs
with MPRV clear, 64 lines at a time with interrupts masked, as a switch in between would set it again. An access fault in the kernel, under MPRV,
within 4 KiB of the stack pointer, is the guard's, and the trap path goes to the interrupt stack before it saves
anything, as the stack it came on is what's at fault; with no frame saved, that fault has no registers for a core dump,
as the MMU's guard page fault doesn't either. So `PMP_STACK_GUARD_MIN_SIZE` doesn't have to hold a trap frame, as
Zephyr's 1024 and 512 do: it's 128 on RV64 and 64 on RV32. At 256, with what aligning it costs, a 1 KiB stack, as
some tests' threads have, overflowed into it in `tests/libs:thread_info` on `qemu_riscv64`: the guard caught it.

**The test.** `tests/arch_conformance/stack_guard.rs` has a thread call itself down to 1 KiB above its stack's bottom,
then write on down a word at a time to the bottom, where the canary is, as deeper calls would, and if it gets back, sleep,
which is a switch. `stack_guard_mpu` expects `fatal CPU exception: cause 0x4` on the four Armv7-M boards,
`stack_guard_pmp` `cause 0x7`, a store access fault, on the four RISC-V boards, and `stack_guard_off`, the same image
without `HW_STACK_PROTECTION`, expects the thread to come back and `STACK_SENTINEL`'s `stack overflow in thread` on all
eight: so each guard test tells the guard from the sentinel, and fails if what catches the overflow is the sentinel. The
writes are what a thread's own stores would be, not pushes, so this isn't a test of PSPLIM, which only checks the stack
pointer: `stack_limit` stays that, on Armv8-M. `ci/mutation_test.py` has `arch: MPU_STACK_GUARD, and the guard lets the
kernel in` (the region read-write) and `arch: PMP_STACK_GUARD, and machine mode not held to it` (MPRV cleared where it's
set), both caught, beside the PSPLIM one, now on `BUILTIN_STACK_GUARD`. `HRM-STACK-002` says so, with `FM-STACK-04`.

**What the guards found.** Once they were on everywhere, four stacks were too small. None of these overflows was new,
but nothing had caught them before. The nRF52840's Bluetooth images build the host and controller on the main
thread's stack, and `bluetooth::enable` and `Host::new` take some 35 KiB between them. At 32 KiB that ran into the
idle thread's stack below, and the MPU guard faulted (`cause 0x4`) as soon as Renode booted them: they have 40 KiB
now. `tests/drivers/crypto`'s case with 16 KiB of buffers had a 16 KiB main stack and went off the bottom in the
`memset` that clears them: its conf gives it 32 KiB. `tests/meta:stack_overflow`'s thread had 1 KiB, and the panic the
sentinel raises in it goes 1376 bytes down on RV64. With no guard that ran over `.data`; with the guard it ran into the
guard, and the run ended `cause 0x7` with the sentinel's message lost. It has 2 KiB, and the guard stays on there.
A cost QEMU adds: it keeps no TLB entry for a page that a PMP entry covers only part of, so under MPRV every
access to the page the guard is in takes a fill and a PMP walk. That costs nothing on hardware, but CoreMark's
data sits in that page, just below its pthread's stack, and on `qemu_riscv64` it ran 9 times slower, past
Bazel's 60 s. `samples/coremark` turns `HW_STACK_PROTECTION` off, as a benchmark may, and as Zephyr's default
has it.

**Absent.** User threads' kernel stacks have no guard, as with PSPLIM: their user stacks are their domain's to protect.
Cortex-R52's PMSAv8-R MPU has no guard: its regions are base and limit at 64-byte granules, so it would be cheap, but the
R port takes faults on a stack of its own mode and would need its fatal path changed as v7-M's was, which wasn't done
here. No guard in supervisor mode, where the MMU's guard pages are the protection with `MM`, nor on `qemu_riscv32_xip` and `hifive1_revb`, whose devicetrees have
no PMP, as `sifive_e`'s QEMU model and Renode's FE310 don't. A frame bigger than the guard that
skips over it isn't caught, as in Zephyr. The Renode boards (`stm32f4_disco`, `nrf52840dk`) have the MPU guard, and the
Bluetooth tests run with it on the nRF52840, but `stack_guard_mpu` isn't run on them.

### 7.54 Core dumps on Armv6-M, RV32E, 32-bit x86 and Xtensa

Item 2d of `docs/ARCH_ALIGNMENT.md`. §7.39's core dumps had registers from four ports; these four now save theirs too, each
in Zephyr's own block for it, and `ARCH_SUPPORTS_COREDUMP` is selected as Zephyr selects it: by `ARM` for any `CPU_CORTEX_M`,
by `RISCV` and by `X86` unconditionally, and for Xtensa by the arch, as Zephyr's dc233c SoC does, there being no SoC symbol
for QEMU's. All are *runs*.

| Port, board | Zephyr's target and block | Saved from |
|---|---|---|
| Armv6-M, `qemu_cortex_m0` | `ARM_CORTEX_M`, version 2, as on v7-M | r4 to r11 first, as they still are: Thumb-1 stores only r0 to r7, so `stmia` takes r4 to r7, then r8 to r11 are moved into r4 to r7 and stored after them. r0 to r3 are free for that, being in the hardware's frame. Then the frame's 8 words are copied through r4 to r7, and SP is where the frame ends, plus the word xPSR's bit 9 says was added to align it. No FPU, so no longer frame |
| RV32E, `qemu_riscv32e` | `RISC_V`, version 3: Zephyr's 33 slots, with x16 to x31 zero, as Zephyr's `memset` leaves them | The trap path already saved what RV32E has, and only that; only its Kconfig and the port's `cfg` kept it from being used |
| 32-bit x86, `qemu_x86` and `qemu_x86_lakemont` | `X86`, version 1: vector, error code, eax, ecx, edx, ebx, esp, ebp, esi, edi, eip, eflags, cs | `__trap_common`'s frame for the vector, the code and eax to edx; ebp, esi and edi as they are; ESP is just past the CPU's frame of eip, cs and eflags, as in ring 0 it pushes no stack pointer |
| Xtensa, `qemu_xtensa` (dc233c) | `XTENSA`, version 1, block header version 2: SoC `DC233C`, toolchain 0, then PC, EXCCAUSE, EXCVADDR, SAR, PS, SCOMPARE1, a0 to a15, LBEG, LEND, LCOUNT | `__exception` already saves every register in its frame before it knows whether it's an interrupt. On the fatal path it now stores where the frame is, with EXCCAUSE and EXCVADDR, and the port builds the block from the frame. Toolchain 0 is what Zephyr's build writes for a compiler that's neither the SDK's GCC nor XCC, as LLVM is |

The Xtensa fault path saves enough because windows are off (call0, §7.26): a0 to a15 are all the address registers there are,
and none of them is left for a window overflow to spill. Nothing is conditional in `port.s`, which has no preprocessor; the three
words are written on every fatal exception, and read only with `DEBUG_COREDUMP`.

**Tests.** `tests/coredump`'s `COREDUMP_BOARDS` has the five boards, so `fault` runs on 13. Each image says what its dump
must hold, and `tools/coredump`, Zephyr's parser and GDB through `coredump_gdbserver.py` each have to agree: the PC at
`hermes_coredump_fault_here`, the stack pointer, every register the fault set and the marker on the stack. Thumb-1 can't take
r8 to r12 as `asm!` operands, nor RV32E s1, nor i586 esi and ebp, so those are loaded inside the assembly; RV32E's dump is also
held to a6, a7, s2, s11, t3 and t6 being zero. Stable Rust has no `asm!` for Xtensa, so `port.s` has
`hermes_xtensa_probe_coredump_fault`, which loads a3 to a15 from a table and faults, and `hermes_xtensa_probe_sp`.
`stored_retained` runs on the x86 boards and RV32E; the Cortex-M0's 16 KiB of RAM has room only for 4 KiB of retained flash,
`stored_retained_small`, and Xtensa's `sim` can't reset. `samples/crash_report` runs on the three that have the room and
a reset, and names ia32's target and finds its PC.

Two readers needed changes. `coredump_check.py` knows `EM_386` and `EM_XTENSA`, and the registers' numbers in Zephyr's x86 and
dc233c GDB stubs. GDB reads none of Xtensa's: it numbers an Xtensa's registers by the core configuration built into it, and only
Zephyr's SDK has a GDB for the dc233c, so that board's dump is held to by the two parsers, and the check says so. And GDB 17
hangs after connecting to an RV32E image's dump, with the stub's 33-register `g` packet against a description of x0 to x15, so
it's given a copy of the image with `EF_RISCV_RVE` cleared, which it reads by RV32I's numbering, the block's own.

**Mutations.** Six, in `reliability:`: Armv6-M's r4 to r11 a slot out, and its alignment word ignored; RV32E's a5 taken from
a4's slot; ia32's ebp slot given esi, and its ESP without the CPU's frame; and Xtensa's a2 to a15 read a word out. Each is caught
by the board's `fault` test.

### 7.55 Floating point on RISC-V, Cortex-M33 and Cortex-M55

Item 2e of `docs/ARCH_ALIGNMENT.md`. Three boards, each a variant of one that was already here, with a Rust target whose ABI
passes floats in FP registers, so that each thread's are its own: Zephyr's `FPU_SHARING`, which Hermes has no symbol for apart
from `FPU`, as with the ABI using them there's no other way to be. All three are *runs*.

| Board | Rust target | QEMU | Kconfig |
|---|---|---|---|
| `qemu_riscv64_fp` | `riscv64gc-unknown-none-elf`: F and D, lp64d | `virt`, `rv64,f=true,d=true` | `RISCV_ISA_EXT_F`, `RISCV_ISA_EXT_D`, `FPU` |
| `qemu_cortex_m33f` | `thumbv8m.main-none-eabihf`: FPv5, single precision, 32 registers | `mps2-an505` | `CPU_CORTEX_M33`, `FPU` |
| `qemu_cortex_m55f` | the same | `mps3-an547` | `CPU_CORTEX_M55`, `FPU` |

**The build.** Each target is its prebuilt stable toolchain, as the others, told apart from its soft-float twin by a constraint
rather than the CPU: `riscv_float`, new, with `riscv_soft_float` the default and riscv64imac's, and Armv8-M by `arm_float`, as
Armv7-A already was. The C toolchains have the same two, `-march=rv64gc -mabi=lp64d` and `-mfpu=fpv5-sp-d16 -mfloat-abi=hard`.
Stable Rust's `cfg` has no `target_feature = "f"` or `"d"` on RISC-V, which made the check that was there a no-op, so the build
gives the port `--cfg=riscv_hard_float` from the constraint, and it refuses to build if `FPU` or `CPU_HAS_FPU_DOUBLE_PRECISION`
disagrees with it either way. Zephyr's `RISCV_ISA_EXT_F` selects `CPU_HAS_FPU`, which `FPU` depends on; `RISCV_ISA_EXT_D` selects
`CPU_HAS_FPU_DOUBLE_PRECISION`, new in `arch/Kconfig` as in Zephyr's, which makes what's saved of each register 64 bits rather than
32, so both change what's built. `FPU` with `RISCV_ISA_EXT_H` is refused, as guests' FP registers aren't kept apart from the
host's, and with SMP isn't offered, as it hasn't been tried (§7.25).

**Armv8-M** needed nothing of its own beyond the target: §7.19's lazy stacking, FPCCR.LSPEN off in user mode and on in the kernel,
and s16-s31 in the switch frame by EXC_RETURN's bit 4, are the same in Secure state with FPCCR.TS clear. The M55's frame has VPR,
MVE's predicate register, in the word an M4F leaves reserved after FPSCR, so it's kept with the rest; nothing Rust builds for this
target uses MVE. A new FP context's FPSCR on Armv8.1-M has LTPSIZE, bits 16 to 18, at 4, whatever was there before, which is all
that `tests/fpu` had to learn. PendSV's branch past the switch became `cmp` and `beq`, as with an FPU and stack limits it's more
than `cbz`'s 126 bytes.

**RISC-V.** Kept as the integer registers are, by the calling convention:

- A trap frame has the 20 that a call may change, ft0 to ft11 and fa0 to fa7, and fcsr: 168 more bytes, after the rest.
- `hermes_switch` keeps fs0 to fs11 and fcsr, always, in the switch frame: nothing else has them, so FS can't say they're
  already kept. A new thread's switch frame is all zeroes, and `__thread_start` clears the other 20, so it starts with nothing of
  anyone's. `enter_user` clears all 32 and fcsr, and sets FS to Initial.
- FS, in `mstatus` or `sstatus`, is what makes the trap path lazy, as in Zephyr's. A trap saves those 20 only if FS was Dirty, which
  the SD bit says in one `bltz`, or if it's from user mode, which is to see only its own. Having saved them, it sets FS to Clean.
  Otherwise everything in them that anyone needs is already kept: by an outer trap's frame, or by being what a call keeps. A
  switch sets FS to Clean on the way out of `hermes_switch`, as a call has just returned and nothing it may change is in use. So an
  interrupt of a kernel thread that hasn't written an FP register since its last switch or trap costs two branches, and saves
  nothing.
- The way back restores them by the same test of the status in the frame, and puts FS back as it was.
- `_start` sets FS to Initial before any Rust, with every register cleared; the supervisor-mode shim does the same in `mstatus`.

Interrupt handlers on RISC-V run masked, so aren't interrupted, and system calls, which can, run with FS Clean after their trap, so a nested
interrupt saves nothing unless the system call has written an FP register since, in which case it does.

**Tests.** `tests/fpu:fpu` runs on `qemu_cortex_m4f`, `qemu_cortex_m33f` and `qemu_cortex_m55f`, all nine of its cases. The
new `tests/fpu:fpu_riscv`, on `qemu_riscv64_fp`, has the same shape in RISC-V's terms, in nine cases: every register and fcsr
through interrupts whose handler writes the 20 and fcsr; through preemption by three threads with their own and one with none;
fs0 to fs11 and fcsr through a voluntary switch; a new thread finding all 32 and fcsr zero after one that had them all full; FS
never Dirty in a handler, as the trap that kept them says so; and user mode keeping its own across yields, sleeps and
preemption, and, having used none, seeing nothing of a kernel thread's that fills every register before each switch. The three
boards are in `PORT_BOARDS`, so `tests/arch_conformance` and `tests/kernel` run on them, as do the samples, and
`qemu_riscv64_fp` and `qemu_cortex_m33f` are in `tests/coredump`'s `COREDUMP_BOARDS`, for the longer trap frame and
Armv8-M's FP frame.

**Mutations.** In `armm:`, five for the M33F and M55F like the M4F's: s16-s31 not restored, not saved, s0-s15 and FPSCR not wiped
for the next thread, and lazy stacking left on for user mode, at entry and after a switch. In `riscv: fp:`, nine: f31 and fa0
each left out of the trap frame, fcsr out of it, fs11 and fcsr not switched, Dirty not looked at from the kernel, user mode's
kept only when Dirty, the trap leaving FS Dirty, and a new thread starting with the last one's. All are caught by `fpu_riscv`.
A new thread's switch frame not being cleared isn't, as every static stack starts as zeroes, so nothing tests it: it's for a
stack that's used again.

### 7.56 Semihosting: the host's files and console

Item 2f of `docs/ARCH_ALIGNMENT.md`. Semihosting was how a run ended, and the TrustZone Secure image's entropy (§7.40): a
trap at each place, with nothing to call it by. Now it's Zephyr's API. `ARCH_HAS_SEMIHOST`, hidden, is selected by `ARM`,
`ARM64`, `RISCV` and `XTENSA`; `SEMIHOST` depends on it and builds `hermes::semihost`, which is Zephyr's
`arch/common/semihost.c`; each port's `semihost_exec(op, args)` is its trap, compiled only with `SEMIHOST`. All *runs*.

| Port | Trap | Notes |
|---|---|---|
| Cortex-M | `bkpt 0xab` | Thumb, v6-M included |
| Cortex-A and R | `svc 0x123456` | They run in Arm state here. QEMU takes the call before the SVC exception, in the kernel's mode |
| arm64 | `hlt 0xf000` | The block is of 64-bit words |
| RISC-V | `slli x0, x0, 0x1f`; `ebreak`; `srai x0, x0, 7` | Uncompressed (`.option norvc`) and 16-byte aligned, so the three are in one page, which is what QEMU checks before it reads the words either side of the `ebreak` |
| Xtensa | `simcall` | QEMU's `-semihosting` on Xtensa answers the simulator's own calls, POSIX's by number (`open` 5, `read` 3, `write` 4, `close` 6, `lseek` 19), not Arm's. The port maps Arm's onto them: `SYS_OPEN`'s modes to `O_` flags, `SYS_READ` and `SYS_WRITE`'s answers to what's left over, `SYS_FLEN` to seeking to the end and back, `:tt` to descriptors 0 and 1. QEMU hands `open`'s flags to the host unchanged, so they're Linux's. Zephyr's `break 1, 14`, OpenOCD's convention, only raises a debug exception in QEMU |

The wrappers are Zephyr's, with Rust's results: `open(path, OpenMode) -> Result<Fd, Error>`, `close`, `flen`, `seek(fd,
offset)`, `read(fd, &mut [u8])`, `write(fd, &[u8])`, `poll_in`, `poll_out`, and `exec(Instr, args)` for the rest. `read`
answers what it read, where Zephyr's answers what was left on a short read; nothing left is `Error::EndOfFile`. An error
is `Error::Host(errno)`, by `SYS_ERRNO`, or -1 on Xtensa, whose calls have none to ask for.

`SEMIHOST_CONSOLE`, in `kernel/Kconfig`, is Zephyr's console backend: `console::Console::put`, which all printing goes
through, calls `semihost::poll_out` instead of the chosen UART's `putc`. QEMU writes it to its standard error, which the
runner reads with standard output. It's output only, so it depends on `!CONSOLE_INPUT && !SHELL`.

**The host's end.** QEMU resolves a relative path against its own working directory, which under Bazel is the test's runfiles
tree. So `hermes_test` has `semihost_put` and `semihost_expect`, `NAME=text` each: with either, `tools/qemu_runner` makes
`$TEST_TMPDIR/semihost`, writes the files to put there, runs QEMU in it (with the image's path made absolute) and afterwards
holds the files to expect to their text. The test stays hermetic, and the host, not the image, is the other end of each file.

**Tests.** `tests/semihost:semihost` on `qemu_cortex_m0`, `m3`, `a9`, `a15`, `r52`, `arm64` and `xtensa`, and
`semihost_riscv` on `qemu_riscv32` and `riscv64`, with `-semihosting-config enable=on,target=native` added, as `virt` ends by
its test device and has no semihosting otherwise: a file written, measured and read back; seeking into one, a short read at its
end and then `EndOfFile`, and `flen` not moving the position; reading `from_host.txt`, which the runner put there; writing
`to_host.txt`, which the runner checks; a missing file's `ENOENT`; and the host's console by `poll_out` and `:tt`.
`tests/semihost:console` runs with `SEMIHOST_CONSOLE` on `qemu_cortex_m3`, `r52` and `arm64`. Not tested: append, as QEMU's
Arm semihosting writes an `a` mode file from its start.

**Mutations.** Five, in `arch:`: a write of no bytes (Cortex-M3), a read answering what it left rather than what it read
(arm64), the RISC-V sequence with `srai` first, so the `ebreak` is a breakpoint (riscv32), Xtensa's `open` with GDB's flag
values, which QEMU passes to Linux as they are, and the runner leaving the host's file empty. Each is caught.

### 7.57 Zero-latency and direct interrupts on Cortex-M

Item 2g of `docs/ARCH_ALIGNMENT.md`. Three things, as Zephyr has them on Armv7-M and Armv8-M Mainline: the kernel's lock
moved from PRIMASK to BASEPRI, `ZERO_LATENCY_IRQS` above it, and `irq::connect_direct`. Armv6-M, which has no BASEPRI, keeps
PRIMASK, in its own `cortex_m_v6.rs`, untouched. All of it is in `arch/arm32/Kconfig.cortex_m`, by Zephyr's names.

**BASEPRI.** `CPU_CORTEX_M_HAS_BASEPRI`, selected by `ARMV7_M_ARMV8_M_MAINLINE` as in Zephyr, makes the lock BASEPRI in
`cortex_m.rs`; without it the port is the PRIMASK one it was, which only a mutation now builds. The priorities are Zephyr's,
in 3 bits, what every M core here has (`NUM_IRQ_PRIO_BITS`):

| Level | What | Zephyr's name |
|---|---|---|
| 0 | the faults, and the zero-latency lines | `_EXC_FAULT_PRIO`, `_EXC_ZERO_LATENCY_IRQS_PRIO` |
| 0 to `ZERO_LATENCY_LEVELS` − 1 | the zero-latency lines, with more than one level | |
| `ZERO_LATENCY_LEVELS` | the SVC: 0 without them | `_EXC_SVC_PRIO` |
| 1 + that | the kernel's priority 0, and what irq_lock raises BASEPRI to | `_IRQ_PRIO_OFFSET`, `_EXC_IRQ_DEFAULT_PRIO` |
| up to 6 | the kernel's priorities 1 and on; the SysTick at its 2 | |
| 7 | PendSV | `_EXC_PENDSV_PRIO` |

So a priority the kernel is asked for is moved down by `_IRQ_PRIO_OFFSET` in `nvic.rs`, and with ZERO_LATENCY_LEVELS at 2
those from 3 on are all one. The order of the kernel's own lines and the SysTick among themselves is as before. What changed
with the lock:

- `irq_lock` is `mrs` BASEPRI, `msr basepri_max`, `isb`, as Zephyr's: the key is what BASEPRI was, and `irq_unlock` puts it
  back, so locks nest by the key alone.
- PRIMASK is set from reset to the end of `Arch::init`, which raises BASEPRI and clears it. From there on it's set only around
  `wfi`: BASEPRI counts for what wakes `wfi` and PRIMASK doesn't, so `idle_wait` swaps the one for the other for the wait, as
  Zephyr's `arch_cpu_idle` does, and what woke it waits for the caller's unlock as before.
- PendSV raises BASEPRI for the switch and lowers it to 0 on the way out, where it cleared PRIMASK. It's only ever entered at
  0, so that's what every thread is switched back in with; a thread in `reschedule`'s window puts its own key back after.
  A zero-latency interrupt may come in during the switch, on MSP, which is all the switch's assembly has to allow for.
- The faults now come as themselves in a locked section, rather than escalated to HardFault, and the SVC isn't masked: neither
  is something the kernel does, but both are what Zephyr's port does.

**`ZERO_LATENCY_IRQS`** and `ZERO_LATENCY_LEVELS` (1 or 2) keep the top levels for lines irq_lock never masks.
`irq::connect_with_flags(line, priority, handler, IRQ_ZERO_LATENCY)` is Zephyr's `IRQ_CONNECT` with its flag. The kernel's
common handler can't be what runs such a line: it takes the lock for the table and the hooks, and ends in the scheduler. So
the line's entry in the vector table becomes `zero_latency::entry`, which finds the handler in a table of atomics by IPSR and
calls it, and that's all. The flag only exists with the symbol, so asking for one without it doesn't build, as Zephyr's
`BUILD_ASSERT` has it. A zero-latency handler mustn't call into the kernel at all; nothing checks that it doesn't. It selects
`SRAM_VECTOR_TABLE`.

**`irq::connect_direct(line, priority, isr, flags)`** is Zephyr's `IRQ_DIRECT_CONNECT`, but at run time: Zephyr writes the
entry at build time, and Hermes, whose `irq_connect!` records are applied at boot, does it into a copy of the vector table in
RAM, Zephyr's `SRAM_VECTOR_TABLE`, which `Arch::init` makes and points VTOR at. `isr` is an `extern "C" fn()`, which the
hardware can call as it is, having stacked what the calling convention lets it change. `isr_direct_declare!` is
`ISR_DIRECT_DECLARE`: its body returns whether to reschedule, and around it `direct_header` makes `in_isr` true, for the kernel
calls the body makes, and `direct_footer` pends the switch only if asked. `direct_pm` is `ISR_DIRECT_PM`. With
`IRQ_ZERO_LATENCY` the line goes above the lock as well. The kernel's table keeps the line taken, as `Handler::Direct`, so
connecting it twice is refused and `disconnect` works as for any other, putting `__irq_entry` back in its entry. The SysTick and
lines beyond the table are refused.

**RISC-V** is *absent*: Hermes takes every trap through one `mtvec` in direct mode, and every PLIC line arrives as the one
machine external interrupt, so a line has no entry of its own to put a handler in; vectored mode would only split the causes.
Per-line vectors need the CLIC, which QEMU's `virt` and `sifive_u` don't have. Cortex-R, 32-bit x86 and posix, which Zephyr
also has direct interrupts on, aren't in this item.

**Tests.** `tests/irq`, on `qemu_cortex_m3`, `m4`, `m4f`, `m7`, `m33`, `m33f`, `m55`, `m55f` and `m33_ns`, by lines with
nothing attached, pended through the NVIC's STIR:

- `zero_latency`, six cases: a zero-latency line runs under irq_lock where an ordinary line at the kernel's most urgent
  priority waits for the unlock; under three nested locks, where letting the inner two go doesn't unmask it; inside an
  ordinary handler that holds the lock; connected directly with the flag; its priority, the SVC's and the SysTick's as read
  back; and disconnected, the line is an ordinary one again. `zero_latency_levels` runs it with 2 levels, on the M3 and M33.
- `direct`, three cases, with `IRQ_TEST_HOOK`, whose hook the common handler runs for every interrupt it takes, here counting
  those of the direct line: three interrupts reach the handler and the hook counts none, then the same line connected the
  ordinary way is counted, which shows the hook would; the direct line is masked by the lock as any other; and a handler that
  gives a semaphore to a better thread switches to it on the way out if it asks, and not until the next yield if it doesn't.

Entry overhead isn't measured: QEMU's M profile has no cycle counter, and the hook says whether the wrapper ran, which is the
point. Everything of `tests/kernel`, `tests/arch_conformance`, `tests/fpu`, `tests/user`, `tests/timing` and `tests/trustzone`
on the Cortex-M boards ran again on BASEPRI; `tests/smp` has no Cortex-M board.

**Mutations.** In `irq:`, the lock left on PRIMASK and a zero-latency line given the default priority, each on the M3 and the
M33; the SVC above the zero-latency lines; two levels made one; a zero-latency handler left in the table after a disconnect; the
direct handler through the wrapper, on both; a direct handler that always reschedules, one that never does, and one whose header
doesn't make it an ISR. In `armm:`, threads switched in under the lock; a thread's reschedule never letting PendSV in; and
the SysTick's priority not moved with the others. All are caught. The idle wait with BASEPRI left raised for the `wfi` isn't
in the list, as it can't be: QEMU's `wfi` wakes for any pending interrupt, whatever BASEPRI says, so on QEMU the swap to
PRIMASK changes nothing, and it's there for hardware.

### 7.58 A GDB stub on 32-bit x86 and Cortex-A

Item 2h of `docs/ARCH_ALIGNMENT.md`, after Zephyr's `subsys/debug/gdbstub` and its ia32 and Cortex-A parts. The image talks
GDB's remote serial protocol on a UART of its own, so a host's GDB can stop it at breakpoints, read and write its registers and
memory and step it, with no JTAG and nothing of QEMU's own gdbserver. *Runs*, against the host's GDB 17, on `qemu_x86`,
`qemu_x86_lakemont`, `qemu_cortex_a9`, `qemu_cortex_a15` and `qemu_cortex_a15f`.

**Kconfig.** As Zephyr's. `ARCH_HAS_GDBSTUB`, new in `arch/Kconfig`, is selected by `X86` if `!X86_64` and by
`CPU_AARCH32_CORTEX_A` in `arch/arm32/Kconfig.cortex_a_r`, and `GDBSTUB`, in `kernel/Kconfig`, depends on it. It also depends on
`!SMP`, as only the CPU that traps stops, and on `!DEMAND_PAGING`, as the stub reads memory with interrupts masked, where a page
fault can't wait for its page. Under it: `GDBSTUB_SERIAL_BACKEND`, the only backend of the choice, which builds the polled UART
link; `GDBSTUB_BUF_SZ`, the packet buffer's size, 256, and 350 on Arm by a default in `arch/arm32/Kconfig`, as Zephyr's, since
Arm's `g` packet is 336 digits (the kernel refuses to build with less than its arch's `g` needs); and
`GDBSTUB_ENTER_IMMEDIATELY`, default y, which puts a breakpoint at `PRE_KERNEL_2`, for GDB to connect to. Without it, the first
stop is the image's own call of `hermes::gdbstub::breakpoint()`. Off by default, so `ci/lint.sh` builds it on the five boards, stopping at boot and not, and without threads; it now also takes the boards to lint, for a change that's only theirs.

**The UART.** The devicetree's chosen `hermes,gdbstub-uart`, Zephyr's `zephyr,gdbstub-uart`: on QEMU the second `-serial`, so
the console is left to the image. The boards have it as `uart1`: COM2 at 0x2f8 on `q35`, `virt`'s second PL011 at 0x9040000
(which QEMU 10 creates when given a second `-serial`), and the Versatile Express motherboard's UART 1 at 0x1000a000. It's polled,
with its interrupt off: nothing else runs while GDB has the CPU, and there's no Ctrl-C while it doesn't.

**The protocol**, `kernel/kcore/src/gdbstub`, host-tested with a model of a CPU and of GDB:

- Packets: `$`, data, `#` and two digits of checksum. One whose checksum is wrong, isn't hex, or doesn't fit the buffer is
  refused with `-`, for GDB to send again, and only a good one is acknowledged with `+`. A reply is sent again for as long as
  GDB answers it with `-`. No run-length encoding is sent and no binary `X` is taken: GDB falls back on `M`.
- `?`; `g` and `G`; `p` and `P`; `m` and `M`, of RAM only, the devicetree's `hermes,sram`, and `E14` elsewhere, so a GDB that
  reads address 0 gets an error rather than a fault in the stub; `c` and `s`, with or without an address; `Z0` and `z0`; `D`,
  which takes every breakpoint out first; `k`; `H`; `qSupported`, with `PacketSize`; `qAttached`; and `vCont` with `c` and `s`, which GDB uses for `c` once `vCont?` says so. Anything else is answered
  empty, which GDB takes as not there: hardware breakpoints and watchpoints (`Z1` to `Z4`), threads.
- A port's registers are a frame of words and a layout, GDB's register numbers in order, each a word of the frame or one that
  isn't saved, of so many bytes, sent as `x`s. `P` to one of those, or to a number past the end, is taken and dropped: GDB writes
  `orig_eax` before resuming an i386 it takes for Linux, as the image's Rust target is i586's Linux, and won't resume if it's
  refused. Zephyr's ia32 stub takes that one register the same way.
- Only the stop of a `c` or `s` is reported, with `S05`: before GDB has said to go on, it isn't waiting for one, and a packet
  it didn't ask for would be taken for the reply to `qSupported`. As Zephyr's `not_first_start`.
- Up to 16 of GDB's breakpoints, each the instruction it replaced kept, put back by `z0`, `D` or `k`.

**Steps.** x86 has one in hardware: EFLAGS.TF, set in the frame for `s` and cleared at the next stop. Zephyr's Cortex-A stub
steps by a breakpoint that matches any address but the PC's, which QEMU doesn't have ("address mismatch breakpoint types not
implemented"). So on Arm the stub puts breakpoints of its own where the instruction can go next, and takes them out at the next
stop, wherever that is. `kcore::gdbstub::arm::next_pcs` says where: after it, and for B, BL, BLX, BX, LDR into the PC, LDM and
POP with it, and data processing into it, by an immediate or a shifted register, where it branches to, by the registers and
memory as they are. A conditional one gets both; one that always branches, only its target. In Thumb state, which nothing the
kernel builds is in, only the next instruction is found, by its length, so a step of a Thumb branch runs on.
But GDB 17 never asks an Arm to step: it steps one by breakpoints of its own, `Z0` where its `arm_software_single_step` says
the instruction goes and then `vCont;c`, even with `vCont?` saying `s` is there. So on Arm what runs against GDB is that, by the
stub's `Z0` and `c`, and the stub's own step, for any other client, is *model*: `next_pcs` is held to hand-assembled
instructions on the host, and the stub's breakpoints for it to a model of a CPU.

**x86.** `__trap_common` sends vectors 1 and 3 from ring 0 to the stub, with the registers in GDB's i386 order just below its
frame: eax, ecx, edx, ebx, esp, ebp, esi, edi, eip, eflags, cs, ss, ds, es, fs and gs, which is what GDB's `g` has before the
x87's. ESP is as for a core dump (§7.54), just past the CPU's frame. Back from the stub, the general registers, EIP and EFLAGS are
put back as GDB left them, but only EFLAGS' status flags and TF: not IF, IOPL, NT or VM. The stack and segments stay. int3
leaves EIP after itself, which is what GDB expects of x86: it moves the PC back itself, and writes it with `G`. Breakpoints are
written to code that paging (§7.52) has made read-only to the kernel too, by WP, which is cleared for the write.

**Cortex-A.** `bkpt` is a prefetch abort whose IFSR says debug event, 0b00010. `__prefetch_abort_entry` looks at that first, on
ABT mode's scrap of stack, which the port now sets up with `GDBSTUB` as well as `MM`, and sends the kernel's to `__gdb_entry`;
a user thread's goes on to be a fault, as before. That `srs`es PC and CPSR onto the stack it came from and pushes r0 to r12, SP
and LR below them, which is GDB's order, then saves the FP registers as for any trap on `qemu_cortex_a15f`, whose stub may use
them. GDB's layout for Arm without a target description is r0 to r15, f0 to f7 and FPS, of the FPA, which nothing has, sent as
`x`s, then CPSR at 25: Zephyr's too. GDB may change the flags, Q and GE of CPSR, not its mode, masks or state; SP stays. GDB's
breakpoint is `bkpt #0`, and the one compiled in is `bkpt #1`, which the stub goes on from, so that both arches stop past the
breakpoint the image calls. Code is written with domain 0, which every mapping is in, made a manager's for the write,
then cleaned to the point of unification and the I-cache invalidated.

**Tests.** `tests/gdbstub:gdb`, on the five boards, with `gdb_peer.py` as its serial peer: QEMU's second `-serial` connects to
it, it gives the image to the host's GDB and passes every byte between QEMU and GDB, and keeps them in `gdbstub_rsp.log`. GDB
connects at the stop at boot, is refused address 0, sets a breakpoint on `gdbstub_target` and continues to it, and there reads
the PC, which has to be the function's, and the argument, from r0 on Arm and from the stack by ESP on x86, which has to be what
the image passed. It reads `GDBSTUB_VALUE` and writes it, steps an instruction, which has to end where GDB's own disassembly says
the next one is, then breaks on the function's return, found by disassembling the image beforehand, and steps that, which has to
end at the caller: on Arm a `pop {r11, pc}`, which GDB steps by a breakpoint where it loads the PC from. Then it continues, and the image has to
see what GDB wrote. `serial_peer.py`'s arguments may now name `{image}`, which the runner replaces with the image's path.

**Mutations**, in `gdbstub:`, fifteen: a wrong checksum accepted; a packet too long taken in part; a refused reply not sent
again; a breakpoint not restored; a step's breakpoints left in; a stop reported that nobody waits for; Arm's POP of the PC read a
word low, and a branch taken from the instruction rather than PC + 8, all caught by `kcore_gdbstub_test`. Then, by GDB on
QEMU: Arm's r0 and r1 swapped in the layout, and the compiled-in breakpoint not gone on from;
ia32's ESP without the CPU's frame, its EIP not put back as GDB left it, no TF for a step, and code written with WP still on;
and memory outside RAM read. All fifteen are caught. Arm's step by the stub's breakpoints never being put in survived the
test on QEMU, which is how GDB was found to step an Arm itself, and it's left out, as only the host tests could catch it. `reliability: coredump ia32's esp without the cpu's frame` now names the line after, as
the stub's frame has the same `leal` first.

**Not done.** Xtensa's stub, which Zephyr has for its SoCs: no GDB on this host has the dc233c's registers (§7.54), so there's
nothing to test it with. Hardware breakpoints and watchpoints, which QEMU models on x86 and Armv7 and could be added with
`Z1` to `Z4`. The R profile, which Zephyr hasn't tried either. Ctrl-C while the image runs, which would need the UART's
interrupt. A user thread's breakpoint, which is a fault, as before.

### 7.59 Memory protection, user mode and demand paging on Xtensa, by its MMU

Item 2b of `docs/ARCH_ALIGNMENT.md`: what Zephyr's `XTENSA_MMU` does, on `qemu_xtensa`, a dc233c on QEMU's `sim`. That core
has the MMU option at version 3, with four rings and 8-bit ASIDs (QEMU's `core-dc233c/core-isa.h`: `XCHAL_HAVE_PTP_MMU`,
`XCHAL_MMU_RINGS` 4, `XCHAL_HAVE_SPANNING_WAY`). §7.26 left it at reset, where way 6 of both TLBs maps all 4 GiB to itself, for
ring 0, readable, writable and executable. Now the kernel runs in ring 0 on page tables and user threads in ring 3.

| | State | Where |
|---|---|---|
| Zephyr's two levels, the kernel's map and one per domain, with the kernel's code read-only and its data not executable | *runs* | `kernel/kcore/src/xtensa_mmu.rs`, `drivers/src/memprot/xtensa_mmu.rs` |
| The TLB refilled from them by the hardware, through PTEVADDR, and the misses it can't refill resolved in the vectors | *runs* | `arch/xtensa/src/port.s` |
| Ring 3, `syscall`, and user faults ending the thread | *runs* | the same, and `arch/api`'s `xtensa_syscall.s` |
| A domain's ASID for ring 3 | *runs*, but adds nothing over the flush at each switch of maps: see below | `drivers/src/memprot/xtensa_mmu.rs` |
| `hermes::mm` and demand paging, accessed and dirty by faults | *runs* | the generic `memprot/mmu.rs` and `hermes::mm`, through this port's faults |
| Loaded modules | *absent*: nothing links an Xtensa module to be loaded anywhere | |
| Caching: write-back or write-through pages, Zephyr's `XTENSA_MMU_DOUBLE_MAP` | *absent*: every page bypasses the cache, as at reset | |

**Kconfig and the devicetree.** `XTENSA_MMU` in `arch/xtensa/Kconfig` `depends on DT_HAS_CDNS_XTENSA_MMU_ENABLED`, the board's
`chosen { hermes,memprot }` being a node of `cdns,xtensa-mmu`, and selects `CPU_HAS_MMU`, `MMU`, `ARCH_HAS_USERSPACE` and
`ARCH_HAS_DEMAND_PAGING`. Zephyr's `XTENSA_MMU_NUM_L2_TABLES` is what `MMU_TABLE_POOL` is for every MMU here, so it isn't added;
nor `XTENSA_MMU_DOUBLE_MAP`, `XTENSA_MMU_FLUSH_AUTOREFILL_DTLBS_ON_SWAP` or `PRIVILEGED_STACK_SIZE`, which would change nothing
built. PTEVADDR is Zephyr's default, 0x20000000.

**The tables.** An entry is 32 bits: the page in 31 to 12, the ring in 5 and 4, the attribute in 3 to 0, of which bit 0 is
executable and bit 1 writable, 2 and 3 the cache, and 12, 14 and 15 no access. So there is no NX bit as such, but code is
attribute 1 and data 2, and read-only data 0, which holds the kernel to them as much as user mode. Bits 11 to 6 are the
hardware's to ignore, and say what was asked for: writable, executable, user, device, accessed, dirty. The hardware reads
only L2 entries, so an L1 entry is always a table, and there are no blocks; RAM's 63 MiB take 16 L2 tables and an L1. An entry
of zeros is a readable kernel page of physical page 0, so `kcore::xtensa_mmu` hands the generic code entries with the ring and
bits 3 and 2 flipped: what the generic code calls nothing is ring 3 and attribute 12 to the hardware. `Format` got
`clear_table`, by default zeros, which this format fills with that, in place: by value, a 4 KiB `Table` was on the stack
of whatever made a domain's map, and that ran the idle thread's 2 KiB stack over in `tests/user`. Ring 3 rather than 0 for
nothing at all, because a user access to a ring-0 page is a privilege fault that doesn't say whether it was a write, and demand
paging has to know.

**Refills.** On a miss the hardware loads the entry at `PTEVADDR + (vaddr >> 10)`, a virtual address, but only if the TLB
already has that page of the window, without a refill of its own; otherwise it's a miss exception. Each L1 entry is the L2
entry that maps its region's page of the window to the region's L2 table, and DTLB way 7, one fixed entry of 4 KiB, maps the L1
table where the window would show it, at `PTEVADDR + (PTEVADDR >> 10)`. So the vector, on a miss, reads the L1 entry through way
7, and if it's a table loads from the entry's address, which `rsr ptevaddr` gives: that load refills the page of the window by
itself, through way 7, and the access, tried again, is refilled by the hardware. If the L1 entry is nothing, it's a fault.
That's Zephyr's scheme, in `RESOLVE_MISS`, on two registers, a0 in EXCSAVE1 and a2 in MISC0.

A miss in the exception mode, in a vector's own work, is a double exception, at a vector of its own, which resolves it as any
other with MISC1 and EXCSAVE2. It also overwrites EXCCAUSE and EXCVADDR, so the vectors put those in EXCSAVE3 and EXCSAVE4
before their first store to a stack, levels 3 and 4 having no interrupts enabled. And a vector that missed would miss again,
without end: the vectors are fetched at an alias, 0x30000000, a megabyte that ITLB and DTLB way 4 map for good to the megabyte
they're in, for ring 0, and jump out by register. Nothing in user mode reaches there, and nothing else is mapped there, so the
fixed entries can't hit alongside a refilled one, which would be a multi-hit exception. The kernel's own code can't be pinned
at its address that way: it's user code in every domain, ring 3 there.

Changing maps writes way 7 and empties the auto-refill ways, 0 to 3 of four entries each, of both TLBs, as what's there may be
from the last map, its pages of L2 tables included. That runs at the alias too. Run at its own address, the loop refilled its own
page part way through, from a page of the old tables it hadn't yet taken out, and left a ring-0 entry for the kernel's code in a
domain where it's ring 3: `tests/user_sync` found that, as an instruction fetch privilege fault in ring 3.

`init` moves VECBASE to the alias, takes way 6's entry for 0x20000000 to 0x3fffffff away from both TLBs, so the window and the
alias aren't mapped twice, builds the kernel's map and loads it, and then takes the rest of way 6. The next fetch misses, and the
vector resolves it.

**Rings and ASIDs.** RASID gives ring 0 ASID 1, as it must, ring 1 ASID 2 and ring 2 ASID 3, neither used, and ring 3 ASID 4
with no domain active, or 5 plus the domain's number. A domain's pages are ring 3, the kernel's ring 0, and ring 0 reaches both.
Maps are flushed at every switch anyway, as the pages of a domain's L2 tables are ring 0's and differ from the kernel's, so the
ASID only means that a ring-3 entry of another domain could never match if one were left. A mutation giving every domain the
same ASID would survive, so there isn't one.

**Ring 3.** A user thread runs with PS's RING 3 and UM set, so its exceptions come to the user vector, which takes the thread's
kernel stack from `hermes_xtensa_kernel_sp`, set by `set_kernel_stack` at each switch to a user thread and by `enter_user`, and
never reads through the user's a1. The frame is the kernel's, with EXCCAUSE and EXCVADDR added, 112 bytes. Whose an exception
was is what the saved PS's ring says. A system call is `syscall`, with the number in a2 and four arguments in a3 to a6, where
the call0 ABI has `hermes_syscall`'s own, and the result in a2; it runs with interrupts on, EPC1 moved past the 3-byte
instruction. There's no `asm!` on Xtensa, so `syscall()` in `arch/api` calls `hermes_xtensa_syscall`, two instructions in a
library of that crate's own, which a module would have a copy of. Any other exception from ring 3 goes to `hermes_user_fault`,
with EXCVADDR, or EPC for an illegal or privileged instruction or a division by zero. `enter_user` sets PS to ring 3 in the
exception mode first, so a miss on the way is a double exception, which leaves EPC1 alone, and clears every register.

**Paging.** The hardware sets no accessed or dirty bits, so a page that hasn't been used is attribute 12, and a clean one isn't
writable; `tests/mm:tracking` says so. Load, store and fetch prohibited (28, 29 and 20) from the kernel or ring 3 go to
`hermes_xtensa_page_fault`, always there, as `port.s` has no `cfg`, which with `DEMAND_PAGING` asks `hermes_page_fault` and
otherwise says no; a yes tries the access again. `invalidate_page` empties the auto-refill ways' slot for the page, in all four
ways: an entry of nothing is cached as well. A freed table flushes them all.

**Semihosting.** QEMU finds the memory a `simcall` names through the TLB as it stands, without a refill, so a buffer whose page
isn't there, nor its page of tables, is a call that writes nothing. `console_write` and `semihost_exec` read each buffer's first
and last byte just before.

**Modules** are *absent*: the loader needs an image linked to be put anywhere, by `-shared` or at zero with its relocations
kept, as `build/module.bzl` does with LLD's `--image-base`. Espressif's GNU ld, the only linker here for Xtensa, has no such
option, a shared link of this target wasn't tried, and `kcore::elf` has none of Xtensa's relocations, whose literal pools and
`l32r` would want more than the others' do. That's a port of its own. So `_NO_MODULE_BOARDS` in `build/registry.bzl` keeps
`qemu_xtensa` out of `PORT_BOARDS_WITH_MODULES` and `EVERY_BOARD_WITH_MODULES`, which `tests/loader` and the samples that load
modules now use, where they used the user-mode lists.

**Tests.** `XTENSA_MMU_BOARDS` puts `qemu_xtensa` in `PORT_BOARDS_WITH_USER_MODE` and `MMU_BOARDS`, so in `tests/user` (31
cases), `user_sync` (28), the four of `memprot`, the 14 of `mm` it can be in, `cache:user` and
`arch_conformance:syscall_interrupts`. The tests' assembly got Xtensa's lines through the port, as there's no `asm!`:
`hermes_xtensa_probe_syscall_on_stack`, a system call on a wild stack, after spinning for an interrupt to find it there;
`hermes_xtensa_probe_privileged`, which reads PS; and `hermes_xtensa_probe_dhi`, data invalidated, by its encoding, for
`cache:user` (`dhwbi` writes back first and is anyone's, as `clflush` is). `ret` is 0x000080 as code to plant, and
`movi a2, 42; ret` as code to map. `kcore::xtensa_mmu` has host tests: entries as the hardware reads them, by QEMU's rules,
for the kernel and a domain, and a window against the model. All 95 tests and samples on `qemu_xtensa` pass with the MMU on,
which every image of its now has: the 20 of `tests/kernel`, `arch_conformance`, `coredump:fault`, `semihost`, `timing`, `meta`,
the rest of `tests` and 21 samples, as before, and the new ones above. A miss is cheap enough not to show: `arch_conformance` takes about 250 of them, none of them double.

**Mutations.** Twelve `xtensa_mmu:` entries in `ci/mutation_test.py`, each caught: user code writable from ring 3, user data
executable, kernel pages in the user's ring, kernel data executable, kernel code writable, a clean page writable (by
`mm:tracking`), reset's identity map left in way 6, the auto-refill ways kept from the last map (by `user_sync`), a user fault
taken for the kernel's, user threads in ring 0, and user faults not paged (by `mm:paging_user`). The six `archs: xtensa:` ones of
§7.26 still apply to the new trap path and are caught. Two more survived and aren't in the list: EXCCAUSE read again where it's
saved, rather than from EXCSAVE3, as no test takes a fault in the vectors' own prologue whose miss is a double exception, and
every domain given the same ASID, as above. `docs/safety/fmea.toml` has seven of the twelve under FM-MPU-01, 02, 03, 05, 07 and
08.

**Limits.**
- Every page bypasses the cache, as at reset, so `CPU_HAS_DCACHE` stays unset, as before.
- No modules, as above.
- No SMP, which isn't written for Xtensa, though QEMU's machines take `-smp 4`, so `USERSPACE` with `SMP` doesn't arise. Core dumps (§7.54) are of kernel faults,
  as before: a user fault ends its thread, and a fault paging sees to returns.
- A `simcall` buffer of more than two pages may still find a page in the middle missing from the TLB.

### 7.60 User mode with several CPUs

Item 2i of `docs/ARCH_ALIGNMENT.md`: `USERSPACE` together with `SMP`, which Zephyr allows on arm64, x86_64 and RISC-V. *Runs* on
`qemu_arm64_smp` (the MMU), `qemu_x86_64_smp` (4-level paging) and `qemu_riscv64_smp` (each hart's PMP, in machine mode), and,
as it shares `memprot/mmu.rs` and cost nothing more, `qemu_cortex_a15_smp` (the short-descriptor MMU), all as `USER_SMP_BOARDS`.
`USERSPACE` no longer `depends on !SMP`, and is on by default there as everywhere else, so `LOADER` comes with it, and runs.

**Why it was refused.** §7.25 said: a domain's map and its active state are global, and changing a map another CPU is on needs
an interrupt that's waited for, for TLBs too; a PMP is per hart, with the same question. Trying it showed all of that, and
more:

- `domain`'s `active`, and the MMU drivers' in `memprot/mmu.rs`, were one each. A CPU taking up a thread of the domain another
  had just put in force skipped its own switch, and ran on whatever map it was on: the user tests faulted where they shouldn't,
  or didn't where they should.
- `update_domain` freed a domain's old tables once the CPU doing it was off them. Another CPU still on them was then walking
  tables that the pool could hand out again: `qemu_x86_64_smp` reset itself on a triple fault.
- A user fault ended the thread in one hold of the lock and switched away in another, so another CPU could find it finished,
  and start it again, on the stack this one was still on: the "a switch without the kernel lock held" assertion. It's one hold
  now, as `exit_with_code` already was.
- The loader's `unload` kills a module's thread and reaps its slot at once. On one CPU the thread is then off the CPU; on
  several it can still be in a system call on another, until that takes the interrupt `kill` sent, and it went on with a slot
  that had been cleared: "a system call from a thread with no domain". `reap` now waits until it's off every other CPU, as
  `Thread::abort` does.
- A thread on its way to ending itself, by a fault or `exit`, could be killed by another CPU first, and then end again,
  counting its domain's threads down twice: `destroy` found it "in use" for ever. `end_current` leaves a thread that's
  already ended as it is.

**Each CPU's domain.** `domain`'s table keeps which domain each CPU has in force, and the switch to a user thread compares
with this CPU's. The drivers keep theirs per CPU too, in `PUBLISHED`, apart from the pool's bookkeeping: what a CPU needs to
get onto the maps now in force (the kernel's root, each domain's, and which domain this CPU is in), as atomics, because
another CPU reads it without the lock. Nothing uses ASIDs or PCIDs, as before: a change of root flushes the TLB, on arm64 by
`tlbi vmalle1`, on x86 by writing CR3, so a CPU's domain switch is its own business, and every CPU flushes only its own TLB.

**The shootdown.** When the CPU holding the lock changes a domain, `domain::publish` has the driver build the new map (or, on a
PMP, publish the new regions), puts it in force on this CPU if this CPU is in it, and then `tell_others`: every other online
CPU whose domain it is, a thread of it running there in user mode, or making a system call, or a kernel thread there after one,
which leaves the map as it was, is sent an IPI and waited for. Each answers with `MemProtect::reload`, which puts in force for
its domain whatever is published now, or nothing if the domain has gone, and says so. Only then does `MemProtect::retire` free
the old tables, which `discard` had kept under an owner of their own, `OWNER_RETIRED`, rather than freeing. A domain destroyed
while a CPU still has it in force (a kernel thread there after one of its threads ended) goes the same way, and that CPU ends up
in none. `set_kernel_executable`, for a loaded driver, changes every map, so it tells every CPU, and with several CPUs the
old maps all stay until then, beside the new ones: the pool needs room for both. With one CPU, `discard` frees at once and
nothing is sent, as before.

This is Zephyr's `z_x86_tlb_ipi` and `arch_mem_domain_*` done on every CPU, in one place for every driver. Zephyr's arm64 uses
`TLBI ... IS`, which broadcasts, because it edits tables in place. Hermes never edits a table in use (§7.8): a change is a new
map, so what the other CPU needs is to be moved to it, which a broadcast can't do, and that move is what flushes. The order is
what makes it safe: published before asked, with a release that the answer's acquire pairs with; the answer after the new root
or the PMP entries are written, with the barriers `set_root` has; and freeing after every answer, still under the lock, so that
no table can be reused before then.

**Waiting with the lock held** is safe only if nothing the waited-for CPU needs is behind the lock or a masked interrupt. Two
places answer, so neither is:

| Where | Why |
|---|---|
| The start of `hermes_irq`, before the claim, and before anything takes the lock | Answering an IPI can't wait for the lock the asker holds |
| Each time round a spin for the kernel lock or a `SpinLock`: `kcore::spin`'s `lock_with`, and `smp::while_spinning` | A CPU spinning for the lock, interrupts masked, would never take the IPI. One spinning for a `SpinLock` whose holder is spinning for the kernel lock would wait on it too |

The second alone would do, as every interrupt takes the lock in `dispatch`, and answers while it spins for it there. The first is
the IPI's own answer, straight away, and doesn't depend on that.

**Stacks for traps and system calls** were already each CPU's. x86_64's RSP0 is in each CPU's own TSS (§7.25), and
`set_kernel_stack` writes this CPU's. On arm64 `SP_EL1` is each CPU's register, and on RISC-V `mscratch` each hart's, and the
switch swaps both with the thread, as it does `sp_svc` on 32-bit Arm. The interrupt stacks were an array already. Nothing
changed there; the user tests on four boards with four CPUs are what says so.

**The system call layer** needed nothing more. One lock for the whole kernel (§7.25) covers domains' regions, their handles and
their threads, so a check of a buffer, or the lookup of a handle, is as it was on one CPU. What was a window on one CPU is a
window on several: a buffer checked, then copied without the lock, can lose its region between the two, to another thread of
the domain. The kernel then reads or writes memory the domain no longer has, through the identity map that every root has for
the kernel, and doesn't fault. That was so already, from preemption between the two.

**MM and DEMAND_PAGING stayed `!SMP`** here, and are with it since §7.80, which did what this paragraph asks. Their window's tables are edited in place, where a page's entry is read and
written back while another CPU's MMU can be setting its accessed and dirty bits, so a write back would lose them, and a dirty
page could be evicted without being written out. That needs atomic swaps of entries in `kcore::pagetable`, a shootdown for
every map, unmap and change (TLBI IS on arm64; an IPI with `invlpg` on x86), and the paging code's faults made safe for two
CPUs faulting on one page. That's much more than this, so it's left. So are ASIDs and PCIDs, which would keep TLB entries across
switches.

**Tests.** `tests/user` and `tests/loader` (all of its targets) run on the four boards as well, with all four CPUs.
`tests/user_sync` goes by which thread runs first, by priority, which is only so on one, so there it's `user_sync_one_cpu`,
`MP_MAX_NUM_CPUS=1` on the same kernel, as `tests/smp`'s `*_one_cpu` targets are (§7.25). `tests/memprot` runs on
`qemu_arm64_smp`, `qemu_cortex_a15_smp` and `qemu_x86_64_smp` too; there's nothing for it on a PMP in machine mode.
`tests/user_smp`, on the four, pins threads to CPUs:

- two user threads of different domains, on CPUs 1 and 2, count in their own memory while CPU 0 watches both counts go up, so all
  three run at once; then each writes the other's, and is ended, faulting at exactly that address, while the other carries on;
- a thread on CPU 1 counts in a region that CPU 0 takes from its domain. When `remove_region` returns, the count must have
  stopped, and the thread end by a fault at that address, twenty times over: without the shootdown it would count on, on the
  old map;
- a thread on CPU 2 waits, then uses a region CPU 0 has just given its domain, which it must be able to, twenty times.

`tests/smp`, `tests/kernel` (as the `*_one_cpu` targets of `tests/smp`) and `tests/arch_conformance` still pass on the SMP
boards, now built with `USERSPACE` and `LOADER`, as do all 288 tests and samples on the four SMP boards (`can_ecu` and
`synth` failed once each under load, and then passed four times of four); `tests/user` still passes on every board it did.
`tests/loader` fails on `qemu_cortex_m3`, `m4`, `m4f` and `qemu_sifive_u` (`Domain(Hardware)`), as it does on the tree this
started from: that's not this.

**Mutations**, in `ci/mutation_test.py` as `user-smp:`: the shootdown not sent, on each of the three boards; a CPU's domain
switch recorded as CPU 0's in `domain`; a CPU's map recorded in the next CPU's slot in `mmu.rs`; a shootdown answered without
loading the new root; a hart answering with its old PMP entries; and a user fault ended in two holds of the lock. Seven
are caught, and the last wasn't when it was looked at again: the hold wasn't needed, and is gone (§7.82). The thread leaves
by the next lock taken, `hermes_pick_switch`'s own, whose `leave_if_ended` switches with it held. The safety case has them as `FM-MPU-09` and `FM-MPU-10`, for the new requirements `HRM-MPU-009` (domains stay apart
across CPUs) and `HRM-MPU-010` (a domain's change is in force on every CPU when it returns).

**What it costs when it's off.** Without `SMP`, `tell_others` and the shootdown are compiled out, `discard` frees at once as
before, and `reload` and `retire` are empty. What's left is `PUBLISHED`, a word for the kernel's root, one for each domain's and
one for the one CPU, written as the maps change.

**Not done.** `MM` and `DEMAND_PAGING` with `SMP`, as above: done since, in §7.80. ASIDs and PCIDs. SMEP, SMAP and PAN, as before (§ "Limits of user
mode and the loader").

### 7.61 Ethernet controllers: Intel's e1000e and igb, Cadence's GEM, SMSC's LAN9118, and a PTP hardware clock

Until this, the only Ethernet device was virtio-net (§7.27). Now there are four real controllers, each on QEMU's model of the
part, each off unless the devicetree enables its node, with a Kconfig symbol each:

| Part | QEMU | Boards | Kconfig | Compatible | Interrupt | Zephyr's |
|---|---|---|---|---|---|---|
| Intel 82574L | `-device e1000e` | `qemu_x86_64`, `qemu_x86`, `qemu_arm64`, `qemu_riscv64` (and `qemu_riscv32`, untried) | `ETH_E1000E`, `ETH_E1000E_PTP_CLOCK` | `intel,e1000e` | MSI-X, MSI or INTx | `eth_e1000`, for the older 82540EM, as `ETH_E1000` and `intel,e1000` |
| Intel 82576 | `-device igb` | The same | `ETH_IGB`, `ETH_IGB_PTP_CLOCK` | `intel,igb` | MSI-X, MSI or INTx | None; `eth_intel_igc` is the i225's |
| Cadence GEM | the machine's own | `qemu_sifive_u`, `qemu_zynq_a9`, `qemu_zcu102` | `ETH_XLNX_GEM` | `cdns,gem` | its line | `eth_xlnx_gem`, `xlnx,gem` |
| SMSC LAN9118 (the AN385's LAN9220) | the machine's own | `qemu_cortex_m3` | `ETH_SMSC911X` | `smsc,lan9220` | its line | `eth_smsc911x`, `smsc,lan9220` |

`qemu_x86` had no PCI before this: it has q35's ECAM now, its first 16 buses, mapped by its PAE tables with the regions placed.
Zephyr's GEM binding asks for a real board's clocks, PHY handle and buffer sizes; QEMU's model has no use for them, so `cdns,gem`
has what this driver uses: its registers, interrupt, an address in case it has none, and its PHY's address on its own MDIO.

**Where things are.** As virtio's are: everything that decides anything is in `kcore::ethernet` (`intel`, `gem`, `lan9118`), over
`Regs` and the `SharedMemory` that virtio's rings use, tested on the host against models of each part as QEMU has it (in
`kcore::ethernet::models`), which can be told to misbehave: lag behind with descriptors, split frames, set error bits, never come out
of reset, have no PHY, lose their link, fill up. `hermes_drivers::ethernet::{intel, gem, smsc911x}` find the part, place its PCI
regions where the devicetree says, route its interrupt and open its registers; `ethernet::dma` is one block of shared memory for all
three that DMA, whose cache maintenance is the kernel's (`hermes_dma_clean`). `kcore::pcie` gained `place_bar` and MSI and MSI-X's
capabilities, with tests on its model function.

**Rings.** Intel's: a ring each way, with a head the part moves and a tail the driver does; the 82574L's legacy descriptors, and the
82576's advanced ones, as QEMU's igb has no other (its `igb_rx_use_legacy_descriptor` is `false` and its legacy transmit a TODO).
32 receive and 16 transmit descriptors, each with its own 2 KiB buffer, and one always the driver's so that head meeting tail is only
ever empty. The GEM's: two-word descriptors with an ownership bit and no tail register, the same sizes in 1536-byte buffers. The
LAN9118 has no DMA: frames are written to and read from its FIFOs a word at a time, after command and status words. A frame is one
descriptor everywhere: one in pieces, or with an error the part reports, is thrown away whole, and a checksum the part checked being
wrong doesn't count, as the stack checks again.

**Interrupts.** Each driver's handler only reads and clears what its part says, and calls what `Ethernet::set_wake` was given, which
`hermes::net::attach_device` makes its thread's `kick`. The thread still looks every `CONFIG_NET_POLL_INTERVAL_MS`, so a lost
interrupt costs latency, not frames. On x86 the Intel parts interrupt by message to the local APIC, at the vector of the node's line:
MSI-X from vector 0 (the 82574L's IVAR has every cause sent there, and the 82576 in its default mode sends everything there itself),
or MSI, or INTx through the I/O APIC, as the node's `interrupt-mode` says, each falling back to the next the function has. Elsewhere
it's INTx, at the GIC or PLIC line the slot's INTA comes in at. `tests/net:slirp_*` checks that the interrupts came: 1191 to 2801 of
them in a run, by MSI-X, MSI and INTx, on `q35`.

**What QEMU's models do that a driver has to know.** Each of these was found by a test failing, or by reading QEMU 10.1's source
after one did, and none is in Zephyr's drivers, which haven't met these models:

- **The 82576 comes out of a software reset with its link down**, and only autonegotiating brings it up, which nothing starts: its
  reset values have no `STATUS.LU`, unlike the 82574L's, and its PHY's are reset too. So the driver restarts autonegotiation through
  MDIC, as Linux's igb asks its PHY to, when the link's down after reset; QEMU's link comes up half a second later.
- **The 82576 drops what overruns its ring; the 82574L and virtio-net hold QEMU back.** QEMU's network layer delivers a queue of
  frames without asking the device again in between, and stops only when the device's receive returns 0: e1000e's does when it's out
  of descriptors, and igb's raises `RXO` and drops it. A real controller drops too, so the driver is right as it is, but
  `net_peer.RawPeer` assumed a link that loses nothing after its burst of 3,000 malformed frames, and sent its last datagram once.
  It now paces that burst by the image itself: every 16 frames, fewer than any ring holds, it waits for the echo of a
  datagram sent after them (a fixed pause, tried first, was overrun by host stalls, 1 run in 10 of `raw_igb_qemu_arm64`), and
  asks for the last one until it's answered. The flood after it is for overrunning, and is run as before.
- **QEMU's GEM keeps a copy of the receive descriptor it's at**, and only reads it again after taking a frame, or when `NWCTRL` is
  written with receiving on. One it found taken stays taken to it, as "buffer not available", however many are given back. The driver
  writes `NWCTRL` again when it's given back what was waited for, as Linux's macb does on that interrupt; the model does the same, and
  the test that fills its ring fails without it.
- **QEMU's ZynqMP GEM has two queues each way and sends from both**, from wherever their pointers are, which is address 0 after
  reset. Every queue past the first that `DESCONF6` says there is gets a descriptor of its own that's always used and owned.
- **The LAN9118's interrupt is active low until it's told otherwise**, which an NVIC takes as asserted from boot: the kernel masked
  line 13 as nobody's before the driver had started. It starts at `PreKernel1` now, before interrupts are on.
- **Writing TIMINCA moves SYSTIM the wrong way.** QEMU's `e1000x_set_timinca` keeps SYSTIM continuous by adding
  `(new − old) × t / 16` to its offset, where it should take that away, so SYSTIM jumps by twice the change of rate times all of the
  virtual time since QEMU started: 18 ms for a change of 150 ppm a minute in. It's still so on QEMU's master. A clock whose counter
  jumps makes PTP's measurements across a change of rate meaningless, and the port's timers with them: the first runs went from
  SLAVE to MASTER every few seconds with negative path delays. The node's `hermes,systim-jumps-on-timinca` has the driver read
  SYSTIM just before each write, just after, and once more, and take the jump, less the reads' spacing, out of the counter itself;
  `tests/net:ptp_clock` then sees a rate of +200 ppm as +199.8 to +200.1 ppm, and −300 as −300.0 to −300.2, on both parts and both
  boards. A frame stamped before the write and read after it is out by the jump: it would have to arrive in the microseconds between
  the servo deciding and the write.
- **Writing SYSTIM does nothing in QEMU**, as each read works it out afresh. The time is set and stepped as an offset to SYSTIM in
  software, as Linux's timecounter does for this part; only the rate is the hardware's.
- **RXSATRL and RXSATRH don't hold the source and sequence ID** they're meant to: QEMU reads them through a C struct with padding
  in it, so they're other bytes of the header. Which frame a receive timestamp belongs to is the descriptor's `TS` bit, which is right.

**What QEMU timestamps, and so what "hardware timestamps" means here.** igb: a frame sent with `TSTAMP` in its descriptor, when
`TSYNCTXCTL` is on and nothing's latched, at the moment its TDT write is handled, which on TCG is the guest's write itself. A frame
received only if it's PTP version 2 on Ethernet, by an EtherType `ETQF` filters with its 1588 bit, whose first header byte
(transportSpecific and messageType) is what `TSYNCRXCFG` says, when nothing's latched: never in UDP, and one kind of message at a
time. e1000e: SYSTIM and TIMINCA, and no timestamps either way (`e1000e_wrn_no_ts_support`). In both, SYSTIM is QEMU's virtual
clock, so a timestamp is when QEMU's model handled the frame, which takes out the guest's poll latency on arrival and nothing else:
it's not a PHY's. Which one kind igb watches for is `kcore::ptp::transport::stamp_kind`'s: a Pdelay_Resp just after a Pdelay_Req
has gone, a Sync while following a master, and otherwise what a master's asked for. What isn't stamped by the part is stamped in
software, by the same clock.

**A PTP hardware clock.** `hermes_drivers::ptp_clock::PtpClock` is Zephyr's class: `get`, `set`, `adjust`, `adjust_rate` in scaled
parts per million (Zephyr's newest, from `5a9b7ad8352`, which deprecates the ratio) and the ratio's `rate_adjust` on top of it,
with Zephyr's own conversions. A clock also has the counter its timestamps are in, `local`, which steps never move. A device has
one through `Ethernet::ptp_clock`, as Zephyr's `net_eth_get_ptp_clock`. SYSTIM counts 2^-19 ns with Linux's TIMINCA for the part,
so its rate goes in steps of 2^-23, 0.12 ppm, and it wraps every 9.8 hours, which reads near each other count across. With
`CONFIG_NET_PKT_TIMESTAMP` (Zephyr's name), `hermes::ptp_clock` is the first ready device's clock rather than the software one, and
`kcore::ptp::port` takes it through `kcore::ptp::clock::Clock`, which `SoftClock` is too; `hermes::ptp` then uses the device's
timestamps wherever it has them.

**Against ptp4l.** `samples/ptp`'s `ptp_igb` and `gptp_igb` are its `ptp` and `gptp` with the 82576 as `eth0`, the clock its SYSTIM,
and the same `ptp4l`s on the tap device (§7.42): the image follows the first, starting 150 ppm fast by TIMINCA, and serves time to
the second, which measures it. In one afternoon's runs, with virtio-net beside them as a baseline:

| Board | Device, profile | 150 ppm found as | `ptp4l`'s offset of the image, median | Worst | Path delay, median | The part's stamps, in / out |
|---|---|---|---|---|---|---|
| `qemu_x86_64` | igb, UDP, E2E | +147.8 ppm | −85.0 µs | −121 µs | 43 µs | 0 / 594 |
| `qemu_x86_64` | igb, gPTP | +152.9 ppm | −72.2 µs | −124 µs | 17 µs | 383 / 262 |
| `qemu_arm64` | igb, UDP, E2E | +131.1 ppm | −9.4 µs | −26 µs | 57 µs | 0 / 600 |
| `qemu_arm64` | igb, gPTP | +151.2 ppm | −56.7 µs | −96 µs | 16 µs | 396 / 264 |
| `qemu_x86_64` | virtio-net, UDP, E2E | +155.2 ppm | −93.5 µs | +168 µs | 69 µs | |
| `qemu_x86_64` | virtio-net, gPTP | +160.1 ppm | +93.1 µs | +320 µs | 54 µs | |

What's plain is the path delay `ptp4l` measures to the image on gPTP, where both of a Pdelay's arrivals are the part's: 16 µs rather
than 54, as the image's stamps no longer wait for its thread to look. The offsets aren't better in any way these runs can tell from
QEMU and the host: `ptp4l`'s own timestamps are software's, and the offsets lean one way by tens of microseconds, which is the
asymmetry of stamping at QEMU's model on one side and in Linux's tap driver on the other. These are QEMU's numbers, not a board's.

**More than one interface.** The stack had room for `NET_IF_MAX_COUNT` interfaces from the start (§7.27); what an image lacked was a
second kind of controller. `tests/net:two_nics` has the 82574L as `eth0` on one slirp network and virtio-net as `eth1` on another,
on `qemu_x86_64` and `qemu_arm64`: each gets its own address by DHCP, each gateway's pinged, and is found on its own interface only.

**Tests.**

| Test | Boards | The far end |
|---|---|---|
| `kcore::ethernet` | The host | Models of the 82574L, 82576, GEM and LAN9118 as QEMU has them, misbehaving as above: rings round many times, rings full, frames split or with errors, buffers too small, stale timestamps, TIMINCA's jump, SYSTIM's wrap |
| `kcore::pcie` | The host | Its model function, with MSI and MSI-X capabilities |
| `//tests/net:slirp_e1000e`, `slirp_igb` | `qemu_x86_64`, `qemu_x86`, `qemu_arm64`, `qemu_riscv64` | All of §7.27's slirp test: DHCP, ICMP, TCP a megabyte each way and both at once, UDP fragmented, IPv6, a flood |
| `//tests/net:raw_e1000e`, `raw_igb` | The same | `RawPeer`: frames written by hand, thousands malformed, and a flood |
| `//tests/net:slirp_e1000e_msi`, `slirp_e1000e_intx`, `slirp_igb_intx` | `qemu_x86_64` | The same as `slirp`, by MSI and by INTx through the I/O APIC |
| `//tests/net:slirp_gem`, `raw_gem` | `qemu_sifive_u`, `qemu_zynq_a9`, `qemu_zcu102` | The same |
| `//tests/net:slirp_lan9118`, `raw_lan9118` | `qemu_cortex_m3` | The same: a Cortex-M board's own networking |
| `//tests/net:two_nics` | `qemu_x86_64`, `qemu_arm64` | Two slirp networks at once |
| `//tests/net:ptp_clock_e1000e`, `ptp_clock_igb` | `qemu_x86_64`, `qemu_arm64` | The system timer: set, stepped, slewed in scaled ppm and by ratio, refused past 1000 ppm, and the counter not moved by a change of rate |
| `//samples/ptp:ptp_igb`, `gptp_igb` | `qemu_x86_64`, `qemu_arm64` | linuxptp's `ptp4l`, as in §7.42 |

`ci/mutation_test.py eth:` breaks 30 of these protections, each of which a test then has to catch.

**What each thing is, by the rules of `docs/ZEPHYR_PORT.md`.**

- *Runs*: the four drivers, on the boards above, through the whole of `tests/net`'s slirp and raw tests; MSI-X, MSI and INTx on
  `q35`, INTx on `virt`; the 82574L's address from receive address 0, which QEMU fills from its EEPROM; SYSTIM as a PTP hardware
  clock on both Intel parts; the 82576's timestamps for PTP, against `ptp4l`, on Ethernet both ways and in UDP on the way out; two
  different controllers in one image.
- *Model*: the 82574L's address from the EEPROM itself, by EERD, as QEMU always has receive address 0 loaded; a PHY that doesn't answer;
  `qemu_riscv32`'s nodes, which no test runs; the GEM's and LAN9118's links going down; frames in pieces and with errors, which
  none of QEMU's models make.
- *Absent*: checksum offload, segmentation offload, VLANs, more than one queue, jumbo frames, multicast filters (every multicast frame
  comes in, as nothing here joins groups), Wake-on-LAN, power management, flow control, and a real PHY's management. Timestamps on
  the GEM, whose QEMU model has none. MSI on `virt`: there's no ITS or IMSIC driver for a message to go to. PTP and the IP stack
  running side by side on two of these in one image, which nothing has tried. The Zynq-7000's second GEM and the ZynqMP's other
  three.

### 7.62 Real boards on QEMU

§7.47 brought real boards in by Renode, which models SoCs. QEMU models a few whole boards too, not only the idealised
machines the `qemu_*` boards run on: an STM32L475 Discovery kit with the L4's clock tree, an STM32VLDISCOVERY, an Olimex
STM32-H405, a MAX78000FTHR, Arm's MPS2 FPGA images and the Raspberry Pi 4B. Each board here is Zephyr's, by its name,
its SoC's Kconfig symbols and its devicetree's compatibles, built for the board's own addresses and peripherals, and run on
QEMU's model of it. Before any driver was written, each machine's `info mtree` and `info qtree` and its source in QEMU 10.1
said what it really models, and what it leaves as an `unimplemented-device` that reads zero and ignores writes.

| Board (Zephyr's) | SoC, `BOARD_`/`SOC_` | QEMU machine | Console | Timer | State |
|---|---|---|---|---|---|
| `disco_l475_iot1` | STM32L475VG, `SOC_STM32L475XX` | `b-l475e-iot01a` | USART1, PB6/PB7, L4 layout | SysTick at 80 MHz, from the PLL | runs |
| `olimex_stm32_h405` | STM32F405RG, `SOC_STM32F405XX` | `olimex-stm32-h405` | USART2, PA2/PA3, QEMU's second serial port | SysTick at 168 MHz | runs |
| `stm32vl_disco` | STM32F100RB, `SOC_STM32F100XB`, 8 KiB of SRAM | `stm32vldiscovery` | USART1, PA9/PA10 | SysTick at 24 MHz | runs, what fits |
| `mps2_an385` | `SOC_AN385` | `mps2-an385` | CMSDK UART0 | SysTick at 25 MHz | runs |
| `mps2_an521_cpu0` | `SOC_AN521_CPU0` | `mps2-an521` | CMSDK UART0, Secure | SysTick at 20 MHz | runs |
| `max78000fthr` (`/max78000/m4`) | MAX78000, `SOC_MAX78000_M4` | `max78000fthr` | UART0, P0.0/P0.1 | SysTick at 60 MHz, the ISO's | runs |
| `rpi_4b` | BCM2711, `SOC_BCM2711` | `raspi4b` | UART1, the mini UART, QEMU's second serial port | the generic timer | runs |

**What QEMU models of each.**

- `b-l475e-iot01a` is the most complete: RCC as a clock tree, with MSI, HSI, HSE and PLL, ready bits that follow the enables,
  SYSCLK's mux and SWS, AHB and APB prescalers, and the Cortex-M's clock and reference clock fed from it; the L4's USARTs in their
  own layout; GPIO, EXTI and SYSCFG. Each USART's interrupt goes through EXTI's direct lines (26 for USART1), unmasked from reset,
  to the NVIC line it has on the chip. FLASH, the timers, LPTIM, DMA and the rest are unimplemented.
- `olimex-stm32-h405` and `stm32vldiscovery` are the F2 family's USART (the F1's and F4's layout), SPI, ADC and, on the F405, timers,
  SYSCFG and EXTI. Their SYSCLK is fixed by the machine, at 168 and 24 MHz. The F405's `stm32.rcc` keeps what's written and has
  only its enables do anything; the F100 has no RCC at all, and reading it gives zero. GPIO is unimplemented on both.
- `max78000fthr` is GCR, the UARTs, the AES block, the TRNG and the instruction caches, at a fixed 60 MHz. The timers, GPIO and
  the watchdog are unimplemented. Its RISC-V core isn't modelled. Nor is the chip's ROM, which starts what's in flash with VTOR
  at 0x10000000: QEMU's VTOR starts at 0, where nothing is, and the CPU locks up reading its first vector. So the registry
  gives the board `-global armv7m.init-nsvtor=0x10000000`, which is where the ROM leaves it.
- `mps2-an385` and `mps2-an521` are what `qemu_cortex_m3` and `qemu_cortex_m33` (on AN505) already run on; `raspi4b` is
  `qemu_cortex_a72`'s.

**The L4's USART.** `serial/stm32_usart.rs` now has two layouts, chosen by the SoC's series, as Zephyr's `uart_stm32` gets them
from ST's LL headers. The L4's, as the F7's and every later series', has a register each for the status, for clearing it, for
receiving and for sending, at other offsets, and CR1's UE at bit 0, not 13; the bits of the status and the other enables are
where they were. An error is cleared by writing its bit to ICR, not by reading the data after the status, and until it is, an
overrun keeps RXNEIE's interrupt raised, which QEMU's model does too. After TE and RE are set the driver waits for TEACK and
REACK, as Zephyr's does on the series that have them. `UART_STM32` now depends on any of `SOC_SERIES_STM32F1X`, `F4X` and `L4X`.

**The L4's clock tree, which runs.** Zephyr's board takes SYSCLK to 80 MHz on the PLL from the 16 MHz HSI, M 1, N 20, R 4, and
so does this one: `soc/stm32.rs`'s `early_init`, behind `CLOCK_STM32_SYSCLK_PLL`, which is on when the devicetree has an
`st,stm32l4-pll-clock` node, as Zephyr's `clock_control_stm32` decides from the devicetree. It turns the HSI on and waits for
HSIRDY, gives flash its wait states first, sets PLLCFGR with PLLREN while the PLL is off, waits for PLLRDY, and moves SW to the PLL
with the prescalers undivided, waiting for SWS to say so. `kcore::stm32_clock` has the arithmetic: the PLL's output, with the
reference manual's ranges for M, N, R, the VCO's input and output and the 80 MHz ceiling; PLLCFGR's fields; and flash's wait
states for the range-1 voltage reset leaves. Both are checked as the image builds: a PLL that doesn't make the `rcc` node's
`clock-frequency`, or whose source isn't `clk_hsi`, doesn't build. It runs from `hermes_drivers::soc::early_init`, which the
kernel now calls before the console, as Zephyr's `soc_early_init_hook`. QEMU's SysTick counts at whatever its RCC model says HCLK
is, so if the PLL weren't taken, SysTick would count at MSI's 4 MHz while the devicetree says 80: which `host_rate` catches.

**Clocks QEMU fixes.** On the F405, the F100 and the MAX78000, QEMU's machine runs at one rate from reset, and its RCC or GCR can't
say a PLL is ready: the F405's never sets a ready bit, and the F100's reads zero. Code that waits for a PLL, as Zephyr's does,
would wait for ever there, so none is written. The devicetrees say the rate QEMU runs at, which for the F405 and F100 is also what
Zephyr's boards set the PLL to (168 and 24 MHz); on the boards themselves, without that set-up, they'd still be on their HSI, at
16 and 8 MHz, and time would go 10.5 and 3 times too slowly. The MAX78000's 60 MHz is the ISO that reset leaves it on, which is
right on the board too; Zephyr's board moves it to the 100 MHz IPO, which QEMU's GCR can't.

**F1 pins.** The F1's GPIO has no alternate function numbers: CRL and CRH have four bits a pin, a mode and a configuration, and a
pin belongs to a peripheral by being an output the peripheral drives or an input it reads. So on `SOC_SERIES_STM32F1X`, `pinmux`'s
third number is 1 for an output at 50 MHz, alternate push-pull, and 0 for a floating input, as Zephyr's F1 pinctrl's ALTERNATE and
INPUT; and the ports' clocks start at bit 2 of APB2ENR. QEMU has no F1 GPIO, so this is written as the manual says and unchecked.

**MAX32.** `serial/max32_uart.rs` (`UART_MAX32`, on `adi,max32-uart`) and `soc/max32.rs` (`SOC_FAMILY_MAX32`): the UART's clock
gate in GCR's PCLKDIS0, cleared to turn it on, and its pins onto AF1 by EN0, EN1 and EN2's CLR and SET registers; its divider,
8-bit frames, a receive threshold of one byte and the baud clock enabled, waited for by BCLKRDY. RX_THD, the receive interrupt,
is a flag that stays set until it's written, whatever the FIFO holds, so `poll_in` clears the receive flags before it looks at the
FIFO: a byte that comes after the look sets them again. The MAX32's errors are of the FIFO, not of a byte, so they're cleared and
what's there is kept. QEMU models no MAX32 timer, so the timer is SysTick, as on any Cortex-M; `TMR` is absent.

**MPS2.** Hermes's `qemu_cortex_m3` was always an MPS2 with AN385, at its addresses, with its CMSDK UARTs, timers and FPGA I/O:
Zephyr's `qemu_cortex_m3` is a Stellaris LM3S6965 (`lm3s6965evb`). So `mps2_an385` is the
same devicetree, by `#include`, with Zephyr's board and SoC symbols, `BOARD_MPS2_AN385`, `SOC_AN385` and `SOC_SERIES_MPS2`, and
the real boards' tests. `qemu_cortex_m3` stays, as hundreds of tests name it. `mps2_an521_cpu0` is the first CPU of AN521's
SSE-200 in Secure state: what it sees is what AN505's one CPU does, at the same addresses (QEMU's `mps2-tz.c` gives AN521 AN505's
RAM and peripheral maps, and Zephyr's devicetrees agree), so its devicetree is `qemu_cortex_m33`'s; the second CPU is held by the
SSE-200's CPUWAIT. Nothing is new in either but which board it says it is, and that it runs the real boards' set on QEMU's
`mps2-an521`, which no board did.

**Raspberry Pi 4B.** `qemu_cortex_a72` runs on `raspi4b` with its console on the PL011. Zephyr's `rpi_4b` has its console on UART1,
the mini UART, a 16550 with its registers four bytes apart, and its RAM from 0x200000, above what the VideoCore keeps: so does
`rpi_4b`, by the `ns16550` driver with `UART_NS16550_REG_SHIFT=2`, on QEMU's `bcm2835_aux` model, QEMU's second serial port. One
CPU runs; the others stay in the spin table, as QEMU's boot code and the board's firmware leave them. The mini UART's baud rate
is the firmware's, set from the board's `config.txt`, which neither Hermes nor Zephyr's driver changes.

**The host's clock.** `tests/timing:host_rate` is `emulator_rate` for QEMU: the kernel's clock across a 2-second sleep against
semihosting's `SYS_ELAPSED`, which QEMU answers from the host's monotonic clock in nanoseconds (`SYS_TICKFREQ` says so). Without
`-icount`, QEMU's virtual clock, which its SysTick counts by at the rate its model of the clock tree gives, is the host's while the
machine runs, so a kernel that keeps the host's time keeps the board's as far as QEMU goes. Each reading of the kernel's clock is
bracketed by two of the host's, and a bracket wider than 2 ms, a host stall, is read again; the two may differ by 1% and both
brackets. They agree to a few hundred microseconds. It runs on every board in `QEMU_REAL_BOARDS`.

**What runs where.** `QEMU_REAL_BOARDS` in the registry, out of `EVERY_BOARD` and `PORT_BOARDS` as `RENODE_BOARDS` are, and
`REAL_BOARDS`, `REAL_ARM32_M_BOARDS` and `REAL_BOARDS_WITH_RAM`, Renode's and QEMU's together, replace the `RENODE_*` lists in every
test and sample that named them, but `emulator_rate`. So each board runs `smoke`, `arch_conformance`, the eight meta-tests of
failure, the kernel's `threads`, `slice`, the five of `sched`, `sync`, `sync_primitives`, `workq`, `irq_shared`, `irq_storm`,
`single` and `sync_single`, `timing`'s `tickless`, `tickful`, `latency`, `latency_realtime`, `micros`, `nesting` and
`timer_limit`, `host_rate`, `samples/hello_world` and `samples/shell`; the Cortex-M ones `irq_priority`. Not `long` or `rate`.
`disco_l475_iot1` not `sync_primitives`: QEMU gives it SRAM1's 96 KiB at `0x20000000` and SRAM2 apart at `0x10000000`, not the
alias that would make them one, and the test's nine 4 KiB worker stacks with the 16 KiB main stack leave the interrupt stack 304
bytes short. The merge's first full run found it; the branch's own runs had not built that image.
`stm32vl_disco`'s 8 KiB, with 8 threads, 768-byte boot, interrupt and work queue stacks and 64 bytes kept across a reset (defaults
in `boards/Kconfig` ahead of `kernel/Kconfig`'s, as a Zephyr board's `Kconfig.defconfig` has them, since a defconfig's would be an
error in an image without threads, which hasn't those symbols), holds
`smoke`, `hello_world`, `irq_storm`, `host_rate` and the meta-tests but `stack_overflow` (there's no MPU to guard with), and no
more: the rest's own threads' stacks don't fit, by 0.1 to 6 KiB. So it's `TINY_RAM_BOARDS`, out of `REAL_BOARDS`, and named by
those, and out of C's boards. All 300 runs on the seven pass: 119 on the three STM32s first, then 181 with the others. On the way:

- `tickless` allowed 4 interrupts in an idle second and 3 in a 300 ms wait, which is SysTick's reloads, every 2^24 counts, at up to
  32 MHz. At 80 MHz that's five reloads a second and at 168 MHz ten, and both boards saw 7 and 12. The bound is now worked out
  from the counter's rate on SysTick, with the old numbers as its floor, so it's no looser on the boards that had it.
- `max78000fthr` locked up on its first vector: see QEMU's VTOR above.
- `threads:equal_priorities_alternate_on_yield` failed once on `olimex_stm32_h405` under the full batch's load and passed 20 runs
  of 20 alone, and again in the second batch. It wasn't found out; it hasn't been seen again.

`host_rate` finds the kernel's clock and the host's agreeing to between 50 and 400 microseconds in two seconds, on all seven.

**Not done, and why.**

- `mps3/an524`: Zephyr has no board for it, so there's no name or devicetree to follow.
- `v2m_musca_b1`: QEMU's `musca-b1` boots from QSPI at 0x10000000, as the board's DAPLink firmware does, and its comment says so;
  Zephyr's board is built for the eFlash at 0x1A000000, which QEMU can't start from. A Hermes board built for QSPI would be a
  board Zephyr hasn't got. Left for later.
- `imx8mp_evk`: an i.MX 8M Plus's UART, GPT and a GICv3 with an A53, three drivers Hermes hasn't got. Left for later, for time.
- The F1 and F4 PLLs, as above; LPTIM1, which is Zephyr's system timer on `disco_l475_iot1`, and the MAX32's TMR, which QEMU
  doesn't model; GPIO and EXTI drivers for the L4, which QEMU does model, as nothing in this set needs them; Zephyr's
  `max78000fthr/max78000/rv32`, as QEMU has no RISC-V core there.

**What mutations found.** `ci/mutation_test.py qemuboards:` has 16, and each is caught: the L4 USART enabled at the F4's bit,
which QEMU's model still sends by but won't receive by; its receive interrupt never on; SYSCLK never moved onto the PLL; the SoC's
early set-up never called; SysTick's rate in the devicetree as reset's MSI, the F405's and F100's HSI, and the MAX78000's IPO, each
by `host_rate`; PLLR encoded as its divider; the VCO allowed past 344 MHz; flash's wait states one short; the H405's and the Pi's
consoles on QEMU's first serial port; and the MAX32's receive flags never cleared, its baud clock never on and its receive interrupt
never on. One survived at first, the VCO's ceiling, as no case had a VCO too fast with everything else in range: there's one now.
Not kept, as no test on QEMU can catch them: the L4's TEACK and REACK not waited for, which QEMU sets at once; the L4's errors not
cleared by ICR, as QEMU's USART never overruns from its chardev, which waits for RXNE to clear; and the F1's pins, the MAX32's pins
and flash's ACR, which QEMU doesn't model.

### 7.63 Nested interrupts on RISC-V and the GIC ports

Until this, only Cortex-M nested: its NVIC preempts a handler with anything more urgent by itself. Every other port ran a
handler masked to its end (§7.1). Now `NESTED_INTERRUPTS` lets a more urgent line into a running handler on RISC-V, by the
PLIC's threshold, as Zephyr's new `RISCV_NESTED_INTERRUPTS`, and on every GIC port, v1, v2 and v3, AArch64 and Cortex-A/R,
by the GIC's running priority, as Zephyr's arm64 and Cortex-A/R always do. It's off unless asked.

**Symbols.** Zephyr's three RISC-V ones: `RISCV_HAS_NESTED_INTERRUPTS`, selected by `INTC_PLIC`, and
`RISCV_NESTED_INTERRUPTS`, which asks, and selects the generic `NESTED_INTERRUPTS`. That's Zephyr's IA-32 name, where it's
on by default; here it's the kernel's switch, prompted on the GIC ports, and it `depends on` the hidden
`ARCH_HAS_NESTED_INTERRUPTS`, which `RISCV_HAS_NESTED_INTERRUPTS` and the two GIC drivers select. Zephyr's
`RISCV_HAS_CUSTOM_NESTED_INTERRUPTS`, for a SoC's own controller to bring assembler macros, is *absent*: no SoC here has one
(no CLIC on QEMU), so the symbol would build nothing.

**How a handler is let in.** The kernel's `hermes_irq` claims the line as before, then, with the symbol, calls the
controller's new `Controller::nest_enter(line)`, enables interrupts, runs the handlers, masks them again, calls
`nest_exit` with what `nest_enter` returned, and only then completes the line. All of the CPU's state, its `mepc`,
`mstatus`, `mcause` and the rest, is already in the trap frame each trap pushes, on whatever stack it came on, so a nested
trap saves its own. What each port's entry needed was one thing: a trap taken on the interrupt stack stays on it, rather than
starting again at its top on top of the handler it interrupted. The frame is on this CPU's interrupt stack if it's below the
top by less than `ISR_STACK_SIZE`; then `sp` goes on from the frame. That's four instructions on RISC-V, a `csel` on
AArch64, and a `movlo` on Cortex-A/R, where `hermes_irq` is then called aligned, as a nested trap leaves the stack 4-aligned.
Cortex-A/R's entry moves straight to SVC mode with `srs`, so IRQ mode's own registers are free again, and the outer
handler's `lr_svc` is in its frame.

**Rescheduling** stays at the end of the outermost handler alone: `hermes_irq_exit` already switched only when `in_isr()` was
false, and the per-CPU count `hermes_irq` keeps is still above 0 at the end of a nested one. The kernel's lock masks every
interrupt as before, so the timer's handler, which holds it throughout, is never interrupted; neither is any critical section.

**RISC-V.** The PLIC lets a source through only above its context's threshold, so a handler's bar is its line's PLIC
priority, written to the threshold. The mode's software and timer interrupts have no priority in hardware. Zephyr ranks those
by their number, MEI over MSI over MTI, and masks the lower ones in `mie`; that would keep the timer out of a software
interrupt's handler, which `tests/timing:nesting` asks for. Here each keeps the priority it was enabled with, as every line
has one, and is masked in `mie` (or `sie`) while it isn't above the bar: its own line always, and so a line raised again in
its own handler waits. `nest_enter` raises the bar and `nest_exit` puts the outer one back, recomputing the bits from what's
enabled rather than restoring saved ones, so a line enabled or disabled meanwhile ends up as asked. With several harts the
software interrupt carries the IPI too, and is held off for the less urgent of the two; only the first hart has the PLIC's
sources, and only it writes the threshold.

That needed one change of meaning: the kernel's priority 0 is the most urgent everywhere, NVIC and GIC alike, and a PLIC's most
urgent is its highest, with 0 meaning never. The PLIC driver wrote the kernel's priority straight in, so it ran the other way.
It now writes `max - min(p, max - 1)`, with `max` the binding's new `riscv,max-priority` (Zephyr's, default 7): 0 is 7, and 6
and on are 1. Every devicetree here gives `HERMES_IRQ_PRIO_DEFAULT`, so nothing that ran changes order.

S-mode is the same code with `sie` and the S context, so the three supervisor boards have it too. Zephyr's PLIC selects
`RISCV_HAS_NESTED_INTERRUPTS` only in M-mode.

**GIC.** The GIC holds off what isn't more urgent than its running priority by itself, and priority drops at the EOI that
`complete` writes, after the handler. The binary point is set to its least, so every bit of the kernel's priorities, 16 apart,
counts for preemption. GICv2 with several CPUs remembers which CPU an SGI came from, from claim to EOI, in one word per CPU,
which a nested claim would replace: its `nest_enter` returns it and `nest_exit` puts it back. Not on AArch64 with FP
(`qemu_arm64_fp`): there a handler's FP registers are nobody's, as it "can't be interrupted" (`__fp_take`), and a nested
handler would take them. The GIC drivers don't select the symbol there, and the port refuses to build with both. BCM2836
(`qemu_raspi3b`) has no priorities, and stays masked.

**Tests.** `tests/timing:nesting` now asserts that the timer gets into a least urgent handler exactly where interrupts nest,
and runs as before, plus `nesting_riscv` on the 10 RISC-V boards (`RISCV_NESTED_BOARDS`: M-mode, S-mode, RV32E, FP, the
hypervisor board, `sifive_u`, `sifive_e` and Renode's HiFive1), `nesting_gic` on the 16 GIC boards, and `nesting_smp` and
`nesting_gic_smp` on the three SMP boards, pinned to the first CPU, which takes the timer. `tests/irq:nesting` raises a second
line from a handler: the Goldfish RTC's alarm set in the past, a PLIC source, on `virt`; SGI 2 to itself on a GIC; another
NVIC line on Cortex-M, which checks the test against hardware that nests by itself. It holds:

- a more urgent line gets in, each way round (local inside external and the reverse, on RISC-V), two deep;
- a less urgent line, and one of the same priority, wait for the handler's end;
- a line raised again in its own handler, five times, waits each time: one deep, never six;
- a thread a nested handler wakes, more urgent than the one interrupted, hasn't run when the outer handler ends, and has once
  it's out;
- what one level of nesting costs of the interrupt stack, times the controller's number of priorities (7 on the PLIC and NVIC,
  15 on the GIC), after what the outermost handler uses already, fits in `ISR_STACK_SIZE`. A level is 136 bytes on Cortex-M
  and Cortex-A/R, 152 with the A15's FP, 196 on RV32, 344 on RV64, 520 with RV64's FP, and 400 to 432 on AArch64: at most
  15 × 432, some 6.3 KiB, of the default 8 KiB. `qemu_cortex_m0`'s 1 KiB, with `SMALL_RAM`, holds 7 levels with 40 bytes over.

With the symbol forced on by `--//build:kconfig_extra`, `tests/kernel`, `irq`, `timing`, `smp`, `user` and `arch_conformance`
pass on `qemu_riscv32`, `qemu_riscv64`, `qemu_riscv64_sv39` and `qemu_riscv64_smp` (131 tests), and on `qemu_arm64`,
`qemu_arm64_gicv2`, `qemu_cortex_a15`, `qemu_cortex_a9`, `qemu_cortex_r52`, `qemu_arm64_smp` and `qemu_cortex_a15_smp`
(214); without it, `tests/irq` and `tests/timing` pass on every board (432).

The same test without the symbol (`nesting_riscv_off`, `nesting_gic_off`) sees nothing get in.

**Mutations**, under `nesting:` in `ci/mutation_test.py`, 15 of them, all caught: a nested trap starting again at the top of
the interrupt stack, on RISC-V, AArch64 and Cortex-A; handlers left masked, on the PLIC and a GIC; the outer bar not put back;
a reschedule at the end of a nested handler; the PLIC's threshold left alone, in M-mode and S-mode; a local line of the same
priority let in; a line raised in its own handler let in; the timer held off in every handler; the kernel's priorities written
to the PLIC as they are; and each GIC's binary point at 7, where nothing preempts. The GICv2 SGI source put back after a nested claim isn't
mutation-tested: it only matters for an SGI from another CPU with another nested inside its handler, which nothing here can
arrange on demand.

**Not done.** x86, where a line's vector is fixed by its number, so the LAPIC's priority classes order lines by number, not by
the priority they're connected with: nesting there needs vectors given out by priority, as Zephyr's `IRQ_CONNECT` does.
Xtensa, MIPS, SPARC and the simulator, whose controllers this didn't touch. AArch64 with FP, above.

### 7.64 A USB device stack: chapter 9, CDC ACM, HID and mass storage, through QEMU's usb-redir to the host of §7.44

Hermes had USB's host side (§7.44) and nothing of its device side: nothing in QEMU is a USB host for a guest's device
controller, and Renode's nRF52840 USBD can't be written to (§7.50). Now it has Zephyr's `usb/device_next` and `udc`: a
device, its classes, and two controllers, Zephyr's virtual one and one of Hermes's own whose bus is usbredir's protocol on a
UART. That second one is how a stranger gets to be on the other end. QEMU's `usb-redir` is the usb-guest half of usbredir,
the protocol SPICE and `usbredirserver` use to put a USB device on one machine into another: it plugs whatever the far end
of its chardev says it is into one of its emulated host controllers. So a Hermes image in one QEMU, speaking the usb-host half
on its second UART, is a device on a `qemu-xhci` in another QEMU, where the host stack of §7.44 enumerates and drives it.
QEMU's USB core, its xHCI and libusbredirparser are the third parties in between, and none of them is Hermes's.

| | Where | Kconfig | Against |
|---|---|---|---|
| The device: descriptors, chapter 9, the control pipe, endpoints, halts and toggles | `hermes_kcore::usbd::{device, desc}`, `hermes::usbd` | `USB_DEVICE_STACK_NEXT`, `USBD_THREAD_STACK_SIZE` | QEMU's usb-redir and xHCI and the host of §7.44; the host side's own class drivers on the virtual bus |
| A virtual bus in the image: the device's controller and the host's | `hermes_kcore::usbd::host`, `hermes::usbd::virtual_bus` | `UDC_VIRTUAL`, `UHC_VIRTUAL` | Itself, on 41 boards |
| usbredir's usb-host, on a UART | `hermes_kcore::usbd::usbredir`, `hermes::usbd::usbredir` | `UDC_USBREDIR`, `UDC_USBREDIR_RX_SIZE`, `UDC_USBREDIR_BUFFER_SIZE` | QEMU 10.1.5's `usb-redir` and libusbredirparser 0.15 |
| CDC ACM, as a `Uart` | `hermes_kcore::usbd::cdc_acm`, `hermes::usbd::cdc_acm` | `USBD_CDC_ACM_CLASS`, `USBD_CDC_ACM_RX_SIZE`, `USBD_CDC_ACM_TX_SIZE` | The host stack's `USBH_CDC_ACM`, through usb-redir |
| HID: a keyboard, boot and report protocol | `hermes_kcore::usbd::hid`, `hermes::usbd::hid` | `USBD_HID_SUPPORT`, `USBD_HID_IN_BUF_COUNT` | The host stack's `USBH_HID` and SeaBIOS, through usb-redir |
| Mass storage: Bulk-Only Transport and SCSI on a RAM disk | `hermes_kcore::usbd::msc`, `hermes::usbd::msc` | `USBD_MSC_CLASS`, `DISK_RAM_VOLUME_SIZE` | The host stack's `USBH_MSC_CLASS` and FAT, through usb-redir |
| `usbd status` | `hermes::usbd` | `USBD_SHELL` | |

**The device** is driven a packet at a time, as a controller sees the bus: a SETUP, then IN and OUT tokens on an endpoint,
each answered with data, an ACK, a NAK or a STALL. Zephyr's controllers take whole transfers in `net_buf`s and split them
themselves; here a controller that's given whole transfers, as usbredir's is, splits them, so that the control pipe's stages
and every endpoint's packets are the device's one engine, tested on the host. A class is a `Class`: its interfaces, numbered
from 0, its endpoints, by their index in its own list, its descriptors, written through a `Writer` that numbers them as the
device placed them, and the requests to its interfaces and endpoints. The device owns none of its classes. Every call that might
reach one is given them as `&mut [&mut dyn Class]`, so that each lives where its own users reach it, and the kernel keeps all
of them and the device behind one lock. Endpoints are numbered in the order classes are bound, the next number each way, and
interfaces likewise; a device with a class of more than one interface says it's a composite with interface associations, class
`0xef`, as Zephyr's does.

**Chapter 9.** The default, address and configured states, and what each allows: SET_ADDRESS only before a configuration,
taking effect once its status stage is done, so that the status stage itself goes to address 0; SET_CONFIGURATION only once
addressed, which starts every endpoint again, halts and toggles cleared and settings back to 0, even when it's the
configuration already chosen; interfaces and endpoints other than EP0 only once configured. GET_DESCRIPTOR has the device,
the configuration, strings in US English only, the device qualifier and the other speed's configuration for a device that can
go at high speed, which a full speed device refuses as it must, and a BOS with USB 2.0's extension (no LPM), with bcdUSB 2.01.
GET_STATUS, CLEAR_FEATURE and SET_FEATURE on the device (self-powered, and remote wakeup if the device says it can), and on
endpoints (halt). GET_INTERFACE and SET_INTERFACE, refusing a setting a class hasn't got. A class's own descriptors, HID's
report descriptor, come by GET_DESCRIPTOR to its interface. Vendor requests to the device go to the first class that takes them, as `USBD_VREQ_SUPPORT`'s, since §7.77.

**The control pipe.** An IN request's answer is made at its SETUP and sent in 64-byte packets, cut to what was asked for; one
that's shorter than asked and a whole number of packets ends with a zero-length packet, or the host would wait for more. The
host may end the data stage early with its status. An OUT request's data is gathered up to its wLength, no more, and the
request done when it's all come, so a refusal is a STALL of its status stage. A STALL lasts until the next SETUP.

**Endpoints.** A halted endpoint answers STALL until CLEAR_FEATURE(ENDPOINT_HALT), which also starts its toggle again, and
which the class is told of. A class halts its own by answering STALL, as Zephyr's `usbd_ep_set_halt`. Each endpoint's DATA0 and
DATA1 are kept: an OUT packet with the toggle that's already been taken is one sent again because its ACK was lost, and is
ACKed and dropped. More than a packet is babble, and halts the endpoint. Remote wakeup is signalled only while suspended and
once the host has enabled it.

**The virtual bus.** `UDC_VIRTUAL` is the device's entry points under the stack's lock, a packet at a time, so the device's own
users get in between; `UHC_VIRTUAL` is a host on it, `hermes_kcore::usbd::host::VirtualHost`, which is
`hermes_kcore::usb::Pipes`, so the host side's own class drivers, written against QEMU's devices for §7.44, drive these
classes: enumeration, `start_cdc_acm`, `start_boot_keyboard` and Bulk-Only Transport, all from `hermes_kcore::usb`. The host
keeps its own toggles and checks the device's against them. A NAK waits a millisecond, or until the device's side has moved
something. On the host, kcore's tests run the same host against each class with the device borrowed whole.

**usbredir.** The bridge is usbredir 0.7's usb-host for one device, with `N` bytes for its largest packet either way. Its
hello has 32-bit ids, as both sides' must, and offers what QEMU needs before it will put a device on an xHCI controller,
64-bit ids, 32-bit bulk lengths and endpoint sizes, and the device's version; after the guest's hello, ids are 64 bits if both
have them. Before the device is plugged in, and after each SET_CONFIGURATION and SET_INTERFACE, it says what the device is made
of, its endpoints' kinds, intervals, interfaces and sizes and its interfaces' classes, read from the device's own
configuration descriptor in its present settings, as `usbredirhost` reads a real device's. Control transfers are run through
the device's control pipe, all their stages at once. The protocol has packets of its own for what a host controller does to
a device rather than asks of it: a reset, SET_CONFIGURATION and SET_INTERFACE, which are made into standard requests here.
QEMU keeps SET_ADDRESS to itself, as a usb-host's device has its own address already, so after each reset the device is given
one. Bulk and interrupt OUT transfers are split into packets; an IN is kept until its endpoint gives a short packet or all that
was asked, gathering one at a time, each endpoint's oldest first; a cancel answers one still waiting as cancelled. Interrupt IN
endpoints are polled once the guest asks with `start_interrupt_receiving`, and what they give is sent as it comes, with ids from
0. An OUT the device has no room for is kept, and nothing more is read from the stream until it's taken, which holds the guest
back; a cancel of such an OUT can't be read until then. A packet longer than `N` is refused as invalid and passed over.
Isochronous streams, bulk streams and buffered bulk receiving are refused, and *absent*. In the kernel, the UART chosen as
`hermes,usbredir-uart` (QEMU's second `-serial`) fills a ring from its receive interrupt, and a thread gives the bridge what's
come and lets it go on with what's waiting, woken by the interrupt and by a class's user with something new.

**Two machines.** `hermes_test`'s `usbredir_device` is a `hermes_image` of a board with a second UART, run in a QEMU of its own
by `tools/qemu_runner/usbredir_peer.py`, beside the test's QEMU, which has `qemu-xhci` and `usb-redir` on a socket. Both connect
to sockets of the runner's, which passes the bytes between as they are, once the other end can take them, the first surprise:
`usb-redir` says hello as soon as it's connected, and a PL011 that's been sent a byte before its machine has finished starting
loses it when QEMU resets the machine, so the device never saw the hello's first byte. The relay holds what the host's QEMU sends
until the device has said its own hello, and what the device says until the host's QEMU has connected. It dropped that at first, and on a
busy host, where the device can be the first of the two to start, `usb-redir` got the device's `ep_info` without the hello that says how to
read it, and QEMU ended with an assertion. The device's console comes out as `device:` lines, which have to include what the test
says; a panic, a `FAIL` or the machine ending by itself fails the run.

`tests/usbd` puts devices on `qemu_arm64` (virt's second PL011), `qemu_cortex_m3` (the AN385's UART 1) and `qemu_x86_64`
(COM2), and hosts on `qemu_x86_64`, `qemu_arm64` and `qemu_riscv64`, each host with a device on another board:

- `redir_acm` (three pairs): the host stack finds a CDC ACM port at high speed, sets 115200 8N1 and DTR and RTS, which the
  device reports back, and sends lines that come back in capitals, one of 3000 bytes across several packets and more than the
  device's rings, and a byte at a time through `Uart`;
- `redir_hid` (two pairs): the host puts the keyboard in the boot protocol and reads `hermes` and a shifted A as presses and
  releases from its interrupt endpoint, every 8 ms at high speed;
- `redir_msc` (two pairs): the host mounts the FAT the device made on its RAM disk, reads the device's file and writes its own,
  which the device reads through its own filesystem, and 40 KiB of sectors, more than the host's 8 KiB transfers, go both ways.

`tests/usbd:virtual` runs a composite device of all three on the virtual bus with the host side's class drivers, on 41 boards:
every one but those with too little RAM (`ALL_BOARDS` and `PORT_BOARDS_WITH_RAM`), the Cortex-M0's 16 KiB among those left out.

What the strangers turned up:

- **The host was wrong.** §7.44's serial ports read 64 bytes at a time, an FT232's packet. A CDC ACM device at high speed
  sends 512, which into a 64-byte transfer is babble: the long line failed. The host now reads whole packets, and a mutation
  holds it to that.
- **SeaBIOS is a USB host too.** On q35 the firmware finds the keyboard first, as it does any USB keyboard, sets it up in the
  boot protocol and reads what it types until the kernel resets the controller. The device now types over and over, and the
  host looks for one whole round.
- **A FAT write is seen before its data.** The device, looking at its own disk while the host writes, found the host's file
  empty: the directory entry comes first. It waits for the whole line.
- **A race in the receive path.** The interrupt handler that fills the ring is also called once from the thread that starts the
  controller, for a UART that only interrupts for what comes later; between a byte read there and its put the interrupt could
  put the bytes after it first. Seen once, as the guest's hello misread; the handler now holds the kernel lock from
  the first read to the last put. `kernel/src/modem/uart.rs` has the same pattern.

| What | Label | How it's shown |
|---|---|---|
| Chapter 9: states, SET_CONFIGURATION, GET_CONFIGURATION, GET_DESCRIPTOR of the device, the configuration and strings | *runs*, against QEMU's usb-redir and the §7.44 host | Every `redir_` test's enumeration, SeaBIOS's too on q35 |
| BOS, the device qualifier, the other speed's configuration, GET/SET_INTERFACE, GET_STATUS, a string in another language | *model* | kcore's tests: no host here asks for them |
| Control transfers: OUT data, IN answers, zero-length packets, STALL | *runs* | SET_LINE_CODING, the class requests, GET_DESCRIPTOR of every kind; a STALL by kcore's tests and the virtual bus |
| Bulk IN and OUT, short packets, many packets per transfer | *runs* | CDC ACM's lines, BOT's 8 KiB transfers |
| Interrupt IN | *runs* | The keyboard, by usb-redir's interrupt receiving |
| Endpoint halts and CLEAR_FEATURE(ENDPOINT_HALT) | *runs* on the virtual bus, *model* otherwise | BOT's cases on the virtual bus and the host; through usb-redir only when something goes wrong, which nothing there makes it |
| Data toggles, a lost ACK | *model* | kcore's virtual host. usbredir carries transfers, not packets, and QEMU's xHCI none of a device's toggles |
| SET_ADDRESS from a host | *model* | QEMU keeps it; the virtual bus and kcore's tests send it |
| Remote wakeup, suspend and resume | *model* | kcore's tests. usbredir has no suspend, and QEMU's xHCI never suspends a port here |
| CDC ACM: line coding, control lines, data both ways, a `Uart` | *runs*, against QEMU's usb-redir and the §7.44 host | `redir_acm` on three pairs of boards |
| CDC ACM's SERIAL_STATE notification, SEND_BREAK | *model* | The host stack reads neither |
| HID boot keyboard: SET_PROTOCOL, SET_IDLE, reports | *runs*, against QEMU's usb-redir, the §7.44 host and SeaBIOS | `redir_hid` on two pairs |
| HID's report descriptor, GET_REPORT, SET_REPORT's LEDs, GET_IDLE | *runs* on the virtual bus, *model* | The host stack asks none of them; kcore's tests and `virtual` do |
| Mass storage: BOT, INQUIRY, TEST UNIT READY, REQUEST SENSE, READ CAPACITY(10), READ(10), WRITE(10), a FAT both ways | *runs*, against QEMU's usb-redir and the §7.44 host | `redir_msc` on two pairs |
| BOT's thirteen cases, a CBW that isn't one and reset recovery, sense for what fails, write protection, MODE SENSE(6), READ FORMAT CAPACITIES | *model* | kcore's tests, the §7.44 host's own BOT on the virtual host, in each case a host can be made to ask for |
| usbredir: the hello, ids, capabilities, ep_info and interface_info, held transfers, cancels, alternate settings | *runs* where QEMU uses it, *model* for the rest | Nothing here has QEMU cancel a transfer or set an alternate setting, and it always offers every capability; kcore's tests are a guest written from the protocol's document, doing each |
| The virtual bus, `UDC_VIRTUAL` and `UHC_VIRTUAL` | *runs*, against itself | `tests/usbd:virtual` on 41 boards |
| CDC ECM and NCM | *runs*, §7.77 | Against Linux's own `cdc_ether` and `cdc_ncm`, Linux as the host |
| DFU, `USBD_DFU` | *runs*, §7.77 | Against dfu-util through Linux's usbfs |
| Isochronous endpoints, UAC2, UVC, MIDI 2.0, Bluetooth HCI over USB | *absent* | The loopback class runs, §7.77 |
| A real device controller, `UDC_DWC2`, `UDC_NRF` and the rest | *absent* | No emulator here has one with a host on the other end (§7.50) |
| Several configurations, super speed | *absent* | |

What's tried: `tests/usbd:virtual` on 41 boards, `redir_acm`, `redir_hid` and `redir_msc` on seven pairs of machines,
`samples/usb_cdc_acm` on the same 41 boards as `virtual`, every `tests/usb` test and `samples/usb_host` and `usb_shell` as before,
and `//kernel/kcore:kcore_usbd_test`, 43 cases on the host. Mutations, `usbd:` in `ci/mutation_test.py`, 41 of them, 4 on QEMU (3
through usb-redir: the capabilities xHCI needs, the address after a reset, interrupt endpoints never polled; and the boot protocol
on the virtual bus), with one more in `usb:` for the host's packet-sized reads, also on QEMU: all caught. Three more were tried on
QEMU and survived, and were taken out, as what they break isn't shown there: the host stack's BOT never expects more than a
device sends, so the IN endpoint's halt before a short CSW never comes up through usb-redir; its serial port reads whole 512-byte
packets, so CDC ACM's zero-length packet after a full one is never needed; and the virtual host's wait after a NAK only spares the
CPU, as the device's thread, more urgent, gets in anyway. Each of the first two is caught on the host instead.

`USBD_SHELL`'s `usbd status` is typed and read by `tests/usbd:shell`, before a host on the virtual bus has configured the
device and after. It can't be had with usbredir's controller, whose UART's interrupts don't go with the shell's console
input, so its line for that one's counts is gone (§7.82).

### 7.65 ivshmem, IPM and the IPC service, between two machines on one memory

Hermes had one machine at a time talking to itself, or to a peer on the host through a NIC or a UART. Zephyr has
the other half of an asymmetric multiprocessor: `drivers/virtualization`'s ivshmem, the inter-processor mailbox
class `ipm`, and `subsys/ipc/ipc_service`, endpoints between processors over backends in shared memory. Here they
run between two QEMUs, each a machine of its own, that QEMU's `ivshmem` gives one memory: a `memory-backend-file`
both map, or the file an ivshmem server hands each by SCM_RIGHTS, with an eventfd per vector per peer for its
doorbell. QEMU's ivshmem device model is the stranger between them. Its own server, `contrib/ivshmem-server`, isn't
installed here, so `tools/ivshmem/ivshmem_server.py` is one written from QEMU's `docs/specs/ivshmem-spec.rst`, and
QEMU 10.1.5 took it as its own.

| | Where | Kconfig | Against |
|---|---|---|---|
| ivshmem: `ivshmem-plain` and `ivshmem-doorbell`, the shared memory, `IVPosition`, the doorbell, MSI-X | `hermes_drivers::virtualization::ivshmem`, `hermes::ivshmem`, `hermes_kcore::ivshmem` | `VIRTUALIZATION`, `IVSHMEM`, `IVSHMEM_DOORBELL`, `IVSHMEM_MSI_X_VECTORS`, `IVSHMEM_SHELL` | QEMU's ivshmem in another machine |
| IPM, and IPM on ivshmem's vector 0 | `hermes::ipm` | `IPM`, `IPM_IVSHMEM`, `IPM_IVSHMEM_EVENT_LOOP_STACK_SIZE`, `IPM_IVSHMEM_EVENT_LOOP_PRIO` | Another Hermes machine, through QEMU's ivshmem |
| A mailbox on an ivshmem doorbell, as a second `mbox` | `hermes_drivers::mbox::ivshmem` | `MBOX_IVSHMEM` | The same |
| The IPC service: instances, endpoints, a thread that calls back | `hermes::ipc_service` | `IPC_SERVICE`, `IPC_SERVICE_THREAD_STACK_SIZE` | |
| ICMsg: Zephyr's `pbuf` each way, sessions or the magic | `hermes_kcore::ipc_service::{pbuf, icmsg}` | `IPC_SERVICE_BACKEND_ICMSG`, `PBUF_RX_READ_BUF_SIZE` | Another Hermes machine |
| RPMsg on static virtio rings, with the name service | `hermes_kcore::ipc_service::rpmsg` | `IPC_SERVICE_BACKEND_RPMSG`, `IPC_SERVICE_BACKEND_RPMSG_NUM_ENDPOINTS_PER_INSTANCE`, `IPC_SERVICE_STATIC_VRINGS_MEM_ALIGNMENT` | Another Hermes machine, and `tools/ivshmem/rpmsg_host_peer.py` |

**ivshmem.** A PCI function, 1af4:1110, found by its ID and placed in a window the devicetree gives `qemu,ivshmem`: the
shared memory at the bottom of it, aligned to its size as a BAR must be, then the 256 bytes of registers, then, for a
doorbell, its MSI-X table. `IVPosition` is this machine's ID from the server, and writing a peer's ID and a vector
to `Doorbell` rings it. Zephyr's API is there as it is: `mem`, `id`, `vectors`, `int_peer`, and `register_handler`
with a `PollSignal` raised on each ring of a vector; and since the memory is device memory on Arm, which takes no
unaligned access, it's read and written a word at a time. Two machines don't know each other's IDs, which the server
gives in the order they connect: a mailbox on the doorbell has each say its own in its slot of a table of two words in
the shared memory, and ring whoever's in the other.

A doorbell only interrupts by MSI-X. On x86 each vector's message goes to the local APIC, at the vector for the node's
line and the lines after it. Arm's `virt` has an ITS, which Hermes hasn't got, and QEMU's GICv3 has no message-based
SPIs (`GICD_SETSPI_NSR` isn't implemented, and `GICD_TYPER.MBIS` is 0), so there each vector's message is sent to a
word in RAM, which the device writes as any DMA, and a thread looks at those words every millisecond: polled, but the
ring is still the device's, and nothing's lost between looks, as each word only says "rung".

**IPM**, Zephyr's `ipm_ivshmem`: a message is a ring of vector 0 of the peer whose ID it's sent to, with no data, and
each ring here calls the callback with ID 0 from an event loop thread, as Zephyr's does.

**The mailbox.** Hermes's `mbox` class had BCM2835's, which is looked at, not called back; it now has Zephyr's
`register_callback` and `set_enabled`, and a second driver, on the doorbell, where channel `n` is vector `n` and a
message carries nothing. ICMsg and RPMsg are on it, as Zephyr's are on its `mbox`: rather than a class of its own for
ivshmem, it's a mailbox like any other.

**The IPC service.** `open_instance`, `register_endpoint` with a `Receiver` (bound, unbound, received, error), and
`Endpoint::send`. An instance is a devicetree node, `zephyr,ipc-icmsg` or `zephyr,ipc-openamp-static-vrings`, naming
its regions of the shared memory and its mailbox. One thread for every instance looks at them when it's signalled, by
the mailbox or by an endpoint being registered, and only then: a lost signal isn't made up for by looking anyway, so
the tests show that signals arrive. It calls back with nothing held, so a callback can send. A send that finds no room
waits up to a second, signalling the other end meanwhile, before it says so.

**ICMsg** is Zephyr's, in Zephyr's layout, so the other end could be Zephyr's: a `pbuf` each way, its reader's index,
then a handshake word, then a cache line on the writer's index, then packets of a big-endian 16-bit length and their
bytes padded to a word, a word left free so full isn't empty. Each end keeps its own index and only publishes it. What it
reads of the other's is checked: an index that isn't a word, or is past the end, which Zephyr's reader doesn't check,
and a length longer than what's been written. The three ways to bind are Zephyr's: `disable`, each writing a magic
packet; `enable`, sessions of 16 bits, each end's new one acknowledged by the other in the handshake words, a message
after the other's session has changed is dropped and unbinds; and `detect`, which falls back to the magic if that's
what it finds, with cache lines of 8 so that buffers with and without a handshake word line up. Zephyr seeds a new
session from the handshake word of the buffer it writes, the other end's request; this seeds it from its own last one,
which is what's meant: a session is never the one before.

**RPMsg** is written from the virtio specification's split virtqueues and OpenAMP's RPMsg header and name service,
not by linking OpenAMP, in Zephyr's static vrings' layout: a status word, `2 × num` buffers, vring 1, vring 0, `num`
the most that fit, a power of two. The host is virtio's driver: it owns every buffer, gives the first `num` to vring 0
for the remote to send in, sends in the next `num` on vring 1 and takes them back from its used ring, and says
DRIVER_OK when the rings are ready, which a remote's `open_instance` waits for, as OpenAMP's does. A remote's endpoint
is announced to address 53; the host binds one of the same name to it, now or when it's registered, and says so with
an empty message, which the remote answers with one of its own. Descriptors carry addresses as both ends agree to call
the region, `hermes,device-address`, not where each sees it, as two machines see ivshmem at different addresses; with
it at the region's own address it's Zephyr's. Everything the other machine wrote is checked before it's used: a
descriptor's index, its buffer, which must be one of the pool's and whole, a ring's index, which can't move on by more
than the ring holds, and a header's length. A corrupt ring stops the instance and tells its endpoints. ICBMsg is
*absent*: it isn't cheap, and is another layout of blocks over ICMsg.

**Two machines.** `hermes_test` and `hermes_sample` have `peer_machine`, another `hermes_image` in a QEMU of its own,
run by `tools/qemu_runner/peer_machine.py`, which is what §7.64's usbredir device now runs on too, and `ivshmem`,
"SIZE:VECTORS", which has the runner serve the memory and the doorbell's socket and put them in both machines'
arguments as `{ivshmem_shm}` and `{ivshmem_socket}`. `host_peer` is a program on the host beside them.

`tests/ivshmem` and `tests/ipc_service` pair `qemu_x86_64` and `qemu_arm64` each way and with themselves:

- `plain` (two pairs): `ivshmem-plain` on one file, each machine writing 64 KiB of pattern and checking the other's;
- `doorbell` (three pairs): IDs found through the table, a hundred rings each way, all of them counted, and a ring of
  a peer that isn't there going nowhere;
- `ipm` (two pairs): twenty messages each answered, none called back while disabled;
- `icmsg` (two pairs) and `icmsg_detect` (one): bound, a hundred messages answered in capitals, sixty sent at once
  into a 4 KiB buffer, a message of 1000 bytes; `icmsg_detect`'s other end binds by the magic, which only works if
  detect fell back to it;
- `rpmsg` (three pairs): two endpoints bound by the name service, each answering differently, a hundred messages of
  400 bytes sent at once through 32 buffers, and one longer than a buffer refused;
- `rpmsg_python` (on both boards): a Hermes remote against `tools/ivshmem/rpmsg_host_peer.py`, a host on the same
  server from the host, written from the virtio and RPMsg specs alone, which lays the rings out, binds on the
  announcement and answers reversed, checking every used element, descriptor and header the remote wrote.

`samples/ipc_ping` pings over ICMsg between two machines of the same board.

What QEMU did that surprised:

- **A doorbell has no INTx at all**, and drops a ring while MSI-X is off, rather than holding it: under TCG it takes
  the eventfd's count and, with MSI-X disabled, does nothing with it. So a machine that's rung before its driver has
  started never hears it, which ICMsg's handshake is made for: each end signals again once it's there.
- **A ring could come before its line was connected.** `samples/ipc_ping`'s first run on q35 died of "interrupt on
  unconnected line 45": the driver enabled MSI-X at PostKernel, and the kernel connected the vectors' lines at
  Application, and the other machine rang in between. Vectors are now written masked, and unmasked once their lines
  or the poller are there; QEMU keeps a masked vector's ring pending in the PBA and sends it on unmasking.
- **The doorbell's vector is the bottom 8 bits**, not the 16 the spec gives it, so a vector of 256 would ring 0:
  `int_peer` refuses one past 255.
- **`IVPosition` is right from the first instruction**: QEMU reads the server's whole setup while it makes the device,
  before the machine starts.
- **An MSI-X message goes nowhere without bus mastering**: it's a write of the device's, which QEMU makes through the
  function's bus-master address space.

| What | Label | How it's shown |
|---|---|---|
| `ivshmem-plain`: the shared memory, placed and read and written a word at a time | *runs*, against QEMU's ivshmem and another Hermes machine | `plain`, x86_64 with x86_64 and arm64 with x86_64 |
| `ivshmem-doorbell`: `IVPosition`, the doorbell, MSI-X to the local APIC | *runs*, against QEMU's ivshmem and another Hermes machine | `doorbell`, `ipm`, the IPC tests on x86_64 |
| A doorbell's MSI-X to words in RAM, polled, where nothing takes messages | *runs* | The same on arm64's `virt` |
| MSI-X to a GICv3 ITS, Jailhouse's ivshmem v2 (`IVSHMEM_V2`), INTx | *absent* | Hermes has no ITS; QEMU has no v2 device; a doorbell has no INTx |
| The server: the protocol, IDs, eventfds, peers coming and going | *runs*, against QEMU 10.1.5's ivshmem client | Every doorbell test; `tools/ivshmem:ivshmem_test`, its own client against it |
| IPM, `IPM_IVSHMEM` | *runs*, against another Hermes machine through QEMU's ivshmem | `ipm`. Zephyr's other IPM drivers are its SoCs', *absent* |
| `mbox` on a doorbell, with callbacks | *runs* | Every IPC test |
| The IPC service, endpoints and their callbacks | *runs* | Every IPC test and `samples/ipc_ping` |
| ICMsg with sessions, `enable`, and `detect` falling back to `disable` | *runs*, against another Hermes machine through QEMU's ivshmem | `icmsg`, `icmsg_detect` |
| ICMsg: a session started again, a corrupt index, every way of binding with every other | *model* | kcore's tests: no test here resets a machine and goes on |
| RPMsg: rings, the name service, two endpoints, buffers taken back | *runs*, against another Hermes machine, and a host written in Python from the specs | `rpmsg`, `rpmsg_python` |
| RPMsg: a corrupt descriptor, ring or header refused | *model*, and *runs* against the Python host in that it checks Hermes's | kcore's tests |
| OpenAMP itself, Linux's rpmsg, `remoteproc`, a resource table | *absent* | Not on this host: no OpenAMP to link, and Linux's rpmsg needs a kernel with it and a remote processor |
| ICBMsg, ICMsg's multiple endpoints (`icmsg_me`), RPMsg-Lite, `send_nocopy` and held receive buffers | *absent* | |
| `spsc_pbuf` | *absent* | ICMsg uses `pbuf` now, and that's here |

What's tried: `tests/ivshmem`, 7 tests; `tests/ipc_service`, 8; `samples/ipc_ping` on 2 boards; and
`//kernel/kcore:kcore_ipc_test`, 28 cases on the host. Mutations, `ipc:` in `ci/mutation_test.py`, 27 of them beside the
three of Hermes's own `ipc` that share the prefix, 11 on QEMU: all caught. One survived at first, a used ring that
jumps past what was ever made available being believed, as every case before had refused it for another reason; a
case where the ring has gone round twice, so that the elements it would read again look real, now holds it. One is
caught only by the Python host: a remote that says it used a whole buffer for a short message, which Hermes's own
host takes, as it only checks a header against what's said to be there.

`IVSHMEM_SHELL`'s `ivshmem` is typed and read by `tests/ivshmem:shell`, one machine that rings its own doorbell (§7.82).

### 7.66 Network protocols, round 2: multicast groups, mDNS and DNS-SD, DHCPv6, and poll, select and getaddrinfo in C

§7.27 left out what needs more than slirp: groups (IGMP and MLD), so every multicast frame came in; mDNS; DHCPv6; and
for C, `poll`, `select` and `getaddrinfo`. Each now runs against a stranger on Linux's side of a tap device: Linux's
own sockets and scapy for groups, python-zeroconf for mDNS and DNS-SD, dnsmasq for DHCPv6 and DNS, and Python's
servers for C's sockets.

| | Where | Kconfig | Against | |
|---|---|---|---|---|
| IGMPv2 and v3, a host's: joins and leaves told robustness times, queries answered, v2 while a v2 querier's heard | `kcore::net::mcast`, `kcore::net::stack` | `NET_IPV4_IGMP`, `NET_IPV4_IGMPV3`, `NET_IPV4_IGMP_ROBUSTNESS`, `NET_IF_MCAST_IPV4_ADDR_COUNT` | scapy 2.8.0's IGMP layers reading every report and writing the queries; Linux's sockets on both ends of a group | *runs* |
| MLDv2, and v1 while a v1 querier's heard | the same | `NET_IPV6_MLD`, `NET_IPV6_MLD_V1_COMPAT`, `NET_IPV6_MLD_ROBUSTNESS`, `NET_IF_MCAST_IPV6_ADDR_COUNT` | the same | *runs* |
| Joining: `Interface::join`, `UdpSocket::join_multicast` (`IP_ADD_MEMBERSHIP`, `IPV6_JOIN_GROUP`), `set_multicast_ttl` | `hermes::net` | | Linux's sockets | *runs* |
| Ethernet multicast filters: the 82574L's and 82576's multicast table, the GEM's hash, the LAN9118's hash | `kcore::ethernet::{intel, gem, lan9118}`, `Ethernet::set_multicast_filter` | | QEMU's models of each, with 41 frames to other groups kept out | *runs* |
| An mDNS responder, and DNS-SD's records | `kcore::net::mdns`, `hermes::net::mdns` | `MDNS_RESPONDER`, `DNS_SD` | python-zeroconf 0.154.0 browsing and resolving | *runs* |
| The mDNS resolver | `hermes::net::dns` | `MDNS_RESOLVER` | zeroconf publishing a name | *runs* |
| DHCPv6: IA_NA, renewal at T1 | `kcore::net::dhcpv6` | `NET_DHCPV6` | dnsmasq 2.92 | *runs* |
| DHCPv6: IA_PD | the same | the same | a server here, its messages by scapy's DHCPv6 layers | *runs*, against our own server |
| DHCPv6: rebinding, the lease ending, NoBinding, Request given up on | the same | the same | | *model* |
| `poll`, `select`, a nonblocking `connect`, `SO_ERROR`, `getaddrinfo` | `lib/c/src/posix/{poll, netdb, socket}.rs` | `ZVFS_POLL`, `ZVFS_POLL_MAX`, `ZVFS_SELECT` | Python's servers and Linux's TCP, dnsmasq for names | *runs* |
| DTLS, TLS 1.2, `LWM2M_DTLS_SUPPORT` | | | | *absent* then; they run since §7.69 |

**The link.** slirp drops multicast and has no DHCPv6, so all of this is on §7.42's tap device: the run moves into a
user and network namespace of its own (`tools/qemu_runner/tap_peer.py`), where it can make `tap0` with no privileges,
QEMU's network is that device, and the peer program has Linux's whole stack on the other side of it, `192.0.2.1` and
`2001:db8::1`, with nothing leaving the namespace. That rather than QEMU's `-netdev socket,mcast=` or `dgram`: those
would put the frames on a UDP group for a peer to read and write raw, and the whole point is that the far end is
Linux's IGMP, sockets and routes, dnsmasq's, and zeroconf's, which want an interface. dnsmasq runs as the namespace's
root: as `--no-daemon`, which also keeps it from changing its user and group, as it can't where its groups aren't
mapped (Bazel's sandbox is a user namespace already); avahi-daemon wants the system bus, and isn't used.

**Groups.** `kcore::net::mcast::Memberships` is an interface's groups, `NET_IF_MCAST_IPV4_ADDR_COUNT` and
`NET_IF_MCAST_IPV6_ADDR_COUNT` of them together, each with how many joined it, so that the last leave is the one that's
told. A join is told at once and again within the second after, robustness times; a leave the same way, and the group
isn't heard from the moment it's left. A query is answered at a time picked at random within what it allows, from the
stack's SipHash of a counter, so that hosts don't all answer at once: one IGMPv3 or MLDv2 report with every group as
MODE_IS_EXCLUDE for a general query, that group's for one about it. An 8-byte IGMP query is a v2 querier's, a 24-byte
MLD query a v1 querier's, and either puts that version in for robustness query intervals and a response interval;
without `NET_IPV4_IGMPV3` IGMP is version 2 throughout, as Zephyr's is by default. Every message goes with a TTL or hop
limit of 1 and the Router Alert option: IPv4's in a 24-byte header, IPv6's in a hop-by-hop header. A query is believed
only as RFC 3810 §5.1.14 says, from a link-local address with a hop limit of 1, and only to the group it's about.
Only any-source membership is had, as Zephyr's: no source lists, no source-specific queries, and no report suppression.
The solicited-node groups of an interface's addresses are heard without being joined, as before, and reported only in
answer to a general query, so a snooping switch that asks learns of them, and one that doesn't, doesn't.

A datagram to a group goes to whichever socket has its port, as one to a broadcast address does, never with an ICMP
error, and with a TTL of 1 unless `set_multicast_ttl` says otherwise, as `NET_INITIAL_MCAST_TTL` has it. A socket
leaves what it joined when it's dropped. Nothing loops a socket's own datagrams to a group back to it.

**Filters.** After every poll the net thread asks the stack for the Ethernet addresses of every group each interface
hears, all systems and all nodes and the solicited-node groups included, and gives them to the device if they've
changed. The 82574L and 82576 set the bits of their 4,096-bit multicast table array, by the address's bits 47 to 36
(`RCTL.MO` 0), and turn off `RCTL.MPE`; the GEM sets its 64-bit hash register, each bit of the index the exclusive-or
of every sixth bit of the address; the LAN9118 sets HASHH and HASHL by the top six bits of the Ethernet CRC of the
address, worked most significant bit first, and sets `MAC_CR.HPFILT` in place of `MCPAS`. A device starts letting
every multicast frame in, as before, so PTP on a device of its own (§7.42), which never sets a filter, is as it was.
virtio-net without its control queue has no filter at all, and there the stack drops frames to groups it isn't in.
All three hashes were right the first time on QEMU: `tests/net:multicast` sends 41 frames to two groups the image
isn't in, which never reach the stack through the three filters, and all do through virtio-net.

**What tests/net:multicast does.** `tools/net_peer/mcast_peer.py` drives the image by commands to a control port. It
sniffs the tap device with scapy, and holds every IGMP and MLD message the image sends to scapy's layers: its type,
records, checksum as scapy works it out, TTL and Router Alert. The image leaves and joins again, and each is told twice
as a record of the right type. Linux's sockets send to the image's groups, which it echoes, and to others, which it
mustn't; Linux joins groups of its own and the image sends to them, which Linux's kernel takes, with a TTL or hop limit
of 1. Then scapy queries as IGMPv3 (general and about one group), MLDv2, IGMPv2 and MLDv1 queriers would, and checks the
answer's version, destination, records and time; after the IGMPv2 query a leave is an IGMPv2 leave to all routers,
and after the MLDv1 one, a done. On virtio-net on four boards, the 82574L and 82576 on `q35` and `virt`, the GEM on
`sifive_u` and the LAN9118 on `mps2-an385`: 10 runs.

**mDNS and DNS-SD.** `kcore::net::mdns::respond` answers a query for `<name>.local`'s A and AAAA records, for
`_services._dns-sd._udp.local`'s PTR to each service type, for each type's PTR to its instance with the SRV, TXT and
addresses in the additional section as RFC 6763 §12 asks, and for an instance's SRV and TXT. Unique records have the
cache-flush bit. A question with its QU bit set is answered to the asker, and a query from a port that isn't 5353, a
one-shot resolver's, is answered to its port with its ID and question, no cache-flush bits and TTLs of at most 10 s
(RFC 6762 §6.7). `hermes::net::mdns::start_responder` runs it on a thread, on port 5353 of both versions of IP, in
224.0.0.251 and ff02::fb, sending with a TTL of 255 and announcing everything twice, a second apart, when it starts. The
resolver, with `MDNS_RESOLVER`, sends `dns::resolve`'s query for a `.local` name from an ordinary port to the group,
and takes an answer with the cache-flush bit, which plain DNS doesn't. zeroconf, as a stranger, browses for
`_hermes._udp`, finds it by DNS-SD's meta-query, resolves the instance to its host, port and TXT, and the host to its
IPv4 and link-local IPv6 address by its own A and AAAA queries, and gets no answer for a name that's nobody's; and the
image resolves `linux-peer.local`, which zeroconf publishes, on 4 boards and the 82574L.

Not here: probing for a name before it's used, so no conflicts are found (§8.1); known-answer suppression (§7.1); NSEC
for a name with none of the type asked (§6.1); goodbyes; answers delayed by 20 to 120 ms (§6); more than a datagram's
worth of records. The address records are those the interface has when the question comes, so a responder started
before it has an address answers with what it has by then.

**DHCPv6.** `kcore::net::dhcpv6::Client` is RFC 8415's: a Solicit within `SOL_MAX_DELAY`, with DUID-LL as its
identifier, Elapsed Time and an ORO for DNS servers, for an IA_NA, an IA_PD or both; the first Advertise that gives any
of them, then a Request to that server, given up on after `REQ_MAX_RC` and back to Solicit; then Renew to that server at
T1, Rebind to any at T2, and everything lost at the end of its valid lifetime or on NoBinding. Retransmission is §15's:
each wait twice the last to a maximum, with a tenth either way at random. T1 and T2 left at 0 by the server are a half
and four fifths of the shortest preferred lifetime. An IA with a status that isn't success is that IA not given: dnsmasq
answers an IA_PD with NoPrefixAvail inside it, and the address alone is taken. The address goes on the interface as a
/128, as DHCPv6 gives no prefix length, and through duplicate address detection; what's on the link is a router's to
say, and with dnsmasq's router advertisements the image reaches 2001:db8::1 through it. A delegated prefix is only said,
by `Interface::dhcpv6_lease`, as Zephyr's is: nothing here routes.

dnsmasq 2.92, the host's, runs unprivileged in the namespace with a range of 2001:db8::100 to ::1ff and its shortest
lease, two minutes, so T1 is a minute in; the image says what it got from the address it got, which the peer holds to
dnsmasq's own log, and then that it renewed, which dnsmasq has to have logged too, on `virt` and `q35`. dnsmasq has no prefix delegation, so
`dhcpv6_pd` has a server written in the peer from RFC 8415, its messages made and read by scapy's DHCPv6 layers, giving
an address and a /56 with T1 at 20 s and sending router advertisements: that's *runs* against our own server, though
not our own encoder. Rebinding, the lease running out, NoBinding and a Request given up on are host-tested only.
Not here: rapid commit, Confirm, Release, Decline, Reconfigure, information-request, more than one IA of each kind,
choosing among Advertises by preference, relays.

**poll, select and getaddrinfo in C.** `poll` looks at each descriptor: a socket by its kernel socket's readiness, which
§7.27's `Event` keeps (`READABLE` as `POLLIN`, `WRITABLE` as `POLLOUT`, `FAILED` as `POLLERR`), files and the console's
output as always ready, and a descriptor that isn't open as `POLLNVAL`; an unconnected stream has hung up, as on Linux.
If nothing's ready it waits on every socket's event at once by `hermes::poll`, up to `ZVFS_POLL_MAX` of them, and looks
again when one changes or time's up, so nothing is polled in a loop. `select` is over it, with an `fd_set` of
`FD_SETSIZE` 256. A nonblocking `connect` was ETIMEDOUT before, as the kernel's connect with no wait gave up and closed
the socket; now `TcpStream::connect_nonblocking` leaves it connecting, `connect` says EINPROGRESS, then EALREADY, `poll`
says `POLLOUT` once it's connected or `POLLERR` if it couldn't be, and `SO_ERROR` says why. `getaddrinfo` takes numeric
addresses and ports, the wildcard or loopback with no host, and names by `hermes::net::dns`, A then AAAA; a port must be
a number, with no services database; `ai_canonname` is the name asked. `tests/c:net` has Python's TCP and UDP echo
servers on Linux's side, one that answers late, a closed port, a client connecting in to the image's listener, and
dnsmasq as the DNS server for `.test`, whose log has to show the image's A and AAAA queries, on 3 boards.

**What testing found.** scapy 2.8.0's `ICMPv6MLReport2` keeps only the first of several records of a report, even one
it built itself, so the peer reads each record with scapy's own record layer, one at a time. scapy's `DHCP6(data)` stays
the base class; `_dhcp6_dispatcher`, which its UDP layer uses, gives the message's own. zeroconf's `AddressResolverIPv4`
says every address in its cache for a name, of both versions, unless asked for one. A mutation, a bad IGMP checksum
taken, survived the first test of it, which changed the group as well, so a query about a unicast address was refused
anyway; the test now changes only the checksum. dnsmasq can't start as `--keep-in-foreground` in Bazel's sandbox, as it
changes group, and the namespace's groups aren't mapped.

**Not here, and why.** DTLS 1.2 and TLS 1.2, and so `LWM2M_DTLS_SUPPORT`, were left for a round of their own: §7.69.

### 7.67 Bluetooth LE, round 2: encryption, bonding, several connections, and a CCM for Renode

§7.49's stack paired to an LTK and stopped there: its link layer had no LL_ENC_REQ, and Renode has no model of the
nRF52840's CCM, so Zephyr's controller couldn't encrypt on it either. This round encrypts, bonds and keeps bonds, and
holds more than one connection, each against Zephyr's own controller and host where it can be had.

| What | Where | Against | State |
|---|---|---|---|
| The encryption start and pause procedures, AES-CCM, MIC, packet counters | `ccm.rs`, `ll.rs` | Zephyr's controller, both roles, on Renode's model of its CCM, and `ble_air_check.py` decrypting with pyca | runs |
| LE Start Encryption, LTK Request, Encryption Change, Key Refresh | `controller.rs`, `host.rs` | Zephyr's host as master and as slave | runs |
| SMP's phase 3: identity keys, responder first; bonding | `smp.rs`, `host.rs` | Zephyr's SMP, taking this end's identity | runs; Zephyr gives none, having no privacy |
| Encrypting again from a bond, no pairing | `host.rs` | Zephyr's central from a Security Request, and Zephyr's peripheral asked straight | runs |
| `BT_SETTINGS`: bonds and the IRK in settings | `kernel/src/bluetooth.rs` | Zephyr's central, across a warm reset | runs |
| Several connections, `BT_MAX_CONN` | `ll.rs`, `host.rs` | two of Zephyr's peripherals at once; Zephyr's central and a sensor of Hermes's at once | runs |
| A model of the nRF52840's CCM for Renode | `tools/qemu_runner/renode/NRF52840_CCM.cs` | the Core Specification's sample data and pyca's AES-CCM, on Renode | runs |
| Legacy pairing, passkeys, numeric comparison, OOB, privacy | | | absent |

**The stranger, and why a model.** Of the three ways the brief gave:

1. Antmicro's other prebuilt nRF52840 Bluetooth ELFs. Renode 1.17.0's own tests and scripts name four: `central_hr` and
   `peripheral_hr`, v2.6.0, which §7.49 has; and `ble_hci_uart`, `ble_central_hr_hci_uart`, `ble_peripheral_hr_hci_uart`
   and `ble_observer_hci_uart`, v3.6.0, a host and its controller on two machines over UART. None pairs, bonds or holds
   two links of its own accord, and every one of them, a controller of Nordic's design on Renode, needs the CCM to
   encrypt, which Renode hasn't got.
2. Building Zephyr's samples: the same CCM is missing whatever's built, and Zephyr's controller has no CCM in software.
3. Against itself, with the air check reading what goes on air.

What makes 1 and 2 possible is a CCM for Renode. Renode compiles C# at run time (`include @file.cs`), so
`NRF52840_CCM.cs` is one, from the nRF52840's product specification, 6.6, at 0x4000F000 on interrupt 15: KSGEN takes the
33 bytes at CNFPTR, the session key, the 39-bit counter, the direction and the IV, as Zephyr's `struct ccm` has them;
CRYPT encrypts or decrypts INPTR's packet into OUTPTR's, in the extended length mode with S0, LENGTH and an S1 byte in
RAM, and MICSTATUS says whether the MIC was right. Zephyr's controller drives it as on the chip: it starts KSGEN itself,
CRYPT by the SHORTS bit to transmit, and by the PPI's fixed channel 25, the RADIO's ADDRESS, to receive. Renode's RADIO
writes a received packet to RAM whole before its ADDRESS event, and the PPI defers its task to the next synchronised
moment, ten microseconds on, so the model decrypting at once is in time for Zephyr's DISABLED interrupt, as the chip's
keeping pace with the radio is. The AES is .NET's. `renode_ccm_test` holds the model, on Renode, to the Core
Specification's sample data, Vol 6 Part C 1 (the master's LL_START_ENC_RSP, `9f cd a7 f4 48`), and to pyca's AES-CCM
at four lengths, both directions and the highest counter; and a MIC changed in one bit has MICSTATUS say so. The AAR,
which shares the address, has its registers but resolves nothing. With the model, the prebuilt `central_hr` and
`peripheral_hr` encrypt: so the stranger stays Zephyr v2.6.0's controller and host, now encrypting, and nothing had to
be built. Its CCM is code of this round's, but the procedures, the session key by Renode's own ECB, the counters and
which PDUs are encrypted are Zephyr's; and every PDU it encrypts is decrypted again by the air check, under pyca's
AES-CCM and a session key the check works out itself.

**The link layer's encryption** (`ccm.rs`, `ll.rs`, `BT_CTLR_LE_ENC`). `ccm::Session` is SK = e(LTK, SKD), SKD the
slave's SKDs over the master's SKDm, and the IV, IVm then IVs; AES-CCM with Vol 6 Part E 2.1's nonce, the 39-bit counter
and the direction bit, set for the master's, before the IV; a 4-byte MIC; and the header's first byte with NESN, SN and
MD masked out as the additional data, so that a retransmission's changed bits don't matter. It's written over an AES
block the link layer is given, and held to the sample data and to `kernel/crypto`'s CCM, which is OpenSSL's.

- Master: HCI's LE Start Encryption holds the host's data and sends LL_ENC_REQ with its Rand, EDIV, SKDm and IVm.
  LL_ENC_RSP's SKDs and IVs make the session; the slave's LL_START_ENC_REQ turns its encryption on both ways, and it
  answers with an encrypted LL_START_ENC_RSP; the slave's own ends the procedure, Encryption Change.
- Slave: LL_ENC_REQ is answered with LL_ENC_RSP, and its host asked, LE Long Term Key Request. With a key it takes
  only what's encrypted from then on and sends LL_START_ENC_REQ in the clear; the master's LL_START_ENC_RSP turns its
  sending on, and its own LL_START_ENC_RSP goes first, before data held. Without a key, LL_REJECT_IND, PIN or Key Missing.
- Again while encrypted: LL_PAUSE_ENC_REQ, encrypted; the slave's LL_PAUSE_ENC_RSP, encrypted, after which it takes
  what's in the clear; the master's in the clear; then LL_ENC_REQ as before, and Encryption Key Refresh Complete.
- While either procedure runs, data from the host waits, and only control PDUs go, the first of them moved ahead.
- A PDU is encrypted once, at its first sending, under the next counter, and sent the same until it's acknowledged.
  What comes is decrypted only if it's new by its SN, so a retransmission isn't counted twice; its counter is used up
  only if it's taken, as one that isn't, the flow control, comes again under the same counter.
- Once encryption's on, everything with a payload is encrypted: a MIC that's wrong, whether a forgery, a replay under
  an old counter, or a PDU in the clear, or a payload too short for a MIC, ends the connection at once, 0x3D.

**Timing: why the ECB.** The answer at TIFS is built in the RADIO's DISABLED interrupt, and with encryption that's
decrypting what came and encrypting the answer: eleven blocks of AES for a one-byte PDU each way. `kernel/crypto`'s AES,
RustCrypto's portable fixsliced one, given a key and a block each time, took 1.6 ms of Renode's virtual time for that at
the board's 64 MIPS: Hermes's LL_START_ENC_RSP went 1.8 ms after Zephyr's, which Zephyr's receiver, timed by its own
TIMER and PPI, had long given up on, and it sent its own again an event later. Renode doesn't keep TIFS for the sender,
but a receiver's own timeout it does. So the AES block is the nRF52840's ECB (`nrf_radio::ecb_encrypt`, `ecb` by phandle
in the devicetree), which Renode models, at once in virtual time, and the chip does in 7.2 µs a block. The link layer
is given the block cipher as a function, `Config::aes`, so it's `kernel/crypto`'s on the host. Zephyr's controller has
the CCM do it alongside the radio; Hermes's has the CPU do it in the interrupt, with the ECB, about 80 µs on the chip.

**The host** asks for Encryption Change, Key Refresh Complete and LTK Request. After pairing the initiator starts
encryption with the LTK at once, Rand and EDIV zero as LE Secure Connections has them; a slave asked for a key gives
the pairing's, just agreed, or its bond's with that peer, and only for a Rand and EDIV of zero; otherwise the negative
reply. `pair()` is Zephyr's `bt_conn_set_security`: a central with a bond encrypts with it, a peripheral sends Security
Request, and a central's SMP that's bonded with the peer that asks encrypts rather than pairs.

**SMP's phase 3 and bonding** (`BT_BONDABLE`, `BT_MAX_PAIRED`). Pairing Request and Response now say whether each end
bonds, and offer the identity key both ways; what's agreed is what both offer, and nothing if either doesn't bond. With
LE Secure Connections there's no LTK to send. Once the link's encrypted the responder sends Identity Information, its
IRK, and Identity Address Information, then the initiator its own; a key that wasn't agreed, or an address before its
IRK, fails the pairing. Then each host has a `Bond`: the peer's identity address, or its address if it gave none, the
LTK, and its IRK; up to `BT_MAX_PAIRED`, the oldest going. This device's IRK is from the RNG. Zephyr v2.6.0's samples
have no `BT_PRIVACY`, so Zephyr takes this end's identity and gives none.

**`BT_SETTINGS`.** With it, each bond goes into settings as `bt/bond/N`, its peer's identity, the LTK and the peer's IRK
in 23 or 39 bytes, and this device's IRK as `bt/irk`, through whatever backend the application chose before
`enable`, which loads them back into the host, in place: the host is 20 KiB, and the copies a move onto the stack makes
overflowed the main thread. Zephyr keeps `bt/keys/<address>` and `bt/id`; settings here are read by key, so these are
slots. `bond_settings_test` pairs with Zephyr's central, keeps the bond on flash simulated in retained RAM, resets warm,
and the new boot's host, given the key by the bond it loaded, is encrypted with by Zephyr's central from its own bond,
with no pairing. Waiting a second before disconnecting is the test's: Zephyr has to have this end's identity to keep
the bond, and LL_TERMINATE_IND would go ahead of it, as this link layer puts it first.

**Several connections** (`BT_MAX_CONN`, up to four). The link layer's state is standby, advertising or scanning, and
beside it a slot for each connection, each with its own transmit queue; a connection's handle is its slot and one, and
everything about it, HCI's events, ACL data and the host's own, says which.

- Connections' events come first. When nothing's on air the link layer takes the soonest event, after skipping any
  already too close to start, as a slave's latency would, which the supervision timeout bounds. Advertising and
  scanning go between: a step of theirs is woken by the next event at the latest, and one that would still be on air
  then, a packet and its answer, is put off until after it, and its state machine carries on from where it was.
- An event's exchanges go on while another fits before this connection's next event, and before any other's.
- A central chooses each new connection's transmit window offset, in 1.25 ms, so that its anchors are as far as can
  be from every other connection's: halfway, for two of one interval. A peripheral's anchors are its central's, so a
  node that's both has events that sometimes collide when the intervals differ, and the later is skipped.
- Advertising connectably and initiating are refused, Connection Limit Exceeded, without a slot free.

The host keeps a connection for each handle: its L2CAP reassembly, SMP pairing, LTK and encryption, and the GATT
server's CCCDs and ATT_MTU for that client, swapped into the one server's while it answers that client, as the values
are everyone's. A notification goes to each client subscribed. The GATT client has one procedure at a time, on any
connection. `hermes::bluetooth` takes a `Conn`, the handle, as Zephyr's calls take a `struct bt_conn *`.

| Test | Nodes | What it shows |
|---|---|---|
| `tests/bluetooth:encryption_peripheral_test` | a sensor of Hermes's, Zephyr's `central_hr` | Security Request, pairing, Zephyr encrypting with its controller on the CCM model, Hermes's identity taken, bonding; notified encrypted; back, and encrypted from the bond with no pairing. The air check decrypts 8 and 12 PDUs |
| `encryption_central_test` | a central of Hermes's, Zephyr's `peripheral_hr` | Hermes encrypting, Zephyr's slave on the model; notified encrypted; the key changed by pausing; back, from the bond |
| `bond_settings_test` | a sensor, Zephyr's `central_hr` | bonds in settings across a warm reset, the key from the bond loaded |
| `pairing_central_test`, `pairing_peripheral_test`, `pairing_test` | as §7.49 | each now encrypts after pairing |
| `multi_central_test` | a central of Hermes's, two of Zephyr's `peripheral_hr` | two connections at once, each subscribed and notifying, every event of each on its channel by the air check |
| `multi_role_test` | a node of Hermes's, Zephyr's `central_hr`, `multi_sensor` | the node a peripheral to Zephyr's central and a central to Hermes's sensor at once, notifying and notified |

On the host, `kcore_bluetooth_test` has encryption against a simulated air that loses and corrupts, a forger's wrong
MIC, replay, PDU in the clear and short PDU each ending the link, pausing and a new key, data held while encryption
starts, a host with no key, different keys; phase 3 both ways and a key not agreed; bonds, a bond for another peer, a
Rand and EDIV that aren't LE Secure Connections'; a central with two peripherals and a node that's both roles, nothing
of theirs on air at once and anchors half an interval apart; a sensor with two centrals whose subscriptions are each
its own. `tools/qemu_runner:renode_ccm_test` is the model on Renode, and `ble_air_check_test` the check's decryption.

**Kconfig**, Zephyr's names: `BT_CTLR_LE_ENC`, `BT_BONDABLE`, `BT_MAX_PAIRED`, `BT_SETTINGS`, `BT_MAX_CONN`. The nRF52840
DK's devicetree has the ECB, `reserved` as the others the radio's driver owns, by the RADIO's `ecb` phandle.

**What's not here.** LL_CONNECTION_PARAM_REQ, Data Length Extension, LE Ping's procedure on air, LL_VERSION_IND on air,
filter accept lists, ADV_DIRECT_IND and the 2M PHY (Renode's medium times every packet at 1M, `ScheduleRadioEvents`'s own
note, so 2M would be a model of a model): *absent*, as before. L2CAP's credit-based channels and GATT indications
confirmed against a peer: *absent*, and indications *model*. Mesh: *absent*. Legacy pairing, passkeys, numeric
comparison, OOB and privacy (resolvable addresses, the AAR) *absent*: this end distributes its IRK, but never uses a
resolvable address of its own, and resolves none.

**What mutations found.** `ci/mutation_test.py bluetooth:` has 26 more, 59 in all: a wrong MIC accepted, a replayed
counter accepted (the receive counter not moving on), a data PDU in the clear accepted after encryption, encryption
without the direction bit, the session key from SKD the wrong way round, NESN and SN authenticated, a retransmission
encrypted again, data not held while encryption starts, the slave's LL_START_ENC_RSP behind held data, the ECB given
its key backwards, an identity address before its IRK taken, keys given without bonding, the responder waiting for
keys it gave, another peer's bond given, a key given for any Rand and EDIV, bonds never forgotten, bonds not loaded
from settings; the CCM model taking any MIC and without the direction bit; the air check taking any MIC and counting
retransmissions; and for several connections, a new connection's anchors anywhere, an event running into another
connection's, advertising and scanning over connection events, more connections than there's room for, and one
client's CCCDs every client's. Those that both ends of Hermes's would get wrong alike, SKD's order, NESN and SN in the
MIC, the ECB's key, the responder's wait, are tried against Zephyr, which catches them. All 26 are caught. Three
survived at first. An IRK taken though no key was agreed is a guard that can't fire, as with the identity key the only
one, phase 3 is over the moment nothing's expected, so it's gone, and the address-before-IRK guard tried instead. The
air check counting retransmissions survived on Renode, which loses nothing, so the check's own test has a
retransmission now. And a new connection's anchors anywhere survived against Zephyr: two connections whose events
collide still work, as the later event's skipped and the supervision timeout is far, so that mutation is the host's,
where the anchors' distance is asserted.

### 7.68 Disks and SD hosts on QEMU's models: NVMe, SD over SPI, the BCM2835 SDHost, a semihosted disk, and Xilinx's SDHCI

Hermes's disks were virtio's, a USB stick's, an SD card on `sdhci-pci` and CFI flash. This round adds the disk and SD
host drivers of Zephyr's that QEMU 10.1.5 has a model of, each held to §7.44's standard for its USB disk: a FAT
filesystem the host's `mkfs.fat` made and `mtools` put a file on, read and written by Hermes, then checked after the
run by `fsck.fat` and `mtools`. The runner's `disk` machinery does that for every one of them; a semihosted disk is the
same image made in QEMU's own directory, by the runner's new `--disk-semihost`.

| What | Where | Kconfig, compatible | Against | State |
|---|---|---|---|---|
| NVMe: admin queue, Identify, one I/O queue pair, Read, Write, Flush, PRPs and PRP lists, several namespaces | `hermes_kcore::storage::nvme`, `hermes_drivers::storage::nvme`, `hermes::storage::nvme` | `NVME`, `NVME_IO_ENTRIES`, `NVME_MAX_NAMESPACES`, `NVME_REQUEST_TIMEOUT`; `nvme-controller` | QEMU's `nvme` on q35, arm64's and riscv64's `virt`, by MSI-X, INTx and polling | runs |
| A completion after its command was given up on; a controller slow to be ready, fatal, failing a command; doorbell strides | the same | | a model of a controller | model |
| SiFive's SPI controller | `hermes_kcore::spi::sifive`, `hermes_drivers::spi::sifive` | `SPI_SIFIVE`; `sifive,spi0` | `sifive_u`'s QSPI2 | runs |
| An SD card in SPI mode: CRC7, R1/R2/R3/R7, data tokens, CRC16 both ways | `hermes_kcore::storage::sd_spi`, `hermes_drivers::storage::sd_spi` | `SPI_SDHC`; `zephyr,sdhc-spi-slot` | QEMU's `ssi-sd` and `sd-card-spi`, 64 MiB and 4 GiB, and an empty slot | runs |
| Bad CRCs, error tokens, refused writes, endless busy, a card that never wakes | the same | | a card on the host, byte by byte | model |
| The BCM2835 SDHost | `hermes_kcore::storage::sdhost`, `hermes_drivers::storage::sdhost` | `SDHC_BCM2835_SDHOST`; `brcm,bcm2835-sdhost` | QEMU's `bcm2835-sdhost` on `raspi4b`, 64 MiB and 4 GiB | runs |
| Its FIFO's pacing, busy waits, CRC16 and command timeouts | the same | | a model of the controller | model |
| A file on the host as a disk | `hermes::storage::semihost_disk` | `DISK_DRIVER_SEMIHOST`; `zephyr,semihost-disk` | QEMU's semihosting on six boards | runs |
| Xilinx's SDHCI, by programmed I/O | `hermes_drivers::storage::sdhci`, `hermes::storage::xlnx_sd_card` | `XLNX_SDHC`; `xlnx,versal-8.9a` | QEMU's `sysbus-sdhci` on `xlnx-zcu102` and `xlnx-versal-virt`, 64 MiB and 4 GiB | runs |
| ADMA2, UHS-I, eMMC on Versal, Zynq-7000's `arasan,sdhci-8.9a`; NVMe's SGLs, several queue pairs, CMB; SD over SPI's multi-block commands | | | | absent |

Each symbol builds what it names and nothing else does. The controller nodes on boards that always have them, `sifive_u`'s
QSPI2 and its slot, `rpi_4b`'s SDHost, ZynqMP's and Versal's first SDHCI, are enabled; NVMe's, on q35 and both virts,
is disabled for an overlay to enable, as a controller that isn't there isn't. Zephyr's name for the SPI slot's driver
is `SPI_SDHC`, not `SDHC_SPI`.

**NVMe.** `hermes_kcore::storage::nvme` is the controller's protocol, on a `Regs` and a `SharedMemory` as xHCI's is, and
`hermes_drivers::storage::nvme` finds QEMU's `nvme`, Red Hat's `1b36:0010`, through the PCIe class, places its first
region at the node's `bar-address`, lets it reach memory and routes its vector 0: by MSI-X to the local APIC on q35, by
INTx elsewhere, where QEMU's command line puts it at slot 4, whose INTA is the GIC's SPI 3 on arm64 and the PLIC's
source 32 on riscv64, or not at all, `interrupt-mode = "none"`, for completions to be looked for. Starting it is the
specification's order: CC.EN cleared and CSTS.RDY waited for, AQA, ASQ and ACQ written low half first, CC with 4 KiB
pages and 64- and 16-byte entries, RDY waited for, with CSTS.CFS an error; then Identify Controller, Set Features for one
queue pair, Create I/O Completion Queue, with vector 0 and interrupts enabled if there's a line, Create I/O Submission
Queue, the active namespace list, and Identify Namespace for each, as many as `NVME_MAX_NAMESPACES` keeps. A namespace's
size is NSZE, its block size the LBA format FLBAS names; one of 512-byte blocks is a `BlockDevice`, from
`hermes::storage::nvme::disk(nsid)`, and any other is listed and refused. CAP is read for MPSMIN, which has to allow 4
KiB, for MQES, which has to allow the queues, and for DSTRD, the doorbells' stride.

One command is outstanding at a time. A submission is the next slot of its queue, a barrier, and the tail doorbell;
the queue's full if the tail would meet the head the controller last reported in a completion's SQHD. A completion is
the entry at the completion queue's head whose phase tag is the one expected, which flips each time round; taking it
moves the head and rings the head doorbell, and one whose identifier is nobody's is passed over and counted. Each
command has `NVME_REQUEST_TIMEOUT` seconds of its own, from `Wait::begin`, as Zephyr's do, so a big transfer split into
several commands doesn't share one. A command given up on still owns the data buffer and the PRP list: a late read
would land on the next write's data, which would reach the disk as success. So nothing more is sent, and neither is
touched, until it has completed: the next command waits for it first, with a time of its own, and if it still hasn't
come fails as it did, until a reset takes it back. With INTx, QEMU holds the line while any completion queue has
something in it, which only whoever's waiting takes, so the handler masks vector 0 by INTMS and the waiter unmasks it
by INTMC before it sleeps again, for a tick at most. The line may be shared, so the handler first looks whether either
completion queue has an entry with the phase expected at its head, by heads and phases `hermes_kcore` keeps for it in
a corner of the shared memory the controller never reads, and claims nothing otherwise. MSI-X needs neither, and its
entry is written masked, unmasked only once its handler's connected; INTx that can't be connected is masked by INTMS.

Data goes through 64 KiB of the shared memory, so what a caller hands over can be anywhere, and a transfer is at most
that and MDTS: QEMU's MDTS is 7, 512 KiB, so 64 KiB it is, and a bigger transfer is several commands. The buffer is
page-aligned, so one page is PRP1 alone, two are PRP1 and PRP2, and more are PRP2 pointing at a list of every page but
the first. `nvme::prps` is the rule for any address, a PRP1 with an offset included, and is tested for that on the host;
on QEMU every transfer starts at a page. One list page has room for 512 entries, 2 MiB, which is past anything here.

`tests/storage:nvme` and `nvme_polled`, on q35, arm64's `virt` and riscv64's `virt`, are QEMU's controller with three
namespaces: the test's FAT disk as 1, a 32 MiB `null-co` that reads as zeros as 2, and a 16 MiB one of 4096-byte blocks
as 3. Transfers of 1, 7, 8, 9, 16, 17, 24, 128, 129 and 300 sectors are written, read back whole and a sector at a time;
eight I/O entries, `NVME_IO_ENTRIES=8`, go round 100 times and the admin queue's 16 round 40 times; a write to
namespace 2 leaves namespace 1 as it was; and FAT on namespace 1 is checked by `fsck.fat` and `mtools` after. The
interrupt test counts a read's interrupts with one, and none without.

`kcore_storage_test` has the same against a model of a controller written from the specification: it follows the
queues by their doorbells, walks PRPs and lists as a controller does and refuses any that break the rules, puts its
doorbells as far apart as its CAP says, and can be slow to get ready, fatal, fail a command, or hold a completion back
until after the command's been given up on, which QEMU's never does. QEMU's controller has more that isn't used: several
I/O queue pairs, SGLs, the controller memory buffer, namespace management, Dataset Management and Write Zeroes, and
interrupt coalescing are *absent*; MSI, which QEMU's `nvme` doesn't offer, is too.

**SD over SPI.** `sifive_u`'s QSPI2 has QEMU's `ssi-sd` on its chip select 0, with a `sd-card-spi` behind it that
takes `-drive if=sd`. `hermes_kcore::spi::sifive` is SiFive's controller, `SPI_SIFIVE`, `sifive,spi0`: SCKDIV for a clock
at or below what's asked, SCKMODE, eight-bit frames, and a FIFO of eight each way that's filled and emptied the same
number of frames at a time, as a frame that comes back with the receive FIFO full is lost. Its own chip selects are
held by CSMODE's HOLD and let go by OFF, hardware control off, with the line's CSDEF bit set for it to rest inactive:
under AUTO a real FU540 asserts it for every frame, which would select the card for the clocks it's to be deselected for.
QEMU's model drives a line to CSMODE's complement, so under OFF it stays active, and there the card is never
deselected, which its `ssi-sd` doesn't mind: frames sent deselected are *model*, the host's model of the controller
asserting under AUTO and HOLD and not under OFF. Anything left in the receive FIFO by a transfer that timed out is
drained before the next, which would take it for its own replies. The class has a new default method for it, `SpiController::hold_cs`, and a `ControllerCs` that makes
one of a controller's lines a `ChipSelect`, as a card has to stay selected across a command, its response and its
data. `SPI_SDHC`, Zephyr's name for `zephyr,sdhc-spi-slot`, is the slot, a child of its controller's node.

The card's side is `hermes_kcore::storage::sd_spi`: commands of six bytes ending in their CRC7, R1 found within eight
bytes, then R2's, R3's or R7's bytes after it; a block between a start token and its CRC16; a written block after a
byte's gap, its data response token, and the card held busy while it programs. CRCs are on: CMD59 asks the card to
check them, every command carries its CRC7 and every block written its CRC16, and every block read has its CRC16
checked here and is read again, three times at most, if it's wrong. Identification is CMD0, CMD8 for a version 2 card,
CMD59, ACMD41 until R1 isn't idle, CMD58 for the OCR, CMD9's CSD through a data token, and CMD16 for a standard
capacity card; what sort of card and how big come out of the CSD by `sdmmc`'s rules, which are shared.

QEMU's card is a stranger in two ways that show. Its R1 says idle only once the card has been in that state for a
command, so CMD0's is 0, not 1: an R1 with no error is taken, and readiness is the OCR's power-up bit after ACMD41,
which QEMU does get right. And it checks no CRC7 or written CRC16 at all, though it sends a real CRC16 with every block
it reads, which is what `every_block_read_comes_with_its_crc_right` holds it to, with no retries. Without a drive the
card isn't inserted and every byte is `0xff`: no answer to CMD0 is no card, `tests/storage:no_card_spi`. A deselected
`ssi-sd` gives `0x00`, which is how a chip select never held shows.

`tests/storage:sd_spi_fat16` and `sd_spi_fat32` are a 64 MiB standard capacity card, addressed by byte, and a 4 GiB
high capacity one, by block, each with FAT the host made and checks. The model in `kcore_storage_test` is a card byte
by byte on the wire, which checks every CRC7 once asked and CMD0's and CMD8's always, checks each written block's CRC16,
answers a byte late, holds the line low while busy, and can get a block's CRC wrong, send an error token, refuse a
write, stay busy for ever, refuse a read, or say idle only by its OCR as QEMU's does. Multi-block reads and writes,
CMD18 and CMD25, which QEMU's `ssi-sd` has, are *absent*: one block a command, as `sdmmc` is.

**The BCM2835 SDHost.** QEMU's `raspi4b` has two SD controllers, the SoC's SDHCI and Broadcom's own SDHost, and one
card, which its GPIO block moves between them by the function select of pins 48 to 53: at reset it's on the SDHCI,
and with all six at alternate function 0 it's on the SDHost. `SDHC_BCM2835_SDHOST`, `brcm,bcm2835-sdhost`, has the
driver set them, from the node's `hermes,gpio-fsel`, the GPIO block's address, where Zephyr has pinctrl, which no board
here has. `hermes_kcore::storage::sdhost` is an `SdHost` for `sdmmc`, as `sdhci-pci` is: SDARG, then SDCMD with its NEW
flag and the response's kind, done when NEW clears, failed if FAIL is set, with SDHSTS saying whether it timed out;
CRC7 errors taken except on an answer that has none, R3's; a busy wait by SDCMD's BUSYWAIT and SDHSTS's busy flag, with
its reporting enabled in SDHCFG and its interrupt unconnected; SDHBCT and SDHBLC before a data command, and the block
through SDDATA, paced by the FIFO's fill level in SDEDM, a write waited for until the FIFO's empty and the data state
machine is back in data mode, and SDHSTS's CRC16, FIFO and timeout errors failing it. A long response is all 128 bits,
its CRC byte zeroed for `sdmmc`. The card clock is the core's over SDCDIV + 2. Polled, as Zephyr's is.

QEMU's model is simple where the part isn't: commands finish inside the write that starts them, the FIFO moves inside
each access, and it has no CRC errors, busy time or data timeouts. Those are *model*: the SDHost's model in
`kcore_storage_test` fills and drains its FIFO a word per look at SDEDM, ends a busy wait a few looks late, and can time
a command out, get a block's CRC16 wrong, or never take a written block. `tests/storage:sdhost_fat16` and `sdhost_fat32`
on `rpi_4b` are a 64 MiB and a 4 GiB card through it, with FAT the host made and checks.

**A semihosted disk.** `DISK_DRIVER_SEMIHOST`, `zephyr,semihost-disk`, is a file on the host as a disk, opened by
§7.56's semihosting: `filename`, relative to QEMU's directory, `disk.bin` unless the node says, of `sector-count`
sectors of 512 bytes. A file that isn't there is made, and one that's shorter is filled out with zeros, as Zephyr's is.
Each read and write is a seek and the host's read or write, which it has done by the time it answers; a short read is an
error, as the size was checked. `hermes::storage::semihost_disk::open()` opens the devicetree's first, and dropping it
closes the file. The runner's `--disk-semihost` makes the test's FAT image in QEMU's directory under that name, so the
same `mkfs.fat`, `mtools` and `fsck.fat` stand on either side of it. `tests/storage:semihost_disk` runs on
`qemu_arm64`, `qemu_cortex_a9`, `qemu_cortex_m3`, `qemu_cortex_r52`, `qemu_riscv64` and `qemu_sifive_u`, a trap of each
kind but Xtensa's, whose `open` takes Linux's flags: not tried there.

**Xilinx's SDHCI.** ZynqMP's and Versal's SD host controllers are Arasan's, the SD Host Controller standard at an address
of their own, and QEMU's `xlnx-zcu102` and `xlnx-versal-virt` make them its generic `sysbus-sdhci`, version 3.00, with
`-drive if=sd,index=0`'s card in the first. So `XLNX_SDHC`, `xlnx,versal-8.9a`, is the existing `sdhci` driver with another front:
`Sdhci::at` the node's address in place of `Sdhci::find` on PCI, and `hermes::storage::xlnx_sd_card()`. Versal's memory
map now starts at 0xf1000000, where its controllers are. By programmed I/O only, so Zephyr's `XLNX_SDHC_PIO`; ADMA2, its
default on Versal, UHS-I's tuning and voltage switching, which QEMU's controller says it has, and eMMC on Versal's
second are *absent*. Zynq-7000's, `arasan,sdhci-8.9a` on `xilinx-zynq-a9`, isn't tried. `tests/storage:xlnx_sd_fat16`
and `xlnx_sd_fat32` on both boards.

**What's tried.** `//kernel/kcore:kcore_storage_test`, 37 cases of this round's on the host beside `sdmmc`'s 8: NVMe's
15, SD over SPI's 12, SiFive's controller's 4 and the SDHost's 6. On QEMU, 21 targets: `tests/storage:nvme` and
`nvme_polled` on three boards, `sd_spi_fat16`, `sd_spi_fat32` and `no_card_spi` on `sifive_u`, `sdhost_fat16` and
`sdhost_fat32` on `rpi_4b`, `semihost_disk` on six boards, and `xlnx_sd_fat16` and `xlnx_sd_fat32` on `qemu_zcu102`
and `qemu_versal`. Every one passed on its first run against QEMU but SD over SPI, whose first run found QEMU's R1.

**What mutations found.** `ci/mutation_test.py storage:` has 72, all caught: 30 for NVMe (the phase tag never flipping,
two pages by a list, a list from the first page, the doorbell stride ignored, the completion head never told, a late
completion taken for the one waited for, no timeouts, a failed command or a fatal controller taken as fine, 4096-byte
blocks taken for 512, transfers past MDTS, INTx never unmasked, the MSI-X entry not written, a command sent or the
buffer written while one given up on might still land, one given up on forgotten, one time for a whole transfer, a
doorbell before its barrier, every interrupt on a shared line claimed, the interrupt waking nobody, ...), 24 for SD over SPI
and SiFive's controller (a read's CRC16 unchecked, CRC16 by the wrong polynomial or from all ones, CRC7's polynomial, any
token taken for a start token, a refused write taken, no gap before a written block's token, busy never or for ever
waited for, each kind of card addressed the other way, readiness before the OCR says, R1's errors ignored, fewer than 74
clocks, an empty slot taken for an error, CRCs never turned on, more than a FIFO's worth at once, the chip select never
held, a chip select let go by AUTO or not left resting by CSDEF, a timed-out transfer's leftovers taken for replies,
the clock above what's asked), 11 for the SDHost, 5 for the semihosted disk and 2 for Xilinx's front. Three
survived at first. SiFive's controller written while its transmit FIFO said it was full: a FIFO's worth at a time, with
as many taken back before more, can never find it full, so that guard is kept and its mutation isn't, as nothing could
catch it. The SDHost's busy wait left out: the model only raised its busy flag when it was looked at, so now it refuses
a command while the card's busy, as a card does. And a semihosted disk read past the end of its file: a size checked
and a file filled out can't be short, so the test cuts one short from the host's side under an open disk, and it's an
error, not old data. CRC7 and a written block's CRC16 are held to the model alone: QEMU's card checks neither. A review
found more: the buffer a timed-out command still owned, one time for every command of a transfer, MSI-X unmasked before
its handler, SiFive's AUTO and a timed-out transfer's leftovers, a model whose barrier was no barrier, an interrupt
test that the tick's poll passed by itself, and a shared INTx claimed blind; each has its test and mutation now. The
handler's claim on a shared line is held to the host's model of the heads and phases it reads: on QEMU no other device
shares its line.

### 7.69 TLS 1.2, DTLS 1.2, and LwM2M and MCUmgr over DTLS

§7.37's TLS was 1.3's alone, so nothing that Zephyr's mbedTLS sockets reach with 1.2 could be reached: not a server of
1.2 alone, not DTLS, and so not LwM2M's `coaps://` or MCUmgr's DTLS transport. Now all four are here, each against a
stranger.

| | Where | Kconfig | Against | Label |
|---|---|---|---|---|
| TLS 1.2, client and server, beside 1.3 on the same connection | `hermes_crypto::tls::v12`, `TlsStream` | `NET_TLS`, `NET_TLS_SERVER` | The TLS list's PRF vectors and OpenSSL's `TLS1-PRF`; `openssl s_server`/`s_client` on the host; Python's `ssl` (OpenSSL 3.5.9) through QEMU | *runs* |
| Credentials by tag | `hermes::net::tls_credentials` | `TLS_CREDENTIALS`, `TLS_MAX_CREDENTIALS_NUMBER` | The same, by tag | *runs* |
| DTLS 1.2, client and server | `hermes_crypto::tls::dtls`, `hermes::net::dtls::DtlsSocket` | `NET_SOCKETS_ENABLE_DTLS` | `openssl s_server -dtls1_2` and `s_client -dtls1_2`, on the host and through QEMU, with datagrams lost on purpose | *runs* |
| LwM2M over DTLS with a PSK | `lwm2m::Client::new_secure` | `LWM2M_DTLS_SUPPORT` | Eclipse Leshan 2.0.0-M18 (Californium's Scandium) | *runs* |
| MCUmgr over DTLS | `mcumgr::udp` | `MCUMGR_TRANSPORT_UDP_DTLS`, `MCUMGR_TRANSPORT_UDP_DTLS_TLS_TAG` | `tools/mcumgr` with `openssl s_client -dtls1_2` as its pipe | *runs* |
| LwM2M bootstrap, LwM2M certificate mode, DTLS connection IDs, RSA | | `LWM2M_RD_CLIENT_SUPPORT_BOOTSTRAP`, `LWM2M_DTLS_CID`, `TLS_DTLS_CID` not added | | *absent* |

**TLS 1.2.** Its handshake is a module of its own, `v12::Handshake`, which takes whole messages with what of them goes
in the transcript and gives its own through a `Flight`, so that TLS on a stream and DTLS differ only in framing. The
suites are ECDHE_ECDSA with AES-128-GCM, AES-256-GCM (so the PRF and transcript with SHA-384), ChaCha20-Poly1305 and
AES-128-CCM-8, over X25519 or P-256, the server's key Ed25519 (RFC 8422) or P-256; and plain PSK with AES-128-GCM and
AES-128-CCM-8, LwM2M's mandatory suite. §7.50's CCM took only 802.15.4's 13-byte nonces; it now takes any RFC 3610
allows, TLS's 12 with a three-byte length, held to NIST SP 800-38C's examples and OpenSSL's `AESCCM`. The PRF is
P_hash over HMAC (RFC 5246 §5), held to the vectors posted to the IETF's TLS list, which OpenSSL 3.5's
`openssl kdf TLS1-PRF` gives too. The record layer's nonce is the 4-byte salt and the 8-byte sequence number sent
explicitly, or for ChaCha20 XORed into the 12-byte IV; the additional data is the sequence number, type, version and
length. What's refused, and how:

- The extended master secret (RFC 7627) is required both ways: a peer without it is refused with `handshake_failure`,
  OpenSSL's `-no_ems` included. Zephyr's mbedTLS only prefers it.
- Renegotiation (RFC 5746): `renegotiation_info` is sent empty and refused unless it comes back empty; a HelloRequest
  or a second ClientHello is answered with a `no_renegotiation` warning and nothing else, which OpenSSL, as a server,
  takes as the end, and as a client, as a refusal (both on the host). In DTLS, as mbedTLS has it, a client still warns,
  and a server that's done drops a new ClientHello without a word.
- A PSK identity the server doesn't know goes on with a key no one has, made from the handshake's own secret, and fails
  at the client's Finished as a wrong key does, so which identities exist can't be asked of it.
- Version negotiation follows the suites, as `TLS_CIPHERSUITE_LIST` does: a client offering suites of both says so in
  `supported_versions`, and takes whichever the server picks; a server that does 1.3 gives it to a client of 1.3, and
  1.2 otherwise, with RFC 8446's downgrade sentinel in its random, which a client that offered 1.3 refuses.
- Nothing's application data before the peer's Finished has been checked, in constant time; the Finished covers the
  whole transcript, and in the extended master secret so does the key block.
- The server's ServerKeyExchange is checked against its certificate's key, and the chain against the anchors, as
  §7.37's; `PeerVerify::None` (`TLS_PEER_VERIFY_NONE`) skips the chain and nothing else.

A server never asks for a client's certificate, and a client asked for one sends none. No session IDs or tickets, so no
resumption; no client certificates; no RSA, for want of a crate in the tree, *absent*.

Two ends that only agree with each other prove little, so `kernel/crypto:openssl_test` holds each end to OpenSSL on the
host: this client against `openssl s_server` with each suite and both keys (Ed25519 with X25519, P-256 with P-256),
PSKs and a wrong one, both versions offered against 1.3 and 1.2, `-no_ems`, `-verify` asking for a certificate, and a
HelloRequest typed in; `s_client` against this server likewise, with `s_client`'s `R` to renegotiate. Then
`tests/net:tls12` does it through QEMU on the four virtio-net boards against Python's `ssl`, which is OpenSSL 3.5.9:

| Case | OpenSSL's end | What happens |
|---|---|---|
| Each ECDHE_ECDSA suite, 15 KB echoed | 1.2 alone, P-256 chain with an intermediate | Connects; `tls-last` names the same suite |
| An Ed25519 server of 1.2 alone | Picks by its own preference | Both name the same suite |
| Both versions offered | Both versions; 1.2 alone | 1.3; 1.2; and 1.2 from a server of both to a client of 1.2 alone, with the sentinel |
| Each PSK suite; a wrong key | `set_psk_server_callback` | Connects; `bad_record_mac` |
| Anchors by tag | 1.2, P-256 chain | Refused (`UnknownIssuer`) with the Ed25519 CA's tag alone; taken with the P-256 CA's |
| OpenSSL connecting in, each suite, a PSK, and 1.3 | `tls12-connect`, through `hostfwd` | The image's server, its chain, key and PSK from tags; 1.3 with a P-256 CertificateVerify |

**Credentials by tag.** `TLS_CREDENTIALS` is Zephyr's volatile store: CA certificates, this end's certificate and key,
and PSKs with identities, borrowed, one of each type under a tag, `TLS_MAX_CREDENTIALS_NUMBER` in all. `Credentials::
from_tags` is `TLS_SEC_TAG_LIST`: anchors, chain, key and PSKs gathered from the tags given, and a tag with nothing
under it is `NotFound` at once. Keys are DER, PKCS #8 for Ed25519 and P-256 and SEC 1 for P-256, as OpenSSL writes them.
The rest of Zephyr's socket options are fields: `TLS_HOSTNAME` is `server_name`, `TLS_CIPHERSUITE_LIST` the suites,
`TLS_PEER_VERIFY` `peer_verify`, `TLS_DTLS_ROLE` which of `connect` and `accept`, `TLS_DTLS_HANDSHAKE_TIMEOUT_MIN` and
`MAX` `DtlsConfig`'s. They aren't socket options because Hermes's sockets are types, not descriptors; C's sockets
(§7.46) have no TLS at all, *absent*. `NET_TLS` stays the name of what Zephyr calls `NET_SOCKETS_SOCKOPT_TLS`.

**DTLS 1.2** (RFC 6347) is TLS 1.2's handshake with its own framing, sans-I/O as §7.37's TLS is, the caller keeping the
clock:

- Records have an epoch and a 48-bit sequence number, both in the additional data with the record's own version. The
  epoch with keys has a window of the last 64: a record already seen, or older than the window, is dropped before it's
  opened, and marked seen only once it has opened, so a forgery takes no number. A record that doesn't open is dropped
  without a word (RFC 6347 §4.1.2.7), as is one of an epoch not being read.
- Epoch 0 is in the clear, so anything in it might be anyone's, and only what the handshake expects next is taken from
  it. It has no window, as forged numbers would move one past the peer's. A fragment past its message's end, a message
  longer than there's room for, a HelloVerifyRequest out of turn or badly made, any message while a ChangeCipherSpec
  is due, and an alert, fatal or not, are dropped; a second first fragment of another length starts the message again.
  An alert in the clear is heard (`heard_alert`) and ends nothing, so a peer's own refusal before its keys costs a
  timeout. What still holds against this is only what epoch 0 can give: someone on the path who sends, before the
  peer, a well-made message of the number the handshake expects can still spoil that handshake, which then fails at
  the Finished or times out. With keys, a malformed message is the peer's, and fails the connection.
- The server's cookie is stateless (`check_hello`): an HMAC-SHA-256, under a secret from the CSPRNG, of the peer's
  address and port and the whole ClientHello but the cookie. Until a ClientHello comes back with a good one, the server
  keeps nothing; the HelloVerifyRequest keeps the hello's record sequence number and message_seq, and the server's
  records start after it. A hello numbered past message_seq 16, or whose record number leaves the server's none to go
  on with before 2^48, gets no answer.
- Handshake messages come in fragments, in any order, up to 8 separate runs of a message at once; only the message
  expected next is put together, and a later one is dropped, to come again; one half put together is forgotten when
  the epoch changes. The transcript has each message as if whole, with its DTLS header.
- What each end sends between hearing from the other is its flight, kept and sent again if no answer comes within the
  timeout, which starts at `handshake_timeout_min_ms` and doubles, the handshake failing with `TimedOut` when it would
  pass `handshake_timeout_max_ms`: mbedTLS's 1 s and 60 s by default, as Zephyr's. A message of the peer's last flight
  coming again means it never got this end's, which goes again at once, but no more than once a timer's period however
  often the peer's comes (RFC 6347 §4.2.4); the server's last flight, its Finished, waits for nothing and goes again
  only that way.
- Datagrams are at most `max_datagram` bytes, Zephyr's `NET_SOCKETS_DTLS_MAX_FRAGMENT_LENGTH`, 1024 by default.

On the host, `crypto_test` runs both ends through a network the test controls: each suite with a cookie first,
200-byte datagrams, each datagram of a handshake lost in turn, the server's last flight lost, nothing answered at all
(retransmissions at 1, 3 and 7 s, then failing at 15 s with 8 s the most), every datagram twice and records in
reverse, every bit of a record changed, records of another epoch or below the window, application data sealed where
the Finished should be, wrong Finished from either end, a cookie for another peer or hello, hellos numbered too far,
each of the things in the clear above sent mid-handshake (which has to finish with no timeout), a forged record far
ahead of the window, a record opened as another epoch's, half a message before the epoch changes, the peer's flight
coming twenty times at once, renegotiation both ways, and 3000 rounds of garbage.
`openssl_test` puts this client against `s_server -dtls1_2` with each suite and PSK, and with `-mtu 300` and the
server's first datagrams lost, and `s_client -dtls1_2` against this server, cookie and all. `tests/net:dtls`, on the
four virtio-net boards, does it through QEMU's slirp with `tools/net_peer/dtls_peer.py`'s relay between the image and
OpenSSL, which loses the datagrams a case names:

| Case | What happens |
|---|---|
| This client against `s_server -dtls1_2`, each suite and the PSK, a line echoed by OpenSSL | Connects; `s_server` names the same suite |
| s_server's first HelloVerifyRequest, its first datagram after the cookie, and the hello sent again for it, lost | Connects, after three timeouts (1.5 s on QEMU); the relay counts what it dropped |
| `s_client -dtls1_2` against this server, each suite and the PSK | Verifies the P-256 chain; the line comes back |
| The same with `s_client`'s hello after the cookie, and the server's first datagram, lost | Both retransmit; connects |

`DtlsSocket` is a client of one server, or a server answering hellos statelessly until one comes back with a good
cookie, and then that peer's alone, as Zephyr's DTLS server sockets are. Records of a wrong PSK's Finished being
dropped as any other bad record, a server with a client of the wrong key waits out its handshake's timeouts, as
mbedTLS's does; and as the server's alert then is in the clear, the client waits out its own.

**LwM2M over DTLS.** `Client::new_secure` is the same client with its CoAP in a `DtlsSocket`, and Security Mode 0 for a
PSK. `tests/cellular:lwm2m_dtls`, on the three boards of `lwm2m`, gives Leshan the endpoint's PSK by its REST API
(`PUT /api/security/clients/`), is told Leshan's CoAP-over-DTLS port, and runs `lwm2m`'s checks (reads in three
formats, a write read back, Discover, Write-Attributes, Observe and notifications, a lifetime written and the Update
after it, Security refused, Reboot executed), with Leshan's own word that the registration is secure. Scandium chose
`TLS_PSK_WITH_AES_128_CCM_8`, with the extended master secret. Certificate mode is in `new_secure`'s reach, but no test
gives Leshan a certificate to check this end's against, so it's *absent* as a claim; there's no client certificate
anyway. Bootstrap is *absent*: the bootstrap server is Leshan's `leshan-demo-bsserver`, another artefact than §7.43
fetched, and the client has no bootstrap state machine.

**MCUmgr over DTLS.** With `MCUMGR_TRANSPORT_UDP_DTLS`, port 1337 takes DTLS records alone, from one client at a time,
with the PSK the application has added under `MCUMGR_TRANSPORT_UDP_DTLS_TLS_TAG`, and PSK suites alone; a client that
says nothing for 5 s (Zephyr's `NET_SOCKETS_DTLS_TIMEOUT`) gives the port up. A certificate isn't enough: with no
client certificates to ask for (Zephyr's `MCUMGR_TRANSPORT_UDP_DTLS_CLIENT_AUTH`, *absent*), its suites would let any
client upload, test and reset, so a tag without a PSK isn't served, and a certificate beside a PSK isn't offered. Python's standard library has no DTLS, so
`tools/mcumgr`'s client gets `smp.OpensslDtls`, which has `openssl s_client -dtls1_2 -quiet` as its pipe: a packet
written in one write is one record, and what comes back is split by SMP's header. `tests/boot:smp_dtls_test`, on the
three bootloader boards: SMP in the clear unanswered, echo and parameters, a 680 KB image uploaded over DTLS, tested,
reset into over SMP, and confirmed in a new session; a client with no PSK asking for a certificate's suite, refused
though the tag has a certificate and its key; and a wrong PSK getting nothing.

**What it costs.** A `Connection` grew from about 1.5 KiB to 2.7 KiB (on a 64-bit host), mostly the transcript's SHA-384 and the room for
1.2's handshake. 1.2's records are kept where 1.3's keys are, its key block as bytes until each ChangeCipherSpec, and its
handshake out of line, so that 1.3 doesn't carry its frames; still, `tests/crypto:handshake`, with two connections in
one thread, needed 20 KiB of stack where 16 KiB had done, and has 24 KiB now. On `qemu_cortex_m3` with `-icount
shift=0`, in instructions, client and server:

| TLS 1.2 handshake | Client | Server |
|---|---|---|
| ECDHE_ECDSA, X25519, Ed25519 chain of one | 7.4 M | 5.7 M |
| ECDHE_ECDSA, X25519, P-256 chain with an intermediate | 24.2 M | 10.7 M |
| PSK, AES-128-CCM-8 | 1.6 M | 0.2 M |

A PSK handshake is the PRF and nothing else, which is why LwM2M devices use it. Code, by `tests/crypto:size_*` on
`qemu_cortex_m3` as in §7.37: a client now adds 200 KiB of text where it added 164 KiB, and a server 44 KiB more where
it added 20, as nothing decides at build time which version an image speaks; read-only data is as it was. A Kconfig
symbol to leave 1.2 out (mbedTLS's `MBEDTLS_SSL_PROTO_TLS1_2`) would be the way to have that back, and isn't here.

**What testing found.** OpenSSL's DTLS server starts its records after the HelloVerifyRequest's sequence number, and a
server here that started from 0 had its ServerHello dropped by the client's window as a replay of the request: the
server's records now start after the hello's. A server whose last flight came back again from a client that had
already had it, and answered, started a ping-pong of flights: only an unanswered flight is sent again now. A record
whose version had been changed was taken, as the additional data had DTLS 1.2's version rather than the record's. A
connection's 1.2 state pushed two connections in a thread past 16 KiB of stack on the M3. `s_client`'s `-ign_eof`
turns its command letters off, so its `R` needs it left out, and `s_server` doesn't flush what it says about a
HelloRequest. LLVM's Xtensa backend ran out of registers ("cannot scavenge register") in the bigger handshake at
-O3, as it did in dalek's arithmetic (§7.37), and no `inline(never)` helped: `hermes_crypto` is built at `-Os` there, as
dalek is. A review found more: MCUmgr served anyone with a certificate's suite; epoch 0's alerts, malformed fragments,
out-of-turn HelloVerifyRequests and a Finished in the clear could each end a handshake, and a forged record numbered
2^48 - 1 could move epoch 0's window past the peer's; half a message survived a change of epoch; a peer's flight
coming again sent this end's every time; hellos could be numbered so the server's records wrapped; and an unknown PSK
identity said so. Each has its test now, and a mutation where one makes sense. `ci/mutation_test.py tls12: dtls:`
breaks each protection in turn: 42 mutations, among them the PRF's labels, Finished, the
extended master secret and `renegotiation_info` both ways, the HelloRequest's answer, the downgrade sentinel both
ways, the ServerKeyExchange's signature, the chain, the record's tag, application data before Finished in TLS and in
DTLS, another tag's credentials, the window, epochs, the record's version and epoch in what's sealed, the cookie,
fragments, retransmission, the doubling, LwM2M's Security Mode, MCUmgr's tag and its PSK suites, and each of the review's above, the window marked before a record opens and the cookie without the peer among them: all caught. One survived first: the
epoch left out of what's opened, which can't matter, as only the epoch being read gets that far, so it's the sealing
side's that's broken now.

**The threat model** is §7.37's, plus: DTLS's cookie bounds what a spoofed source can make a server keep to nothing, and
what it can make one send to a ClientHello's size; replays within and below the window are dropped; a changed record
or one of another epoch can't end a connection, and nothing in the clear can end a handshake, though a well-made
forgery of what's expected next can spoil one; a wrong PSK fails to make one. Nothing here is checked for timing either:
Finished and the cookie are compared with `ct::eq`, tags by the AEADs' own constant-time comparisons, and the PRF is
HMAC; the handshake's state machine and the fragments' bookkeeping work on public data.

### 7.70 Kernel round 4: triggered work, meta-IRQ threads, slices with SMP, heaps of their own, work timeouts, device dependencies, backtraces

A gap analysis against Zephyr's `fd3e8135dc0` found these of its kernel still absent. Each is Zephyr's semantics under
Zephyr's Kconfig name, with a Rust-shaped API, and where there are rules, they're in `kcore` with host tests of their own.

| | Where | Kconfig | Against | Label |
|---|---|---|---|---|
| Triggered work, `k_work_poll_*` | `hermes::poll::TriggeredWork`, `kcore::work::Triggered` | `POLL` and `WORKQUEUE` | `tests/services:triggered_work`, every board | *runs* |
| Meta-IRQ threads | `kcore::metairq`, `kcore::preempt::next_thread_metairq`, `kcore::smp::decide` | `NUM_METAIRQ_PRIORITIES` | `tests/kernel/sched:metairq` on every board; `tests/smp:metairq` on four CPUs and `metairq_one_cpu`; kcore's model of several CPUs | *runs* |
| Slices of their own with SMP | `thread.rs`, `thread::slice` | `TIMESLICE_PER_THREAD`, `TIMESLICE_PRIORITY` with `SMP` | `tests/smp:slices`, three CPUs at once; `tests/libs`' `slices` and `slice_ceiling` with one | *runs* |
| `k_heap`: waiting allocation, `aligned_alloc`, `calloc`, `realloc`, statistics | `hermes::kheap::KHeap`, `k_heap_define!` | (always) | `tests/kernel/heap:kheap`, every board | *runs* |
| `sys_multi_heap` | `hermes::kheap::multi` | `MULTI_HEAP` | the same | *runs* |
| Heap hardening | `kcore::heap::Hardening` | `SYS_HEAP_HARDENING_BASIC`, `_FULL`, `_EXTREME` | `tests/kernel/heap:canary`, `heap_canaries`, `kheap_extreme`; kcore | *runs* |
| A queue's configuration, a work item's time limit | `hermes::workq::WorkQueueConfig`, `WorkQueue::overran` | `SYSTEM_WORKQUEUE_NO_YIELD`, `WORKQUEUE_WORK_TIMEOUT`, `SYSTEM_WORKQUEUE_WORK_TIMEOUT_MS` | `tests/kernel/workq:timeout`, every QEMU board | *runs* |
| Device dependencies, deinitialization | `device::required`, `supported`, `order_violations`, `deinit`, `init` | `DEVICE_DEPS`, `DEVICE_DEINIT_SUPPORT` | `tests/device:deps`, every board; `tools/dts` | *runs* |
| Stack walks and backtraces | `kcore::stackwalk`, `hermes::stackwalk`, `tools/qemu_runner/backtrace.py` | `ARCH_STACKWALK`, `EXCEPTION_STACK_TRACE`, `FRAME_POINTER`, `STACKWALK_MAX_FRAMES` | `tests/meta:backtrace` and `backtrace_panic` on AArch64, RISC-V 32 and 64, x86-64, and their SMP boards | *runs* |
| Null pointer detection | `drivers/src/memprot/armv7m_mpu.rs`, `pmp.rs` | `NULL_POINTER_EXCEPTION_DETECTION_MPU`, `CORTEX_M_NULL_POINTER_EXCEPTION_PAGE_SIZE`, `NULL_POINTER_EXCEPTION_DETECTION_PMP`, `NULL_POINTER_EXCEPTION_REGION_SIZE` | `tests/memprot:null_*` on Cortex-M3, M4, M7 and RISC-V 32, 64 and 64 SMP | *runs* |
| `eventfd`, C11 threads, `uname`, thread CPU-time clocks, boot arguments | `lib/c` | `ZVFS_EVENTFD`, `COMMON_LIBC_THRD`, `POSIX_THREAD_CPUTIME`, `BOOTARGS`, `BOOTARGS_STRING`, `DYNAMIC_BOOTARGS` | `tests/c:extras` on the five QEMU boards, `extras_append` on `qemu_x86_64` and its SMP board | *runs* |
| Null pointer detection on Armv8-M; `eventfd` in `poll`; boot arguments from a devicetree; the dedicated-workqueue template | | | | *absent* |

**Triggered work.** A `TriggeredWork<N>` holds a work item, `N` poll events and a wait. Its wait is in the poll table
threads use, which now takes waiters of any type (`PollTable<N, W>`): a thread, or a work item named by its timeout slot,
one of the work queues' `MAX_DELAYABLE_WORK`, which the delay table now hands to anything that implements `Delayed`.
An object's `notify` finds it there as it finds a polling thread; its timeout comes through the timer's interrupt as a
delayed item's does. `kcore::work::Triggered` decides: whichever of an event, the timeout and a cancel comes first under
the kernel lock ends the wait and the others find nothing to do; submitting again replaces a wait on the same queue, is
`InUse` on another, and `Busy` (Zephyr's `-EINVAL`) once fired and queued but not started, after which its handler can
submit it again. Something ready already, or `NoWait`, submits it at once, with `Ready` or `TimedOut`. As `poll` here takes
nothing, the events' states are what was found when the wait ended, and `result()` is Zephyr's `poll_result`.

**Meta-IRQ threads.** The `NUM_METAIRQ_PRIORITIES` most urgent priorities, which have to be cooperative ones too, are
meta-IRQs: a ready one takes the CPU from what it outranks, cooperative or under the scheduler lock, as Zephyr's
`should_preempt` lets it. The cooperative thread it took the CPU from was promised that nothing else would, so the CPU keeps
a record (`kcore::metairq::Held`, Zephyr's `metairq_preempted`) and goes back to that thread, if it's still ready, before
anything but another meta-IRQ, however urgent; a suspend or an end forgets it. One difference from Zephyr: only a thread
that was still ready is recorded, so a cooperative thread that blocked to wake the meta-IRQ isn't owed anything when it
wakes. With SMP, `decide` has both rules, and a thread owed a return is no other CPU's to take, as Zephyr leaves it out of
its run queue; `cpus_to_kick` goes by `decide`, so a CPU running a cooperative thread is interrupted for a meta-IRQ that may
only run there. kcore's random model of several CPUs (§7.25) now runs with two and three meta-IRQ levels too, its naive
chooser sorting by the rules, and its promises kept: nothing waits behind what it outranks unless that CPU owes a return.
Writing it found the model's own staleness: it refreshed each CPU's view lazily, where the kernel works out every CPU's
state afresh for each choice, and a record only valid for a thread another CPU could run made that matter.

**Slices with SMP.** Each CPU already had a slice clock (§7.25); now it has the length too, chosen by
`SlicePolicy::ticks_for` as its thread comes on, so `TIMESLICE_PER_THREAD` and `TIMESLICE_PRIORITY` no longer refuse
`SMP`. The boot CPU's timer is asked to come as often as the shortest slice running anywhere, and charges each CPU in
turn; up to one expired thread per CPU has its function called in that interrupt, on the boot CPU, where Zephyr calls it on
the thread's own CPU. `tests/smp:slices` runs three pairs at once, each pair on its own CPU, the long and short lengths
swapped from one CPU to the next, and asks of each what `tests/libs:slices` asks of one: the long one's every stint at
least its length, the short one's shorter than the default at least once, and each function called for its own thread.

**Heaps.** A `KHeap` is a static buffer with `kcore::heap`'s allocator over it, set up the first time it's used. An
allocation that finds no room waits on the heap's wait list, for what's left of its timeout, and every free wakes all its
waiters, as Zephyr's does, each looking again in turn; one last look as the time runs out catches a free that came with it.
`realloc` keeps an allocation where it is if it fits, and otherwise moves it, the old one untouched on failure.
`kheap::multi::MultiHeap` is `sys_multi_heap`: heaps with numbers, and a function choosing among them for each allocation,
a free finding its heap by address. Hardening is every heap's, the kernel heap's too, which now shares its region code with
`kheap` (`mem_region.rs`): `_BASIC` is what was always done, refusing a free whose header and right neighbour disagree;
`_FULL` puts a canary in the last word of each chunk, past what was asked for, made from the chunk's place and size and
checked whenever the allocation is freed, reallocated or looked at, and by `check`; `_EXTREME` checks the whole heap before
each allocation and free. A refused free panics: `tests/kernel/heap:canary` writes one byte past an allocation and passes
only if the kernel stops at the free saying the heap's corrupted.

**Work queues.** A queue's thread now yields between items while more are waiting, as Zephyr's does, unless its
`WorkQueueConfig` says `no_yield`. With `WORKQUEUE_WORK_TIMEOUT`, a queue's `work_timeout_ms` times each item on one of the
work queues' timeout slots; one still running then is printed, kept for `WorkQueue::overran`, and its thread ended from the
timer's interrupt, as Zephyr's `work_timeout_handler` aborts it: nothing more on that queue runs. `kill` (§7.60) takes the
thread the interrupt came in on now, as Zephyr's `k_thread_abort` from an interrupt does. Writing the test found that QEMU's
nRF51 timer, `qemu_cortex_m0`'s, never reaches its compare while it's read in a loop, so the item that overruns doesn't read
the clock; and that a reschedule moved outside the kernel lock left the next thread running with interrupts masked on v6-M.
On the simulator no time passes while a thread runs, so an item can't run too long there.

**Devices.** `tools/dts` now writes each node's `REQUIRES` and `SUPPORTS`, the ordinals of what edtlib says it depends on
(phandles, its parent, its interrupt parent) and of what depends on it, and with `DEVICE_DEPS` `device_define!` puts them in
the device's `DeviceExtras`, a record in flash beside its boot entry (see *Afterwards*): `device::required` and `supported` are Zephyr's handle queries, by the devices that have drivers, and
`order_violations`, also printed at boot, finds a device that starts no later than one it requires, which a level given in
the wrong order does. With `DEVICE_DEINIT_SUPPORT`, `device_define!` takes a `deinit`, `device::deinit` is Zephyr's (not
initialized, `-EPERM`; none, `-ENOTSUP`; its own refusal), and `device::init` brings a device back. One addition: with both,
a device isn't taken down while one that depends on it is ready (`InUse`, `-EBUSY`), which Zephyr leaves to its caller.

**Backtraces.** `FRAME_POINTER` makes `kconfiggen` add `-Cforce-frame-pointers=yes` to the configuration's rustc
arguments, so everything Hermes builds keeps its frame record; Rust's prebuilt `core` isn't rebuilt. `kcore::stackwalk`
follows the records, AArch64's x29 and x86-64's rbp pointing at theirs and RISC-V's s0 just above, and stops at a null,
unaligned or out-of-RAM frame pointer, one that isn't above the last, a null return address or `STACKWALK_MAX_FRAMES`, so a
broken stack is never read past RAM. With `EXCEPTION_STACK_TRACE` a panic prints `backtrace:` and `  #N 0x...` lines, and
a fatal exception its address first and then the frames it interrupted: `hermes_fatal`'s own record holds the frame
pointer the trap found, as the ports change stacks but not that register, except RISC-V's, whose trap made s0 its frame and
now gives it back before the call. The runner looks each address up in the ELF's symbols (a return address one byte back,
in its call) and prints the names; `hermes_test`'s `expect_backtrace` checks them in order. On AArch64, the walk through
`core`'s `panic_fmt` came out whole. Writing it found that `walk` had been compiled as a tail call, giving up the very frame
it was about to read, which a `black_box` stops.

**Null pointers.** On the Armv7-M MPU, `NULL_POINTER_EXCEPTION_DETECTION_MPU` takes the region just below the stack
guard's, which wins over every domain's, for `CORTEX_M_NULL_POINTER_EXCEPTION_PAGE_SIZE` bytes at 0 with no access and never
run, privileged code and user mode alike, and a domain has a region fewer. The image is laid out so that only the vector
table is there, as Zephyr pads its image: `__null_guard_end`, from `kconfiggen`, moves the code above it, and Cortex-M's
entry code left `.text.boot` for a section of its own. The core fetches vectors by the default map, not the MPU, which QEMU
holds to as well. Not with `SRAM_VECTOR_TABLE`, whose copy reads that table, nor on Armv8-M, whose regions mayn't overlap.
On RISC-V, `NULL_POINTER_EXCEPTION_DETECTION_PMP` locks PMP entry 0 over `NULL_POINTER_EXCEPTION_REGION_SIZE` bytes at 0
with no access: locked, machine mode is held to it too, interrupt handlers included, and the stack guard's two entries and a
domain's all move up one. A null pointer's read is then MemManage (exception 4) or a load access fault (cause 5).
`virt` has a hole at 0 that faults anyway, so the tests read 0x1000 past null, its boot ROM, inside a region of 0x2000,
where only the entry stops them; and the threads and user-mode suites pass with it on.

**The C library's extras.** `eventfd` is a counter in the descriptor table, read and written as eight bytes, which waits
while it's zero, or full at `UINT64_MAX - 1`, unless `EFD_NONBLOCK`, one at a time with `EFD_SEMAPHORE`; it isn't polled, as
`ZVFS_POLL` is for sockets. C11's threads are `lib/c/libc/threads.c` over the pthreads, each error turned into C11's few.
`uname` says Hermes, "hermes", a release and the CPU. `POSIX_THREAD_CPUTIME` gives `CLOCK_THREAD_CPUTIME_ID` and
`pthread_getcpuclockid` a thread's `THREAD_RUNTIME_STATS`. `BOOTARGS` hands C's `main` the words of `BOOTARGS_STRING`, or with
`DYNAMIC_BOOTARGS` on x86-64, QEMU's `-append`: PVH leaves its start_info in ebx, which `_start` now keeps, and the line is
copied out before anything can use the low memory it's in. The test runner's script now quotes each QEMU argument, so one
with a space stays one. Boot arguments from a devicetree's `chosen/bootargs` aren't here: Zephyr's are its string or its
loader's.

**What review found**, and what changed for it. With SMP, a thread ended from another CPU while it spun for the kernel lock,
with interrupts masked, got the lock before the interrupt telling it, and went on to yield or block on itself, already off
every queue: `IdList::remove` panicked (the `loader_qemu_riscv64_smp` failures, 6 in 40 runs before; 40 of 40 now). The
outermost hold of the lock now checks, from a thread, whether its thread has been ended, and switches away for good, which
covers every such call at once. Not while it holds a spinlock, though, which no one could then take again:
spinlocks are counted on each CPU always, not only with `ASSERT`, and an ended thread holding one goes on, is never
switched away, and what it would do to itself, a wait, a yield, is undone, until the last one goes and unmasks the
interrupt that's been waiting, which switches it away. `tests/smp:kill` ends a thread in a loop of kernel calls 400
times, and another 400 times one making kernel calls under a spinlock, which is then taken; and
`tests/smp:work_timeout` has the work timeout end eight queues whose items make kernel calls, on the SMP boards. The
scheduler lock was counted per CPU, so a meta-IRQ that suspended or ended a locked thread left its CPU locked for good: it's
the thread's now, saved and restored at each switch, as Zephyr keeps it. A work timeout could end a queue whose item had just
returned, its thread waiting for the lock to say so: it says so first. `WORKQUEUE_WORK_TIMEOUT` refuses `DEMAND_PAGING`, as
ending a thread waits for a page it has on its way, which an interrupt can't. A size whose canary overflowed wrapped to a
16-byte chunk on 32 bits. A triggered resubmit replaces its registrations all or nothing, and a fired wait's work goes on its
queue in the same hold of the lock. A stack walk is bounded by the thread's own stack where that's known, a mapped one
included (`tests/meta:backtrace_mm`), never reads its guard, and keeps its fault per CPU; it takes those bounds
once, at the start, with interrupts masked, so a thread moved mid-walk still walks its own. A thread ended while
it polls takes its registrations with it (`tests/smp:kill_poll`): left, they held room in the table for good, and
named a thread whose slot the next one gets. Items queued behind a queue that's been ended stay pending, as in
Zephyr. `WORKQUEUE_WORK_TIMEOUT_TEST_HOOK`, for tests only, runs a queue's timeout between each item's return and
its thread taking the lock, the window that race was in, every time (`tests/kernel/workq:timeout_race`).

**Mutations.** `ci/mutation_test.py kernel4:` breaks each in turn: 56 mutations, among them a triggered wait firing twice,
an event or a timeout never triggering work, a replaced wait left registered, a fired item taken back; a meta-IRQ waiting
for a cooperative thread, no return to the thread taken from, a debt for a preemptible thread or a suspended one, and with
SMP the rule, the kick and the exclusion; a thread's own slice not given it on a CPU and its function not called; a free
waking nobody, a timeout saying would-block, a canary not written or not checked, extreme hardening looking at nothing; a
work timeout never armed, an overrunning queue going on, yielding and not; a device taken down under what depends on it, an
order violation unseen, requirements and supports swapped; and a walk going down, off the stack or without limit, a fault's
walk starting from the trap, RISC-V's frame pointer left as the trap's, and no frame pointers at all; and since review, an ended
thread going on with its call, the scheduler lock left on the CPU, a canary's size wrapping, a registration replaced without
room, a walk reading the guard or only RAM, no null region or entry, a domain over it, an unlocked entry, the guard's entries
not moved, the code left in the region, an eventfd's semaphore, limit and wait, another thread's clock, the boot arguments
from either place, and C11's timeout; and since a second review, an ended thread leaving, or switched away, with a
spinlock held, a poller's registrations left behind, and a work timeout ending a queue whose item has returned: all
caught. One fix has none: a fired wait's work submitted in the same hold of the lock. `fire` is only reached with the
lock held, from `notify` or the timeout, so a version letting go between would need the lock taken again inside it,
and no interleaving a test could arrange tells the two apart: equivalent as far as a mutation can see. One was
dropped as equivalent: the boot CPU's slice length for every CPU's charge, as a slice's clock is started with its own
length at each switch, and the length charged against only refills it after an expiry that switches anyway.
`HRM-SCHED-010` and `FM-SCHED-03` in the safety evidence cover meta-IRQs, and `HRM-SCHED-004` now has the SMP slices;
`HRM-THREAD-005` with `FM-THREAD-04`, `FM-THREAD-05` and `FM-THREAD-06` an ended thread, `HRM-SCHED-006` with `FM-SCHED-04` the scheduler lock's owner, and
`FM-MPU-11` the null region, under `HRM-MPU-008`.

**Afterwards** (§7.70b, on agent/kernel4-fix). The full suite found two regressions. *The 8 KB board stopped linking*:
`stm32vl_disco`'s hello_world, which had used all 8 KB, wanted 96 bytes more of `.data` and 88 of `.bss`, as every
`Device` carried `requires`, `supports` and `deinit`, 20 bytes each, and the delay table trait objects, whether or not
`DEVICE_DEPS`, `DEVICE_DEINIT_SUPPORT`, `POLL` or `WORKQUEUE_WORK_TIMEOUT` was on. What an option adds now costs nothing
without it, as Zephyr's `struct device` has `deps` and `ops.deinit` only under those options: a device's extras are a
`DeviceExtras` in flash, only made with one of its options, which its boot entry points at in room a `sys_init!` entry takes
anyway (`NO_EXTRAS` otherwise); the delay table holds plain `&DelayableWork` unless triggered work or work timeouts can put
something else in it; and `WorkQueueConfig` has `work_timeout_ms` only with its option. hello_world is back to exactly
f99de9a's `.data` 0xb90 and `.bss` 0xe30. A host test pins `Device`'s size, and `ci/lint.sh` links the board's hello_world
and irq_storm, as only a link sees RAM run out. *The M7's loader test timed out*, always, in its last case, which loads a
module about 480 times. The null pointer's page had moved Cortex-M's entry code out of `.text.boot`, and the linker put it
among the drivers' code, at 0xfa68 in that image. The guest did exactly what it had (the same exceptions for each module
loaded), but QEMU ran it ten times slower: its TLB flushes, one at each MPU register write, were clearing tables of 10 to 23
MB, against a few hundred bytes before, its softmmu TLB having grown to its largest. Which layouts set that off is QEMU's
heuristic, not Hermes's; the linker script now puts the entry code straight after the vector table, or after the null
pointer's page with that on, as it was before, and `arch_conformance` checks it's there on every Cortex-M. Mutations: a
device keeping its deinit function in RAM, and the entry code left wherever the linker puts it, both caught.

*Then the M33's user test* failed `user_mode_is_preempted_by_the_timer` (13 runs in 15): its spinner hadn't run 5 ms
after it was started, with the same TLB flushes of 16 MB. With QEMU's debug information the cause is QEMU's (10.1.5):
`tlb_set_page_full` counts out a page it finds in the victim TLB, which was counted out already when it went there, and
an MMIO page's entry is never found there, as `victim_tlb_hit` compares its flags too. So a store to the system control
space's page (0xe000ec00) that has to refill it, after an instruction fetch from a page in the same TLB slot (the code
at 0xec00 in its 256 KB window, at the TLB's first size) pushed it out, takes the count of entries below zero; at the
next flush it reads as huge, and the TLB doubles to its largest, about every flush, for good. Choosing an MPU region
with RNR and then writing RBAR and RLAR or RASR, separate stores with a fetch between, was that pattern wherever the
driver's code landed in that slot: the M7's `deactivate` at 0xef3e and the M33's `activate` at 0x1000ebc6. Both MPU
drivers now write RNR, RBAR and RLAR (or RASR) in one store-multiple, the Armv7-M's turning the region off at its old
base first, from a copy of the bases, and the Armv8-M's only turns off the regions the last domain turned on. With
`activate` wholly in that slot, the count never goes below zero, the flushes stay at a few hundred bytes, the user
test passes 30 in 30, and the loader test, rebuilt at 7921886's layout with only this, finishes in 0.3 s.

### 7.71 On-chip drivers on QEMU's models, round 3: entropy sources, SiFive's watchdog, GPIO, and I2C parts

The real boards and SoC-like machines of §7.26 and §7.62 had their UARTs and timers driven and little else, though QEMU
10.1.5 models more of each. This round ports the Zephyr drivers for what it models, each held to QEMU's model, the
stranger, with Zephyr's compatibles and Kconfig names; QEMU's `hw/` source (10.1.5's tarball, sha256
`1f1209b4db82e6c4417eaf6e7e0b073563572a042d9fb7492b084ba65a9c0693`, read outside the repository) settled what each model
does. The brief's list was longer than one round: it went in order and stopped after the third item, and the rest is
*absent* below, with why. A second part, below from **STM32's GPIO** on, took up from there and went as far as the
CMOS clock in the brief's item 6. A third, below from **The 82540EM** on, took the rest in order and closes the
section: what it ran, and why the rest is *absent*.

| What | Where | Kconfig, compatible | Against | State |
|---|---|---|---|---|
| Arm's FEAT_RNG, RNDRRS, retried as Zephyr's | `hermes_kcore::entropy::fill_from`, `hermes_drivers::entropy::arm64_rng` | `ENTROPY_ARM64_RNG`, `_MAX_RETRIES`, `_RETRY_WAIT_USEC`; `hermes,arm64-rng` | `-cpu max` on `qemu_arm64_max`; a Cortex-A53 without it, left not ready | runs |
| RISC-V Zkr's seed CSR: ES16, BIST and WAIT retried, DEAD | `hermes_kcore::entropy::zkr_seed`, `hermes_drivers::entropy::riscv_zkr` | `ENTROPY_RISCV_ZKR`, `_MAX_RETRIES`, `_RETRY_WAIT_USEC`; `hermes,riscv-zkr` | `zkr=true` harts on `qemu_riscv32`, `qemu_riscv64`, and `qemu_riscv64_sv39` in supervisor mode | runs |
| A source that's slow, or never ready, or dead | the same | | host draws | model |
| nRF51's RNG, polled | `hermes_kcore::entropy::nrf_rng`, `hermes_drivers::entropy::nrf5` | `ENTROPY_NRF5_RNG`, `ENTROPY_NRF5_BIAS_CORRECTION`; `nordic,nrf-rng` | `microbit`, `qemu_cortex_m0` | runs; bias correction *model* |
| MAX78000's TRNG | `hermes_kcore::entropy::max32_trng`, `hermes_drivers::entropy::max32` | `ENTROPY_MAX32_TRNG`; `adi,max32-trng` | `max78000fthr` | runs; its clock gate *not checked* |
| BCM2835's RNG | `hermes_kcore::entropy::bcm2835_rng`, `hermes_drivers::entropy::bcm2835` | `ENTROPY_BRCM_BCM2835_RNG`; `brcm,bcm2835-rng` | `raspi3b`, `qemu_raspi3b` | runs; warm-up and FIFO pacing *model* |
| SiFive's watchdog, resets | `hermes_kcore::watchdog::sifive`, `hermes_drivers::watchdog::sifive` | `WDT_SIFIVE`; `sifive,wdt` | `sifive_e`'s AON block, `qemu_riscv32_xip` | runs |
| SiFive's GPIO, with interrupts | `hermes_kcore::gpio::sifive`, `hermes_drivers::gpio::sifive` | `GPIO_SIFIVE`; `sifive,gpio0` | `sifive_e` (32 pins) and `sifive_u` (16) | runs |
| STM32's GPIO, with EXTI and SYSCFG | `hermes_kcore::gpio::stm32`, `hermes_drivers::gpio::stm32` | `GPIO_STM32`; `st,stm32-gpio`, `st,stm32-exti` | `b-l475e-iot01a`, `disco_l475_iot1` | runs; clock gates *not checked* |
| The BCM2711's GPIO | `hermes_kcore::gpio::bcm2711`, `hermes_drivers::gpio::bcm2711` | `GPIO_BCM2711`; `brcm,bcm2711-gpio` | `raspi4b`, `rpi_4b`: outputs | runs; pulls *model*; inputs and interrupts absent |
| The BSC, Broadcom's I2C, polled | `hermes_kcore::i2c::bsc`, `hermes_drivers::i2c::bcm2711` | `I2C_BCM2711`; `brcm,bcm2711-i2c` | BSC1 on `raspi4b`, `rpi_4b` | runs; its divider *model* |
| DS1307 | `hermes_kcore::ds1307`, `hermes_drivers::rtc::ds1307` | `RTC_DS1307`; `maxim,ds1307` | QEMU's `ds1338` on BSC1 | runs; CH and 12-hour form *model* |
| TCA9546A and TCA9548A switches | `hermes_kcore::i2c::tca954x`, `hermes_drivers::i2c::tca954x` | `I2C_TCA954X`; `ti,tca9546a`, `ti,tca9548a`, `hermes,tca954x-channel` | QEMU's `pca9548` on BSC1 | runs |
| PCA9554 | `hermes_kcore::gpio::pca95xx`, `hermes_drivers::gpio::pca95xx` | `GPIO_PCA_SERIES`; `nxp,pca9554` | QEMU's `pca9554` behind the switch | runs; its interrupt absent |
| DPS310 | `hermes_kcore::sensor::dps310` | `DPS310`; `infineon,dps310` | QEMU's `dps310` behind the switch | runs, on its one fixed sample |
| The CMOS clock as a counter | `hermes_drivers::counter::cmos` | `COUNTER_CMOS`; `motorola,mc146818` | `mc146818rtc` on `q35`, `qemu_x86_64` | runs |
| The 82540EM | `hermes_kcore::ethernet::intel`, `hermes_drivers::ethernet::intel` | `ETH_E1000`; `intel,e1000` | QEMU's `e1000` against slirp and a raw peer, on `q35` (both CPUs), arm64 and RISC-V `virt` | runs; its EEPROM *model* |
| `fw_cfg`, with DMA | `hermes_kcore::fw_cfg`, `hermes_drivers::firmware::fw_cfg` | `QEMU_FWCFG`, `_MMIO`, `_IOPORT`; `qemu,fw-cfg-mmio`, `qemu,fw-cfg-ioport` | QEMU's on `virt` and `q35` | runs |
| ramfb | `hermes_drivers::display::ramfb` | `QEMU_RAMFB_DISPLAY`; `qemu,ramfb` | `-device ramfb` on `qemu_arm64` and `qemu_x86_64`, by `screendump` | runs |
| nRF51's GPIO | `hermes_kcore::gpio::nrf`, `hermes_drivers::gpio::nrf` | `GPIO_NRFX`; `nordic,nrf-gpio` | `microbit`, `qemu_cortex_m0` | runs; interrupts absent |
| nRF51's TIMER1 and TIMER2 as counters | `hermes_kcore::counter::nrf_timer`, `hermes_drivers::counter::nrf_timer` | `COUNTER_NRF_TIMER`; `nordic,nrf-timer` | `microbit`, `qemu_cortex_m0` | runs; QEMU's same-tick clear *model* |
| nRF51's FICR | `hermes_drivers::hwinfo::nrf` | `HWINFO_NRF`; `nordic,nrf-ficr` | `microbit`, `qemu_cortex_m0` | runs |
| BCM2711's RNG200 on `rpi_4b`; STM32's SPI, ADC and timers on the F405; the Pi's framebuffer and `brcm,bcm2835-dma` | | | | absent |

Each symbol builds what it names. The SoCs' nodes are on their boards, disabled, for an image to enable, as Zephyr's
SoC files have them: `qemu_cortex_m0`'s RNG, `max78000fthr`'s TRNG and `qemu_raspi3b`'s RNG each labelled `entropy0`,
which is where `hermes::random` and the CSPRNG look; `qemu_riscv32_xip`'s watchdog and GPIO, and `qemu_sifive_u`'s GPIO,
a second node on the block its `sifive,gpio-restart` already names. Nothing changes for an image that leaves them off,
on the 16 KiB boards included.

**Entropy.** Every source fills all of what's asked or fails, `EntropyError` now `hermes_kcore`'s, which drivers
re-export. RNDRRS and the seed CSR are instructions, which Zephyr has as devices with no node; here a node says to have
one, `hermes,arm64-rng` or `hermes,riscv-zkr`, and a test's overlay puts it in virtio's place as `entropy0`.
`fill_from` is Zephyr's loop for both: a look that finds nothing is retried up to `_MAX_RETRIES` times in a row, with a
busy wait of `_RETRY_WAIT_USEC` between, counted again from each value, and DEAD fails at once. A busy wait is the
kernel's `busy_wait_us`, which drivers reach by a hook, `hermes_driver_busy_wait_us`, as they do the bus's wait. RNDRRS is
read by its encoding, `s3_3_c2_c4_1`, success being NZCV's Z clear. A CPU without FEAT_RNG would take it as undefined, so
the device's init reads ID_AA64ISAR0_EL1's RNDR field and leaves the device not ready if it's 0, and `fill` asks again
for whoever didn't look: on `qemu_arm64`'s A53, `tests/drivers/entropy:rndr_absent` sees it not ready, a fill fail
rather than fault, `hermes::random` fall back to the clock, and the CSPRNG refuse. `hermes::random` now takes `entropy0`
only once it's ready, and a source that's said it has failed, rather than that it's busy, isn't asked again, which
would otherwise cost each number its retries; no model here fails while ready, so that latch is untested. The seed CSR has to be written as it's read, `csrrw` of zero, and only its low 32 bits count on
RV64; ES16 gives sixteen bits, BIST and WAIT nothing yet. Machine mode always has it; supervisor mode only once
mseccfg.SSEED is set, which the S-mode shim does when `ENTROPY_RISCV_ZKR` is on, with mtvec pointed past the write
first: a hart with neither Zkr nor Smepmp has no mseccfg, and the write would otherwise trap to QEMU's reset vector and
hang there. The node needs a hart with Zkr, as no ID register says; on one without, `zkr_absent` shows the first read
of seed is an illegal instruction the kernel reports as fatal. QEMU's harts have Zkr only when asked,
`-cpu rv64,zkr=true`, and its seed CSR is ES16 always, unless the host's random source fails, when it's DEAD; so BIST,
WAIT and DEAD are *model*, `fill_from` against host draws.

The three SoCs' generators are MMIO, behind a `TryLock` (moved to `bus.rs` from virtio, which re-exports it), so
another thread finding one in use is told it's busy, as with virtio-rng. The nRF51's RNG is polled: EVENTS_VALRDY cleared,
TASKS_START, then for each byte VALRDY waited for, VALUE read and VALRDY cleared, in that order so that a byte arriving
between is passed over and never taken twice, and TASKS_STOP after. Each clear is read back, as nrfx does, as an
nRF52's write buffer could otherwise let the next look see the byte just taken: *model*, as the M0 and QEMU don't
buffer. A byte is 167 µs on QEMU, 660 µs with
`ENTROPY_NRF5_BIAS_CORRECTION`'s DERCEN, which QEMU only times. Zephyr's keeps two pools filled from the interrupt; an
nRF51's 16 KiB can't spare that, and nothing here needs entropy in a handler. The MAX78000's TRNG gives a word in DATA
whenever STATUS's RDY says so, which on QEMU is always; its clock is PCLKDIS1's bit 2, cleared from the node's
`clock-gate`, which QEMU's GCR doesn't model, so *not checked*. The BCM2835's is started once, after writing its warm-up
count, unless the firmware has it running, and RNG_STATUS's top byte counts the words its FIFO has. Zephyr also masks
its interrupt at 0x10, past the 16 bytes its own devicetree gives the block; here that's only done when the node's
registers reach it. QEMU models the 16 bytes, always has a word, and ignores the write past them. QEMU's `raspi4b` has no
RNG at all, and a real BCM2711 has the RNG200, `brcm,iproc-rng200`, not this block: *absent* on `rpi_4b`.

`tests/drivers/entropy` runs `entropy.rs` on each: every length from 1 to 65 filled exactly with nothing either side,
4 KiB (1 KiB with `SMALL_RAM`) whose byte histogram has chi-squared under 400 at 255 degrees of freedom and whose ones
are within six deviations of half, no output repeating with any period, 64 requests in a row each new, small requests
adding up to output as varied, `hermes::random` seeded from it, `SeedQuality::Source(16)`, and the CSPRNG seeded by it
where there's room. `two_boots.rs` keeps 16 bytes in retained RAM, resets the machine, and holds the next boot's to be
different, with QEMU's log counting the one reset: on `qemu_arm64_max`, `qemu_riscv64`, `qemu_cortex_m0`,
`max78000fthr` and `qemu_raspi3b`. `kcore_drivers3_test` has the decisions against models of each block: retries,
counts that start over, the seed CSR's four states, a byte ready from before not taken, the generator stopped after, a
FIFO never read empty, and the warm-up.

**SiFive's watchdog.** `sifive_e`'s always-on block counts its 32768 Hz clock, compares the count shifted right by
WDOGCFG's SCALE with WDOGCMP0's 16 bits, and with RSTEN resets the machine: QEMU's `watchdog_perform_action`, a system
reset. `select` takes the smallest scale the count fits in, as Zephyr's `wdt_sifive_convtime`, and refuses one whose
low bits, dropped by the scale, take the timeout below the window. Every register but WDOGKEY takes one write after the
key, so each write is the key first. Setup writes the configuration, the compare and a feed, then ENALWAYS; a feed is
WDOGFEED's value; disabling clears WDOGCFG and the count; and init stops one a bootloader left running, only with `WDT_DISABLE_AT_BOOT`, whose name, meaning and default (off)
are Zephyr's, as QEMU's reset clears WDOGCFG and only the host model tells the two apart. Zephyr's calls
nothing, since the interrupt is the same timeout with RSTEN, and neither does this: a callback is `NotSupported`. QEMU's
reset clears WDOGCFG, so it can't say a reset was its own, and `caused_reset` is false. `tests/drivers/watchdog:
sifive_bite` on `qemu_riscv32_xip`, which has no other way to reset, feeds it for twice its 2 s timeout, stops it for
one and a half, then lets it go: one reset, which the runner holds QEMU's log to, no sooner than a third of its time
and not after three times it, and not running again after. Its interrupt line, PLIC 1, isn't connected.

**SiFive's GPIO.** A register per function, a bit per pin: VALUE is what a pin's input sees, PORT what an output
drives, and rising and falling edges and high and low levels each have an enable and a pending register cleared by
writing ones. An output's input is left on, which the hardware allows, so `get` reads back what QEMU works out the line
to be from PORT, OUTPUT_EN and the pull-up, as its `update_state` does, not a register echoed; a pin taken is taken from
its I/O function, IOF_EN. Configuring an interrupt clears what was pending, as an old edge isn't the one asked for.
Each pin has its own PLIC line, the node's first interrupt and on from it: `sifive_e`'s 8 to 39, `sifive_u`'s 7 to 22.
Zephyr's binding lists all of them; here `interrupts` is pin 0's, and `hermes,irq-pins` lists the pins whose lines the
kernel connects, by an array of interrupt records the kernel's `gpio.rs` builds at compile time, all to the port's one
handler with that pin as its argument, which takes only that pin's pending bits, as Zephyr's handler takes the pin from
the claimed line. One taking every pin's would leave another line pending at the PLIC with nothing to show for it when
claimed, and the storm guard, at `IRQ_STORM_LIMIT` such in a row, would mask it for good: the test checks no line was
claimed with nothing pending and no delivery named two pins, with two pins' edges made pending at once with
interrupts masked. A pin in `hermes,irq-pins` past `ngpios`, whose line would be another device's, fails the build.
A pin without a line refuses an interrupt. `qemu_riscv32_xip` connects four, as
`SMALL_RAM`'s eight handlers wouldn't take 32; `sifive_u` all but pin 10, which is the machine's restart.

`tests/drivers/gpio:sifive`, on both, drives inputs from outside the machine with the bench's qtest `set_irq_in` on
`/machine/soc`: both machines pass the GPIO device's input lines up to their SoC by `qdev_pass_gpios`, which leaves the
device with none, and QEMU asserts and dies if asked for one there. -1 lets a line go. Outputs and their neighbours,
active low, the pull-up and a line let go, rising, falling and both edges each on its own line, an edge not watched for
not taken, a level while it's there and turned off from its callback, and a pin without a line: all against QEMU's
model. Pull-down is `Unsupported`, as the block has none. The pins' I/O functions, and outputs QEMU sends elsewhere,
aren't looked at.

**STM32's GPIO.** Zephyr's `gpio_stm32` and, for its interrupts, `intc_exti_stm32`, in the L4's layout, on QEMU's
`stm32l4x5` GPIO, SYSCFG and EXTI. A port is an `st,stm32-gpio` child of the pin controller, clocked by its bit of
the controller's `clock-gate`, its place among the ports, which is also what SYSCFG calls it. An output's level goes
into ODR by BSRR before MODER makes it one, so it never drives what it wasn't asked to; it's push-pull; pulls are
PUPDR's, both ways. `get` reads IDR, an output's too, which QEMU works out from the mode, the pull and what's
outside, as its `update_gpio_idr` has it. EXTI has sixteen lines for the GPIO, one a pin number, and SYSCFG's
EXTICR says which port's pin each is, so pin 3 can interrupt for one port at a time: a second port asking is told
`GpioError::Busy`, Zephyr's `-EBUSY`, and turning off a line another port has leaves it alone. Asking for a line
masks it, points EXTICR at the port, sets the rising and falling triggers, clears what was pending, and unmasks it.
EXTI sees edges only: a level is `Unsupported`, as on Zephyr's. Its sixteen lines come in on seven of the NVIC's, as
Zephyr's `line-ranges` has them on the `st,stm32-exti` node, which also says where SYSCFG is and its clock gate;
each handler takes only its own lines' pending bits and calls each port whose pins they are, which a table of the
started ports, filled as each starts, finds. Configuring a pin turns its interrupt off first: the other way, an
output's own new level was an edge on the way, which the test caught. QEMU's EXTI keeps the level each line last had,
from whichever port it was, and sees only a change from that, so the first edge after a line changes port can be
lost, where the hardware would see the new port's level: the test starts its edges from a known level.
`tests/drivers/gpio:stm32` on `disco_l475_iot1`, ports D and E, which QEMU's board leaves free (its DM163 has
PA2 to PA7, PA15, PB0 to PB2 and PC3 to PC5): outputs and neighbours, active low, pull-up and pull-down, inputs
driven by the bench's qtest `set_irq_in` on each port's own lines and let go by QOM's `disconnected-pins`; rising,
falling and both edges, pins 5, 7 and 12 made pending at once with interrupts masked, two of them sharing an NVIC
line, each called for once and no line claimed with nothing pending; a line one port's then the other's; and an
output's own edges, through SYSCFG. QEMU's GPIO clock gates aren't modelled: *not checked*. The F405 of
`olimex_stm32_h405` has no GPIO in QEMU: there it's absent.

**The BCM2711's GPIO.** Zephyr's `gpio_bcm2711`: the block's 58 pins cut into banks, children of a
`brcm,bcm2711-pinctrl` node, each its first pin and `ngpios`, Zephyr's two of 28 and 18. Three bits of function
select a pin, ten a register; GPSET and GPCLR drive the latch, only ever written, as they read as nothing, where
Zephyr's reads them first; GPLEV reads the pins; pulls are two bits a pin from 0xe4. An output's latch is set before
it's made one, so that the silicon never drives the old latch for a moment, where Zephyr's makes it one first. QEMU's
`bcm2838_gpio` drives its outside line only on a GPSET or GPCLR that changes the latch while the pin's an output,
not on a function change, so there a new output's first level isn't seen outside until it next changes, and the test
changes each after. The banks share GPFSEL2 and the pull registers, each changed by a read and a write, so all of
them take the block's one lock, which keeps other CPUs out too. QEMU's model has no inputs, and logs every detect and event register as unimplemented, so
interrupts are `Unsupported` and inputs read back only what was latched: both absent. What an output drives is held
to the lines QEMU raises and lowers outside the machine: the bench's new `outputs` interface asks qtest's
`irq_intercept_out` for a device's output lines, reads the `IRQ raise` and `IRQ lower` lines QEMU then sends from
among its answers, and writes the lines' levels into the image. `tests/drivers/gpio:bcm2711` on `rpi_4b`: outputs,
neighbours, toggles, active low, and the second bank from GPIO 28, its pins in the first and second set and clear
registers and the fourth and fifth function selects. Pulls go to registers QEMU only stores: *model*.

**I2C on the BCM2711.** Zephyr's `i2c_bcm2711`, polled where Zephyr's uses the interrupt, which the three BSCs QEMU
has share. A transfer is cut where its direction changes; each segment is one START, the address, and DLEN bytes
through the FIFO, waiting for TXD or RXD before each and DONE after, with the controller's STOP at the end of DLEN.
So a change of direction is a STOP and a START, not a repeated START, which the BSC can only make by starting the
next segment between the last byte and the STOP: Linux times that, Zephyr doesn't, and nothing here does. ERR is a
NACK, of the address if no byte had gone and of a byte if one had; CLKT a clock held too long; the FIFO is cleared
and DONE, ERR and CLKT with it after every segment. A segment that never finishes, with neither DONE nor CLKT, is
a timeout, after which the controller is disabled and waited for, a bounded time, to say it's no longer active. The divider is the `clocks` node's 500 MHz over the node's
`clock-frequency`, with Zephyr's edge delays, which QEMU ignores: *model*. On BSC1, `i2c1` on `rpi_4b`, which is
QEMU's `i2c-bus.1`, the test puts QEMU's models of four parts, each driven as Zephyr's driver for it:

- **DS1307** (`RTC_DS1307`, QEMU's `ds1338`): the seven time registers in one read from a pointer, the CH bit
  holding no time, 12-hour hours read as such, a two-digit year as 2000 to 2099. A chip that lost its battery comes
  up with CH set, at 2000-01-01: Zephyr's `init` starts it, which makes that read as a time; here `init` leaves it
  stopped and `get_time` says `TimeUnset` until `set_time`, whose seconds have CH clear, starts it. QEMU's model
  ignores CH and starts with it clear, so that is *model*, against the host model with `init` in the way. A time is
  set in two writes, the date as the first of the new month and year, then all of it, for QEMU's model, which takes
  each register as it comes and normalises the date, so that Zephyr's one write of 31 December from 29 February made
  3 December; the extra write is harmless to the real part, whose registers are each their own. If the second write
  fails it's tried again, and then the registers read before are put back. The test runs QEMU's calendar, from `-rtc base=2024-02-29T23:59:50`, through New
  Year and 29 February 2028. CH and 12-hour form are *model*: QEMU ignores CH and is only ever written in 24 hours.
- **TCA9548A** (`I2C_TCA954X`, QEMU's `pca9548`): each channel a `hermes,tca954x-channel` child, a bus whose
  transfers go out once the switch has that channel, told only when the channel changes, as Zephyr's remembers it,
  and told again after one it didn't hear. Zephyr's channels are its binding's children, with no compatible; here a
  node needs one to be found. `i2c-mux-idle-disconnect` and the reset line: absent.
- **DPS310** (`DPS310`, QEMU's `dps310`), behind channel 3: the eighteen coefficient bytes, a temperature then a
  pressure measured on command at one sample each, compensated by the datasheet's formulas in integers, rounded
  down. QEMU's model is a fixed sample from a real part: 24.738430 °C and 92.946311 kPa at one sample a measurement,
  which its reset PRS_CFG and TMP_CFG say, worked out by Python's fractions from its registers, and held exactly. Two
  ways from Zephyr's, for QEMU's model: MEAS_CFG is read and only its control bits changed, as Linux's driver does,
  as QEMU keeps whatever's written there, ready bits included, so Zephyr's whole-register write leaves no
  measurement ever ready; and the product ID, which QEMU's model doesn't answer for and reads as 0xff, is let pass
  as that only on a node with `hermes,unanswered-product-id`, which the test's overlay gives it; a real part is held
  to 0x10, as Zephyr's. Other rates of sampling, and their Kconfig: absent.
- **PCA9554** (`GPIO_PCA_SERIES`, QEMU's `pca9554`), behind channel 5: INPUT, OUTPUT, POLARITY and CONFIG, OUTPUT and
  CONFIG cached as Zephyr's does, an output's level before it's made one, POLARITY cleared. Its outputs are held to
  the lines QEMU drives outside, by the bench's `outputs`, and its inputs driven by qtest. It has no pulls; its
  interrupt line, which QEMU's model doesn't have, is absent, and with it interrupts and callbacks.

`tests/drivers/i2c:bcm2711` on `rpi_4b`: probes and NACKs of address and data, a 56-byte stream through the
DS1338's RAM, the calendar, the sensor's values and which channel the switch has after it, each part only on its
channel, and the expander's pins both ways. `kcore_drivers3_test` has each part against a model of QEMU's.

**The CMOS clock as a counter.** Zephyr's `counter_cmos` on the same `motorola,mc146818` node `RTC_MC146818` drives:
the calendar, read twice the same and not while it updates, decoded from whichever format firmware left it in by
`CmosFormat`, and counted as seconds since 1970 at 1 Hz; a calendar that isn't one, or one always updating, is
the last count again, not zero, as a count mustn't go back (*model*: QEMU's always holds a date). It can't stop or take a top value or an alarm, as Zephyr's
can't. The two are each other's alternative, as in Zephyr: `COUNTER_CMOS` depends on `RTC_MC146818` being off.
`tests/drivers/counter:cmos` on `qemu_x86_64`, with `-rtc base=2024-02-29T23:59:58`: the count is 1709251198 or just
after, as Python's `calendar.timegm` has it, it goes a second at a time, and across QEMU's leap day.

**The 82540EM.** Zephyr's `eth_e1000` is for the 82540EM, QEMU's `e1000`, which is a third part of
`hermes_kcore::ethernet::intel`, `Part::I82540`: its queue 0 and its descriptors are the 82574L's legacy ones,
and what differs is small. EERD is laid out otherwise, done in bit 4 and the word's address from bit 8, where the
later parts have bits 1 and 2, as QEMU's `flash_eerd_read` and Linux's `e1000` have it; it has no SYSTIM, so no
clock is started and none offered; it has no MSI or MSI-X, so `intel,e1000`'s `interrupt-mode` is INTx or none;
and its second region is I/O ports, which `place_bar` refuses to put in memory and so leaves. QEMU's model only
clears CTRL.RST, resetting nothing, which is harmless as `start` writes everything it uses; it comes up with
STATUS.LU and its address in receive address 0, so the EEPROM path is *model*, against the host model in the
part's own layout. Each board with the others' nodes has `e1000_0` at slot 9, whose INTA comes in where slot 5's
does, a shared line: pin 21 of q35's I/O APIC, and `virt`'s as for `e1000e0`; on x86 its window is mapped past
the PCI memory window. `tests/net:slirp_e1000` and `raw_e1000` run on `qemu_x86_64`, `qemu_x86`, `qemu_arm64` and
`qemu_riscv64`, as the e1000e's do: DHCP, pings, TCP echoes of every size, megabytes both ways, IPv6, against
slirp, and against the raw peer's stack written by hand, with over a thousand interrupts by INTx. After review,
each of the three parts claims an interrupt only for the causes it asked for, ICR and IMS: TXDW, set after every
frame sent but never asked for, had claimed a shared INTx line's interrupt from another card and been counted as
one. A host test holds it, as one card on a line can't show it on QEMU.

**fw_cfg and ramfb.** QEMU's firmware configuration device was hwinfo's alone, by its selector and data
register. Zephyr's `QEMU_FWCFG` is now what reaches it, its transports and one lock, as selecting moves a
position the device keeps for everyone: `HWINFO_FW_CFG_*` select it and go through it. `hermes_kcore::fw_cfg`
finds a file by its whole name in the directory at key 0x19, and writes an item by DMA, the only way QEMU still
takes writes: a descriptor of control, length and address, all big-endian, in memory with the data after it,
its address handed to the DMA register big-endian, high half first, as the low half's write starts the transfer
and QEMU finishes it before that write returns; then the control word is zero, or has its error bit, which QEMU
sets for a write past the item's end or to one not writable. `QEMU_RAMFB_DISPLAY` writes `etc/ramfb`, 28 bytes:
the framebuffer's address, DRM's XR24, no flags, width, height and stride, all big-endian, the file's length
checked first, and DMA's feature bit before that. Zephyr's framebuffer is a reserved region named by
`memory-region`, which here would be outside the RAM the MMU maps; it's a static of the image instead, in
XRGB8888, written a row at a time through the shared-memory handle that cleans what a device can't see, and the
binding has no `memory-region`. Neither the framebuffer nor fw_cfg is used by a handler, so each is held by a
`BusLock`, which waits, rather than with interrupts masked for a whole rectangle or a directory read. q35's port node now covers the DMA ports, 0x510 to 0x51b. `tests/gui:ramfb`, on
`qemu_arm64` and `qemu_x86_64`, the latter with `-vga none` as `screendump` takes the first display, runs the
GUI test the other displays run: the thermostat drawn through `hermes::gui`, used by a virtio tablet and
keyboard, and held to `kernel/gui/golden`'s images pixel for pixel. The hwinfo tests still pass through the new
transport, and `kcore_drivers3_test` has a model of QEMU's `fw_cfg_dma_transfer`.

**STM32 on the F405: absent, from QEMU's models.** Each was read before any code: none models enough to hold a
driver to. Its SPI, `stm32f2xx_spi`, transfers a frame on every read of DR as well as on every write, so every
byte a driver reads clocks another out, and what it reads is the answer to that second frame; with no device on
its bus and no chip select (the F405 has no GPIO in QEMU) there's nothing to talk to anyway. `SPI_STM32` would
be written to QEMU's mistake. Its ADC, `stm32f2xx_adc`, never sets SR's EOC, which every driver, Zephyr's
included, waits on, and its DR is a counter going up by 7 on each read while SWSTART is set, not a conversion.
Its timers, `stm32f2xx_timer`, count at a fixed 1 GHz whatever the board's clocks, whether CEN is set or not,
and never wrap at ARR, and the update event is set for the virtual time it's due at added to the time now, so
twice as late as it should be: `COUNTER_LL_STM32_TIMER` would have nothing true to count.

**nRF51's GPIO.** Zephyr's `gpio_nrfx` without GPIOTE, on `nordic,nrf-gpio`: each pin configured whole by its
PIN_CNF, an output's level put in OUT by OUTSET or OUTCLR before PIN_CNF makes it one, and its input buffer left
connected, so that `get` reads IN, what the pin is, as QEMU's `update_state` works it out: what's driven outside,
or else the pin's own output, or else its pull. Zephyr connects it only for a pin that's an input too. A toggle
goes from OUT, the latch, not from IN, which something outside may be holding the other way. Interrupts need
GPIOTE, of which QEMU's nRF51 has a placeholder: `Unsupported`, and absent. `tests/drivers/gpio:nrf` on
`qemu_cortex_m0`: outputs, neighbours, active low and a new output's first level held to the lines QEMU drives
outside, read by the bench's `outputs` on `/machine/nrf51`, to which the model passes its lines; inputs driven
by qtest's `set_irq_in` there and let go by -1, which leaves an input its pull, which QEMU also shows outside as
the pin's level.

**nRF51's TIMER1 and TIMER2 as counters.** Zephyr's `counter_nrfx_timer`: each enabled `nordic,nrf-timer` but the
kernel's own clock, which on `qemu_cortex_m0` is TIMER0. The devicetree's foreach couldn't say that, so
`dtgenerate` now gives each compatible a `dt_foreach_okay_unchosen_` macro too, without the node `chosen { hermes,timer }` names, the kernel's clock, and only that: a chosen console is still its driver's.
The binding takes Zephyr's `max-bit-width`, 16 for TIMER1 and TIMER2 as on the part (QEMU's would count to 32),
and `prescaler`. The count goes from 0 to the top: CC3 is the top with its short to CLEAR, as Zephyr's has it,
as the part holds the count at CC3 for a tick and clears it on the next, and CC3's event is the wrap's callback.
QEMU's model clears in the same tick as the count gets there, so the top would never be counted and the period
would be a tick short: a node with `hermes,qemu-clears-on-compare`, which the test's overlay gives both timers,
has CC3 one past the top, or, for a top of the whole width, zero, reached by going over, with no short. That is
*model*: the host model has both, the silicon's tick of grace and QEMU's same-tick clear, and only QEMU's runs. CC0 is the alarm, so many ticks on
round the top, written before its old event is cleared, and moved on to just ahead of the count, twice as far
each time, if the count got there first, so an alarm is late but never early; a compare of zero is reached only
by the clear, never by counting, so it's one instead. The count is read by capturing it into CC1. QEMU's model
works its count out only when it's looked at, and its STOP doesn't look, so what was counted since the last look
was lost: `stop` captures first, which the part doesn't need. `tests/drivers/counter:nrf`, TIMER1 at 31.25 kHz and
TIMER2 at 125 kHz, every difference taken round the top: the rate against the kernel's clock, stopped and carrying
on, an alarm once and on time, short alarms, one waiting for a stopped counter, one cancelled, bad ones, a top's
wraps and callbacks, an alarm past a wrap, a new top from zero, and the two apart; TIMER0 isn't a counter.

**nRF51's FICR.** Zephyr's `hwinfo_nrf`: DEVICEID's two words, the second first, each most significant byte
first, from a `nordic,nrf-ficr` node labelled `hwinfo0`, disabled for an image to enable. QEMU's FICR is a fixed
table, `nrf51_nvm.c`'s, whose DEVICEID[0] is 3 and DEVICEID[1] 0x12345678 (the constant beside it looks meant to
be DEVICEID[1], a word on): `tests/drivers/hwinfo:hwinfo_nrf` holds the ID to 12 34 56 78 00 00 00 03. Its reset
cause stays the kernel's, from retained RAM, as on the other boards.

**Absent, and why.** With the third part, §7.71 closes. `SPI_STM32`, `ADC_STM32` and `COUNTER_LL_STM32_TIMER` on
`olimex_stm32_h405`: QEMU's models don't do what the parts do, as above. The brief's last item, the Raspberry
Pi's framebuffer through the mailbox and `brcm,bcm2835-dma`: not started, as the round stopped at what was solid.
`i2c_sifive` (no SiFive machine models I2C),
STM32 GPIO on the F405 (QEMU's F405 has none), the BCM2711's GPIO inputs and interrupts (QEMU's has neither), the
PCA9554's interrupt line (QEMU's has none), and GPIOTE and the nRF51's TWI (QEMU's are stubs) can't be run here at
all.

Mutations, `ci/mutation_test.py drivers3:`, 38, all caught (34, and after review a line taking every pin's, a take
clearing pins it wasn't asked for, the Zkr grant hanging a hart without mseccfg, and a buffered clear not read back): entropy's retry count off by one and never counted again,
the seed CSR's WAIT taken as entropy and DEAD retried, supervisor mode not let in, RNDRRS's flags read the wrong way,
RNDR ready or run on a CPU without it, the nRF51's byte from before taken, its generator left running, a byte taken
twice and not waited for, the MAX32's TRNG not waited for and a word spent on each byte, the BCM2835's empty FIFO read,
no warm-up, and never started; the watchdog written without its key, fed without effect, with no reset, never counting,
counting when disabled, left running from boot, rounded below its window, and at a coarser scale than needed; and the
GPIO's pending bits never cleared, an old edge taken for a new one, an input not let in, rising edges watched as
falling and high levels as low, no pull-up, a pin left to its I/O function, every pin on pin 0's line, and a pin with no
line taking an interrupt.

Part 2's, `ci/mutation_test.py drivers3b:`, 64, all caught, one after a test was added for it (a switch that heard
its byte but said it hadn't), 13 more after review (the DS1307's oscillator started by `init`, a failed set not tried
again or not undone, the PM bit ignored; any part's 0xff taken as a DPS310's, c0, c00 and c10 unsigned; CLKT not seen
or left for the next, the BSC left active or not waited for after a timeout; STM32's toggle; the CMOS count going to
zero), and the BCM2711's order turned round: an output made one before its latch is set. The banks' shared lock has
none, as no board here runs the BCM2711 with more than one CPU. The 49 kept of the first 51: STM32's output made one before its level, left open-drain, no pull-up and pull-down as
up, never driven low, SYSCFG not told whose line, rising edges watched as falling, levels taken as edges, an old edge
taken, another port's line taken and turned off, a handler taking every line, pending never cleared, configuring
leaving the interrupt on or turning it off only after, and a line called for on every port; the BCM2711's bank's offset and second registers forgotten, never cleared, toggled to where it was,
pull-up as down, a field over its neighbours, interrupts taken; the BSC's change of direction not a new segment, a
NACK not seen, every NACK the address's, DLEN one long, never a read, the divider the bitrate, a NACK left for the
next; the DS1307's date set as it comes, a stopped clock read, twelve o'clock as twelve, the last century;
the switch never told again, a switch that didn't hear taken as told, a channel's number for
its bit; the PCA9554's output made one before its level, left an input, toggled high, polarity left inverted; the
DPS310's MEAS_CFG written whole, c1 unsigned, pressure uncompensated, QEMU's product ID refused; and the CMOS
counter's binary taken for BCD, 24 hours for 12, the century not read, and 2 Hz.

Part 3's, `ci/mutation_test.py drivers3c:`, 30, all caught, one replaced: a check of which descriptors the
82540EM has, as the legacy and advanced transmit DD bits are the same bit of the same word, so that mutation
couldn't be caught and the check went. The 82540EM's EERD laid out as the 82574L's, a clock started where it has
none, its INTx at the wrong pin, found by the 82574L's ID; fw_cfg's DMA address in the CPU's order by memory and
by port, its descriptor little-endian, a write without selecting, a file found by the start of its name, ramfb's
stride in pixels; the nRF51's GPIO output made one before its level, its input disconnected, pull-up as down,
never driven low, toggled from the pin, interrupts taken; the counter stopped without a look, an alarm the count
got past left there, one at zero, a top one short, the whole width with a short, an alarm's interrupt left on, no
prescaler, no bit width, the kernel's clock taken as a counter, and, after review, the silicon's top one past
as only QEMU wants and QEMU's property ignored, which a test of the top being counted then caught, and an Intel
controller claiming an interrupt for causes it never asked for; and the FICR's words in address order and
little-endian. The two older fw_cfg selector mutations follow the code to `drivers/src/firmware/fw_cfg.rs`.

The bench's `outputs` interface and the tests' overlays are linted by `ci/lint.sh`'s lines for §7.71.

### 7.72 Architecture round 4: CPU operations by firmware, RISC-V under OpenSBI, the AIA, and Sv48

The brief had six items in order: CPU operations as a class, with PSCI and SBI behind it; RISC-V's AIA; Sv48 and
ASIDs; arm64 stack guards and a safe exception stack; `MEM_DOMAIN_ISOLATED_STACKS`; and arm64's PMUv3. The first
three are done, as far as QEMU can show them, and the rest are *absent* below, with why. Each was looked for first
under other names: none existed, but for the `boot_el`-chosen PSCI calls in each Arm port that item 1 replaces.

| What | Where | Kconfig, compatible | Against | State |
|---|---|---|---|---|
| CPU operations as a class: `cpu_on`, `cpu_off`, `system_reset`, `system_off`, `version` | `hermes_pm_cpu_ops` (`//drivers/pm_cpu_ops`) | `PM_CPU_OPS` | | runs |
| PSCI, by the conduit the devicetree names: SMP bring-up, reset and power off on arm64 and 32-bit Arm | `pm_cpu_ops::psci` | `PM_CPU_OPS_PSCI`; `arm,psci-0.2`, `method` | QEMU's PSCI at EL2 (`hvc`) and EL3 (`smc`), and the arm64 port's own EL3 code under `virt,secure=on` | runs |
| The kernel in S-mode under OpenSBI: TIME for the timer, IPI between harts, HSM to start them, SRST to reset and turn off | `pm_cpu_ops::sbi`, the RISC-V port | `RISCV_S_MODE_EXTERNAL_SBI`, `PM_CPU_OPS_SBI` | QEMU 10.1.5's OpenSBI 1.5.1 (`-bios default`), one hart and four | runs |
| `cpu_off` | both | | | compiled; nothing in the kernel turns a CPU off |
| The AIA: the M-level APLIC in MSI mode, the M-level IMSIC, claims by `mtopei` | `hermes_drivers::intc::aia` | `RISCV_APLIC`, `RISCV_IMSIC`, `RISCV_AIA`; `riscv,aplic`, `riscv,imsics` | `virt,aia=aplic-imsic`, one hart and four | runs |
| PCIe MSI-X to the IMSIC | `hermes_drivers::ethernet::intel` | | `e1000e` and `igb` on `qemu_riscv64_aia` | runs |
| Sv48, and probing `satp` for it | `kcore::riscv_sv::Sv48`, `memprot::riscv_sv` | `RISCV_MMU_SV48` | `qemu_riscv64_sv48`; the same with `sv48=false` | runs |
| APLIC direct mode (`aia=aplic`), S-level AIA, lines to harts other than the first, IMSIC IPIs, nesting with the AIA | | | | absent |
| ASIDs on RISC-V and arm64; arm64 stack guards and a safe exception stack; `MEM_DOMAIN_ISOLATED_STACKS`; `ARM64_PMUV3` | | | | absent |

**The class.** Zephyr's `drivers/pm_cpu_ops` is a set of functions each backend defines; here it's the crate
`hermes_pm_cpu_ops`, below the ports, which call it, as `//drivers` is above them. `cpu_on(cpu, entry, context)`
is PSCI's CPU_ON and SBI's hart_start, both of which take a word for the started CPU's first register, which the
ports use for its stack. It's an `unsafe fn`: a CPU started anywhere runs whatever's there at the kernel's
privilege, so the caller promises `entry` is the port's code for it and the stack is that CPU's alone. The raw
`ecall` is the crate's own; what the RISC-V port re-exports to drivers is the typed calls, `set_timer`, `send_ipi`,
`probe`, `version` and `hart_state`. `cpu_off`, `system_reset(warm)` and `system_off` only come back if the firmware
wouldn't. PSCI's calls mark x4 to x17 changed too, as SMCCC 1.0 lets firmware change them; the port's own EL3 code
changes x0 to x2.
Each interface's codes map to one `Error`: PSCI's NOT_SUPPORTED, INVALID_PARAMETERS, DENIED, ALREADY_ON and
ON_PENDING, INVALID_ADDRESS, and SBI's NOT_SUPPORTED, INVALID_PARAM, DENIED, INVALID_ADDRESS, ALREADY_AVAILABLE and
ALREADY_STARTED, to the same six; anything else is kept as it came. `PM_CPU_OPS` is on by default where the
devicetree has a `psci` node, or the board says it's under an SBI, since the ports have no other way there; SMP on
Arm now needs `PM_CPU_OPS_PSCI`, and on RISC-V in S-mode `PM_CPU_OPS_SBI`.

**PSCI's conduit.** The arm64 port used to pick `hvc` or `smc` by the level the machine started it at, and the
32-bit port always used `hvc`. Now the `psci` node's `method` says, as Linux's and Zephyr's: `hvc` on the
`virt` boards started at EL1, `smc` on `qemu_arm64_el2`, where QEMU answers at EL3, and on `qemu_arm64_el3`,
where the port's own EL3 code does, for SYSTEM_OFF and SYSTEM_RESET only. It's checked at compile time to be one
of the two. CPU_ON is the SMC64 function on AArch64 and SMC32 on 32-bit Arm. Boards without the node,
`qemu_zcu102`, `qemu_versal` and the Raspberry Pis, are as they were: no firmware, or the BCM2835's power manager.
`tests/pm:cpu_ops` asks each conduit for its version, and has it refuse to start the CPU that's running, as
ALREADY_ON, and CPU 64, as INVALID_PARAMETERS; the EL3 code refuses both as NOT_SUPPORTED. The SMP, reboot and
soft-off tests are what show CPUs started and the machine reset and turned off through the class, QEMU's log of
CPU resets the witness for resets.

**RISC-V under OpenSBI.** `RISCV_S_MODE_EXTERNAL_SBI`, Zephyr's name, has the image started in S-mode at
0x80200000 by firmware that's done machine mode's setting up and stays there: QEMU's own OpenSBI with
`-bios default`. The shim of §7.23 isn't built. What it did is asked of the SBI instead: the timer by the TIME
extension, read from the `time` CSR, as OpenSBI's PMP keeps the CLINT from S-mode (its banner shows the region);
another hart's software interrupt by the IPI extension, a hart's own `sip.SSIP` set and cleared directly; resets
and power off by SRST, with no fallback, so that a firmware that wouldn't is a failure, not the test device doing
it instead. Ending a test with a failure has no SBI call, and OpenSBI leaves the test device to S-mode, so that's
still how a test ends. RAM is 0x80200000 to 0x83e00000: OpenSBI's 2 MiB below, and QEMU's devicetree for it above.

The firmware picks which hart to start, by a lottery, and the kernel boots on hart 0: a hart that isn't asks HSM
to start hart 0 at `_start`, and stops itself, to be started again by the kernel. Those are two calls, so hart 0
can come to start that hart while HSM still has it started: `start_cpu` then waits, by hart_get_status, as long as
it's started or on its way to stopped, and asks again once it's stopped. If HSM won't start hart 0, the hart says so
on the firmware's debug console (DBCN) and stays where it is. None of this has run: on QEMU hart 0 has won every
lottery seen, and nothing here can make it lose, so the swap, the wait and the message are untested. With SMP each hart's number is
kept in `tp`, as S-mode can't read `mhartid`: set where it starts, not restored from a trap frame, which may be
another hart's by then, and left out of the registers `arch_conformance`'s probes change. So there's no user mode
with SMP in S-mode, where `tp` would be the user's; the trap path's `satp` words aren't each hart's either.
`RISCV_MMU` no longer selects `ARCH_HAS_USERSPACE` with SMP, nor, until §7.80, `ARCH_HAS_DEMAND_PAGING`; the port refuses to build
`USERSPACE` with both, and `RISCV_PMP` depends on `!RISCV_S_MODE`, as PMP's CSRs are machine mode's. The kernel's map is
each hart's by `riscv_sv`'s `init_secondary`.

Boards: `qemu_riscv64_opensbi`, which is a `PORT_BOARD` and one of `RISCV_S_BOARDS`, so it runs what the other
S-mode boards run, user mode, paging and `MM` included; and `qemu_riscv64_opensbi_smp`, four harts, which runs
`tests/smp`.

**The AIA.** QEMU's `virt,aia=aplic-imsic` replaces the PLIC with a machine-level APLIC at the PLIC's address,
whose sources are numbered as the PLIC's were, and an IMSIC for each hart, an interrupt file a page apart from
0x24000000. `qemu_riscv64_aia` and `_smp` delete the PLIC's node and give the APLIC its label, so every device
keeps its line. The kernel stays in machine mode. `RISCV_AIA` keeps the PLIC driver's local lines, the CLINT's
software and timer interrupts and the IPI, and replaces its external side: `init` turns on the first hart's
file, `eidelivery`, with threshold 0 and every identity enabled in its `eie`, sets `mmsiaddrcfg` to that file's
page and the hart-index width to the CPUs', and `domaincfg` to IE and MSI delivery. Enabling a line makes it a
level-high source, targeted at hart 0 with its own number as the identity, and enables the source by `setienum`.
The file's `eie` can't be what says which lines are on, as the CSRs that reach a file are its own hart's, and a
line is enabled from whichever CPU its driver runs on: the first version did that, and `tests/irq:aia_level` on
`qemu_riscv64_aia_smp` found a line enabled from another hart never arriving. So `eie` has exactly the identities
there can be, a wired line's own number, 1 to the sources, and a message's, `MSI_BASE + n` for line `n`, where
`MSI_BASE` is past the kernel's numbers for the timer and the IPI; and the driver keeps the lines the kernel has
enabled, and a claim of an identity whose line isn't is spurious, not a call of an unconnected line. A message and
its line's wire are then two identities for one kernel line, as a message and INTx are one line on x86.
A claim is `csrrw` of `mtopei`, which takes the identity. Completing a line writes its number to `setipnum`, as the
AIA spec's §4.9.2 says for a level-sensitive source in MSI mode: the message is sent once, when the source becomes
pending, and if the device still holds the line after its handler, nothing would send it again:
`tests/irq:aia_level` has the Goldfish RTC's alarm hold its line through two calls of its handler, writes a
message to a line's identity and sees it arrive once, and writes messages to identities no enabled line is behind,
and to the timer's and the IPI's numbers, and sees nothing called. An identity's
number is its priority in an IMSIC, so the kernel's priorities aren't kept, and `RISCV_HAS_NESTED_INTERRUPTS`
isn't selected. Every line goes to hart 0, as the PLIC's do with SMP.

MSI and MSI-X: the Intel drivers' message is now `message::address()` and a vector, which on the AIA is the
first hart's file and the line's message identity, so the 82574L and 82576 are written straight to the IMSIC, with INTx off.
The AIA board's devicetree has them by MSI-X, `interrupt-mode = "msix"`, and `slirp_e1000e_msi` by MSI.
`tests/net:slirp_e1000e`, `_igb`, `_e1000e_msi` and `raw_*` run on `qemu_riscv64_aia`, and so do the UART's interrupt-driven
tests, the RTC's alarms, every virtio test, MMIO and PCI, and the shared-line tests; the SMP board runs
`tests/smp`.

**Sv48.** `RISCV_MMU_SV48`, Zephyr's name: `kcore::riscv_sv::Sv48` is Sv39's entries under a fourth level, with
leaves from 2 MiB down, and `satp`'s mode 9. Writing an unsupported mode leaves `satp` as it was, so after setting
it the driver reads it back and stops if the mode isn't what it asked for: the spec's probe, which
`tests/mm:sv48_absent` sees with `-cpu rv64,sv57=false,sv48=false`. `MM_VIRT_BASE` is 0x4000_0000_0000 with it,
64 TiB, past what Sv39 reaches, so `tests/mm`'s mappings use the fourth level. kcore's walker, written from the
spec, holds Sv48 to the same tests as Sv39. `qemu_riscv64_sv48` is one of `RISCV_S_BOARDS`.

**ASIDs: absent.** QEMU 10.1.5's RISC-V TLB is flushed whole on every change of `satp` and every `sfence.vma`,
whatever ASID either names, and its Arm TLB likewise on a change of TTBR0's ASID. So tagging domains' maps with
ASIDs would change nothing QEMU could show, and a mutation that left a stale ASID's entries in the TLB couldn't be
caught: there are never any. Each domain's map is also a new root when it changes, never edited in place.

**arm64 stack guards and a safe exception stack: absent.** Zephyr's `ARM64_STACK_PROTECTION` depends on
`ARM_MPU`, the Cortex-R82's; with the MMU it has none. Here it would be a guard page under each thread's stack,
taken out of the kernel's map, which every domain's root shares, so it would have to be at thread creation, for
stacks of at least two pages aligned to one, and given back at exit; `INIT_STACKS`'s scan would have to skip it.
The safe stack is nearly there: with `MM` the EL1 sync entry already checks whether the fault is in the stack
pointer's page before saving anything, and goes to the interrupt stack. Not started, for want of the time to do
the rest of it properly.

**`MEM_DOMAIN_ISOLATED_STACKS`: absent.** User threads' stacks are in their domain's map, and kernel threads'
are in the kernel's, which every domain's map includes, kernel-only; another domain's user stack isn't mapped for
user mode. What Zephyr's option adds is taking the other threads' stacks out of each domain's kernel half too.
Not started.

**`ARM64_PMUV3`: absent.** Zephyr's newest PMU API (`perf_counter_*`) and its PMUv3 backend. Not started.

**What was run.** After review, every test of the five new boards and, of the boards whose code changed (every
RISC-V, arm64 and Cortex-A board), the 815 tests of `tests/pm`, `smp`, `arch_conformance`, `smoke`, `arm64`, `irq`,
`user`, `user_smp`, `memprot`, `mm`, `hyp` and `kernel/irq_shared`, and the Intel controllers' on x86, with kcore's:
1,329 of 1,330 passed. Their other some 3,300 weren't run, as at the rate this host built them that would have taken
over a day. The one failure, `samples/echo_server` on `qemu_riscv64_aia_smp`, its last IPv6 UDP reply timing out,
isn't §7.72's: run 40 times, `qemu_riscv64_smp` fails it 8 times on this branch and 3 times at the commit it started
from, and the two new SMP boards once in 15 each, while `qemu_arm64_smp` passes 40 of 40. It was an SMP race
older than this round, in closing UDP sockets, since fixed: §7.27's "What testing found".

**Mutations.** `ci/mutation_test.py arch4:`, 23, all caught: PSCI by the other conduit, ALREADY_ON not mapped,
arm64's reset and 32-bit Arm's power off not asked of the class; SBI's HSM by the wrong extension, ALREADY_AVAILABLE
not mapped, off as a cold reboot and reset as a shutdown, the timer never asked for, an IPI to the hart sending it,
`tp` restored from a trap frame, and a secondary hart's number not kept; the AIA's claim leaving the identity
pending, the identities not enabled, a level line not sent again (which needed `tests/irq:aia_level`: the network
tests never leave a line high), a threshold that lets nothing through, messages to another hart's file (which
survived until the board's controllers really were by MSI-X: they'd been by INTx), and a line targeted at the wrong
identity, an identity no enabled line is behind taken, and a message's identity taken for its line, these two
after review; Sv48's `satp` not checked, three levels, and mode 8. Eight older mutations of what moved follow it:
PSCI's function numbers into `pm_cpu_ops::psci`, `hvc` and `smc` at EL1 and EL2 into the boards' `method`, the
PLIC's threshold into its `ext`, and RISC-V's interrupt stack by hart behind `tp`.

### 7.73 Bluetooth LE, round 3: L2CAP's credit-based channels, against Zephyr v4.5 built here

§7.49 and §7.67 held Hermes's Bluetooth to Zephyr v2.6.0's `central_hr` and `peripheral_hr`, the only nRF52840 ELFs
Antmicro publishes with a host on them. Neither opens a credit-based channel, and v2.6.0's controller stops Data Length
Extension at 27 bytes. So this round's stranger is Zephyr built here, at `d1d74eba22d6` (v4.5.0-rc3), for the nRF52840
DK: its own host and controller, which run on Renode's nRF52840 unchanged, beside Hermes on the same medium.

| What | Where | Kconfig | Against | State |
|---|---|---|---|---|
| The air capture, several machines writing at once | `tools/qemu_runner/renode_air.py` | | `multi_central_test`, 30 of 30 | runs |
| L2CAP's LE credit-based channels: open either way, credits, SDUs segmented and put back together, closed either way | `hermes_kcore::bluetooth::coc`, `host.rs`, `hermes::bluetooth::l2cap` | `BT_L2CAP_DYNAMIC_CHANNEL` | Zephyr v4.5's host as server (an echo app on its API) and as client (its `l2cap_coc_initiator` sample) | runs |
| A peer's K-frame with no credit, longer than the MPS, an SDU over the MTU or past its length, credits past 65535 | the same | | a peer of Hermes's misbehaving on a simulated air | model |
| EATT, the enhanced credit-based mode, `BT_L2CAP_SEG_RECV` | | | | absent |
| Data Length Extension, 2M PHY, legacy and passkey pairing, privacy, filter accept lists, extended advertising, prepared writes, Service Changed, BAS/DIS/HIDS, the BT monitor | | | | absent: see the end |

**The harness's flake first.** `multi_central_test` failed about one run in ten in `ble_air_check.parse`, on a line of
the air capture that was NULs. It wasn't a race between the run and the check, which only reads the file once Renode's
been killed: the line was a whole frame's length of NULs, between two good ones, and the frame was gone. The hook on
the medium's `FrameProcessed` runs on the sending machine's thread, and Renode runs machines in parallel within a quantum,
so with three machines two sent at once, through one `StreamWriter`, which isn't safe for that. Its writes now go through
`TextWriter.Synchronized`, a lock round each call, and a capture line that isn't a whole frame is a problem the run
reports by its line number, rather than an exception in the check. 30 runs of 30 pass, every capture checked whole.

**Zephyr v4.5, built here.** `third_party/zephyr_ble/build.sh` fetches Zephyr at that commit and the four modules its
`west.yml` names for this (`hal_nordic`, `CMSIS_6`, `mbedtls`, `tf-psa-crypto`), as tarballs, builds with the host's
`arm-none-eabi-gcc` and Zephyr's minimal C library, and strips each ELF into `third_party/zephyr_ble/elves`, with its
sha256 in `SHA256SUMS`. Each tarball's sha256, the Python packages' versions and the compiler's, 15.2.0, are pinned,
and a fetch lands in a directory of its own before it's moved into place. Built twice from nothing it gives the same
bytes. `third_party/zephyr_ble/LICENSE` covers what's in them: Zephyr, mbedtls, tf-psa-crypto and CMSIS_6 under
Apache-2.0, nrfx under BSD-3-Clause. They're in the tree, 150 KiB each, because
Bazel has none of CMake, Ninja, Zephyr's Python packages or a GCC for Arm, and the ELFs Antmicro publishes for the
nRF52840 have none of this round's features; a release of these on a server, fetched by `http_file` with its sha256 as
§7.49's are, would be better. Two of them:

- `l2cap_echo`, an app of this round's on Zephyr's API (`third_party/zephyr_ble/l2cap_echo`): an L2CAP server on PSM
  0x29 with an MTU of 512 and `alloc_buf`, so Zephyr's host puts segmented SDUs back together, that prints each SDU's
  length and sum and sends it back by `bt_l2cap_chan_send`. The app is Hermes's; the L2CAP, credits, segmentation and
  reassembly in it are Zephyr's.
- `samples/bluetooth/l2cap_coc_initiator`, Zephyr's own, its code unchanged: it connects to the first connectable
  advertiser it hears, opens a channel to PSM 0x29 and sends "Hello from client" every two seconds. Its `prj.conf`
  gives the host's PSA crypto no heap, which Zephyr's log says on its first CMAC, so the build gives it 4 KiB.

Zephyr v4.5's controller on Renode 1.17's radio did nothing odd: its `peripheral_hr`, built the same way, went through
§7.49's `central_hr` exchange with Hermes's central, discovery, notifications, a channel map and both updates; only its
answer to a write of the control point differed, 0x80 where v2.6.0's HRS said 0x03.

**Channels** (`hermes_kcore::bluetooth::coc`, `BT_L2CAP_DYNAMIC_CHANNEL`). Vol 3 Part A 3.4, 4.22 to 4.24 and 10.1, as
Zephyr's `bt_l2cap_le_chan`:

- Opening: LE Credit Based Connection Request with the PSM, this end's CID, MTU 256, MPS 64 and one credit; the
  response's CID, MTU, MPS and credits taken if the CID is a dynamic one not already this connection's, and the MTU and
  MPS at least 23 and the MPS at most 65533. A request is answered with SPSM not supported if nothing listens on the
  PSM (`l2cap::listen`, Zephyr's `bt_l2cap_server_register`), Invalid Source CID, Source CID Already Allocated, No
  Resources (two channels at once, on all connections) or Unacceptable Parameters, as 4.23 has them. A Command Reject
  of the request, from a peer without the mode, is a refusal too. A request unanswered for 2 s, Zephyr's RTX, is
  given up on and its slot freed, `ChannelRefused`; an answer after that, or to nothing asked, is ignored, as Zephyr
  ignores it. A success with a CID, MTU or MPS that isn't allowed leaves the peer with a channel this end can't name
  to close, so the link's dropped, Unacceptable Connection Parameters, as Zephyr drops it.
- Sending: an SDU no longer than the peer's MTU, and this end's 256, goes as K-frames each no longer than its MPS, the first with the SDU's
  length in front, one credit each. The host's ACL queue is 16 packets of 27 bytes: a K-frame is cut into them only
  when there's room for all of it, and the rest waits for Number of Completed Packets, or credits, as the next does.
- Receiving: one SDU at a time, one credit at a time, as Zephyr gives them. A credit when the channel opens, another
  after each K-frame that leaves the SDU unfinished, and another once the application has taken the whole of it
  (`l2cap::recv`), which needs no event: `ChannelReceived` can be lost, to a full queue or a `wait_for` that wanted
  something else, and the SDU waits for `recv` regardless, `l2cap::pending` saying it's there. So the peer never has more coming than the SDU being put back together holds, and that SDU's buffer
  is the channel's own, 256 bytes. A K-frame with no credit, longer than this end's MPS, an SDU length over the MTU,
  or more data than the SDU's length said, and credits past 65535 from the peer, close the channel, as 10.1 says
  the receiver shall: Disconnection Request, and the channel's gone when it's answered.
- Closing: Disconnection Request and Response either way; one for a CID that isn't there, or for a channel still
  being asked for, which the peer has no CID of, is Command Rejected, Invalid CID in request, with the CIDs. This
  end's request is done with when it's answered, Command Rejected, or unanswered for 2 s. The link lost closes every
  channel on it. A credit indication of none is ignored, as Zephyr ignores it.

`hermes::bluetooth::l2cap` has `listen`, `connect` (which waits for the answer), `send`, `recv`, `disconnect` and
`info` and `pending`; `Event::ChannelConnected`, `ChannelRefused`, `ChannelReceived`, `ChannelSent` and `ChannelDisconnected` say what
happened. Without `BT_L2CAP_DYNAMIC_CHANNEL` the module isn't built and the host Command Rejects a request for a channel,
as before, and the host has no room for channels, `Host<0>`: each is some 540 bytes, two SDU buffers. The response
timer is the host's `tick`, which the host's thread gives it at least every 250 ms when channels are built.

The host is still made on the stack and moved into its static, some 20 KiB a copy, and these changes ran the 40 KiB
main stacks of eight Bluetooth configurations into their guards, in `Controller::new`, beneath `enable`'s frame: that
frame held the host's temporaries while the radio's driver made the controller. The host's made in a function of its
own now, never inlined, and they're at 40 KiB again. Making it in place, which would need a `const` empty host or
`unsafe`, isn't done.

| Test | Nodes | What it shows |
|---|---|---|
| `tests/bluetooth:l2cap_central_test` | a central of Hermes's, Zephyr's `l2cap_echo` | the channel opened by Hermes, Zephyr's MTU 512, MPS 65 and one credit at a time; SDUs of 0, 1, 23, 61 to 65, 200 and 256 bytes each put back together by Zephyr, by its printed length and sum, and echoed in Hermes's 64-byte K-frames, compared here, the 200's with its event swallowed by a `wait_for` and found by `pending`; one of 257 refused as too long, not Busy, though Zephyr would take it; the channel closed by Hermes, which Zephyr prints |
| `l2cap_peripheral_test` | an echo server of Hermes's, Zephyr's `l2cap_coc_initiator` | the channel opened by Zephyr with its MTU of 63, three greetings taken and echoed, which Zephyr prints, and the channel closed by Hermes, then the link |
| `l2cap_test` | both of Hermes's | the central's SDUs echoed by Hermes's server |

On the host, `kcore_bluetooth_test` has eight cases of `coc`, seven of two whole stacks on the simulated air and five
of a host alone with its controller played by the test: a request unanswered given up on at 2 s and its late answer
ignored, a close unanswered and one rejected, a Disconnection Request for a channel still asked for refused, a bad
success dropping the link, and a host without room for channels. On the air: every
length of SDU both ways and the next waiting for its credit until the last's taken; the same through an air that loses
and corrupts; an SDU taken with its event missed; a PSM nobody listens on and an MPS of 22 refused; a peer that sends with no credit, a K-frame longer than
the MPS and an SDU over the MTU, each closing the channel; and the link lost closing them.

**What mutations found.** `ci/mutation_test.py ble3:` has 21: the capture written without its lock, caught only by
`renode_air_test`'s assertion that the hook's text has the lock, as a race one run in ten can't be a test's failure,
and a garbled line passed on; and of the channels a K-frame taken with no credit, one longer than the MPS, an SDU over the MTU, more than
the SDU's length, credits never given back, a credit given while an SDU's untaken, sending with no credits, credits
past 65535 taken, segmenting to this end's largest K-frame rather than the peer's MPS, and past the peer's MPS against
Zephyr, which closes the channel, a PSM nobody listens on accepted and an MPS under 23 accepted; then, after review, a request nobody answers held for
ever, a rejected close held, a Disconnection Request closing a channel still asked for, a bad success keeping the
link, an SDU waiting unseen by `pending`, on the host and against Zephyr, and an SDU past this end's MTU but within
Zephyr's 512 sent as Busy rather than too long, against Zephyr. All 21 are caught. Of the first 15 tried, four survived. Two were tests' gaps: a K-frame with no credit was only tried after a whole SDU, where
the check that an SDU's untaken refuses it anyway, and a K-frame over the MPS only where it was also longer than its
SDU, so either check caught it; each now has a case only it refuses. One was a mutation that changed nothing: segmenting
to 65 against Zephyr, whose MPS is 65; 66 is caught. And sending with no credits, held against Zephyr, survived: Zephyr
checks its credits, but counts one given back the moment it's handled a K-frame, before the next can come, so
Hermes's sending ahead of them never shows on Renode. That one is held to the host's tests instead, which catch it,
and isn't kept.

**What's not here, and why.** The brief's order was these, then Data Length Extension, then security, extended
advertising, GATT and the BT monitor; this round stopped after the first.

- EATT (`BT_EATT`) needs the enhanced credit-based mode, L2CAP_CREDIT_BASED_CONNECTION_REQ and its several channels at
  once, and ATT bearers on them: not cheap on top. *Absent*.
- Data Length Extension (`BT_DATA_LEN_UPDATE`): the link layer's PDUs are 27 bytes everywhere, its queues (8 PDUs a
  connection), the radio's DMA buffers, CCM, HCI's buffer size and the time it allows an exchange, so 251 is a change to
  all of it. Zephyr v4.5 with `BT_CTLR_DATA_LENGTH_MAX=251`, built as above, is the stranger it would have; v2.6.0's
  controller has `BT_CTLR_DATA_LENGTH_MAX` 27, and doesn't ask for more of a peer that says no feature for it, as this
  link layer says none. 2M PHY stays a model of a model: Renode's medium times every packet at 1M. *Absent*.
- Legacy pairing and passkeys, privacy and filter accept lists, extended advertising, prepared writes, Service Changed,
  BAS, DIS and HIDS, and the BT monitor: *absent*, not begun. Of the strangers for them, v2.6.0's `peripheral_hr`
  already has `BT_BAS`, `BT_DIS`, `BT_GATT_SERVICE_CHANGED`, legacy pairing's code and `BT_RPA`; Zephyr v4.5's
  `peripheral_hids`, `peripheral_dis`, `peripheral_accept_list`, `peripheral_identity`, `extended_adv` and
  `central_gatt_write` samples build the same way as this round's two. Linux's `btmon` is on this host.

### 7.74 Bluetooth Mesh on the advertising bearer, against Zephyr v4.5's mesh

Zephyr's `subsys/bluetooth/mesh` is a node on the advertising bearer (and GATT's), from the network layer to the
access layer, with provisioning over PB-ADV (and PB-GATT) as a device or a provisioner, and the Foundation models.
This is the advertising bearer's half of it, in `hermes_kcore::bluetooth::mesh`, which has no radio or clock, and
`hermes::bluetooth::mesh`, which drives it from the host's thread of §7.49. The other end is Zephyr v4.5's mesh,
built by §7.73's `build.sh`: its own `mesh_provisioner` and `mesh` samples, their code unchanged, and an app of this
round's on its mesh API, on Renode's nRF52840s beside Hermes's.

| What | Where | Kconfig | Against | State |
|---|---|---|---|---|
| s1, k1 to k4, AES-CCM with a 4- or 8-byte MIC and additional data, network privacy, the beacon's authentication | `mesh::crypto` | | the Mesh Profile's sample data, 8.1 to 8.4; Zephyr, by everything below | runs |
| Network PDUs: IVI and NID, obfuscation, encryption, the message cache | `mesh::net`, `mod.rs` | `BT_MESH` | Zephyr's nodes, each way | runs |
| Relaying with TTL, and the relay feature on and off | `mod.rs` | `BT_MESH_RELAY` | four of Hermes's nodes in a line on Renode's range function | runs; a relay among Zephyr's *model* |
| The replay protection list | `mesh::net::Rpl` | | Zephyr's nodes, whose messages it takes; a replay | runs; a replay *model* |
| Lower transport: unsegmented and segmented access messages, Segment Acknowledgments, retransmission, giving up | `mesh::transport`, `mod.rs` | | Zephyr's AppKey Add to Hermes (2 segments) and Hermes's Composition Data Status to Zephyr (3), and Zephyr's to Hermes's provisioner; segments both ways over two relays | runs; loss, a receiver gone *model* |
| Upper transport: application and device keys, AID, SZMIC | the same | | Zephyr, each way | runs |
| Advertising beside scanning, for the bearer | `ll.rs` | | Zephyr's scanners hearing Hermes's, and Hermes's hearing theirs | runs |
| PB-ADV: links, transactions, segments and their FCS, acknowledgments, retransmission | `mesh::pb_adv` | | Zephyr's provisioner, and Zephyr's device | runs |
| Provisioning as a device: ECDH P-256, AES-CMAC (algorithm 0), no OOB or static OOB, both confirmations checked | `mesh::prov` | `BT_MESH_PROVISIONEE` | Zephyr's `mesh_provisioner` | runs; static OOB, a wrong confirmation, reflections *model* |
| Provisioning as a provisioner, and the Configuration Client | `mesh::prov`, `mesh::access` | `BT_MESH_PROVISIONER` | Zephyr's `mesh` sample | runs |
| Configuration Server: AppKey Add, Composition Data, Model App Bind, Subscription Add, Publication Set, Default TTL, Relay, Beacon, Node Reset | `mesh::access` | | Zephyr's provisioner's AppKey Add, Composition Data Get and binds | runs; Subscription Add, Default TTL, Relay, Node Reset, Publication Set's address, key and TTL, and Beacon Set *model*; a publication's period, which is refused, and its retransmission *absent* |
| Health Server: faults, attention, period | the same | | Hermes's provisioner, its attention and period set on the host | model; no fault is ever had, or tested |
| Generic OnOff Server and Client: Get, Set, Set Unacknowledged, Status, TID | the same | | Zephyr's app's client and server, each way | runs |
| Secure network beacons sent, every 10 s | `mod.rs` | | their network ID, IV index and authentication checked on the host | model |
| IV Update, Key Refresh, Friend, Low Power, GATT bearer and proxy, PB-GATT, virtual addresses, vendor models, heartbeat, settings, Private beacons, SAR configuration, OOB but static | | | | absent: see the end |

**Zephyr's mesh, built here.** `build.sh` builds three more ELFs, the same way as §7.73's two, at the same commit:

- `samples/bluetooth/mesh_provisioner`, its code unchanged: it provisions itself, then each device whose
  unprovisioned beacon it hears, over PB-ADV, adds its application key, reads its composition data, and binds each
  model but the Configuration Server's. Its `prj.conf` keeps the CDB and replay list in settings on NVS on flash, and
  Renode's nRF52840 has no NVMC to keep them in, so it's built without settings, as `mesh` and `mesh_onoff` are; and
  without waiting for a press of button 1 before provisioning, `MESH_PROVISIONER_USE_SW0`, which nothing here
  presses. Its PSA crypto wants a heap, as `l2cap_coc_initiator`'s did.
- `samples/bluetooth/mesh`, its code unchanged: a device with the Configuration and Health Servers and the Generic
  OnOff Server and Client, provisionable over PB-ADV and PB-GATT, which prints each set of its server.
- `mesh_onoff`, Hermes's app on Zephyr's mesh API (`third_party/zephyr_ble/mesh_onoff`): the same models, provisioned
  over PB-ADV, whose client, once a provisioner's bound it, switches every node every two seconds, acknowledged, and
  prints each status, as its server prints each set, with `(own)` after what's its own. Zephyr's `mesh` sample only
  switches on a button press.

Zephyr's mesh on Renode did nothing odd: its provisioner provisioned and configured its `mesh` sample at once. Later, run
alone and in the full suite, `zephyr_provisioner_test` failed one run in ten with a stack overflow in both Zephyr
ELFs at once, as provisioning began: in the provisioner's `bt_long_wq`, which makes the P-256 key, 1024 bytes, and
in `mesh_onoff`'s `bt_mesh_workq`, which sends, 776 (Zephyr's defaults, by the thread addresses against the unstripped
ELFs). All three mesh ELFs are now built with `BT_LONG_WQ_STACK_SIZE` and `BT_MESH_ADV_STACK_SIZE` of 2048, the
`mesh` sample too, whose 1300 and 1536 hadn't overflowed yet but run the same code; 30 runs of 30 pass.

**The bearer.** Mesh sends everything as ADV_NONCONN_IND and listens all the time, so the link layer now advertises
beside scanning, as Vol 6 Part B 1.1.1's state machine allows and Zephyr's controller does: LE Set Advertising Enable
while scanning, for non-connectable advertising, puts each advertising event, on 37, 38 and 39, between the
scanner's listens, a listen with no end being cut short for it; scanning stopped leaves the advertising going, and
started again takes it back. Connectable advertising while scanning is still refused. `hermes::bluetooth::mesh` scans
passively every 30 ms for 30, takes every ADV_NONCONN_IND report the host has, before the application's queue sees
it, and sends one advertisement at a time, as Zephyr's bearer does: each network PDU three times at 20 ms (Zephyr's
`BT_MESH_NETWORK_TRANSMIT_COUNT` of 2), by advertising for as long as three events take and stopping. The host's
thread wakes for the node's timers and the bearer's end. The controller has one advertising set, which the bearer
takes from `mesh::init` on: the application's own `advertise` and `stop_advertising` are refused then, Busy, rather
than silently replaced, which is how Zephyr's legacy advertising bearer (`BT_MESH_ADV_LEGACY`) scopes it too, as it
owns the one set; Zephyr's extended one gives the application sets of its own, which this controller hasn't.

**The network layer** (3.4). A network PDU is IVI and NID, then CTL, TTL, SEQ and SRC obfuscated by PECB, then DST
and the transport PDU under AES-CCM with the network nonce and a 4-byte NetMIC, 8 for control messages. One network
key, whose NID, encryption key and privacy key are k2's, network ID k3's and beacon key k1's; the IV index the
provisioner gave, the one before taken by IVI, but for IV index 0, which has none before: IVI 1 then is refused,
not taken as 0xffffffff, which would move its source past anything it could send. What's heard is dropped if no key's NID and NetMIC fit it, if its
source isn't unicast, if its source and SEQ are in the message cache of 32 (Zephyr's `BT_MESH_MSG_CACHE_SIZE`), or if
it's from this node. It's this node's if it's to its address, all nodes, all relays with relaying on, or a group a
model's subscribed to. A relay sends on what has TTL 2 or more and isn't to it alone, with TTL one less, re-encrypted,
three times: decided before the node takes the PDU, which may be a Config Node Reset to it, which leaves it with no
address and no keys, so that it isn't then relayed under keys of zeros. The replay protection list, 16 sources (Zephyr's `BT_MESH_CRPL`), keeps for each the IV index and
SEQ of the newest message taken from it, and the SeqAuth of the newest segmented one. Each network PDU to this node
is checked against it, and a message no newer dropped; but it's moved on only once a whole message has been taken,
its TransMIC checked (or, a control message having none, a Segment Acknowledgment of what this node's sending),
as Zephyr's is (`bt_mesh_rpl_update` after the upper transport, `transport.c`). So someone with the network key
alone can neither move a source on to its highest SEQ, locking it out, nor fill the list; and the segments of one
message are taken in any order, their SEQs all newer than the last whole message's. A source that doesn't fit in a
full list isn't taken.

**Transport** (3.5, 3.6). An access message is encrypted under an application key (AKF 1, its AID k4's) or a device
key, with the application or device nonce and a 4-byte TransMIC; 8-byte ones (SZMIC) are taken. If it's no more than
15 bytes it goes whole; otherwise in segments of 12 with SeqZero, SegO and SegN, up to 8 of them here (Zephyr's
default is 32 to send and to take; its `mesh` sample takes 3). A unicast destination acknowledges, Segment
Acknowledgment's BlockAck, at once when it has them all and otherwise 150 ms and 50 a hop after the first; the
sender sends again those not acknowledged, 200 ms and 50 a hop after they've gone, four times in all, then gives up,
`Event::Sent { ok: false }`; a BlockAck of none, from a receiver that can't take it, gives up at once. To a group, each
goes twice with no acknowledgment. One segmented message is sent at a time, two put back together, each given up after
10 s with nothing new. A segment whose SeqAuth is no newer than the last segmented message taken from its source is
dropped, the last itself acknowledged again, as Zephyr's `rpl->seg` has it, so a message is taken once however late
its segments come again; and one of an older message than the source's being put together is dropped rather than
taking its place.

**Provisioning** (5.2.2, 5.3, 5.4). PB-ADV: a provisioner sends Link Open with the device's UUID every 500 ms until
Link ACK, for up to 60 s; a transaction is a Transaction Start (its segment count, length and TS 27.010's FCS) and
Continuations, sent every 500 ms until acknowledged (Zephyr's `BT_MESH_PB_ADV_RETRANS_TIMEOUT`), given up after 30 s;
one with a wrong FCS isn't acknowledged, a whole one that comes again is acknowledged again, and continuations that
come before their start are kept. The provisioning protocol from either end: Invite, Capabilities (one element,
algorithm 0, static OOB if there's a value), Start (algorithm 0, no OOB public key, no authentication or static),
the public keys, P-256 from `kernel/crypto`, a peer's off the curve or this end's own reflected refused; the
confirmations, AES-CMAC under k1 of the ECDH secret and the ConfirmationInputs' s1, each end's checked against its
random before anything follows, and the device refusing its own reflected; then the network key, its index, the IV
index and the address under the session key and nonce, with an 8-byte MIC, and the device key from k1. A
provisioner refuses a device whose elements' addresses would run past 0x7fff, Cannot Assign Addresses; a device
that can't take what it's given says Provisioning Failed rather than that it's provisioned. Algorithm 1
(HMAC-SHA256), OOB public keys and input and output OOB are absent: Zephyr's provisioner takes algorithm 0 when the
device says only that, and Hermes's provisioner chooses it of Zephyr's device's two.

**Access and models** (3.7, 4). One element; opcodes of one and two bytes; a message reaches a model only under a
key it may use, the device key for configuration and an application key it's bound to for the rest, and only at an
address it has. The Configuration Server answers AppKey Add, Composition Data Get (page 0: CID, PID, VID, CRPL,
features and its SIG models), Model App Bind, Model Subscription Add, Model Publication Set, Default TTL, Relay and
Beacon Get and Set, and Node Reset, with the specification's status codes; the Configuration Server and Client can't
be bound. The Health Server has no faults, ever, and says so; it keeps its attention timer, and a period that changes
nothing, as it never sends Health Current Status. A publication's period is refused, as Zephyr refuses it for a model that has nothing to publish by the clock, and
its retransmission is taken and not acted on. The Generic OnOff Server takes
Get, Set and Set Unacknowledged, a repeat of a TID from the same source to the same destination within 6 s answered
but not done again, and publishes its state on a change if it has a publication; a transition time and delay are
taken but not waited for. The Configuration and Generic OnOff Clients send and report what's answered.

`hermes::bluetooth::mesh` has `init` with the element's models and the composition data's IDs, `prov_enable`,
`provision` and `app_key_add`, `bind` and `subscribe` of a node's own, `onoff_set` and `onoff_get`, `send` of any
access message, and `next_event` and `wait_for`; `mesh::provisioner` has `provision_adv` and the Configuration
Client's `app_key_add`, `comp_data_get`, `mod_app_bind`, `mod_sub_add` and `relay_set`. The node, some 4 KiB, is
made in its static by a `const fn`, and a Config Node Reset puts it back field by field, in place, so the node itself
is never on a stack. What it does is, deep in the host's thread: a message's reassembly, decryption and answer, and
provisioning's P-256, so `BT_RX_STACK_SIZE` is 16 KiB with `BT_MESH` rather than 8. Without `BT_MESH` none of it is
built. AES is the
nRF52840's ECB, and AES-CMAC is made of it here (`cmac_with`), as `kernel/crypto`'s CMAC has its own software AES.

| Test | Nodes | What it shows |
|---|---|---|
| `tests/mesh:zephyr_provisioner_test` | Zephyr's `mesh_provisioner`, Hermes's node, Zephyr's `mesh_onoff` | Zephyr's provisioner provisions both, in whichever order it hears them, adds its key (two segments), reads each one's composition data (three back from Hermes) and binds Health, OnOff Server and OnOff Client; then Zephyr's client switches Hermes's server on and off and hears its status, and Hermes's switches Zephyr's, which prints it |
| `hermes_provisioner_test` | Hermes's provisioner, Zephyr's `mesh` | Hermes provisions Zephyr's sample over PB-ADV, adds its key, reads its composition data (three segments), binds each model, and switches its server on, off and on, which it prints, with each status back |
| `provisioning_test` | both of Hermes's | the same between Hermes's |
| `relay_test` | four of Hermes's, 10 m apart, a range of 15 | node 1 to node 4, three hops: a set with TTL 2 runs out at node 3; one with TTL 3 gets there and its status back; a segmented message each way, its segments and acknowledgments relayed |

Renode's medium has a range function, `SetRangeWirelessFunction` and each radio's `SetPosition`, monitor commands the
test gives its nodes; with it, a node hears only those in range, as it doesn't across the whole medium otherwise.

On the host, `kernel/kcore:kcore_mesh_test` holds the toolbox, the keys, four network PDUs, a segmented device-key
message, an application-key message with additional data and a secure network beacon to the specification's sample
data, and AES-CMAC on a given AES to `kernel/crypto`'s; and nodes on a simulated bearer: provisioning, configuration
and switching, through an air that loses 30%; a wrong static OOB value, a random not committed to, Provisioning Data
with a bad MIC, a reflected key and confirmation; a relay line and TTL running out; a relay relaying once whatever it
hears; a replay after the message cache has forgotten; a model under a key it isn't bound to; segments to a node
that's gone, given up on after their four goes; a transaction with a wrong FCS; a segment short of 12 bytes not
taken; and the rest of configuration, a subscription, Relay Set, Default TTL, Health's attention, a secure network
beacon and Node Reset, between Hermes's nodes. `kcore_bluetooth_test` has the link
layer's advertising beside scanning.

**What mutations found.** `ci/mutation_test.py mesh:` had 27 first, each a protection or a behaviour broken: the replay list taking anything, the message cache never matching,
the NetMIC unchecked, a relay keeping the TTL, relaying at TTL 1, relaying with the relay off, segment
acknowledgments ignored, segments never sent again, never given up on, a whole message never acknowledged, segments
but the last of another length than 12 taken; the device taking a random it never committed to, the provisioner the
same, the device taking its own confirmation back, a public key reflected, Provisioning Data taken without its MIC,
a PB-ADV transaction with a wrong FCS taken, one taken twice; a model taking any application key, configuration under
an application key, an OnOff TID repeated done again; k2's privacy key from T2, PECB without the IV index; and the
link layer's advertising beside scanning woken late, and refused. Two are held to Renode: the TTL kept, by
`relay_test`, which shows the range function really keeps node 1 from node 4; and the confirmation's random and
AuthValue swapped, which both of Hermes's ends would agree on, caught by Zephyr's provisioner in
`zephyr_provisioner_test`. All 27 are caught. Of the first 27 tried, three survived, each a test's gap, now filled:
a short segment was only ever refused where its message's TransMIC would have failed anyway, so a test now sees
that the rest isn't acknowledged as whole; the provisioner's check of the device's random was tried with the
provisioner's own Random corrupted on its way too, so the device refused first; and the advertising beside scanning
woken late was hidden by the scanner's 10 ms windows waking it anyway, so the test's scanner now has 1 s ones.

After review, 17 more, 44 in all, all caught: the replay list moved on before the TransMIC, or by any control
message; IVI 1 at IV index 0 taken as 0xffffffff; IVI read or sent the wrong way, and the NID not sent; a relay
relaying what was for it alone, or deciding after a Node Reset; a node's own messages taken back; a segmented message
taken twice; an older SeqAuth taking a newer one's place; SegO past SegN taken; a Node Reset keeping the application
keys; a model taking any destination; a PB-ADV Link Open never given up; addresses past 0x7fff given; and the
application's advertising let over the bearer's, on Renode. One survived first: a model's destination check, tried
only with a group no model had, which the network layer drops first; a test now has a group only the Health
Server's in. Not mutated, as nothing can tell: the NID check on what's heard, as a PDU under another NID fails its
NetMIC anyway; and Provisioning Failed for a device that can't take its data, as the session refuses all that
`provision` would first.

**What's not here, and why.**

- IV Update and Key Refresh: one IV index and one network key, as provisioned; a secure network beacon is sent,
  authenticated, and what's heard of others isn't acted on. SEQ runs out at 2^24 and the node stops sending, where IV
  Update would begin. *Absent*.
- Friend and Low Power: a Friend's queue, polls, and the friendship credentials (k2 with P, which the sample data
  tests); `Lower::Control` takes no control message but the acknowledgment, and heartbeat is the same. *Absent*.
- GATT: the proxy, PB-GATT and the proxy protocol need connectable advertising beside the mesh's, and a GATT service
  of their own; Zephyr's `mesh` sample advertises both, and its PB-ADV half is what's used. *Absent*.
- Virtual addresses (Label UUIDs as the CCM's additional data, which the CCM has, against the sample data), vendor
  models and three-byte opcodes, more than one element, network or application key, composition data pages but 0,
  the SAR Configuration models, Private beacons, Opcodes Aggregator, and the newer provisioning algorithm, HMAC-SHA256.
  *Absent*.
- Persistence (`BT_MESH_SETTINGS`): what provisioning gives, the keys and SEQ, live in RAM; a node that resets is a
  device again. Zephyr's samples here are built without settings too, as Renode's nRF52840 has no NVMC. *Absent*.
- Zephyr's nodes relaying for Hermes's, and Hermes's for Zephyr's: every node here hears every other, but for
  `relay_test`'s, which are Hermes's. Zephyr's samples relay, and with positions the same test would have one of them
  in the middle; not done. Relaying against Zephyr is *model*.

### 7.75 Networking, round 3: forwarding, NAT, VLANs, a bridge, packet sockets, capture, net_mgmt and the path MTU

§7.27 and §7.66 made a host. This round makes a router of it, and gives it the rest of what Zephyr's `subsys/net` has
between the link and the sockets: VLANs, a bridge, packet sockets, capture, `net_mgmt`'s events and the connection
manager, and path MTU discovery. Every item has Linux's own stack on the far side: its sockets, its routing, its
802.1Q interfaces, its `AF_PACKET` sockets, its error queues and tcpdump. As before, everything that decides
anything is in `kcore::net`, host-tested; each item has a Kconfig symbol of Zephyr's name, and an image without it
has none of its tables, queues or code. What it does have with all of them off: six more counters in `Stats` (24
bytes), the capture's socket (an `Option` of a handle and an interface, 8 to 16 bytes), each interface's MTU, NAT
flag and role (a VLAN's, a bridge's or a port's: 6 bytes, 8 with alignment), and 4 more bytes of headroom in the
transmit buffer for a VLAN's tag.

| | Where | Kconfig | Against | |
|---|---|---|---|---|
| A route table, longest prefix first, for what's sent and what's forwarded | `kcore::net::forward::Routes`, `Interface::add_route`, `net::remove_route` | `NET_IPV4_ROUTE`, `NET_IPV4_MAX_ROUTES`, `NET_IPV6_ROUTE`, `NET_IPV6_MAX_ROUTES` | Linux behind a gateway, both versions | *runs* |
| IPv4 forwarding: TTL less one, time exceeded, net unreachable, fragmentation needed | `kcore::net::stack` | `NET_IPV4_FORWARDING` | Linux on both sides, its sockets' TTLs and error queues | *runs* |
| IPv6 forwarding: hop limit less one, time exceeded, no route, packet too big | the same | `NET_IPV6_FORWARDING` | the same | *runs* |
| NAT: masquerading out of an interface, TCP, UDP and echo | `kcore::net::forward::Nat`, `Interface::set_masquerade` | `NET_IPV4_NAT`, `NET_IPV4_CONN_TRACK_MAX_NUM` | Linux on both sides, the outside with no route back | *runs* |
| VLANs: 802.1Q tags, an interface each | `Interface::add_vlan` | `NET_VLAN` | Linux's `vlan` interfaces for 10, 20 and 30 | *runs* |
| An Ethernet bridge, learning and flooding | `kcore::net::bridge::Fdb`, `net::add_bridge`, `Interface::bridge_add_port` | `NET_ETHERNET_BRIDGE`, `NET_ETHERNET_BRIDGE_FDB_MAX_ENTRIES`, `NET_ETHERNET_BRIDGE_FDB_AGEING_TIME` | two Linux hosts on one subnet | *runs* |
| Packet sockets, `SOCK_RAW` and `SOCK_DGRAM`, by protocol or `ETH_P_ALL` | `net::socket::PacketSocket` | `NET_SOCKETS_PACKET`, `NET_SOCKETS_PACKET_COUNT` | Linux's `AF_PACKET` sockets | *runs* |
| Capture of every frame in and out | `UdpSocket::capture`, `net::capture_stop` | `NET_CAPTURE` | tcpdump reading the pcap, and Linux's packet socket on the wire | *runs* |
| `net_mgmt`'s address events, the connection manager's L4 connected and disconnected | `kcore::net::conn_mgr`, `net::mgmt` | `NET_MGMT_EVENT`, `NET_MGMT_EVENT_QUEUE_SIZE`, `NET_CONNECTION_MANAGER` | slirp's DHCP server | *runs* |
| Path MTU discovery, both versions | `Stack::path_mtu`, `net::path_mtu`, `Tcb::path_mtu_lowered` | `NET_IPV4_PMTU`, `NET_IPV6_PMTU` | Linux routing over a 1280-byte link | *runs* |
| An interface's MTU | `Interface::set_mtu` | | (as the forwarding test's) | *runs* |
| Spanning tree, CAN sockets, IPv6 privacy extensions, SOCKS5, MQTT-SN, STUN, Prometheus, zperf (the syslog backend is §7.76's) | | | | *absent* |

**Forwarding.** What a router forwards is what's sent to its own Ethernet address for an IP address that isn't
its own, so a broadcast or a frame to someone else is never forwarded however it's addressed inside. A router
takes what's to any of its addresses on any interface as its own (RFC 1122's weak host), as Linux does. Nothing
from 0.0.0.0, loopback or a link-local address, nothing to one, and nothing to a broadcast, an interface's
directed broadcast included, goes on (RFC 1812 §5.3.7, RFC 3927, RFC 4291 §2.5.6). A TTL or hop limit of 1 is
time exceeded, from the router's address on the interface it came in by; nowhere to go is net unreachable or
ICMPv6's no route; and a packet bigger than the way out's MTU is fragmentation needed with that MTU if it has DF
(RFC 1191), or packet too big (RFC 4443 §3.2), as routers never cut IPv6 up. No error is ever sent about an ICMP
error or a fragment after the first (RFC 1812 §4.3.2.7, RFC 4443 §2.4), and all of them are under §7.27's 20 a
second. The next hop is an interface's own network first, then the route with the longest prefix, then any
interface's gateway or router: `Stack::next_hop_v4` and `next_hop_v6`, which the host's own traffic now goes by
too, so a route is as much for what it sends as for what it forwards.

Sources in 240/4 aren't forwarded either. Two things differ from Linux. What's forwarded isn't cut into pieces: an IPv4 packet without DF that's too big
for the way out is dropped and counted, as nothing here holds a packet longer than the frame it came in. And as
§7.27's stack has no queue behind ARP or neighbour discovery, the first packet to a neighbour not yet known is
lost while it's asked for, and what comes after goes: a ping's first, or a SYN that's sent again a second later.
Zephyr queues it.

**NAT** is Zephyr's `NET_IPV4_NAT` (new in 4.5, and experimental there) as Linux's `MASQUERADE`: an interface
with `set_masquerade` has what's forwarded out of it go from its own address, with ports of its own, and only
answers come back. A flow is a protocol, the inside's address and port, and the far end's. The outside port is
the inside port if that's free, else the next free one of the same range, below 1024 or not (RFC 4787 REQ-3 and
4, RFC 5382 REQ-7); one inside address and port keeps the same outside port to whoever it talks to
(endpoint-independent mapping, REQ-1); and only the far end a flow went to is let back in (address and port
dependent filtering). Nothing that comes in by a masquerading interface is forwarded unless it's an answer: one sent
straight to an inside address, to the router's Ethernet address, is dropped. An echo goes by its identifier (RFC
5508), the reply by the one the request went out with, which another inside host's having the same one changes. A port one of the router's own sockets has is
never given to a flow. Unanswered flows last 5 s and answered ones 60 s idle, Zephyr's defaults. Checksums are
mended as RFC 1624 says, without the rest of what they cover, which is how Zephyr's are; UDP's 0 stays 0.
Zephyr's rules match by input interface, addresses and protocol, with a priority; here there's the output
interface alone. ICMP errors about a flow from the outside aren't translated back (RFC 5508 §5), and a datagram
in pieces can't go through, having no port after its first. Hairpinning (RFC 4787 REQ-9), an inside host reaching
another by the router's outside address and port, isn't here.

**VLANs.** `add_vlan` makes an interface of its own on another's device, with its tag: tagged frames are its,
what it sends is tagged, untagged ones stay the device's own interface's, a priority-only tag (VID 0) is as good
as none, and those for a VLAN there's no interface for are dropped and counted. It has its own addresses,
neighbours and groups; the device lets in every group once it has VLANs. Every driver here takes frames of 1514
bytes at most, tag and all, so a VLAN's MTU is 1496 (Linux's interfaces on the far side are set to that too);
Zephyr's leaves 1500 to drivers that say they take 1518. No hardware tagging. A VLAN takes one of
`NET_IF_MAX_COUNT`'s interfaces, which is all `NET_VLAN_COUNT` would say. A VLAN, a bridge or a bridge's port can't
have VLANs, having no device of its own.

**The bridge** is Zephyr's bridge interface, IEEE 802.1D's relay without its spanning tree: an interface of its
own with an Ethernet address, IP addresses and sockets, whose ports have none. Each frame a port takes in has its
source learned as being on that port, goes out of the port its destination is known on, or every port but the
one it came in by if it's a group's or nobody's yet, and up to the bridge if it's to the bridge or a group; one
for an address on the port it came in by goes nowhere, and one to 802.1D's reserved groups, 01-80-C2-00-00-00 to
0F, is never relayed. A port's own addresses, routes and groups go when it becomes one. Learned addresses age out after
`NET_ETHERNET_BRIDGE_FDB_AGEING_TIME`; a full table learns nothing more, as Zephyr's. The bridge's own frames go
the same way. A port has to take in every frame, which virtio-net does: nothing here asks a device for
promiscuous mode, so Intel's, Cadence's and SMSC's controllers can't be ports. One bridge is as many as there's
need for (`NET_ETHERNET_BRIDGE_COUNT`'s default).

**Packet sockets** see every frame their interface's device takes in, whoever it's to, alongside the stack, of
their protocol or all of them, as `AF_PACKET`'s do. A raw one reads and writes whole frames; a datagram one what's
after the header, with the sender's address and the type said apart, and has its header written for it. They
don't see what the host sends, which Linux's `ETH_P_ALL` does. Their queues are UDP's size.

**Capture** sends a copy of each frame an interface takes in or sends, as it is, in a datagram of its own, to
where a UDP socket is connected, never the capture's own. Zephyr puts those datagrams in an IPIP tunnel for the
host to take off; here the collector writes them to a pcap file as they come. A frame for which the socket's queue
has no room is lost, and counted.

**`net_mgmt` and the connection manager.** After each time round, the stack's thread holds what addresses each
interface has to what it had, and queues an event for each address added or taken away, `NET_EVENT_IPV4_ADDR_ADD`
and the rest, and `NET_EVENT_L4_CONNECTED` when the first address that reaches beyond its link comes (an IPv4
one, or an IPv6 one that isn't link-local) and `_DISCONNECTED` when the last goes. `mgmt::next_event` takes them
in order; what doesn't fit in `NET_MGMT_EVENT_QUEUE_SIZE` is lost and counted. Zephyr's are callbacks by mask, with
interface up and down and many more; the connection manager's connectivity API, bindings, timeouts and
persistence aren't here.

**The path MTU** is learned from fragmentation needed and packet too big about a packet whose source is this host's,
and only ever lowers what's known; it lasts ten minutes (RFC 1191 §6.3, RFC 8201 §4). It's never believed below 576
for IPv4, the least any host takes, which keeps anyone from having this send in pieces of 68; or below IPv6's 1280.
What IP sends to that destination is cut to it, and the TCP connection the error was about sends smaller segments
from then on, and sends again at once what was in flight, which was lost. An error about TCP counts only if it quotes
a segment of one of this host's connections, by its addresses and ports, with a sequence number still in flight, as
Linux has it; one that doesn't is ignored altogether. An error about anything else, UDP or no connection at all, is
believed as long as the packet it quotes is from one of this host's addresses: anyone on the path, or who can
guess the addresses, can lower a destination's path MTU, though never below the least of its version and only for
ten minutes. Each TCP connection offers and sends no more than its interface's MTU, or the path's if that's known
and less, takes: on a VLAN that's 1456 bytes, and a path MTU learned while connecting outlives the SYN-ACK.
`NET_IPV4_PMTU_DESTINATION_CACHE_ENTRIES` and IPv6's, 3 each by default, are known at once, the one that ends
soonest making way; with PMTU off there are none. Zephyr's datagram packetization probing (`_DPLPMTUD`) isn't here.

**What tests/net does.** All on virtio-net, with the peer program on Linux's side of §7.66's tap device, on 4
boards each.

| Test | Linux |
|---|---|
| `forward` | QEMU makes a second tap device, which the peer moves into a second namespace of its own; Linux's routes on each side go through the image. UDP of both versions arrives with one less TTL or hop limit, read by `IP_RECVTTL` and `IPV6_RECVHOPLIMIT`; a network behind the far side is reached by the image's route through it; a TTL or hop limit of 1 and a destination with no route are time exceeded and unreachable, from the image's address, on Linux's error queue (`IP_RECVERR`); 300 kB of TCP of each version goes through and back; with the outside's MTU 1280, 1400 bytes with DF is fragmentation needed and packet too big with 1280, which Linux takes as the path's MTU (`IP_MTU`), and TCP finds it for itself; then with the outside's route back gone and the image masquerading, UDP is seen from the image's address with the port kept, its answer gets back, a datagram from another port doesn't, and TCP and ping go through |
| `vlan` | Linux's interfaces for VLANs 10, 20 and 30 on the tap device. UDP of sizes up to the MTU, and ping, on 10 and 20, which Linux only hears back if tagged right; IPv6 on 10; the image's address on 20 isn't answered on 10; what's sent on 30 is dropped and counted |
| `bridge` | the two namespaces of `forward`, on one subnet: they find each other by ARP and by neighbour discovery's groups, ping, carry 300 kB of TCP, and each has the other at its own Ethernet address; the bridge answers at its own |
| `packet` | Linux's `AF_PACKET` sockets: raw frames of up to 1514 bytes echoed back whole, datagrams with the image's header written, and a type the image has no socket for seen only by its `ETH_P_ALL` one |
| `capture` | pings and echoed datagrams, captured to port 4242, written as pcap: tcpdump reads them as Linux's requests and the image's replies, and none of the capture's own; each captured ping and echo is byte for byte one Linux's packet socket saw |
| `pmtu` | Linux routes over a veth pair of 1280 bytes to a second namespace, whose routes back say `advmss 1460`: the image's TCP of both versions and its 1400-byte IPv6 datagrams only get there by what Linux's router says |
| `mgmt` | slirp, IPv4 only: the link-local address isn't connectivity, an address set by hand is, its going isn't, and slirp's DHCP's is again |

The kcore tests have a router between two hand-written links (`stack/forward_tests.rs`): each rule above, the NAT
against its RFCs' requirements, VLANs' tags, the bridge's learning, ageing and moving, packet sockets' protocols,
capture's not capturing itself, and the path MTU's least and its lowering of TCP's segments.

**What testing found.** `/sys/class/net` in the run's namespace is the host's, as sysfs is mounted again only by
whoever wants it; waiting there for QEMU's tap1 never ended, and the peer asks `ip link` instead. tcpdump, as root
in the namespace, would become its own user, which the namespace hasn't got, and is run with `-Z root`. Nor is everything captured something Linux's packet socket saw: the image's first hellos can come before it's open, so
only the pings and echoes are held to it. ARP isn't always captured either: on `qemu_riscv64` the first
ARP request was asked for to send the capture, which is the capture's own. The stack's
ports are one space for both versions of IP, so an echo of each on port 7 is one socket too many. A mutation,
link-local destinations forwarded, survived the first test, which only sent from a link-local address; the test now
sends to one that isn't the router's, and nothing at all may go out, not even neighbour discovery for it.

**What review found.** TCP offered and sent Ethernet's MSS whatever the interface's MTU or the path's, so on a VLAN
every full segment went in pieces, and a path MTU learned while connecting was undone by the SYN-ACK's MSS. An echo
reply was looked for by the identifier the request had inside, not the one it went out with, so the second of two
inside hosts with one identifier never heard back. A masquerading interface forwarded anything sent to the router's
Ethernet address for an inside address. A closed capture socket's slot went on being sent every frame, whoever had it
next. And an ICMP error about any TCP packet of this host's lowered every connection to its destination. Each has a
test and a mutation now. Two of those mutations survived their first tests: a SYN-ACK undoing a path MTU, as the
segments still fitted once IP had cut them, which the test now refuses; and a port keeping its routes, which are inert
with no address of its own to send from, and are now seen by `Stack::routes`.

**Not here, and why.** Spanning tree (`NET_ETHERNET_BRIDGE_STP`): there's one bridge and no loop to break, and
nothing on Linux's side to test it against short of a second bridge. CAN sockets (`NET_SOCKETS_CAN`): `hermes::can`
already reads and writes frames with filters, against Linux's vcan (§7.35), and a socket over it would add a
shape, not a capability. IPv6 privacy extensions (`NET_IPV6_PE`), SOCKS5, MQTT-SN, STUN, the syslog log backend,
Prometheus and zperf weren't begun in this round.

### 7.76 Observability: CTF tracing, syslog and semihosted logs, a shell over telnet, MCUmgr's other groups, and hawkBit

§7.13 had a ring of trace records and three log backends, §7.17 a shell on the console, and §7.38 MCUmgr's image and
OS groups. This round gives each what Zephyr has beside it, with someone else's reading of the protocol at the far
end wherever one is installed. Each item has Zephyr's Kconfig name where the meaning is the same, and an image
without it has none of its code: `stm32vl_disco`'s `hello_world` has every text symbol the size it was before the
round (one, `retained::crc32`, is now kept out of line, as a module added to `kcore` changed its codegen units and
it went into `on_boot` for 826 bytes).

| | Where | Kconfig | Against | |
|---|---|---|---|---|
| CTF tracing to a second UART | `hermes::tracing`, `kcore::ctf` | `TRACING`, `TRACING_CTF`, `TRACING_BACKEND_UART` | Zephyr's own TSDL metadata, read by `tools/ctf`, on `qemu_arm64`, `qemu_cortex_a15`, `qemu_cortex_m3`, `qemu_x86_64` | *runs* |
| CTF tracing to RAM, dumped by the bench | the same, `tracing::ram_trace` | `TRACING_BACKEND_RAM`, `RAM_TRACING_BUFFER_SIZE` | the same, through QEMU's monitor's `memsave`, on 5 boards | *runs* |
| The syslog backend, RFC 5424 over UDP | `log::net`, `kcore::log::syslog` | `LOG_BACKEND_NET`, `LOG_BACKEND_NET_SERVER`, `LOG_BACKEND_NET_MAX_BUF_SIZE` | a parser written from RFC 5424's ABNF, held to util-linux's `logger --rfc5424` | *runs* |
| The semihosting backend | `log::semihost` | `LOG_BACKEND_SEMIHOST`, `LOG_BACKEND_SEMIHOST_BUFFER_SIZE` | QEMU's semihosting and `tools/log_decode`, on 4 boards | *runs* |
| The shell over telnet | `shell::telnet`, `kcore::shell::telnet` | `SHELL_BACKEND_TELNET`, `SHELL_TELNET_PORT`, `SHELL_TELNET_LINE_BUF_SIZE` | a client written from RFCs 854, 855, 857 and 858, and Ncat 7.92 | *runs* |
| MCUmgr's file group | `hermes_dfu::groups`, `mcumgr::groups` | `MCUMGR_GRP_FS` | `tools/mcumgr` over UDP, hashlib's SHA-256, zlib's CRC-32 | *runs* |
| MCUmgr's settings, statistics and shell groups | the same | `MCUMGR_GRP_SETTINGS`, `MCUMGR_GRP_STAT`, `MCUMGR_GRP_SHELL`, `SHELL_BACKEND_DUMMY_BUF_SIZE` | the same | *runs* |
| MCUmgr without the image group | `mgmt::Server::handle_os`, `mgmt::answer` | `MCUMGR` no longer needs `IMG_MANAGER` | the same | *runs* |
| hawkBit's DDI: poll, deployment, artifact, feedback | `hermes::hawkbit`, `kcore::hawkbit` | `HAWKBIT`, `HAWKBIT_TENANT` | a DDI server on Python's `http.server`, written from hawkBit's documentation | *runs*; installing into a slot *absent* |

**CTF.** Zephyr's `subsys/tracing/ctf` writes each event as a CTF packet of its own, packed and little-endian, as
it has since "tracing: ctf: Use packets" (11bb2dc414e), which the port's baseline has: the packet header's `uint16_t
stream_id` (0), the packet context's `uint16_t packet_size`, the packet's length in bits, then the event header, a
`uint64_t` timestamp in nanoseconds (`TRACING_CTF_TIMESTAMP`, on by default there and always here) and a `uint16_t`
id, then its fields, with names as `ctf_bounded_string_t name[20]`: 4 bytes a packet more than an event alone. `kcore::ctf` lays out the events Hermes has hooks for with
Zephyr's ids: `thread_switched_out` and `_in` (0x10, 0x11), `isr_enter` and `_exit` (0x1B, 0x1C), the semaphore's
`give_enter`/`_exit` and `take_enter`/`_exit` (0x22, 0x23, 0x24, 0x26), the mutex's `lock_enter`/`_exit` and
`unlock_enter`/`_exit` (0x29, 0x2B, 0x2C, 0x2D), and `named_event` (0x62), which is `tracing::named_event`. A name
is cut to 19 bytes so that it always ends, where Zephyr's `strncpy` can leave 20 with no NUL. A thread's id is its
slot's number and an object's its address, both 32 bits; a timeout is in ticks, `K_TICKS_FOREVER` as `0xffffffff`;
a return is Zephyr's: `-EBUSY` for nothing there with no wait, `-EAGAIN` for a timeout, `-EPERM` for unlocking
another's mutex.

The hooks are `#[cfg(CONFIG_TRACING_CTF)]` at each call, so without it a semaphore's `take` is what it was. With it,
`TRACING_SYNC`'s way: the event's made and written with interrupts masked, its timestamp taken in the same critical
section, so the stream's in time order. A thread switch passes the names from the slots the scheduler already has,
as nothing may take the kernel's lock again there. `TRACING_BACKEND_UART` writes to the UART chosen as
`hermes,tracing-uart` (Zephyr's `zephyr,tracing-uart`), polled, on the boards that have a second one: `qemu_arm64`,
`virt`'s 32-bit Arms, `qemu_cortex_m3` and `qemu_x86_64`. `TRACING_BACKEND_RAM` is Zephyr's `tracing_backend_ram.c`:
events go in from the start until the next doesn't fit, and then none do, so the buffer is the start of the trace
and never a torn event. Without `TRACING_CTF`, `TRACING` is the ring of §7.13 as it was.

`tools/ctf/ctf_read.py` reads a stream by a TSDL file: typealiases of integers, the trace's byte order and packet
header, the stream's packet context and event header, and each event's fields, integers and fixed arrays of them.
That's all of Zephyr's metadata, which is in `third_party/zephyr_ctf` unchanged (from the baseline, 0534e997e; all of
its events parse), so the layout is held to Zephyr's description and not to Hermes's idea of it. With packets in the
metadata, the stream is read packet by packet, each `packet_size` bits long and holding whole events to its end
exactly, so a size that's wrong, in bytes say, is a failure. `tests/services:ctf_uart` and `ctf_ram` have a worker take a
semaphore, be given it, lock a mutex, an interrupt, and named events, and `tools/ctf/ctf_peer.py` decodes the whole
stream, with any unknown id or event cut short a failure, time never going back and not standing still, and finds
those events in order with their fields, the worker's id and the objects' addresses bound by the first event that
has them and held to after. The RAM test has the bench dump the buffer through QEMU's monitor, `memsave` to a file
the peer then reads, as a debugger would; the bench's commands now have `{tmpdir}` for such a file. Babeltrace 2
isn't installed here, so it hasn't read a Hermes trace; nor has Trace Compass.

*Absent*: the rest of Zephyr's hooks (work queues, timers, message queues, sockets, ...), `TRACING_ASYNC` and its
thread, the semihosting, USB and ITM backends, `TRACING_HANDLE_HOST_CMD` to start and stop from the host, and
SystemView.

**Syslog.** `LOG_BACKEND_NET` sends each message in a datagram of its own, formatted as Zephyr's log output does
with `LOG_OUTPUT_FLAG_FORMAT_SYSLOG` and without `_RFC5424_STRUCTURED_DATA`:
`<PRI>1 TIMESTAMP HOSTNAME APP-NAME - - - module: message`. The priority is facility 16 (`local0`), as Zephyr's, by 8,
plus RFC 5424's severity: 3, 4, 6 or 7, and 4 for a report of drops. The timestamp is the record's time since boot,
to the microsecond, so in 1970, as Zephyr's is with no SNTP. The host name is `LOG_BACKEND_NET_HOSTNAME`, a symbol
of Hermes's own, as Zephyr takes the network's; the app name is the thread, `t3`, or `isr`, as Zephyr puts the
thread's name there. Header fields are printable ASCII with no spaces, so anything else becomes `_`. A message longer
than `LOG_BACKEND_NET_MAX_BUF_SIZE` is cut short. The server is `LOG_BACKEND_NET_SERVER`, an address with or without
its port, or `log::net::set_server`, Zephyr's `log_backend_net_set_addr`; until there is one, and whenever the
network won't take a message, it's lost and counted (`log::net::lost`). A message is handed to the socket without
waiting, as Zephyr's is with `ZSOCK_MSG_DONTWAIT`: one it has no room for is dropped and counted, so a link that's
down, or a server whose address never resolves, costs messages and not the log thread's time, and the console's
backend behind it, and whatever the network logs, aren't held up. `tests/net:syslog_unreachable` logs 40 messages to
an address on slirp's subnet that nobody has, each flushed through every backend, in under 2 s, with none of them
dropped from the queue and each one sent or counted. It still takes the network's lock, so the backend is the log
thread's alone: it needs deferred mode, and isn't written in a panic. In binary
mode a message is its dictionary numbers and arguments, as the console's line has it. TCP, structured data and a
host name from DHCP are *absent*.

`tools/net_peer/syslog_peer.py` parses each datagram by RFC 5424's ABNF: PRI up to 191 and no leading zero, version
1 to 999, a timestamp that `datetime` takes with at most six digits of fraction, each header field 1 to its limit of
printable ASCII, structured data or `-`, and a space before the message. Nothing third-party that receives syslog is
installed here, so the parser is held to util-linux's `logger --rfc5424 --udp`, a sender written by others, as well
as to RFC 5424's own examples and to what it must refuse. `tests/net:syslog`, on the four virtio boards, logs at
three levels and from an interrupt, and one message too long, and holds what net_peer's syslog port took apart to it.

**Semihosting.** `LOG_BACKEND_SEMIHOST` is Zephyr's, writing each line, or frame in binary mode, by `SYS_WRITE`.
Zephyr writes to handle 1; QEMU's Arm-compatible semihosting has no handle open before the guest opens one, so this
opens `:tt` for writing, which is the host's console as Arm's semihosting defines it, once, and falls back to
`SYS_WRITEC` if that's refused. With a host attached, a trap answered at once, so it's safe with interrupts masked and
in a panic. Without one, it isn't safe anywhere: on Cortex-M, `bkpt` with no debugger is a HardFault, and on other
ports the trap is taken as an ordinary exception, so `LOG_BACKEND_SEMIHOST` is for images that always run with one.
`tests/logging:semihost_string` and `_binary` are the round trip of §7.13 with the console's backend off, so the
messages reach the runner only by QEMU's standard error, on `qemu_arm64`, `qemu_cortex_m3`, `qemu_cortex_r52` and
`qemu_riscv64`; in immediate mode, so that what the test prints on the UART can't land in the middle of a line.

**Telnet.** `SHELL_BACKEND_TELNET` is a second shell, with its own line and history, for one connection at a time on
`SHELL_TELNET_PORT` (23), on a thread of its own. The console's shell and it are each a `shell::Port`: the line
editor's state, and how its output goes out. Output is made with interrupts masked, as on the console, so a port
whose sending can wait holds it, in `SHELL_TELNET_LINE_BUF_SIZE` bytes, until they're unmasked, and loses and counts
what doesn't fit; a client that doesn't read for `SHELL_TELNET_CLIENT_TIMEOUT_MS`, a symbol of Hermes's own, is let
go. `kcore::shell::telnet` is the protocol. Zephyr's backend strips commands and, unless
`SHELL_TELNET_SUPPORT_COMMAND`, which it calls experimental, answers none; this negotiates. On connecting it says
`WILL ECHO` and `WILL SUPPRESS-GO-AHEAD`, which puts a telnet client in character mode, so the shell's own editing
works. `DO` of either draws no answer, as it's already so and RFC 854 says not to answer what doesn't change
anything, so two ends can't answer each other for ever; `DO` of anything else is `WONT`, `WILL` is `DONT` except for go-ahead, and subnegotiations are skipped whole.
A `DONT` of either is accepted with `WONT`, as RFC 854 requires and Zephyr's backend does, and with echo off what's
typed isn't echoed, though prompts and what commands print still are; `DO` turns it back on with `WILL`. In data,
`IAC IAC` is a 255 and a 255 going out is doubled; a CR is the end of a line and the NUL or LF RFC 854 has
follow it is dropped, so `CR LF` is one Enter. Like the console's, there's no login.

Python's `telnetlib` left its standard library in 3.13, and no `telnet` is installed, so `tools/net_peer/telnet_peer.py`
is a client written from the RFCs: it checks the greeting, has `DO ECHO` and `DO SGA` draw nothing and `DO
TERMINAL-TYPE` and `WILL NAWS` draw `WONT` and `DONT` and nothing more, sends a window size's subnegotiation, types
`IAC IAC` and then a command ended `CR NUL`, and another ended `CR LF`, after which there has to be one prompt; then `DONT ECHO`, which has to draw `WONT ECHO` alone, after which a
command typed isn't echoed though its answer comes, and `DO ECHO`, `WILL ECHO`. Then
Ncat 7.92, which knows nothing of telnet, types a command ended by LF and closes. `tests/net:telnet` runs both
through QEMU's hostfwd, twice for the telnet client, so the second connection gets a shell of its own.

**MCUmgr's groups.** `hermes_dfu::groups` answers the file group (8), settings (3), statistics (2) and the shell (9)
as Zephyr's MCUmgr documentation has them, behind a trait each, so that the protocol and its checks run on the host
against models: `kernel/dfu/src/groups_tests.rs`. `mgmt::answer` is now what frames any group's answer, and
`Server::handle_os` answers the OS group with no slots, so `MCUMGR` no longer needs `IMG_MANAGER` and
`MCUMGR_GRP_IMG` does.

- Files: an upload (`{"name", "off", "data", "len"}`) starts the file afresh at offset 0 and goes on from where it's
  got to; a piece for anywhere else gives the upload up, as Zephyr's `fs_mgmt.c` does: its
  `FS_MGMT_ERR_FILE_OFFSET_NOT_VALID`, which SMP version 1 says as `MGMT_ERR_EUNKNOWN`, with where it had got to as
  `len`, so a client starts again; nothing may go past the first piece's `len`, which ends the upload, and a piece for
  another file mid-upload is refused. A download is from an offset no further than the end, with `len` in the first
  piece. Status, SHA-256 and CRC-32 of the whole or of a part, the types supported, and close. A file's name has to
  be an absolute path with no empty, `.` or `..` part, no NUL or backslash, and at most 64 bytes, Zephyr's
  `MCUMGR_GRP_FS_PATH_LEN`: Zephyr takes what the file system does and leaves checking to a hook. Here FAT refuses
  `..` itself, so from the host the check can't be told apart from FAT's; it's for file systems that would take it.
  The file stays open only while an upload is under way, so the device's own code can open any other. As Zephyr's
  Kconfig warns, this is unauthenticated access to everything on the file system, secrets included; Zephyr's
  `MCUMGR_GRP_FS_FILE_ACCESS_HOOK`, by which the application filters each access, is *absent*.
- Settings: read (`max_size` honoured), write, delete, commit (`settings::commit`, new, Zephyr's
  `settings_commit`), load and save.
- Statistics: telemetry's (§7.13), whose names are `group.field`, so a group is what's before the first dot; list
  and a group's fields.
- Shell: `{"argv"}` run as the console would run it, its output kept in `SHELL_BACKEND_DUMMY_BUF_SIZE` bytes as
  Zephyr's dummy backend keeps it, then cut to what the answer has room for, before a character rather than in one,
  and `ret` the command's: 0, its error, or `-ENOEXEC` for no such command.

Errors are Zephyr's `MGMT_ERR_*` in `rc`, as for the other groups (§7.38). `tools/mcumgr`'s client has the groups
now, written from the same documentation; `tools/net_peer/mcumgr_peer.py` drives every command over UDP through
hostfwd, with hashlib's SHA-256 and zlib's CRC-32 to check what the device says, and `tests/net:mcumgr_groups`, on
the four virtio boards, checks the uploaded file as its own FAT has it. smpclient does the same groups since §7.82. The
image management group's `slot info`, the OS group's other commands, the log and crash groups, and SMP version 2's
group errors are *absent*.

**hawkBit.** `hermes::hawkbit::probe` is one round of Zephyr's `hawkbit_probe`: `GET
/{tenant}/controller/v1/{controllerId}`, whose `config.polling.sleep` it hands back for the caller's next round and
whose `_links.deploymentBase` it follows; the deployment, from which it takes its action's id and its first chunk's
first artifact, its size, its SHA-256 and its `download-http` link; the artifact itself, which has to be that size and
then have that SHA-256 before the caller's `install` is given it; and the feedback, `{"id", "status": {"execution":
"closed", "result": {"finished": "success" | "failure"}, "details"}}` to the deployment's link with `/feedback`. A
link is followed by its path alone, against the server in use, so a server can't send the device to another host.
The server is a `hawkbit::Server`, an address and the name each request's `Host` header gives, as Zephyr's
`HAWKBIT_SERVER` and `HAWKBIT_PORT`; the peer checks every request's.
`kcore::hawkbit` reads and writes the JSON with `kcore::json`.

There's no hawkBit server here (it's a Java application on Docker), so `tools/net_peer/hawkbit_peer.py` serves the
DDI subset on Python's `http.server`, written from hawkBit's documentation: the base resource with or without a
deployment, the deployment with hashlib's three hashes, the artifact as it is, with a byte changed, or a byte short,
and the feedback, which it checks has DDI's shape and is about the action it's open for. `tests/net:hawkbit` probes
with nothing to do, then each kind of artifact: the good one is handed over and closed with success, the others
never are and are closed with failure. The whole artifact is in the caller's buffer, not streamed into the secondary
slot through `flash_img` as Zephyr's is, so installing an update this way is the caller's, and *absent* here; so are
TLS, the target and gateway security tokens (`HAWKBIT_DDI_TARGET_SECURITY`, `HAWKBIT_DDI_GATEWAY_SECURITY`,
`HAWKBIT_DDI_SECURITY_TOKEN`), so any client that can reach the server can poll as this controller, configuration
data, cancelation, `hawkbit_autohandler`'s own polling, and the action being kept across a reset.

**Mutations**: `ci/mutation_test.py observe:`: a name not ended, the id's or the timestamp's place or order, time
standing still, a field missing, a torn event in RAM, a return's errno, a switch out not traced; a priority without
its facility, a severity, the fraction's unit, a host name's spaces, the space before the message, a message not cut
short, and the parser's PRI and version, a send that waits; nothing written by semihosting; a doubled IAC, a 255 not
doubled, answering what's already so, accepting other options, refusing to stop echoing, echoing after it, the
greeting, the NUL or LF after CR; a CTF packet's size in bytes; a path's `..` and a relative one, a piece written
anywhere, past its length, a download past the end, a file kept open, an unknown command's `ret`, a
delete ignored, a checksum over the whole file; an artifact's hash and size, failure said to be success, feedback
with no action, and the sleep's seconds.

### 7.77 USB devices, round 2: CDC ECM and NCM, DFU and the loopback class, against Linux's own drivers

§7.64's device stack had CDC ACM, HID and mass storage, with the host of §7.44 on the other end. The classes
added here have no host in Hermes, and none in QEMU, so the other end is Linux: this host's own kernel,
`/lib/modules/$(uname -r)/vmlinuz`, booted under KVM (TCG where `/dev/kvm` isn't to be had) in a QEMU whose
`qemu-xhci` has QEMU's `usb-redir` on it, the other end of which is the Hermes device of §7.64 in a QEMU of its own.
Linux enumerates it, binds its own class driver, and Linux's own programs use it.

| | Where | Kconfig | Against |
|---|---|---|---|
| CDC ECM | `hermes_kcore::usbd::cdc_ecm`, `hermes::usbd::cdc_ecm` | `USBD_CDC_ECM_CLASS` | Linux's `cdc_ether`, `ping` and TCP |
| CDC NCM, NTB16 | `hermes_kcore::usbd::cdc_ncm`, `hermes::usbd::cdc_ncm` | `USBD_CDC_NCM_CLASS`, `USBD_CDC_NCM_MAX_DGRAM_PER_NTB`, `USBD_CDC_NCM_NTB_IN_SIZE` | Linux's `cdc_ncm` |
| DFU 1.1, run-time and DFU modes, the secondary slot | `hermes_kcore::usbd::dfu`, `hermes::usbd::dfu` | `USBD_DFU`, `USBD_DFU_ENABLE_UPLOAD`, `USBD_DFU_MANIFESTATION_TOLERANT`, `USBD_DFU_TRANSFER_SIZE`, `USBD_DFU_POLLTIMEOUT`, `USBD_DFU_FLASH`, `USBD_DFU_FLASH_SLOT1` | dfu-util 0.11 through Linux's usbfs |
| Loopback | `hermes_kcore::usbd::loopback`, `hermes::usbd::loopback` | `USBD_LOOPBACK_CLASS` | Linux's `usbtest` and `testusb` |
| Vendor requests to the device | `hermes_kcore::usbd::device` | (Zephyr's `USBD_VREQ_SUPPORT`, always) | `usbtest`'s control tests |
| IN transfers waiting | `hermes_kcore::usbd::usbredir` | `UDC_USBREDIR_PENDING` | QEMU's `usb-redir` under Linux |
| Linux as a USB host | `tools/linux_host` | | |

**Linux as the host.** `tools/linux_host/initramfs.py` makes an initramfs of what's installed here: the programs an
init script runs, with the libraries `ldd` says they need, and the kernel's own modules in the order `modules.dep`
says they load; `linux_host.py` boots it beside the device (`usbredir_peer.DevicePeer`) and passes when the script
says `LINUX: PASS` and the device has said what's expected of it. Nothing of Linux is fetched: the kernel, its
modules and its headers are the host's. A host without them, `/lib/modules/<release>/vmlinuz` and its modules, or,
for the loopback's test, kernel-devel's headers to build `usbtest` against, or a host program a script runs, has
the test print `SKIP: <what's missing>` and pass, as none of these can be had otherwise (Leshan's tests need Java, and
fail without it). A run that's to show something refuses that with `HERMES_NO_SKIP=1`, and then it fails: §7.82. In a
container, whose running kernel's files are elsewhere, it's the newest kernel installed that's booted. KVM is used
where `/dev/kvm` is there, TCG where it isn't. What is fetched, by sha256, is built here, so that the build needs
nothing of the host but its C compiler: dfu-util 0.11 and libusb 1.0.27, both from their source, libusb's Linux
backend (usbfs and netlink) linked into dfu-util; Linux v7.2.15's `tools/usb/testusb.c`; and its
`drivers/usb/misc/usbtest.c`, built at test time against the headers of the kernel booted, as the host's kernel
doesn't have `CONFIG_USB_TEST`. A kernel whose headers it won't build against is a `SKIP` with the compiler's
words, not a failure.

**CDC ECM.** Two interfaces in an association: the communication interface, with CDC's header, union and Ethernet
networking descriptors and a notification endpoint, and the data interface, whose setting 0 has no endpoints and
setting 1 a bulk pair. The host's end has the address in iMACAddress; the device's own is another. Choosing setting
1 starts the link afresh and queues CONNECTION_SPEED_CHANGE then NETWORK_CONNECTION; `cdc_ether` turns its carrier
on without waiting for them, so that they're *model*, as a mutation that took them away showed. SET_ETHERNET_PACKET_FILTER is taken, with no data; nothing else (no multicast filters, no
statistics). A frame to the host that's a whole number of packets ends with a zero-length packet; one from the host
ends at a short packet, and Linux, which sends no zero-length packet, sends a byte of 0 after a frame of whole
packets, taken off when the frame's IP header says it's one byte shorter, as Zephyr does. A frame longer than 1518
bytes is dropped whole. Two frames wait each way, and a full queue NAKs the host. Its link is a
`hermes_drivers::ethernet::Ethernet`, so the stack has it as an interface (`hermes::net::attach_device`), woken
whenever the controller's moved something.

**CDC NCM** is ECM's interfaces with NCM's subclass, functional descriptor (NCM 1.0, SET_ETHERNET_PACKET_FILTER only)
and data protocol, and NTB16 transfer blocks. From the host a block ends at a short packet or at `dwNtbOutMaxSize`
(2048), as Linux pads its blocks to it. What the host wrote is checked before it's believed: NTH16's signature,
header length and block length (no shorter than a header and a table, no longer than came), the table's place (on
a 4-byte boundary, after the header, inside the block), signature and length (at least 16, a multiple of 4, inside
the block), each datagram (not in the header, inside the block, no longer than a frame), and tables chained by
their next index at most four deep, so a chain that loops ends. A table's pairs are read to its zero pair or its
end, and at most `wNtbOutMaxDatagrams` of them. A block whose header or first table is no good is dropped whole; a
datagram that's no good is passed over. A block's datagrams are read in place, one at a time, and the next block is
NAKed until the last good one's taken; Zephyr copies them out instead, and takes two. To the host, frames go in a
block on 4-byte boundaries until the next wouldn't fit in what SET_NTB_INPUT_SIZE asked (2048 up to this side's
`USBD_CDC_NCM_NTB_IN_SIZE`, 8192) or there are 16; its table goes after them when the host asks for the block, and
frames that come meanwhile go in the other block. A block with room waits up to a millisecond for more, as Linux
waits 400 µs: the controller's thread looks again that soon rather than being kicked at each frame, and only while
the host has an IN waiting, so that a host that's stopped reading doesn't have the thread wake each millisecond.
SET_NTB_INPUT_SIZE's size lasts until setting 0, as NCM 1.0's 7.2 has it, not just until setting 1 is chosen
again. Zephyr sends
one frame a block. NTB32, the 8-byte SET_NTB_INPUT_SIZE, CRC mode and GET/SET_MAX_DATAGRAM_SIZE are refused.

**DFU.** One interface with no endpoints, as Zephyr's: protocol 1 in the run-time mode, where only DFU_DETACH,
DFU_GETSTATUS and DFU_GETSTATE are answered and DFU_DETACH and a bus reset within its wValue, no longer than
wDetachTimeOut (1000 ms), start the DFU mode (bitWillDetach clear: the host resets the device); with no reset by
then, it's back in appIDLE. A device with no image refuses DFU_DETACH, and has setting 0 all the same. Protocol 2 in
the DFU mode, a setting for each image, named. A reset in dfuMANIFEST-WAIT-RESET starts the run-time mode, the new
image's; every other reset in the DFU mode stays in it, in dfuIDLE, a transfer given up. DFU 1.1 has a device whose
firmware is valid go back to the run-time mode at any reset, but Linux resets a device again as it enumerates it
afresh after the detach, which would undo the detach; in dfuMANIFEST-WAIT-RESET only a reset is heard. DFU 1.1's
appendix A: any request the state doesn't allow is a STALL and, in the DFU mode, dfuERROR with errSTALLEDPKT, which
only DFU_CLRSTATUS leaves; a request the wrong way round is one too. A download is blocks numbered from 0 in order
(errADDRESS otherwise), none longer than wTransferSize (512, the control pipe's most; one longer than that, which
the device refuses before DFU sees it, is told DFU and is errSTALLEDPKT too), each written at the DFU_GETSTATUS
after it, under the stack's lock, before it's answered with dfuDNLOAD-IDLE: Zephyr answers dfuDNBUSY and writes
meanwhile, after bwPollTimeout. Here the erase of a sector and its write hold the device for as long as they take,
and dfuDNBUSY is never said; the empty DFU_DNLOAD ends it, and the DFU_GETSTATUS after that finishes the image, then
says dfuIDLE (manifestation tolerant) or dfuMANIFEST-WAIT-RESET. An upload is blocks from the image's beginning
until a short one. A reset part way through gives the transfer up. The one image is the secondary slot, by
`flash_img`, erased a sector at a time as the blocks come and its hash checked at the end; the application asks the
bootloader for it, as on Zephyr's DFU_DOWNLOAD_COMPLETED. Zephyr's default is the primary slot; under MCUboot here
the primary is what runs and is swapped, so it's *absent*. `start_in_dfu_mode` has a device start in the DFU mode, as
a bootloader's would.

**Loopback** is Zephyr's: one vendor interface, setting 1 a bulk pair and an interrupt pair. An OUT transfer is kept
from the start of a buffer, and the IN endpoint sends the buffer round, a packet at a time; zeros until then, which
is `usbtest`'s default pattern. Vendor requests 0x5b and 0x5c to the device keep and give back their data, for
which the device now gives a vendor request to the device to the first class that takes it, as Zephyr's
`usbd_cctx_vendor_req`. `usbtest` has no `new_id` any more (`no_dynamic_id`), so Zephyr's sample's way of having it
take Zephyr's IDs as Gadget Zero's doesn't work; the test's device has Gadget Zero's IDs, 0525:a4a0, itself.

What Linux turned up, which §7.64's host never had:

- **usbnet keeps 60 INs waiting** on a network device's bulk IN endpoint, and cdc_acm 16. The bridge kept 8 and
  refused the ninth, out of turn, and QEMU's USB core asserts when a packet that isn't the first of its endpoint's
  queue completes, refused or not (`usb_packet_complete_one`). Holding the guest back until one's answered, as was
  tried first, stops what's behind it too, an OUT that the INs' answers wait for: an echo stops. Now
  `UDC_USBREDIR_PENDING` is 64 by default, and with every slot taken the oldest IN of the new one's endpoint is
  answered with nothing, as though the device had sent a zero-length packet, which keeps the endpoint's order; one
  to an endpoint with none waiting is refused, being the first of its own. Only while that oldest is part way
  gathered is the guest held back, until the device has finished it. `linux_acm` has a device with 8 under Linux's
  cdc_acm, 50 lines echoed.
- **Linux sends faster than the device's thread reads.** The UART's ring overran under TCP, a byte was lost, and the
  stream with it: QEMU said "invalid usb-redir packet type" and Linux's transmit queue timed out, in 5 runs of 6.
  A full ring now turns the receive interrupt off and leaves the bytes in the UART's FIFO, so that QEMU stops
  taking them from the socket; the thread turns it on again once it's made room, and takes what waited, which
  the AN385's CMSDK UART doesn't interrupt for. The filling, the holding back and the letting go are `usbredir::Receive`, tested on the host against a UART that interrupts as the CMSDK does; the
  loopback's devices have a ring of 512 bytes, so that it fills under testusb, on the CMSDK too
  (`linux_testusb_from_m3`).
- **An interrupt endpoint that always has something**, the loopback's, kept the thread polling it for ever, and the
  application never ran. A poll now gives at most 8 packets an endpoint, and those alone don't send the thread
  round again.

| What | Label | How it's shown |
|---|---|---|
| ECM: descriptors, setting 1, frames both ways, the byte after whole packets, a zero-length packet to the host | *runs*, against Linux's `cdc_ether` | `linux_ecm` (device on qemu_x86_64) and `linux_ecm_from_arm64`: pings of 56, 982 (a frame of 1024) and 1400 bytes, 64 KiB echoed over TCP |
| ECM: NETWORK_CONNECTION and CONNECTION_SPEED_CHANGE, the packet filter's refusals, a frame too long, a full queue, the carrier going down | *model* | kcore's tests |
| NCM: NTB16 both ways, several frames a block each way, blocks padded to the most | *runs*, against Linux's `cdc_ncm` | `linux_ncm` (qemu_arm64) and `linux_ncm_from_x86`, as ECM's; the device counts blocks of several frames each way |
| NCM: each bounds check, tables chained or looping, wNtbOutMaxDatagrams, SET_NTB_INPUT_SIZE's range | *model* | kcore's tests: Linux writes good blocks |
| DFU: DETACH and the reset, the DFU mode, a download into the secondary slot checked and asked for, an upload | *runs*, against dfu-util 0.11 | `linux_dfu` on qemu_arm64: a signed image of 218744 bytes down, and the 4 MiB slot back |
| DFU: each request out of turn, block order, wTransferSize, abort, a failed check, a reset part way, not tolerant | *model* | kcore's tests |
| Booting the image DFU wrote | *absent* here | The bootloader's swap is §7.38's, shown with SMP's uploads; this test stops at the request |
| Loopback: bulk, interrupt, vendor requests, halts, unlinks | *runs*, against Linux's `usbtest` | `linux_testusb` (qemu_x86_64), `_from_arm64` and `_from_m3`: testusb's tests 0 to 14, 17 to 21, 25 and 26, 20 times each |
| usbredir: more INs than slots, an OUT behind them | *runs*, against Linux's `cdc_acm` | `linux_acm`: 8 slots, 16 reads waiting, 50 lines echoed |
| DFU: wDetachTimeOut, no image, a block past the control pipe, dfuMANIFEST-WAIT-RESET's reset | *model* | kcore's tests |
| DFU's dfuDNBUSY | *absent* | Blocks are written before DFU_GETSTATUS is answered |
| Loopback: testusb's test 24, writes unlinked from a queue | *runs*, against Linux's `usbtest` on QEMU's EHCI | `linux_testusb_unlink`. On its xHCI it never ends, by QEMU's doing (§7.82) |
| Isochronous endpoints: loopback's third pair, UAC2 (`USBD_AUDIO2_CLASS`) | *absent* | Neither the device stack nor the usbredir bridge carries them (§7.64); QEMU's `usb-redir` does, by its iso streams, which the bridge refuses. UAC2 needs that first |
| DWC2 as a host on rpi_4b (`UHC_DWC2`) | *absent* | QEMU's `raspi4b` has a `dwc2-usb` with a USB bus a `usb-kbd` can go on, so it could run; not done in this round |

What's tried: the nine `linux_` tests, 5 times each, every `tests/usbd` and `tests/usb` test as before, and
`//kernel/kcore:kcore_usbd_test`. Mutations: `ci/mutation_test.py usb2:`, 46, 8 of them against Linux.

### 7.78 Boards, round 2: Zephyr's `qemu_cortex_m3` at last, the HiFive Unleashed, the Raspberry Pi Zero 2 W and the i.MX 8M Plus EVK

§7.62 brought in the real boards QEMU models whole. This round adds five more of Zephyr's, each by its name, its SoC's and
board's Kconfig symbols and its devicetree's compatibles, each run on QEMU 10.1.5's model of it, and puts right a name that
was never Zephyr's.

| Board (Zephyr's) | Hermes | QEMU machine | Console | Timer | State |
|---|---|---|---|---|---|
| `mps2/an385` | `mps2_an385`, what `qemu_cortex_m3` was | `mps2-an385` | CMSDK UART0 | SysTick at 25 MHz | runs, one of every feature's boards |
| `qemu_cortex_m3`, TI's LM3S6965 | `qemu_cortex_m3`, `BOARD_QEMU_CORTEX_M3`, `SOC_TI_LM3S6965` | `lm3s6965evb` | Stellaris UART0, FIFOs on | SysTick at 12.5 MHz | runs, what fits in 64 KiB |
| `hifive_unleashed/fu540/u54` | `hifive_unleashed_u54`, `BOARD_HIFIVE_UNLEASHED_FU540_U54`, `SOC_FU540_U54` | `sifive_u,msel=11`, 5 harts | SiFive UART0 | CLINT, hart 1 | runs |
| `hifive_unleashed/fu540/e51` | `hifive_unleashed_e51`, `BOARD_HIFIVE_UNLEASHED_FU540_E51`, `SOC_FU540_E51` | `sifive_u,msel=11`, 5 harts | SiFive UART0 | CLINT, hart 0 | runs |
| `qemu_riscv64` with Sv48 | `qemu_riscv64_sv48`, §7.72 | `virt` | | | runs already: nothing added |
| `rpi_zero_2w`, BCM2710A1 | `rpi_zero_2w`, `BOARD_RPI_ZERO_2W`, `SOC_BCM2710` | `raspi3ap` | the mini UART, QEMU's second serial port | the generic timer | runs |
| `imx8mp_evk/mimx8ml8/a53` | `imx8mp_evk_a53`, `BOARD_IMX8MP_EVK_MIMX8ML8_A53`, `SOC_MIMX8ML8_A53` | `imx8mp-evk` | UART4, i.MX UART, QEMU's fourth serial port | the generic timer, 8 MHz | runs |
| `imx8mp_evk/mimx8ml8/a53/smp` | | | | | *absent*: QEMU starts at EL3 with no firmware to answer PSCI |

**A name put right.** Hermes's `qemu_cortex_m3` was always Arm's MPS2 with AN385, at its addresses, with its CMSDK UARTs,
timers, LAN9118, SBCon and PL022s; Zephyr's `qemu_cortex_m3` is TI's Stellaris LM3S6965, on QEMU's `lm3s6965evb`, and
§7.62 had only given the MPS2 its own name beside the old one. Now the board every feature's tests run on is
`mps2_an385`, with its own devicetree and `BOARD_MPS2_AN385`, out of `QEMU_REAL_BOARDS` so that no test has it twice;
every test target, mutation, lint case, sample and document that said `qemu_cortex_m3` follows it (`tests/timing:host_rate`
keeps it by name, as it was one of the real boards'). Earlier sections of this document still say `qemu_cortex_m3` for it,
as they were written. The name is the LM3S6965's.

**The LM3S6965.** 256 KiB of flash at 0, 64 KiB of SRAM, a Cortex-M3 with QEMU's 8-region MPU, which the part has and
Zephyr's SoC doesn't use; `NUM_IRQS` of 43, to the Ethernet controller's line 42, as Zephyr's. QEMU's `stellaris_sys`
works the system clock out of RCC as reset leaves it, SYSDIV 15 of a 200 MHz PLL, 12.5 MHz, which its SysTick counts by:
the devicetree says 12.5 MHz, where Zephyr's says 12, the internal oscillator's, and `host_rate` holds it to QEMU's.
`boards/Kconfig` gives `SOC_TI_LM3S6965` a 4 KiB boot stack, which only runs the kernel's start once there are threads, and
a 2 KiB interrupt stack, as a Zephyr board's `Kconfig.defconfig` would; with them it runs every test of the real boards'
set but `sync_primitives`, 14 KiB short, as `disco_l475_iot1` is, and `samples/coremark`'s CRC run, whose heap can't hold two
contexts, and which CoreMark doesn't notice until its CRCs come out wrong.

- **Its UART** (`UART_STELLARIS`, `ti,stellaris-uart`, Zephyr's `uart_stellaris`) is a PL011 with Luminary's IDs, which is
  how QEMU models it. `hermes_kcore::stellaris_uart` has what the datasheet's chapter 13 says to do, over any `Regs`, tested
  against a model of the part: disabled while it's set up, IBRD and FBRD from the clock, rounded to the nearest 64th, LCRH
  written after them, which is what latches them, and the FIFOs on, 16 bytes each way, where Zephyr's leaves them off.
  An overrun keeps the FIFO's bytes and loses the next, and the last byte read says so with OE: that byte is good and is
  kept, the overrun is said after it, and RSR is cleared by ECR and the OE interrupt by ICR, or it would stay raised; a byte
  with a framing, parity or break error is dropped. Its clock is RCGC1's bit for it and its pins AFSEL's, in
  `drivers/src/soc/stellaris.rs`, as Zephyr's `soc_config.c` does them; QEMU gates nothing, so those aren't checked. Polled,
  by its receive interrupt, and driven by interrupts both ways (`UART_INTERRUPT_DRIVEN`, `UART_ASYNC_API`): it's in
  `UART_IRQ_BOARDS`, and `tests/drivers/uart`, `tests/rtio:uart` and `samples/serial_rtio` pass on it. QEMU's PL011 takes a
  byte from its chardev only when it has room for it, so an overrun never happens there: that part is *model*.
- **Its Ethernet controller** (`ETH_STELLARIS`, `ti,stellaris-ethernet`, Zephyr's `eth_stellaris`), QEMU's `stellaris_enet`:
  a MAC and PHY with no DMA, frames through 2 KiB FIFOs a word at a time. `hermes_kcore::ethernet::stellaris`, tested
  against a model of the datasheet's chapter 15. A frame goes out as its payload's length and the destination's first two
  bytes in the first word, the rest after, and TR's NEWTX, with padding and the check sequence the MAC's; while NEWTX is
  still set, the FIFO's frame hasn't gone and `send` says `Full`. A frame comes in after a word whose low half is all the
  FIFO holds of it, its length, the frame and its check sequence: where the next frame starts. That length is believed as
  far as the FIFO's 2 KiB go. A frame this doesn't take, a runt, or one longer than 1514 bytes, as a VLAN-tagged 1518-byte
  frame is, or anything up to what the FIFO holds, is read out a word at a time and counted as dropped, and the frames
  queued behind it are kept: the model holds a VLAN frame, a 2 KiB one and a runt each ahead of 30 good ones, which all come
  through. Only a length the FIFO couldn't hold, under 6 bytes or over 2 KiB, means it has lost its place: nothing after
  can be found, and it's emptied, receiving off, RSTFIFO, and on again, rather than reading what the length says into a
  buffer. RXINT stays raised while NP says a frame is waiting, acknowledged or not, which the model does too; so the
  handler masks it, as StellarisWare's does, and `receive` unmasks it once NP is zero and then looks at NP again, as a frame
  may have come in between (the model has one come there, and it's taken). A receive error, RXER, empties the receive FIFO,
  as Zephyr's driver does, under the lock in `receive`, which the handler tells; a frame lost to a full FIFO, FOV, is
  counted. QEMU never raises RXER or FOV for frames that fit, so both are *model*. The part has no
  address: one in IA0 and IA1 already, a boot loader's or QEMU's `-nic`'s, is kept, and otherwise it's the devicetree's,
  Zephyr's. QEMU doesn't model the PHY's MII registers, so the link says up. `tests/net:raw_stellaris` runs
  `tools/net_peer`'s `RawPeer` against it, ARP, ping, UDP echoes, thousands of malformed frames and a flood, in 64 KiB:
  IPv4 and UDP only, two sockets of each kind, 1600-byte queues and a 4 KiB stack for the stack's thread. TCP, IPv6 and
  DHCP don't fit beside it. On QEMU the stack's 1 ms polling would find frames without the interrupt, so no test there
  shows it's needed; that it's masked and unmasked as above is shown on the model.
- **GPIO**: Zephyr's `ti,stellaris-gpio` ports, *absent*: nothing in this set needs them.

**The HiFive Unleashed.** `qemu_sifive_u` was already QEMU's FU540, booted from DDR on the first U54. Zephyr's board has
two targets, `/fu540/u54` and `/fu540/e51`, each one hart with the others off, and no SMP; its SRAM is the L2 cache as
loosely integrated memory, `l2lim`, as the board has nothing in DDR until a first-stage loader trains it. Zephyr's
devicetree gives `l2lim` all 32 MiB of its address range, as QEMU's machine has it, but the part has only the cache's 2
MiB behind it, 16 ways of 128 KiB, those not enabled as cache being the LIM (FU540-C000 Manual v1p0, chapter 13, "Level 2
Cache Controller"), and an image at the top of 32 MiB would fault on the board. So here it's the first 1.75 MiB, 14
ways, two left to the cache, and every test of both boards fits in it. So both boards here run from L2LIM, and their machine is `sifive_u,msel=11`: MSEL 11 is the mode select that has the mask ROM load
the first stage from the SD card into L2LIM, and QEMU starts every hart there, where the image is. Five harts, as the part
has. `hifive_unleashed_u54` is `qemu_sifive_u`'s devicetree with L2LIM for its RAM, on hart 1; `hifive_unleashed_e51` is
that on hart 0, the E51, RV64IMAC in machine mode only, whose PLIC context is 0, its only one, and whose timer is the
CLINT's first; the U54s park. `SOC_FU540`, `SOC_FU540_E51` and `SOC_FU540_U54` are Zephyr's, and select what the image is
built for. The FU540's peripherals are the drivers §7.68 and §7.71 brought up on `qemu_sifive_u`: SiFive's GPIO, with the
bench moving its inputs, the PWM, and an SD card in SPI mode on QSPI2, by SiFive's SPI controller, at FAT16 and FAT32, and
an empty slot; each runs on both boards. Zephyr's u54 target has `FLOAT_HARD`; here the U54's F and D aren't used, as
`qemu_riscv64_fp` has them on `virt` only: *absent*.

**`qemu_riscv64` with Sv48.** §7.72 added `qemu_riscv64_sv48`, which runs the paging and user mode suites, as
`RISCV_S_BOARDS`: there was nothing to add.

**The Raspberry Pi Zero 2 W.** A BCM2710A1, which is the BCM2837's four Cortex-A53s, the BCM2836's local interrupt
controller and the BCM2835's peripherals, in a package of its own with 512 MiB. QEMU has no Zero 2 W; its `raspi3ap`,
the 3 A+, is the same SoC with the same memory, and `qemu_raspi3b` already runs the SoC's devicetree. Zephyr's board has its
console on UART1, the mini UART, a 16550 with registers a word apart, which is `ns16550` with
`UART_NS16550_REG_SHIFT=2`, as `rpi_4b`'s, on QEMU's `bcm2835_aux`, its second serial port, on the AUX line, 29 of the
BCM2835's, 61 here; and its RAM from 0x200000, 256 MiB of it. Zephyr's board has one CPU, `cpu@0`: so has this, the
others parked where QEMU starts them. On it: the BCM2835's RNG and mailbox (§7.71), and the
SDHost with the card moved to it by GPIO 48 to 53, at FAT16 and FAT32. Not the GPIO block: Zephyr's devicetree gives it to
the BCM2711's driver, whose pulls are the BCM2711's `GPIO_PUP_PDN_CNTRL`, which the BCM2835 hasn't, having GPPUD and
GPPUDCLK; QEMU's `bcm2835_gpio` would take the rest, but a driver that gets the pulls wrong on the part isn't brought up
here, *absent*.

**The i.MX 8M Plus EVK.** QEMU 10.1 has `imx8mp-evk`, whose `info mtree` has the four A53s, the GICv3 at 0x38800000 and
its redistributors at 0x38880000, four `imx.serial` UARTs, GPT, GPIO, I2C, eCSPI, SDHCI, the FEC, the watchdogs, the CCM,
and 0x40000000 up as RAM. It starts the A53s it's given at EL3, with no firmware: what answers PSCI on the board is
Trusted Firmware, and here nothing does. So the board has no PSCI node and `ARM64_NO_FIRMWARE`: the port goes down
to EL1 itself, as on `qemu_arm64_el3`, with its own vectors at EL3, which answer an `smc` with PSCI's NOT_SUPPORTED
rather than leaving it nowhere, and CNTFRQ written from the timer's `clock-frequency`, 8 MHz, which only the highest EL
can and firmware would have; and SPIs are routed to CPU 0 by GICD_IROUTER, written for each, rather than left at a reset
value that's UNKNOWN on the part and only zero on QEMU. There's no reset. Turning off is by semihosting, as on every QEMU
board here, and as on `hifive_unleashed_*` by `RISCV_SEMIHOSTING_EXIT`: without a debugger attached, `hlt #0xf000` or
RISC-V's semihosting trap is an undefined instruction or a breakpoint, so on the boards themselves turning off is
QEMU's only, and would fault. Zephyr's `a53` target
runs on CPU 3 beside Linux, from 1 MiB at 0xc0000000, its console on UART4; here it runs on CPU 0, the one QEMU starts, from 64 MiB at 0xc0000000, so `-m 3G`, with UART4 as the console, QEMU's fourth
serial port. Its timer is the generic timer, at the 8 MHz of the SoC's system counter, which CNTFRQ says.

- **Its UART** (`UART_MCUX_IUART`, `nxp,imx-iuart`, Zephyr's `uart_mcux_iuart`), `serial/imx_iuart.rs`: reset by UCR2's SRST,
  which reads back set when it's done; 8 data bits, both ways on, CTS ignored, UCR3's RXDMUXSEL, which the reference manual
  says is always to be set; the reference clock undivided, UBIR 15 and UBMR for the rate. A byte says in its own word whether
  it came with an error; an overrun is USR2's ORE, written to clear it. Polled, and by RRDY's interrupt, as the shell
  has it, which runs. Driven by interrupts both ways (`UART_INTERRUPT_DRIVEN`), `tests/drivers/uart:irq_driven`'s echo
  runs on it. The asynchronous API (`UART_ASYNC_API`) lost a 200-byte line when this was written, and runs since §7.82,
  which has why: `async_api`, `tests/rtio:uart` and `samples/serial_rtio`. QEMU's model ignores the rate, and nothing
  makes it report an error: those are unchecked.
- Zephyr's `a53/smp` target, on two A53s started by PSCI's CPU_ON, *absent*: tried, and the first CPU's SMC came back
  to its own EL3, where nothing was. It needs the port to be its own Trusted Firmware at EL3, holding the second CPU
  and releasing it on CPU_ON, which isn't written.

**What runs where.** The new boards are in `QEMU_REAL_BOARDS`, so each runs the real boards' set of §7.62: `smoke`,
`arch_conformance`, the meta-tests of failure, the kernel's suites, `timing`'s, `host_rate`, `samples/hello_world`,
`samples/shell`, and C's `libc` and `c_hello` where there's a C toolchain. Every test of every new board, and of
`mps2_an385`, passes; each new board's ran five times: 46 on `qemu_cortex_m3`, 47 on each HiFive Unleashed and on the Zero 2 W, and 42 on the
i.MX 8M Plus EVK, 229 tests and 1,145 runs, with none failing. After review, every test of the five boards (230, with
`irq_driven` on the i.MX's) and those of the arm64 boards the EL3 and GICv3 changes touch (281) passed, and the HiFive
Unleashed's and the i.MX's again five times, with `raw_stellaris` and kcore's tests: 139 tests and 695 runs, none
failing.

**What mutations found.** `ci/mutation_test.py boards2:` has 22, and each is caught. On the host, against the models: the
Stellaris UART's overrun not cleared by ECR and ICR, the byte that came with an overrun dropped, and its FIFOs left off; the
Ethernet controller's receive length believed whatever it is, a frame it doesn't take believed, or emptying the FIFO
and the frames behind it, its frame interrupt never masked in the handler and never unmasked once the frames are taken,
and its interrupt not acknowledged. On QEMU: the UART's
receive interrupt never on (`samples/shell`) and its line not its own (`tests/drivers/uart:irq_driven`); the controller's
receiver never on and a frame never sent (`tests/net:raw_stellaris`); SysTick at Zephyr's 12 MHz (`host_rate`); the HiFive
Unleashed started where DDR would be, without MSEL 11; the E51 on a U54's PLIC context and on a U54's timer; the Zero 2 W's
console on the PL011, and its mini UART's line not its own; and the i.MX UART's receiver never on, its receive interrupt
never on and its line not its own. Not kept, as nothing on QEMU can catch them: RCGC's clock gates and AFSEL's pins, which
QEMU's Stellaris doesn't model, the controller's interrupt line, as the stack's polling finds frames without it, its
receive error's reset, which QEMU never asks for, the i.MX UART's soft reset, which QEMU's model finishes at once, and
CNTFRQ and GICD_IROUTER at EL3, which QEMU's `imx8mp-evk` already has as they're written.

**Not done, and why.**

- SMP on the HiFive Unleashed's U54s and the Zero 2 W's A53s: Zephyr's boards have none, one hart and one CPU each, so
  neither has here.
- Floating point on the U54 (Zephyr's `FLOAT_HARD`), as above.
- The LM3S6965's GPIO, the Zero 2 W's (as above), the i.MX 8M Plus's GPT, GPIO, I2C, eCSPI, FEC, SDHCI and watchdogs,
  all of which QEMU models: nothing in this set needs them, and each is a driver Hermes hasn't got. Left for later.
- The i.MX 8M Plus's M7 and its HiFi4 DSP (Zephyr's `m7` and `adsp` targets): QEMU models neither.
- Running on the i.MX 8M Plus's CPU 3, as Zephyr's does beside Linux: QEMU starts CPU 0 alone, and nothing here is beside it.

### 7.79 Protocols, round 3: HTTP/2, SSH, WireGuard and LoRaWAN; QUIC and HTTP/3 not yet

Zephyr's baseline (`0534e997e`) has all five of this round's protocols: HTTP/2 and HTTP/3 in its HTTP server
(`subsys/net/lib/http`), QUIC (`subsys/net/lib/quic`), an SSH server and client (`subsys/net/lib/ssh`), WireGuard
(`subsys/net/lib/wireguard`) and LoRaWAN (`subsys/lorawan`, native and loramac-node's). Four of them are here, each
against someone else's implementation, and the fifth isn't, for the reason below. Like TLS (§7.37, §7.69), each
protocol is written with nothing to do with sockets, so that its host tests can feed it what no peer would send, and the
kernel puts a socket under it.

| Protocol | Zephyr's | Hermes | Stranger | State |
|---|---|---|---|---|
| ALPN (RFC 7301) | `TLS_ALPN_LIST` | `ClientConfig::alpn`, `ServerConfig::alpn`, `TlsStream::alpn` | `openssl s_client -alpn`, `s_server -alpn`; curl; Python's `ssl` | *runs* |
| HPACK (RFC 7541) | `http_hpack.c`, no dynamic table | `hermes_kcore::net::hpack`, a dynamic table each way | RFC 7541 Appendix C, all of it, both ways; curl; h2 | *runs* |
| HTTP/2 server (RFC 9113) | `HTTP_SERVER_VERSION_2` | `hermes::net::http2::serve`, `HTTP_SERVER_VERSION_2` | curl 8.15 (nghttp2 1.66), h2c and over TLS; Python's h2 4.4.1 | *runs* |
| HTTP/2 client | none: Zephyr's client is HTTP/1.1 | `hermes::net::http2::Client`, `HTTP2_CLIENT` | Python's h2 as the server, h2c and over TLS | *runs*, beyond Zephyr |
| SSH server and shell | `SSH_SERVER`, `SSH_SHELL` | `hermes_crypto::ssh`, `hermes::shell::ssh`, `SSH_SERVER`, `SSH_PORT` | OpenSSH 10.0's `ssh` | *runs* |
| SSH client | `SSH_CLIENT` | | | *absent* |
| WireGuard | `WIREGUARD` | `hermes_crypto::wireguard`, `hermes::net::wireguard`, `WIREGUARD` | Linux 7.2's own, in a user namespace | *runs* |
| LoRaWAN 1.0.3, class A, EU868 | `LORAWAN`, `LORAWAN_REGION_EU868` | `hermes_crypto::lorawan`, `hermes::lorawan`, `LORAWAN` | a network server written here in Python from the specification, the MAC on the host and all of it on boards, over a modelled radio | *model* |
| QUIC, HTTP/3 | `QUIC`, `HTTP_SERVER_VERSION_3` | | | *absent* |

**ALPN** comes first, as h2 over TLS needs it. Both versions, both ends: a client offers its list in ClientHello; a
server takes the first of its own protocols the client offered and says it in TLS 1.3's EncryptedExtensions or 1.2's
ServerHello, refusing a client that offered only others with `no_application_protocol` (120); a client takes an answer
only if it's one name and one it offered. A server with no list ignores ALPN, as RFC 7301 lets it. Held to
`openssl s_client` and `s_server` on loopback (`//kernel/crypto:openssl_test`), in 1.3 and 1.2.

**HPACK.** Integers of any prefix up to 32 bits, strings raw or by Huffman's code (Appendix B, transcribed by a script
and checked canonical by it, then decoded by its canonical form, a length at a time), the static table and a dynamic
table of `N` bytes, each entry kept as its two lengths and strings, never more than the 32 bytes and strings it's counted
for, so a table of size `N` always fits in `N`. Evicted oldest first, emptied by an entry bigger than it all (§4.4). A
decoder takes a size update only at a block's start and only up to what its end allowed (§4.2, §6.3); an index past both
tables, an integer past 32 bits, EOS or padding of 8 bits or not of ones in Huffman's code, and a string past the caller's
buffer are each an error, which HTTP/2 makes COMPRESSION_ERROR. An encoder says the peer's smaller table first, then the
last (§4.2), indexes what it can, Huffman-codes a string when that's no longer, and never indexes `authorization` or
`set-cookie`. Appendix C's sixteen examples, C.2 to C.6, transcribed by a script from the RFC's text, are decoded with the
table after each checked, and encoded, byte for byte.

**HTTP/2** (`hermes_kcore::net::http2`) is either end of a connection: bytes in by `receive`, out by `outgoing`, the
application told of fields, heads, data and resets through a `Handler`. The preface and SETTINGS each way, acknowledged;
the peer's SETTINGS_INITIAL_WINDOW_SIZE moves every open stream's send window by the difference, negative if it must
be (§6.9.2), its MAX_FRAME_SIZE how big DATA is, its HEADER_TABLE_SIZE the encoder's table. Streams: ids only up and of
the right parity, states as §5.1, this end's SETTINGS_MAX_CONCURRENT_STREAMS kept by refusing past it with RST_STREAM
REFUSED_STREAM, the peer's by `open` saying no. Flow control both ways for the connection and each stream: DATA past a
stream's window resets it with FLOW_CONTROL_ERROR, past the connection's ends it; padding counts; what's received is given
back by WINDOW_UPDATE once half a window's used, as the handler has it by then. A WINDOW_UPDATE of 0 is PROTOCOL_ERROR and
one past 2^31-1 FLOW_CONTROL_ERROR, of the stream or the connection. Header blocks over HEADERS and CONTINUATION, with
nothing between (§6.10); a block whose stream is refused or closed is still decoded, as the table must stay in step. A
block that's malformed (§8.2: upper case, a pseudo-header after a field or of the other direction, `connection` and its
kind, TE but `trailers`, a request without `:method` or `:path`, a response without `:status`) resets its stream. PING
answered, PRIORITY read and ignored, PUSH_PROMISE refused (push is off by this end's SETTINGS), GOAWAY taken: this end's
streams past its last are reset as REFUSED_STREAM, to be tried again. Every stream this end resets, for whatever
the peer did, is told to the handler too, so a request waiting on it fails at once and the connection goes on. A 1xx
response (103 Early Hints, say) comes before the final one and isn't taken for it. A frame past this end's MAX_FRAME_SIZE, a first frame
that isn't SETTINGS and a header block past what this end can hold end the connection with GOAWAY.

`hermes::net::http2` puts it over any `ByteStream`, TCP or `TlsStream`, its buffers on the heap. `serve` answers requests
on up to 8 streams at once through a `Service`, pulling each response's body a window's worth at a time by `body`, so
that a stream waiting for its window doesn't hold up the others and no body need be in memory; `Client` sends requests
on streams at once, their bodies as the windows let it, and `finish` reads until all are answered. `ByteStream` gained
`is_would_block`, for reading without waiting while there's something to send.

Against strangers (`tests/net:http2`, on `qemu_arm64`, `qemu_riscv32`, `qemu_riscv64`, `qemu_x86_64`), through slirp:
curl with `--http2-prior-knowledge` and with `--http2` over TLS 1.3 (ALPN), four paths at once with `--parallel` on one
connection (curl says it made one), 70 000 and 100 000 bytes among them, past every window, then a POST of 150 000 bytes;
Python's h2 as a client giving the image a window of only 4096 bytes, asking for five streams at once, pinging it, and
sending an upper-case field, which comes back as RST_STREAM PROTOCOL_ERROR; and the image's client of h2's servers, by
prior knowledge and over TLS with ALPN, a window of 4096 bytes each, four GETs and a POST of 100 000 bytes at once, h2
saying it saw five streams, more than one at a time, and SETTINGS acknowledged. Each end checks every byte of the other's.
`//kernel/kcore:http2_curl_test` is the server against the host's curl on loopback. h2, hpack and hyperframe are pinned
by hash in `third_party/python/requirements.txt`. h2load and nghttp aren't installed, so no load test. Zephyr's server
upgrades from HTTP/1.1 (`h2c` by `Upgrade:`), which here is *absent*: prior knowledge or ALPN only.

**SSH** (`hermes_crypto::ssh`) is a server, sans I/O as TLS is. Zephyr's offers curve25519-sha256, an RSA host key,
aes128-ctr with hmac-sha2-256, and password and public-key authentication; here the same but with an Ed25519 host key,
as there's no RSA (§7.69):

- Key exchange by `curve25519-sha256` (RFC 8731) or its old name, host key `ssh-ed25519` (RFC 8709), `aes128-ctr`
  (RFC 4344), `hmac-sha2-256` (RFC 6668), no compression; the exchange hash and keys by RFC 4253 §7–8. OpenSSH's strict
  key exchange (`kex-strict-s-v00@openssh.com`) when the client offers it, as OpenSSH 9.6 and later do: nothing but the
  exchange's own messages before the first NEWKEYS, and sequence numbers back to 0 at each NEWKEYS, which closes Terrapin.
  Strictness is only known from the client's KEXINIT, so anything it sent before is found then, by the KEXINIT's
  sequence number not being 0, and refused; and so is a wrong guess's packet, which would otherwise be ignored.
- A packet's length is checked before anything is done with it: 12 to 35 000 (RFC 4253 §6.1), a whole number of blocks;
  then the rest is decrypted and its MAC checked in constant time before any of it is read; then its padding, at least 4.
  Blocks are 8 bytes before there are keys and the cipher's 16 after, the larger of the two as §6 has it.
  Any of those wrong ends the connection with DISCONNECT.
- Users by password, compared in constant time, and against a dummy for a user who isn't there, so that the time
  doesn't say which users are; or by Ed25519 key, asked about first (USERAUTH_PK_OK) then signed over the
  session id and the request (RFC 4252 §7); `max_auth_tries` failures end it. Nothing of the connection protocol, messages
  80 to 100, before a user's authenticated.
- One session channel: `pty-req` taken (the shell then echoes), `exec` and `shell` to the handler, CHANNEL_DATA held to
  this end's window and maximum packet, what's sent to the client's, WINDOW_ADJUST as half's used, `exit-status`, EOF and
  CLOSE. One channel at a time, and other kinds refused.
- No re-keying: a second KEXINIT ends the connection. OpenSSH asks for one only after a gigabyte or so.

`hermes::shell::ssh` (`SSH_SERVER`, `SSH_PORT`), like the telnet backend (§7.76), is a shell of its own on a thread of its
own, started by `start` with the host key and users the application gives, and with `SSH_LOGIN_GRACE_TIME` (OpenSSH's
LoginGraceTime, 120 s) for a client to log in in, or be let go, as one connection at a time would otherwise be one
silent client's for ever (`tests/net:ssh` has one let go after 5 s and an ssh behind it get in): an `exec` runs one line and says how it ended
(127 for no such command, as a POSIX shell does), a `shell` is an interactive session. Output is held while interrupts are
masked and sent as the session's data after, as far as the client's window goes, waiting for it up to 5 s.

Against OpenSSH 10.0's `ssh` (`tests/net:ssh` on the four boards): `ssh -T host "kernel uptime"` by an Ed25519 key that
`ssh-keygen` made, with `ssh -v` saying it agreed on curve25519-sha256, ssh-ed25519, aes128-ctr and hmac-sha2-256; the same
by password, given by SSH_ASKPASS; a command that isn't one, exit 127; a wrong password, refused; and `ssh -tt` on a pty of
Python's own, the prompt, a command typed, echoed and answered, and `~.` to leave. `ssh` checks the host key against a
known_hosts entry throughout (`StrictHostKeyChecking=yes`). `//kernel/crypto:openssh_test` does the same on loopback, and
that `ssh` refuses a host key it doesn't know. The client half (Zephyr's `SSH_CLIENT`), chacha20-poly1305@openssh.com
and AES-GCM, `-etm` MACs, port forwarding and SFTP are *absent*.

**WireGuard** (`hermes_crypto::wireguard`), from the whitepaper, to one peer. Zephyr's is a virtual interface with several
peers; here the inner packets are the application's, whole IP packets in and out of `WgTunnel` (`hermes::net::wireguard`),
with no interface for the stack to route through, which is *absent*. BLAKE2s (`hermes_crypto::blake2s`, RFC 7693, held to
its Appendix B and the reference implementation's keyed vectors), its HMAC and the KDFs, X25519, ChaCha20-Poly1305 and,
for cookies, XChaCha20-Poly1305 by HChaCha20 (held to the XChaCha draft's vector):

- Noise_IKpsk2 as initiator and responder, with a preshared key. A responder's session is used only once the initiator
  has sent on it; an initiation from a key that isn't the peer's is refused before the second DH.
- The handshake's chaining keys, DH outputs and keys wiped once done with, through the KDFs too.
- The peer's endpoint follows its authentic data from a new address (whitepaper §2.1, roaming): the test moves Linux's
  side to another address and the image's answer still reaches it.
- MAC1 on every handshake message, checked before anything else; under load (`set_under_load`) MAC2 too, from a cookie of
  this end's (a MAC of the sender's address under a secret that changes every two minutes), sent in a cookie reply
  encrypted to the MAC1 it answers; a cookie reply bound to another MAC1 isn't taken. A peer's cookie reply is taken
  to this end's initiation or to its response alike.
- An initiation's TAI64N timestamp has to be later than the last taken, so that none can be replayed.
- Transport data with its counter as the nonce, checked against a window of 2048 counters (RFC 6479's bitmap) and moved
  only once it's authentic; nothing past REJECT_AFTER_MESSAGES.
- §6's timers by `tick`: a handshake again after REKEY_TIMEOUT, for up to REKEY_ATTEMPT_TIME; a new one after
  REKEY_AFTER_TIME or REKEY_AFTER_MESSAGES; keys dropped after REJECT_AFTER_TIME; a keepalive after KEEPALIVE_TIMEOUT of
  receiving with nothing sent.

The stranger is Linux's own WireGuard, the kernel's. `ip link add type wireguard` needs CAP_NET_ADMIN, which a user
namespace gives without root, so `tools/net_peer/wg_peer.py` forks a child into a user and network namespace of its own,
with wg0 at 10.9.0.1 configured over netlink by pyroute2 (pinned by hash) and a UDP echo service behind it. wg0's socket is
in that namespace and slirp's forward isn't, so the child keeps a UDP socket from before it left and relays between it
and wg0's endpoint inside. `tests/net:wireguard` (the four boards): the image initiates, sends UDP inside the tunnel to
the echo service in IPv4 packets of its own of 1 to 1392 bytes of payload, past the padding's edges, and checks each echo;
Linux says, by `WGDEVICE_A_PEERS`, that it had a handshake and bytes both ways; then Linux forgets the image and sends to
it, so that Linux initiates and the image answers as responder, and echoes back on the new session. Cookies, the replay
window and the timers are held to the other end of this module in memory (`//kernel/crypto:crypto_test`), as Linux can't
be made to be under load, to replay or to wait two minutes here. No vectors of WireGuard's own are published; Linux is
the check.

**LoRaWAN** (`hermes_crypto::lorawan`), LoRaWAN 1.0.3 for an end device of class A, EU868, after the specification:

- Over-the-air activation: a JoinRequest with a DevNonce that only goes up from the last one kept, as one must never be
  used twice; the JoinAccept decrypted by AES's encryption (the network server encrypts with AES's decryption), its MIC
  checked by AES-CMAC under the AppKey, and NwkSKey and AppSKey derived from it (§6.2.5).
- Data both ways: FRMPayload encrypted by the A_i blocks under AppSKey or, on port 0, NwkSKey; MIC over B0 and the frame
  (§4.3.3, §4.4). A downlink's MIC is checked before anything of it is read, its 16 bits of FCnt made 32 past the last and
  replays refused; one authentic for its own count but not past the last is told apart as a replay.
- MAC commands in FOpts and on port 0 both: the frame's discarded (§4.3.1.6). A frame past 255 bytes is refused.
- Confirmed frames acknowledged both ways; LinkADRReq's data rate, TX power and channel mask (ChMaskCntl 0, of the
  channels there are, or 6, all of them; others refused) taken all or none and answered
  by LinkADRAns; ADRACKReq after ADR_ACK_LIMIT uplinks with no downlink, and the data rate a step down every ADR_ACK_DELAY
  after; class A's windows, RX1 after the JoinAccept's RxDelay or JOIN_ACCEPT_DELAY1, RX2 a second later.

`hermes::lorawan` (`LORAWAN`) has it join and send over a `Radio` an application gives, sleeping until each window. No
emulator here has a LoRa radio, so LoRaWAN is *model*, by two tests. `tests/lorawan` (§7.82) runs that half on three
boards, with a radio that's lines on the second UART and a far end that has a window hear a frame only if it opened in time
by the board's own clock. `//kernel/crypto:lorawan_ns_test` has the MAC alone talk, over a modelled radio of lines with times on them, to `tools/lorawan_ns`, a network server written here in
Python from the specification with the cryptography package's AES and CMAC, which a downlink only reaches if it starts in
one of the device's windows. It joins (and the server refuses the same JoinRequest again), is echoed, has a confirmed
downlink and acknowledges it, has its confirmed uplink acknowledged, takes LinkADRReq and answers it, asks for ADRACK after
64 quiet uplinks and is answered, and has its replayed uplink refused by the server. The specification publishes no
vectors, so both ends here are written from it alone. Regions but EU868, class B and C, MAC commands but LinkADRReq,
LoRaWAN 1.1's keys, and Zephyr's services (clock sync, fragmentation, multicast) are *absent*.

**QUIC and HTTP/3: absent.** A peer exists: OpenSSL 3.5's `s_client -quic` is a QUIC client, though `s_server` has no QUIC,
curl here is built without HTTP/3, and no h3 client or server is installed (aioquic would have to be pinned). What isn't
is the time: QUIC v1 is TLS 1.3's handshake over CRYPTO frames with its own key schedule and header protection, packet
numbers and ACK ranges, loss recovery and streams, then QPACK under HTTP/3, and this round spent its time on the four above
rather than leave five half done. The TLS 1.3 here (§7.37) is solid enough to build it on.

**Mutations** (`ci/mutation_test.py proto3:`). ALPN: a server taking what it doesn't speak, a client taking an answer it
never offered. HPACK: a size update past what was allowed or after a field, a table that never evicts, an index past the
table or of 0, EOS or 8 bits of padding taken, an integer past 32 bits. HTTP/2: either receive window not held, sending
past the peer's window (also by curl through QEMU), WINDOW_UPDATE of 0 or past 2^31-1 taken, the initial window not moving
the streams', streams past the setting, frames between a block and its CONTINUATION, upper case taken, frames past
MAX_FRAME_SIZE, a first frame that isn't SETTINGS. SSH: the MAC not checked, a length past 35 000, padding under 4, a
channel before authentication, a password that's a prefix, a signature not checked or not over the session id, tries
unbounded, strict key exchange taking anything or not resetting sequence numbers (by OpenSSH), sending past the window, the
exchange hash without the client's KEXINIT (by OpenSSH), `exec`'s status for no such command (through QEMU). WireGuard:
the replay window not checked, never moved, or too wide; MAC1 or, under load, MAC2 not checked; an initiation's timestamp
repeated; an initiator that isn't the peer; a cookie reply not bound to MAC1; keys kept past REJECT_AFTER_TIME; a late
keepalive; the protocol's identifier wrong (by Linux, through QEMU); BLAKE2s's last block not marked. LoRaWAN: a
downlink's or a JoinAccept's MIC not checked, a downlink FCnt repeated, a DevNonce used again and the payload's direction
wrong (by the Python server), ADRACKReq never asked, a confirmed downlink never acknowledged.

**Not done, and why.** QUIC and HTTP/3, as above. HTTP/1.1's upgrade to h2c, an SSH client, SSH's other ciphers and
forwarding, WireGuard's virtual interface and several peers, and LoRaWAN beyond class A in EU868: each is more of the same
kind as what's here, and left for later. A load test of HTTP/2 (h2load) and WireGuard under real load, as no tool for
either is installed.

### 7.80 Virtual memory and demand paging with several CPUs, and a C++ runtime

Two things the plan had carried since §7.60 and §7.46: `MM` and `DEMAND_PAGING` together with `SMP`, and C++. Zephyr
has both: its `kernel/mmu.c` is SMP's too, under `z_mm_lock`, with arm64's fast path serialized against it since
`a176436fcf0`; and `lib/cpp`. OpenThread, which this section's number once also covered, is §7.144's.

#### MM and demand paging with SMP

*Runs*, on the four SMP boards that have an MMU, `MM_SMP_BOARDS`: `qemu_x86_64_smp` (4-level paging, accessed and
dirty bits by hardware), `qemu_arm64_smp` (a Cortex-A53: both by faults), `qemu_cortex_a15_smp` (short descriptors: both
by faults) and `qemu_riscv64_opensbi_smp` (Sv39 in supervisor mode under OpenSBI, both by hardware as QEMU has it), each
with four CPUs under QEMU's multi-threaded TCG, so really at once. `MM` no longer `depends on !SMP`, and `RISCV_MMU`
selects `ARCH_HAS_DEMAND_PAGING` with SMP again. `qemu_riscv64_smp` and `qemu_riscv64_aia_smp` are in machine mode with a
PMP, and have no pages to map. User mode with paging is on the first three; RISC-V's S-mode still has no user mode with
SMP (§7.72).

**What was already right.** §7.60 listed what it would take: atomic swaps of entries, a shootdown for every unmap and
change, and the fault path made safe for two CPUs on one page. The third needed nothing. `kcore::paging::Pager`'s states
(§7.23) were written for threads that preempt each other with the lock let go for anything slow, and several CPUs are no
more than that: everything it decides is under the one kernel lock (§7.25), which is this port's `z_mm_lock`; a page on
its way in or out is `PagingIn` or `PagingOut`, which is Zephyr's busy flag on a frame, and a second CPU faulting on it
waits and looks again; a pinned page's frame is no candidate. The first run of `tests/mm:paging` on four CPUs passed on
three boards of four as it was.

**What several CPUs change** is what's outside the lock: the other CPUs' MMUs, which write to entries and remember them.

- *An entry is swapped, not read and then written.* On x86 and RISC-V the MMU of a CPU that writes to a page sets the
  entry's dirty bit, by a locked compare-and-swap of its own, at any moment. A victim's entry read and then zeroed could
  have been clean at the read and dirty by the write: the page would go without being written out, and come back as it
  was before its last write. `kcore::pagetable`'s `write_page` now asks its `TableSink` to `exchange` a page's entry,
  and the MMU driver's sink, with `SMP`, does it with an atomic swap on the entry's own word. What the swap returns is
  final: a CPU whose TLB says "writable, not yet written" has to walk the tables to set the bit, and finds nothing
  there; one whose TLB says "written" set the bit before the swap. Without `SMP` it's the read and write it was.
- *An entry that changes is never gone.* `PageMapper::change_page` took the new accessed and dirty bits from its caller,
  who had read the entry a moment before. It now takes a function of what the entry said in its last moment, and returns
  that. With `SMP` the new entry goes in by a compare-exchange (`TableSink::compare_exchange`) over the one the function
  was asked about, and if an MMU noted something in it meanwhile, the function's asked again: so clearing an accessed bit
  for NRU, noting a fault, or `protect` can't lose a dirty bit, and another CPU that walks the tables at any moment finds
  the page, as it was or as it's to be. That's a promise `protect` has to keep. With `MM` alone nothing deals with a
  translation fault, and with paging a pinned page may be used with interrupts masked, where a fault is the end; so a
  change by way of a zero entry, which this first was on every CPU, could end an image for reading a page while another
  CPU made it read-only. Arm's break-before-make doesn't ask for that. It's for a change of address or of the kind of memory,
  not of permissions or of what's noted of a page's use, so `MmuHardware::BREAK_TO_CHANGE` has the bits it's for, and
  only a `protect` to or from `DEVICE` goes that way: the entry away, out of every CPU's TLB by a broadcast `TLBI`, as the
  shootdown would come too late, and then the new one. Nothing else may be using a page while that happens to it.
- *Every CPU forgets a page before its frame is anything else's.* Taking an entry away flushed the TLB of the CPU that
  did it. Another CPU that has the page in its TLB can go on reading and writing the frame for as long as the entry
  stays there, which on QEMU is until something flushes it. So after an entry is taken away (an eviction, `page_out`,
  `unmap`), in the same hold of the lock, `mm::forget_elsewhere` runs §7.60's shootdown for every other CPU that's up,
  and waits: each answers by `MemProtect::reload`, which loads the root it's on again and so discards its whole TLB and
  walk caches, as nothing here has ASIDs. Only then is the frame read for the store, freed, or given to another page. The
  module is `smp::shootdown` now, used by `domain` as before and by `mm`. It's a whole-TLB flush per CPU for each page,
  where arm64 could broadcast `TLBI VAE1IS` and x86 could send the address: the cost is QEMU's to hide, and one mechanism
  is one thing to get right.
- *`protect` tells them once, at its end.* It lets the lock go between pages, as there can be many, and one shootdown after
  the last is enough for what it promises, which is from when it returns. Until then a CPU can go on writing through what its
  TLB has of a page made read-only, but only of a page that had been written before, and that's noted as its entry changes
  (§7.23) and stays noted until the page is written out: a CPU whose TLB has the page as clean has to walk the tables to
  write, and finds the new entry. If the page is chosen to go before `protect` is done, its eviction has a shootdown of its
  own before the frame is read. That last shootdown is of *every* CPU, the one making it too. Between two pages the thread
  can be moved, and then the CPU it ends up on isn't the one that forgot the pages before: with only the others told, a
  thread could write a page it had just made read-only, and on three boards of four `guard_read_only_moved` had it do so.
- *Clearing accessed bits sends nothing of its own.* A CPU that still had such an entry in its TLB would use the page without
  the entry ever saying so again, but a policy clears bits only of candidates, on its way to choosing one of them. So if any
  were cleared there's a victim, evicted in the same hold of the lock, and that eviction's shootdown has every CPU forget
  everything. When there's nothing to choose, and the thread waits for a frame that's on its way (`Victim::Wait`), there
  were no candidates and nothing was cleared. A shootdown for the bits as well was written, and its mutation survived, which is
  how it was seen to be the same one twice.
- *Nor does a new mapping, or a fault that's noted in an entry.* A CPU that remembers a page of paging's as absent, or not
  yet used, or not written, faults, and the fault path finds the entry already right and flushes just that CPU's. That's
  also what RISC-V's caching of invalid entries needs on the other harts, with no interrupt sent; but only for paging's own
  pages: see what's not done.

**The fault that goes on for ever** (§7.23) was told from a stale TLB entry by happening twice running for one thread
at one address. With several CPUs a second one can be honest, as TLBs are each CPU's own: a thread moved from one CPU with
an old entry to another with one as old faults twice, with nothing wrong; and with interrupts on before the lock is taken, the
CPU that flushes needn't be the one that faulted. So `kcore::paging::spurious` remembers, for each CPU, what it was last made
to forget a page for, noted in the hold of the lock the flush was made in; a fault is refused only if the CPU *it was
taken on* has forgotten the page for that thread and address already; and whenever any entry of paging's changes, whoever
changes it (a fault, a pin, an eviction, `protect`), every CPU's is dropped. QEMU walks the tables
again before it says an access isn't allowed, so an old entry that allows less makes no fault there, and what holds this is
a model on the host: threads that move between CPUs whenever they could, over entries that change with nobody told, and
not one of their faults may be refused.

**What the ports had only one of.** Two things were each CPU's own on paper and one in fact, and nothing had shown it,
as only `MM` uses them and `MM` had one CPU:

- Armv7-A's abort path looks at a fault on ABT mode's scrap of stack before it has anywhere to save a register
  (§7.23). There was one scrap. Two CPUs faulting together, which is what paging on four CPUs does all the time, each
  got back the other's `r0` to `r2`: a racer read a word that wasn't there. Each CPU has its own now.
- x86_64's double-fault stack, for a stack that's run onto its guard page, was in the first CPU's TSS only. A thread
  overflowing on any other CPU reset the machine instead of saying why. Each CPU's TSS has its own.

arm64's and RISC-V's spare registers for the same check (`tpidr_el1`, `sp_el0`, `sscratch`) are each CPU's by nature.

**Tests**, in `tests/mm`, all on the four boards:

- Everything `tests/mm` already had (`mapping`, `paging`, `paging_nru`, `paging_ram_disk`, `tracking`, the eight
  `guard_*` and `refuse_*` images), and `paging_user` on the three with user mode. Their threads now land on any CPU.
- `paging_smp`, and `paging_smp_nru` with NRU, six cases:
  - Zephyr's `test_touch_anon_pages` and its zigzags, and random reads and writes after them, by a thread pinned to
    each CPU, all four at once, each on its own quarter of a mapping four times the size of memory;
  - Zephyr's `test_smp_concurrent_fault_race`: a writer and a reader on two CPUs let go together at one page, 200
    times, by turns paged out and in memory but clean. The reader sees what was there, the write is still there after
    the page has been out and back, and the store was written exactly once for it, which is what says the dirty state
    was neither lost nor invented;
  - Zephyr's `test_smp_page_out_race`, made stricter: a thread on one CPU counts in a page, reading back each count,
    while another CPU sends the page out 2000 times. Zephyr checks that the frame's bookkeeping is consistent; this
    checks that the count never goes back, which a lost dirty bit or a write to a frame the page had left would do;
  - a frame given away too soon: the same counting thread, and the other CPU sends its page out and at once writes and
    reads back every frame there is, sixty times over. A CPU still writing through a TLB entry nobody took from it
    would be writing in one of those;
  - a page in use isn't the one to go: a thread on one CPU reads a page over and over while another CPU goes through
    1100 evictions, waiting each time for the page to be read again. The policy clears the page's accessed bit as it
    looks, at every choice; the reading CPU has to be made to forget the entry for its next read to set the bit
    again, and then the page never goes. If it isn't, the busiest page there is looks like the idlest and goes
    every few dozen evictions. By the reading thread's own paging counts: not once;
  - eviction under a mapper: one CPU maps, fills, checks and unmaps, by turns what can be paged out and what's locked,
    while another runs a mapping four times the size of memory through the same frames.
- `guard_unmap_other_cpu` and `guard_read_only_other_cpu`, each without paging and with it: a thread on CPU 1 writes
  to a page as fast as it can while CPU 0 unmaps it, or makes it read-only. It has to fault at its next write, which
  ends the image; if it's still writing a while later, the test fails.
- `protect_other_cpu`, without paging and with it: a CPU reads and writes pages as fast as it can while another changes what
  a run of them allows, over and over, to what still allows it. With no fault path, and then with paging on pinned
  pages with interrupts masked, a single moment with no entry ends the image.
- `guard_read_only_moved`: a thread moved to another CPU half way through a `protect` of 200 pages, which then writes the
  first of them, on the CPU that wasn't the one to change it.
- `dirty_other_cpu`: a page written on one CPU just as another sends it out, or changes its entry, 24,000 times each, with
  the delay between the two swept. Every write has to be there when the page comes back. This is the race that a read and
  then a write of an entry would lose, through the driver's own sink and under a real MMU of QEMU's. With the driver made to do
  that, it failed 40 times in 40, but only after as many as 503 rounds of the 1500 on x86_64, so that many it needs.
- `mapping` has a page go from memory to `DEVICE` and back, the one change that still goes by way of no entry.
- `guard_stack`'s thread overflows on CPU 1, by its mask; before it was on whichever CPU it landed.
- `kcore`: `what_an_entry_last_said_is_what_the_exchange_found_there`, for a sink that swaps, and the like for one that
  compares first; the model of `spurious`; and a locked page that's no longer pinned, below.

**A locked page on its way out** could be chosen as a victim. `unmap` lets go of its pins and then, in later holds of the
lock, takes its pages away, as does a `map` that couldn't pin all of what it was asked for; in between, a locked page is
resident with nothing to say it can't go, and has no place in the store. Eviction by another thread would have gone to a slot
that isn't there, and panicked. It was so with one CPU as well, by preemption, and was found by reading. Such a page is no
candidate now, and a thread with nothing else to evict waits for its frame, which is about to be free.

**What ran.** All of `tests/mm`, 433 targets on 28 boards, 83 of them on the four SMP boards: the 59 that were there
before for one CPU, and the 24 new ones, which were each run five times more, 120 runs with none failing. With them, as
the shootdown moved and the ports changed under them: `tests/user`, `tests/user_smp`, `tests/user_sync`, `tests/loader`,
`tests/memprot`, `tests/smp` and `tests/arch_conformance` on the SMP boards (203), `tests/gdbstub`, which shares Armv7-A's
abort scratch (5), and `tests/smoke`, as every image's linker script changed (60). All pass.

Again after review, with entries changing in place and the four tests that go with that: all of `tests/mm`, now 449 targets
and 99 of them on the four SMP boards, and the same 203. All pass but one of the 203, `smp_ticket` on `qemu_riscv64_aia_smp`,
which ran out of its 280 s on a host with several times more to run than CPUs. It has no MMU and nothing of this in it, and alone it
passes five times in five, in 34 to 43 s. The new tests ran five times each; `guard_read_only_moved` hung in one, by two flags
of its own that could go up and down while the CPU looking for them wasn't running. It goes by counts now, and passes 40 times
in 40 on each board with two host CPUs for its four, where it had hung 17 times in 20.

**On a crowded host** these tests are slow, and three things about them were wrong. A shootdown waits for every CPU, and QEMU's are
threads of the host's: with four of them on two host CPUs, `paging_nru` on x86_64 takes 50 to 62 s where it takes 2.7 s on four, and on one, 108 s. It isn't
stuck, but it was ended as if it were: a test's `timeout_secs` could be longer than Bazel gives its size, so Bazel was first, and nothing said how far
the image had got. `hermes_test` and `hermes_sample` now ask Bazel for longer than the test gives itself. And `paging_smp` had two asserts that only
the host could keep: that four threads were in the middle of their work at once, and that two had been seen at one page at the same moment. The
threads now wait for each other there instead.

**Mutations**, `big: mm:`, `big: arm64:`, `big: armv7-a:` and `big: x86_64:` in `ci/mutation_test.py`, 33: a page sent out
and left in the other CPUs' TLBs, on each of the four boards; a mapping taken away, and one made read-only, left there, each
without paging and with it; the CPU a thread was moved to during a `protect` not told; the shootdown asking nobody; an entry
gone for a moment as it changes, on each board; a pinned page faulting to note a write; a page's entry taken and its state
changed in two holds of the lock; nobody waiting for a page another CPU has on its way; a pinned page a candidate, and a
locked one on its way out, whose frame nobody waits for, or that can't be unmapped for having been written; an entry's last word read apart from the swap, in `kcore` and, on x86_64 and Sv39, by the driver under a live MMU,
for an entry taken away and for one changed; a fault put down to the wrong CPU, and an entry's change giving only one CPU another try;
one abort scratch between Armv7-A's CPUs; and a double-fault stack for x86_64's first CPU alone. All are caught. Two more survived, for a
shootdown after accessed bits were cleared, and what they removed was removed, as above. The two boards that note writes by
faults can't lose one to a read and a write, as every write to an entry there is under the lock, so `dirty_other_cpu` says
nothing of them. What no test here can tell is a stale entry's second honest fault on a real TLB, as above, and whether the
broadcast `TLBI` of a break is needed.

**Not done.** ASIDs and PCIDs, so every shootdown and every domain switch is a whole TLB (QEMU flushes whole on any
root change, so neither a saving nor a stale entry could be shown: gap M5). `TLBI ... IS` on arm64 instead of the
interrupt. A fault with interrupts masked still panics (`DEMAND_PAGING_ALLOW_IRQ`). User mode with SMP on RISC-V's
S-mode (§7.72), and so paging for user mode there. One kernel lock is the only lock, and the store has one thread in it
at a time, so two CPUs' faults take turns at the pager and at the store, though not at clearing a fresh frame. Code
written to a page and then made executable is synchronized by the CPU that did it; where the architecture doesn't carry
that to the others, as RISC-V's `fence.i` is a hart's own, nobody asks them, which QEMU, having no instruction cache to
go stale, can't show. Two shootdowns that were missing here, for a RISC-V hart that remembers a page as absent and for a
`map_phys` that runs out of tables, are §7.82's.

#### A C++ runtime

Zephyr's `lib/cpp`, on §7.46's C library: `CPP`, with `MINIMAL_LIBCPP`, `STD_CPP98` to `STD_CPP26` and
`STD_CPP_VERSION`, and `STATIC_INIT_GNU` in the kernel. *Runs*, on the 63 boards that have a C toolchain (`C_BOARDS`,
which is where `tests/c:libc` runs: every board but `native_sim`, `qemu_leon3`, `qemu_xtensa` and `stm32vl_disco`).

```python
hermes_test(name = "cxx", srcs = ["cxx.cpp"], boards = C_BOARDS, conf = "cpp.conf")     # CONFIG_CPP=y, CONFIG_STD_CPP17=y
hermes_sample(name = "cpp_hello", srcs = ["main.cpp"], boards = C_BOARDS, conf = "prj.conf", transcript = "transcript.txt")
```

**The compiler** is §7.46's: the host's clang, with the same `--target=` and ABI flags per CPU, which compiles `.cpp`,
`.cc` and `.cxx` as C++ by their names. So a board has a C++ compiler if it has a C one: every CPU clang has, and not
`qemu_xtensa` (clang has no Xtensa), `qemu_leon3` (linked in one pass by GNU ld, §7.46), `native_sim` (glibc's names) or
`stm32vl_disco` (8 KiB of RAM, where C's tests don't fit). There's no `arm-none-eabi-g++` on this host, and nothing
here would use one. C++ adds three flags, for C++ alone: `-nostdinc++`, `-fno-rtti` beside C's `-fno-exceptions`, and
`-fuse-cxa-atexit`, so that every target registers destructors the same way. `-std=` is the
image's Kconfig's: `//lib/cpp:std_flag` writes it to a file from the image's `.config`, which clang reads as `@file`, and
fails the build of an image with C++ in it and no `CPP`. So `STD_CPP*` changes what's compiled, and the test checks
`__cplusplus` against `CONFIG_STD_CPP_VERSION` as it runs.

**No C++ standard library but the minimal one.** The host has libstdc++'s headers for x86_64 Linux and nothing for any
target, and no libc++. So `MINIMAL_LIBCPP`, Zephyr's default, is the only member of its choice, always on with `CPP`: it's
there for the name, for code and a `.conf` written for Zephyr that ask for it, and setting it changes nothing that's built.
It has `<new>`, `<cstddef>` and
`<cstdint>` as Zephyr's has them, and, since they cost a line each, the C library's headers by their C++ names with their
names in `std` (`<cstdlib>`, `<cstring>`, `<cstdio>`, `<cctype>`, `<ctime>`, `<climits>`, `<cinttypes>`, `<cerrno>`,
`<cassert>`, `<cstdarg>`). No containers, strings, streams, `<atomic>`, `<memory>` or `<type_traits>`: `GLIBCXX_LIBCPP`,
`LIBCXX_LIBCPP`, `REQUIRES_FULL_LIBCPP`, and with them `CPP_EXCEPTIONS` and `CPP_RTTI`, which Zephyr only offers with a
full library, are *absent*. A `throw`, a `dynamic_cast` or a `typeid` doesn't compile. Building libc++ from LLVM's source
for each target is what it would take.

**What's under C++**, and where each piece is:

| | Zephyr | Here |
|---|---|---|
| Constructors of static objects, `.init_array` | `STATIC_INIT_GNU`, `kernel/init_static.c`, between `POST_KERNEL` and `APPLICATION` on the main thread | The same, `kernel/src/static_init.rs`: by priority (`.init_array.N`, lowest number first, as the linker script sorts them), then in link order; in a file, in the order defined, which is the compiler's. C's `__attribute__((constructor))` too. The kernel and its heap are up: a constructor may allocate, lock and sleep |
| Destructors of static objects | `__cxa_atexit` does nothing: none ever runs | `__cxa_atexit` is the C library's, on one list with `atexit`, which grows from the heap past its first 32. `exit`, and so `main` returning, runs them last registered first, so in the reverse of construction, with `atexit`'s among them by when each was registered |
| `__dso_handle` | A weak null | Its own address; nothing reads it |
| `new`, `delete`, all the forms to C++17's aligned ones | `malloc`, `aligned_alloc`, `free`; a plain `new` with no memory returns null | The same functions, on the kernel's heap. A plain `new` with no memory says so and ends the image, as there's no `bad_alloc` to throw and a compiler takes a plain `new`'s result for non-null; `new (std::nothrow)` returns null. `new` of nothing is an object of its own. Placement forms and `std::launder` in `<new>` |
| Guards of function-local statics, `__cxa_guard_*` | The toolchain's libsupc++ or libc++abi | `lib/c/src/cpp.rs`, on one recursive kernel mutex held from acquire to release: a second thread waits and finds the object made; a constructor that reaches another static goes through; one that comes back to its own panics, where the standard leaves it undefined |
| `__cxa_pure_virtual` | Spins for ever | Says "a pure virtual function was called" and ends the image as failed; `__cxa_deleted_virtual` the same |
| `__atomic_*` for a CPU without the instructions | `cpp_atomics.c`: compare-exchange, exchange and fetch-ops of 1, 2 and 4 bytes, interrupts masked | Load, store, exchange, compare-exchange and the six fetch-ops of 1, 2, 4 and 8 bytes, and the four that take a size, under the kernel lock, so with other CPUs kept out too. Armv6-M and RV32E call them for every size, the other 32-bit ports for 8, and 32-bit x86 calls the sized ones, as its 64-bit integers are aligned to 4 |
| `cpp_vtable.cpp`: `__class_type_info`'s vtables | For RTTI | Not needed without it |

The C library's headers were written to be included from C++ (`__HERMES_BEGIN_DECLS`), and now are. x86_64's
`va_arg` of a double (§7.46) is a `_Generic` in C, which C++ hasn't: `<stdarg.h>` has a template specialized for `double`
and `long double` for C++ there, `const` and `volatile` or not.

**Where a function's static can be constructed.** By a thread, as the guard is a mutex. One that's constructed already is a
load of its guard, from anywhere, an interrupt handler too. Reached there for the first time it panics, with `CONFIG_ASSERT`,
as a mutex belongs to a thread, and before there are threads it panics as nobody can own one; constructors of
static objects run on the main thread, so only a driver's initialization calling C++ could be that early. What an
interrupt handler uses, a thread calls for once first.

**Not on `native_sim`.** `STATIC_INIT_GNU` depends on `!ARCH_POSIX`, and so does `CPP`. An image there is a Linux process,
and glibc has run everything in `.init_array` before the kernel starts, its own and the C runtime's among them, which
aren't written to be run again: with the option on, a constructor there was seen to run twice.

**What it costs when it's off.** Nothing calls `static_init`, `lib/c/src/cpp.rs` isn't compiled, and nothing of `lib/cpp`
is linked. The linker script has `.init_array`'s two symbols around nothing. The C library's exit list takes two words
an entry where it took one, in images with C in them.

**Tests**, `tests/cpp`:

- `cxx`, on all 63: Zephyr's `tests/lib/cpp/cxx`, which is first that every header parses as C++ (all of `lib/c/include`
  and the minimal library's), then its four cases (a static object's constructor, one that allocates, `new` and
  `delete`, aligned `new`), `libcxx`'s `test_new_aligned`, and `atomics_c`'s compare-exchange, by the compiler's builtins
  as there's no `<atomic>`, with the other operations and 8 bytes. Beyond Zephyr's: constructors' order by priority and
  definition; a constructor that locks and sleeps; arrays' constructors and destructors; a virtual destructor through a
  base; placement; `new` of nothing; `nothrow` at an impossible size; `delete` giving back what `new` took, for each
  form, by going round many times more than the heap holds; a function's static with a slow constructor reached by
  three threads and the main one at once, made once (by one and the main one where 16 KiB of RAM has room for no more
  stacks); a constructor reaching another function's static; a double through `...`; and that `__cplusplus` is what
  Kconfig chose.
- `cxx_std98`, `11`, `14`, `17`, `2a`, `20`, `2b`, `23`, `26`: the same source as each standard, on the five boards of
  `ALL_QEMU_BOARDS`. Zephyr only builds these; here they run. C++11 is Kconfig's default, as it is Zephyr's, and was at
  first the one standard nothing here was compiled as: `cxx` and the rest choose C++17.
- `exit_order`, on all 63: two static objects, 41 functions' statics made in `main`, and two `atexit` functions; the
  verdict is printed by the function registered first of all, so it's the last thing the image does, and it's the only
  thing that says the test ended.
- `pure_virtual`, on all 63: a base's constructor calls one, and the image has to end saying so.
- `guard_recursion` and `new_no_memory`, on `ALL_QEMU_BOARDS`: a static's constructor that comes back to its own static,
  and a plain `new` of more than there is. Each has to end the image with its own message.
- `samples/cpp_hello`, on all 63, by its transcript: a static object made before `main` and ended after it, virtual
  functions, a lock held by an object, a function's static shared by two threads, `new` and `delete`.

**What ran.** 239 targets of `tests/cpp` and the sample's 63, each five times: 1,510 runs, none failing. `tests/c`'s 138
and `samples/c_hello`'s 63 still pass with `exit`'s new list under them.

**What was found.**

- clang runs a constructor that only counts as it compiles, and leaves nothing in `.init_array` for it. The test of
  priorities passed with the linker script's two lines the wrong way round, and with them sorted by name, until its
  counter was volatile: two mutations survived first.
- An array of static objects registers one destructor for all of it, so the test's 40 were one entry, the exit list
  never grew past its first block of 32, and losing the blocks after it went unseen. They're 40 functions' statics now.
- What plain `malloc` gave on `qemu_arm64` was aligned enough every time the test asked, so aligned `new` done by
  `malloc` passed. The test allocates something of another size before each, at four alignments up to 1024.
- clang takes a `new` nothing uses to have worked, and leaves it out, `nothrow` or not, as it does `malloc` (§7.46): the
  sample said "something" for a `new` of two gigabytes on every 32-bit board. What comes back is kept in a volatile.
- `AtomicU8::swap` doesn't exist on Armv6-M or RV32E, where Rust has only loads and stores: the guards' "being
  constructed" byte is a load and a store, under the mutex that makes that enough.
- 32-bit x86 aligns a 64-bit integer to 4, so clang calls `__atomic_compare_exchange` and `__atomic_exchange` by size
  for it, not the `_8` functions: the link failed until those were there.
- Three boards have 16 KiB of RAM, and room for one more thread's stack: the guard test's threads are as many as can be
  made, with the main thread as one more, and the sample's two threads are the main one and one other.

**Mutations**, `big: cpp:`, 24: constructors with a priority run after those without, and in link order;
constructors not run at all; a function's static made again by a thread that waited, and a guard that never says its
object is made; a constructor back at its own static let round again; `delete[]`, sized `delete`, C++98's plain
`delete` and aligned `delete` each giving nothing back; aligned `new` no more aligned than `malloc`; `nothrow` `new`
ending the image, and plain `new` handing back a null; the exit list losing what's past its first block, and running
first registered first; a pure virtual call spinning, as Zephyr's does; the atomics' nand done as and, a failed
compare-exchange not saying what was there, and 64 bits losing their top half, each on a CPU that calls out for them;
every standard compiled as C++17; x86_64's `va_arg` of a double as clang has it, and of a `const` one; and constructors, or
C++, let on to `native_sim`. All are caught. C++98's plain `delete` had been said to be caught and wasn't: its target named a
board that `cxx_std98` isn't built for, Bazel said so with an error, and `mutation_test.py` took any error for a test that
failed. It's only a catch now if a test ran and failed.

**Not done.** A full C++ library, exceptions and RTTI, as above. `SYS_HASH_MAP_CXX`. Zephyr's `tests/lib/cpp/libcxx`
but for the one case, as the rest is `<array>`, `<vector>`, `<memory>` and exceptions; its `userspace` test, as C here
is kernel-mode (§7.46). C++ on `native_sim`, `qemu_leon3` and `qemu_xtensa`, with C. Destructors of static objects
don't run if the image ends any other way than `exit`: a panic, `_Exit`, `abort`.

### 7.81 The PC's leftovers: PS/2 by the 8042, AHCI, and a TPM 2.0 behind the TIS

Three things `q35` has that nothing here drove, one of them Zephyr's class and two that Zephyr doesn't have at all. Each
is logic in `hermes_kcore` against a model written from the specification, a thin driver, and a run against someone
else's implementation: QEMU's devices, and for two of them something on the host that shares none of this code.

| What | Zephyr's | Hermes | Stranger | State |
|---|---|---|---|---|
| The `ps2` class | `drivers/ps2`, `ps2.h`: `ps2_config`, `ps2_write`, `ps2_read`, `ps2_enable_callback`, `ps2_disable_callback` | `hermes_kcore::ps2::Ps2`, `hermes::ps2`, `PS2` | | *runs* |
| Intel 8042 | none: Zephyr's controllers are embedded controllers', `PS2_XEC`, `PS2_NPCX`, `PS2_IT51XXX` | `hermes_kcore::ps2::i8042`, `intel,i8042`, `PS2_I8042` | QEMU's `i8042` on `q35`, 64- and 32-bit | *runs*, beyond Zephyr |
| A keyboard on a port | none | `hermes_kcore::ps2::keyboard`, `hermes,ps2-keyboard`, `INPUT_PS2_KEYBOARD` | QEMU's PS/2 keyboard, keys from the monitor | *runs*, beyond Zephyr |
| A mouse on a port | none | `hermes_kcore::ps2::mouse`, `hermes,ps2-mouse`, `INPUT_PS2_MOUSE` | QEMU's PS/2 mouse, by QMP's `input-send-event` | *runs*, beyond Zephyr |
| AHCI and SATA disks | none: no AHCI, no ATA | `hermes_kcore::storage::ahci`, `hermes::storage::ahci`, `hermes,ahci-pci`, `AHCI` | QEMU's `ich9-ahci`; the host's `mkfs.fat`, mtools and `fsck.fat` | *runs*, not in Zephyr |
| TPM 2.0 behind the TIS | none: no TPM driver of any kind | `hermes_kcore::tpm`, `hermes::tpm`, `tcg,tpm-tis-mmio`, `TPM`, `TPM_TIS` | swtpm 0.10.2 behind QEMU's `tpm-tis` and `tpm-tis-device`; the host's `hashlib` | *runs*, not in Zephyr |
| A TPM's generator as an entropy source | none | `hermes,tpm-entropy`, `ENTROPY_TPM` | swtpm | *runs*, not in Zephyr |
| Measured boot by the bootloader | none | | | *absent* |

**The `ps2` class** is Zephyr's, method for method: `config` gives a port a callback for each byte that comes or takes
it away, `write` sends a byte, `read` takes one that came with no callback, and `enable_callback` and
`disable_callback` let the port's device send or hold it off. Zephyr's `ps2_read` has no timeout of its own; here one
that finds nothing waits a tenth of a second and says so. A byte that comes with no callback set is kept, sixteen of
them; a seventeenth is lost, and counted, and what's kept is still what the device said, as far as it goes. A callback
set later has them first, so a key pressed while its driver was starting isn't half lost. One thing is added:
`damaged`, how many of the port's bytes were thrown away as damaged, by which a callback knows there's a hole.

*One byte at a time, in order.* A byte's taken from the controller with it held and handed to its callback with it let
go of, so that a callback can write to a port. Between the two an interrupt could take the next byte and hand it over
first, or call the callback inside itself: a key's `1c f0 1c` heard as `1c 1c f0` leaves the key down and releases
whatever's pressed next. So handing over is a turn that one caller has at a time, given up under the same lock that
finds nothing left: whoever comes meanwhile takes nothing, and the one whose turn it is looks again after each byte. A
thread can have the turn, reading the other port, so interrupts stay masked until it's done, or anything more urgent
could keep a keyboard waiting on it. A callback that reads a port gets what was already waiting there for a reader, and
is otherwise told it's busy: nothing's taken from the controller until it returns, so it'd wait its tenth of a second
with interrupts masked for nothing. *Runs:* `tests/drivers/ps2:ports` has a thread take a key's first byte with the
keyboard's line off, turns it on from inside the callback, and raises another interrupt there, which mustn't come. The
interrupt between the taking and the handing over is *model*: masked, it can't happen on one CPU.

**The 8042.** Zephyr has the class and three embedded controllers under it, and no driver for the PC's own, so this
one is from the controller's documentation, named as Zephyr names its (`PS2_I8042`). Starting it is the dance every
PC operating system does: both ports held off; what's in the output buffer thrown away; the configuration byte read
and written back with both interrupts off and translation off, so that a keyboard's set 2 arrives as set 2; the
controller's self-test, which must answer 0x55; the configuration written again and the buffer thrown away again, as
some controllers put their configuration back when they test themselves, which lets both devices talk into the
answers that follow; the second port let go and the configuration read, which says whether there is one; each port's
own test. The ports stay held off until each is asked for. A byte is the first port's or the second's by bit 5 of
the status read with it, whichever line interrupted, as one handler may find the other's byte; one whose status says
parity or timeout is counted and dropped. Nothing is ever written while the input buffer is full, each write waiting
for it, with a time; a byte to the second port goes behind 0xd4. All that waiting is spinning with interrupts masked,
as a command and its argument are two writes: on hardware that answers it's microseconds, on a controller that doesn't
it's up to 20 ms for a write or a change of who may send, and up to a second, once, for starting it.

On it, **a keyboard** (reset, self-test, set 2 asked for and read back, scanning on; set 2 decoded with its 0xe0 and
0xf0 prefixes, Print Screen's make-believe shifts passed over, Pause's eight bytes taken as one key that never comes
up) and **a mouse** (reset, the IntelliMouse knock of sample rates 200, 100, 80, its ID read to see whether it has a
wheel, reporting on; packets of three or four bytes, found again by bit 3 of the first if the stream's joined part way,
an overflowed one dropped whole). Bit 3 can be set in a movement's byte too, so alone it can take a while to find a
packet's start again, with every movement meanwhile wrong: a byte the port says was damaged ends the packet it was in,
as it does a key's code, and so does half a second in the middle of one, which is Linux's time for it. What answers a
reset without a mouse's ID isn't started as a mouse. Both are devices of the input subsystem, with Linux's codes, as the
virtio ones are (§7.45).

*Against QEMU:* `tests/drivers/ps2:input` presses keys from QEMU's monitor, as a person at its console would, and
moves, clicks and scrolls the mouse by QMP's `input-send-event`, on `qemu_x86_64` and `qemu_x86`: the test image asks
the runner for each over the bench (§7.14) and takes the events from the input queue, which only the two interrupts
fill. `tests/drivers/ps2:ports` has nothing of Hermes's on the ports and speaks to QEMU's keyboard and mouse through
the class alone. A mouse's packet left unfinished is run there too, its first byte put in the controller's output buffer
by command 0xd3. *Model:* a controller that resets its configuration at self-test, has one port, fails a port's
test, never answers or never takes a byte, a keyboard held down through all of it, a byte damaged on the wire, and
something other than a mouse on the mouse's port; QEMU's does none of that.

**AHCI.** Not in Zephyr: it has NVMe, SDHC, virtio-blk and flash disks, and no AHCI or ATA driver, so the names
(`AHCI`, `AHCI_REQUEST_TIMEOUT`, `hermes,ahci-pci`) are this tree's. `q35` has the ICH9's controller built in at
00:1f.2; the driver finds it by its class (01 06 01, which every AHCI controller has), places its ABAR, the sixth
region, where the devicetree says, and sends its interrupt by MSI to the local APIC, as the xHCI and NVMe drivers do
on `q35`, where no PCI line reaches the I/O APIC; or with `interrupt-mode = "none"` looks for each command's end.
The controller is reset and taken out of legacy mode, and each port it has given a command list and a place for
received FISes, FIS receive turned on before the port's started and the device waited on to stop being busy, which
is the order the specification insists on and the model refuses to be done out of. The controller's reset takes each
link down, and a device has 10 ms to bring it up again, so a port with nothing on its link is looked at for 50 ms before
it's taken for empty; and once the link's up the error register is cleared, as the device's first FIS isn't taken while
it says the link has changed. Both are *model*: QEMU's link is up at once. A port's signature says what's on
it; a disk is asked by Identify Device for its size, its sector size and whether it has 48-bit addresses, and a
packet device (a CD-ROM drive) or a disk of 4096-byte sectors is listed and never sent a command.

One command is outstanding at a time, on the whole controller, through one command table and one buffer of 64 KiB:
Read DMA Ext, Write DMA Ext and Flush Cache Ext, a longer transfer as several commands. NCQ wasn't cheap, and
isn't here: with one command at a time it would queue nothing, and its completions come by another FIS and another
register. A disk says how deep its queue is, and that's reported and not used. A command is done when the
controller clears its bit in CI, failed when the port's interrupt status says so first, and wrong if the byte count
the controller wrote back isn't what was asked.

*Timeouts and who owns the buffer*, as §7.68's review asked of NVMe. A command given up on still has the command table
and the buffer: a read that arrived late would land on the next write's data, which would then reach the disk as a
success. AHCI has a way to take them back that NVMe hasn't short of a reset: the port's ST is cleared and its CR waited
on, after which the controller should touch nothing of that port's. So a command that times out, or fails, has its port
stopped and started before anything else is sent. Between the two the device may have to be reset by its link, a
COMRESET of at least a millisecond and then its first FIS waited for again: a port mustn't be started with its device
busy, so whenever its status says it is, and always when a command was given up on, as the device still has that one.
QEMU shows why always: its status doesn't say busy, and stopping the port doesn't stop the transfer, which lands in the
buffer whenever the disk's done. A device that doesn't come back has only its own port down, stopped, so the buffer
isn't its; it's reset again for each command it's asked for. A port that won't stop (CR never clears) still owns the
table and the buffer, and as they're every port's, nothing more is sent to any port, and not a byte of either is
written, until a later attempt finds it stopped or the controller's started again, which resets it. The specification
would have a COMRESET tried on it too; that's *absent*. An interface error the controller says it went on from isn't a
failure. *Runs:* `tests/storage:ahci_timeout` has QEMU's throttling, by QMP, hold a read for longer than its second,
and the driver's clock give it up and the next read be right. A port that won't stop, a device that says it's busy and
one that doesn't come back are *model* only.

*Against QEMU:* `tests/storage:ahci` and `:ahci_polled` on `qemu_x86_64`, with a disk on port 0 that the host's
`mkfs.fat` made and mtools put a file on, a `null-co` disk on port 1 and an empty CD-ROM drive on port 2. The image
reads the host's file, writes its own, a directory of thirty and a file of 300 KiB, and transfers of every size round
the buffer's 128 sectors; afterwards the host's mtools reads what was written and `fsck.fat` checks the filesystem. A
wait is checked to have been ended by the interrupt and not by its tick running out, and in the polled test to have had
no interrupt at all; which of the two a target is comes from its devicetree, so an MSI that couldn't be set up, for
which the driver makes do with looking, fails the test. Hot-plug, port multipliers, ATAPI, power management, several
commands at once and anything but 512-byte sectors are *absent*.

**A TPM 2.0.** Not in Zephyr, which has no TPM driver and no TPM class; the shape and the names (`TPM`, `TPM_TIS`,
`tcg,tpm-tis-mmio`, Linux's compatible for the same thing) are this tree's. Two layers. `hermes_kcore::tpm` is the
TPM's commands, from part 3 of the Library specification, over anything that carries a command and its response:
Startup, Shutdown, GetCapability for the manufacturer, GetRandom, and PCR_Extend and PCR_Read in the SHA-256 bank
with the empty password's session. A response's tag, its length against what the transport carried, and every
length inside it are checked, and nothing's taken from one that's wrong anywhere: a TPM sits on a bus that can be
tapped. `hermes_kcore::tpm::tis` is the PC Client's FIFO interface, locality 0, polled: the locality asked for and
waited on, `commandReady`, the command's bytes by `burstCount`, `Expect` checked to be set before the last byte
and clear after it (the TPM agreeing how long the command is), `tpmGo`, `dataAvail`, a header that says how long
the response is, `dataAvail` checked clear after its last byte, and `commandReady` again. Anything out of that
order, or a wait that runs out (`TPM_TIS_TIMEOUT_MS`, each wait its own), ends with `commandReady`, which is also
how the interface cancels a command that's still running, so the next starts from a known state. Commands and
responses are copied through the FIFO, so there's no buffer for a late response to land in. The waiting is spinning, for
up to that long at each step, so an interrupt handler is told the TPM's busy whether or not it is, and so's one that
asks the entropy device under it.

The device's `init` takes the locality and sends Startup of a cleared state. Firmware may have sent it already, and
then the TPM answers TPM_RC_INITIALIZE, which is no failure. That isn't hypothetical: on `q35` SeaBIOS finds the TPM
first, starts it and measures itself into PCRs 0 to 7, so every run of the test there goes that way, and on Arm's
`virt`, where nothing runs first, the Startup is the driver's own. That path *runs* only for as long as QEMU's SeaBIOS
does this, so the driver says which it was (`started_by_firmware`) and the test holds it to yes on `q35` and no on
`virt`: a SeaBIOS built without its TPM support would fail there, and not leave the path untested. A child node,
`hermes,tpm-entropy`, is the TPM's generator as an entropy device (`ENTROPY_TPM`), GetRandom as many times as fills the
buffer. `hermes::tpm::measure` extends a PCR with the SHA-256 of some data, and `replay` works out what a PCR should
hold from the digests in order.

*Against swtpm.* `tests/drivers/tpm:tis` on `qemu_x86_64` (QEMU's `tpm-tis`, at 0xfed40000) and `:tis_device` on
`qemu_arm64` (`tpm-tis-device`, the first thing on `virt`'s platform bus, at 0xc000000), both with `-tpmdev emulator`,
behind which is swtpm, run by the test's peer on the host (`tools/tpm_peer/swtpm_peer.py`). The image finds the TPM and
its manufacturer, takes random bytes from it directly and as an entropy device, measures two texts into PCR 10 and
holds the PCR against its own replay, reads the PCRs a TPM starts at all ones (17 to 22, which nothing here could make
up), is refused PCR 17 by TPM_RC_LOCALITY, and ends with Shutdown(STATE). A handler that asks for random bytes on the
way is turned away, and a second driver, given memory laid out as an interface that's stopped dead, gives up on it in
no less than its time. The Shutdown has swtpm keep its PCRs. When QEMU has gone, the peer starts swtpm again on the
same state and speaks to it directly: Startup(STATE), PCR_Read of PCR 10, and the value held against
`SHA-256(SHA-256(zeros ‖ SHA-256(first)) ‖ SHA-256(second))` worked out with Python's `hashlib` from the texts the
build gave it. So the image's SHA-256, its PCR_Extend and the order it measured in are checked by something that shares
no code with it; three of the mutations (another text, another order, no Shutdown) are caught by the peer and by
nothing in the image. *Model:* burst counts from 1 to 4096, a TPM that never gives the locality, never finishes,
disagrees about a command's length, or answers with a response longer, shorter or other than it says; swtpm does none
of that. QEMU's interface is laxer than the specification in one place the model isn't: it goes from a finished command
straight to Ready, so a command begun without `commandReady` works on it.

**Measured boot is absent**, and what's here is its two ends without the middle. The bootloader (§7.38) already
has the SHA-256 of the image it's about to start, and extending a PCR with it would be a few lines; but its tests
are scenarios of boots run by `boot_bench.py` against a board's flash, which has no way to put a TPM's backend
behind QEMU or to ask swtpm afterwards, and a measurement nothing checks isn't one. Sessions, sealing, NV indices,
the event log, the CRB interface, TPMs on SPI and I2C, localities other than 0 and the interface's interrupt are
*absent* too.

**Costs nothing where it's off.** All three are nodes with `status = "disabled"` in the boards that have them, so
no image has any of it unless an overlay asks: `PS2_I8042`, `AHCI`, `TPM_TIS` and the rest depend on their nodes
being on. `PS2`, which Zephyr leaves to the application to turn on, is on by default where the controller's node is.

**Mutations:** `ci/mutation_test.py extras:`, 184 of them: 64 for the 8042, keyboard and mouse, 68 for AHCI, 52 for
the TPM and the TIS, each against the model, QEMU, or both.

### 7.82 What was claimed, made true

A sweep of what this and ZEPHYR_PORT.md said against what the tree did, in five parts: text that was out of date, symbols
nothing read, code no image had, defects left open, and labels of *runs* whose other end was written by the same hand. It
adds little; what it found is below. Where something hasn't been shown it says so.

**Symbols.** `MODEM_PIPE` is what `hermes::modem::pipe` is built by, and its users select it. `UDC_DRIVER` was set by hand
in every configuration and read by nothing, and is gone: there's a symbol for each of the two controllers. `BT_MESH_PB_ADV` was always on and is gone, as
PB-ADV is the only bearer there is. `THREAD_LOCAL_STORAGE` meant something other than Zephyr's and is
`THREAD_LOCAL_VALUES`.

**In an image at last.**

- *LoRaWAN's windows*, `hermes::lorawan`, on three boards (`tests/lorawan`, §7.79). Any frame in RX1 closed RX2, another
  device's too, which LoRaWAN 1.0.3 §3.3.3 has only for a frame of the device's own. `send` now also says whether the
  uplink was acknowledged and whether the downlink wants to be. A window is open for eight symbols of its data rate's: at
  SF12 the 100 ms there were are three, and a radio takes about five to find a preamble. The far end calls a window too
  short for that a defect, and one that wasn't opened for something sent, but not one that a slow host made late. MAC
  commands on port 0 are done and no longer handed to the application as a payload. Still *model*: the radio is lines on a
  UART.
- *`smf`'s parent states and `bitarray`*, in `tests/kernel/objects:libs`. ZEPHYR_PORT.md had `bitarray` as `hermes`'s, and
  it couldn't be reached from there: only `kcore::mem_blocks` had it.
- *`usbd status` and `ivshmem`*, the two shell commands only lint had built, typed at an image. `usbd status` had a line
  for the counts of usbredir's controller, which no image can have, as that UART's interrupts and the shell's console
  input exclude each other; the line is gone.
- *Mesh's Publication Set, Beacon Set and Health period*, on the host, *model*. Publishing couldn't be ended without a key:
  Publication Set to the unassigned address (4.2.2.1) was refused if its other field named one the node hadn't. And its
  status repeated what was asked for, and it took a key the model wasn't bound to. Now it's as Zephyr's `cfg_srv.c`
  answers: what's set, zeros where nothing is or on an error, and an error for a key that isn't bound, a friend's
  credentials, a period, and configuration's own models. A TTL there isn't goes unanswered.
- *NVMe's test* wrote a pattern whose seed only reached the lowest byte of a word, and kept the highest: blocks that were to
  differ were the same, so one written over another would have passed. The same lines were in five other storage tests.
  And it took whatever interrupt mode the driver ended in; it now asserts the one its devicetree asked for.

**Defects.**

- *The i.MX UART's asynchronous API* lost a long line (§7.78) because of what an overrun was taken for. URXD's OVRRUN
  marks the last place of a full FIFO, whether or not anything was lost; USR2's ORE says that something was. The driver
  took the first for the second and gave up receiving on a FIFO that was merely full. An overrun is both. `async_api`,
  `tests/rtio:uart` and `samples/serial_rtio` run on the board, as on the other 29 with the interrupt-driven API. No test
  shows a real overrun there: QEMU's model never sets ORE for data that's come, so that one is still reported is *read,
  not run*.
- *`testusb`'s test 24* queues writes and takes two back, and hung. The device has taken every packet by then, and Linux's
  own log has it wait for the writes behind the two for ever: it stops the endpoint to take one out, and QEMU 10.1.5's
  xHCI, which has read the whole queue ahead, drops all of it, says where the first was, and goes on past the rest. (QEMU's
  source has a FIXME there, that data might be lost.) Nothing here can put that right, and on QEMU's EHCI the test
  passes: `tests/usbd:linux_testusb_unlink`.
- *A user fault that ends its thread in two holds of the lock* was a mutation nothing caught, as what it removes isn't
  needed: whoever would start or reap the thread, on another CPU, or on Cortex-M in an interrupt that comes before the
  switch, finds by `still_leaving` that it's on its stack still. So the outer hold is gone, and its mutation with it: the
  one of `still_leaving` is `smp:`'s, and `tests/smp` catches it.
- *An interrupt could start again the thread it had come in on*, on the stack it was about to go back to, as `still_leaving`
  asked only of other CPUs, and with one CPU of none. `Thread::kill` and `start` in one handler did it anywhere, and on
  Cortex-M a handler that only starts what has finished did, if it came between a user thread's fault, or a thread's own
  end, and PendSV, which then saved registers the user thread had chosen over the pc and xPSR the new one was to start
  with, in privileged mode. An ended thread is now on its stack until its CPU has switched away, whoever asks (§7.25).
  `tests/user:user_restart` has both, with an interrupt raised in the middle of each fault, `user_restart_refused` the handler
  that can't wait, and `tests/kernel/threads` a thread that ends with an interrupt pending.
- *Two of §7.80's shootdowns.* RISC-V lets a hart remember that a page was absent, so a new mapping is now told to the
  others there, once for each call. And a `map_phys` that runs out of tables half way tells them once of what it takes
  back. With demand paging a new page is still told to nobody, as a hart that's behind faults and is put right, except where
  a fault is the end: `MapFlags::LOCK`, which `map_stack` is, tells the others once on RISC-V, and `pin` tells them
  everywhere, as another CPU can also have the page from before it was first written to. A user's buffer that a system
  call writes to with interrupts masked is forgotten by the CPU that does it. *Model:* QEMU's TLB keeps no absent entries,
  walks the tables again before it reports a fault, and nobody uses the address, so `tests/mm:shootdowns` and
  `shootdowns_paging` count the requests each CPU was sent, and that's all they show. The user's buffer is *read, not run*.

**Strangers.** Each of these ran against a peer in `tools/` written for the test from the same documents by the same
hand. Now it runs against someone else's as well. Python's are pinned in `third_party/python/requirements.txt` by the
hashes of wheels alone, as a source archive's `setup.py` would run here; the archives' hashes were there too, and
`requirements_test` finds one that's back. Those that aren't fetched are the host's: README.md lists its packages.
A test that hasn't its dnsmasq, chronyd, pppd or Linux kernel says `SKIP:` and which, and passes, so a run where that
would be taken for a pass, `ci/test.sh` among them, sets `HERMES_NO_SKIP=1` and has it fail. The container's list of
packages hasn't been built with, nor has a test run in one: the newest kernel being booted there has a host test alone.

| What | Against | What it found |
|---|---|---|
| DNS, and the DHCPv4 client | dnsmasq, `tests/net:dns_stranger` | Nothing |
| SNTP | chronyd, `tests/net:sntp_stranger` | Nothing |
| MQTT 3.1.1 | amqtt's broker and client, `tests/net:mqtt_stranger` | Messages thrown away |
| CoAP | aiocoap's server, `tests/net:coap_stranger` | A block taken for the whole |
| WebSocket | `websockets`, `tests/net:websocket_stranger` | The rest of a text message called bytes; two closes |
| PPP | pppd and `ppp_async` in §7.77's Linux machine, `tests/cellular:linux_ppp_*` | The far end's MRU not told to the stack |
| Modbus RTU | pymodbus's client and server on a pseudo-terminal, `tests/modbus:rtu_*` | There was nothing to run |
| MCUmgr by UDP and the console | smpclient, `tests/boot:smpclient_*`, `tests/net:mcumgr_stranger` | A setting's `max_size` never answered |
| CDC ACM, HID, mass storage devices | Linux's `cdc_acm`, `usbhid` and `hid-generic`, `usb-storage` and `vfat`, `tests/usbd:linux_{acm,hid,msc}` | A disk no big read or write got through |

- *MQTT.* A message that came while the client waited for an acknowledgment of its own was acknowledged and dropped,
  which is at-least-once broken. It now stays in the buffer, unacknowledged, until `receive` hands it over. If the
  buffer fills with them while something's being waited for, the oldest is let go, unacknowledged, and `missed` counts it.
  It's gone then: a broker doesn't send it again on that connection, where it stays one of those in flight, and sessions
  are clean. And a message whose acknowledgment couldn't be written in time was taken out of the buffer and never
  reported. The message is now handed over, and the acknowledgment goes when it can. A message at QoS 2, which the client
  never asks for, was acknowledged as if at QoS 1, and is a protocol error.
- *CoAP.* aiocoap sends the first kilobyte of a longer body with Block2, whose odd number says that whoever doesn't
  understand it is to reject the answer (RFC 7252 §5.4.1). The client passed over every option and returned the kilobyte
  as all there was. Now it's `RequestError::Option`, with the option's number and the answer's code, so that a 4.13 with
  Block1, a request too long for the server, isn't taken for an answer too long for this end. A Block2 that says it's the
  first block and the last is the whole answer. Block-wise transfer itself is still *absent*.
- *WebSocket.* The continuations of a text message were reported as bytes; and a client that had said it was closing
  answered the server's answer with a second close. The first showed against `websockets`; the second was found by reading,
  and our own peer now looks for it. A server that closes first was answered, and then answered again by `close`, and
  data could still be sent: it's said once, and what's sent after is refused. While this end waits for its own close to be
  answered it goes on answering pings, as RFC 6455 §5.5.2 has it.
- *A packet that time runs out on part way*, found by reading. MQTT's client and WebSocket's put the next one after what
  had gone of it, which the other end takes for the rest. What's left is now kept, and goes before anything else, and
  answers this end owes, such as a pong or a close, are put behind it once each (`net::stream::Outgoing`). What's come is
  read meanwhile: the other end can be the one that's waiting, for what it's said to be read. `TlsStream` kept its rest,
  but wouldn't read until it had gone, so two ends that both had more to say than TCP takes stood still until time ran
  out, each time. While there's something still to go, a read looks every 20 ms for room for it. HTTP/2's client began a
  frame again if a `finish` that had timed out was called again. A Modbus TCP client whose request got no answer took
  that, when it came, for the next one's, so there is no next one: it's to connect again. `tests/net:mqtt_stream`,
  `websocket_stream` and `http2_stream` have a stream that stops where it's told to, and `tls_stream` has both ends on
  loopback, with one of them not reading.
- *PPP.* pppd asked for no more than 576 bytes at a time. LCP agreed, and the stack went on sending 1500, which the link
  dropped. The interface's MTU now follows the far end's MRU. That stopped at 576 at first, or 1280 with IPv6 built in,
  though this link has no IPV6CP and carries only IPv4: now it goes as low as LCP does, 128, and pppd asks for 296.
  The first runs stopped dead part way, every one of them on arm64 with others beside it, and that was the test's: QEMU's
  PL011 waits inside the guest's write for its socket to have room, and the relay between the two machines (§7.64's
  `usbredir_peer.py`) waited for that QEMU to read. It no longer waits for either.
- *Modbus RTU* was frames and a CRC with nothing to put them on a line. `hermes::modbus_serial::Line` (`MODBUS_SERIAL`) is a
  unit that answers, and one that asks, over any pipe: frames end at three and a half characters' quiet. The tests say
  300 baud, for that quiet, 128 ms, to be longer than a busy host's pauses. A line that's never quiet, which pymodbus
  doesn't make and a pipe in the client's test does, is given up on at the caller's deadline. A request waits for the
  quiet as well, from when the last one sent has gone, which matters when that was to every unit and nobody answers. A
  pipe doesn't say when its last byte is on the wire, so it's taken to have sent none by the time the write returns, which
  is twice what a UART needs. Another unit's answer is passed over, and the one asked waited for. QEMU's line has no
  speed, and pymodbus tells frames by what's in them, so those three are seen on a pipe of the test's own, which
  keeps when each frame was given to it: *model*, and nobody has looked at the gap on a wire. A 16550 keeps up to eight
  characters to itself, longer than the quiet below 57600 baud, so with this built it interrupts for each
  (`UART_NS16550_RX_EACH`), as `tests/modbus:each_byte` reads from QEMU's. The PL011's FIFO is off, and the CMSDK UART has none.
  ASCII mode, RS-485's driver enable and the serial-only functions are *absent*.
- *MCUmgr.* A client that asks for more of a setting than there can be is told how much that is, by `max_size` in the
  answer, as Zephyr documents and smpclient reads. It wasn't said. smpclient took everything else as it was: uploads,
  tests, confirms, hashes, statistics and the shell, though all of it is answered with SMP 1's `rc` (§7.76).
- *Mass storage.* Linux reads and writes up to 240 blocks of a disk at a time, and usbredir's controller had room for 32:
  a longer write was refused and a longer read ended in an error, and Linux reset the device until it gave the disk up. The
  host stack, the only one to have used it, asks for 16. `UDC_USBREDIR_BUFFER_SIZE` is by default what Linux needs
  where there's a disk. The device's own code was right, and so was all of CDC ACM and HID.
- *TCP, read and not run*, while looking for PPP's stop: an ACK on a segment outside the receive window is passed over
  with the segment, where RFC 9293 §3.10.7.4 would have it taken when the window is shut. The other end's next ACK makes
  it good, so it costs time and not data. It's as it was.
- *What the strangers do that they shouldn't*, which the tests allow for by name: amqtt 0.12.2 sends whoever connects
  what's kept for anyone's subscription, before they've asked, and passes messages on at the subscriber's QoS and not the
  lower of the two; pymodbus 3.16.2's server answers for units it hasn't got, and its client says nothing of answers it
  didn't ask for, so the peer counts the bytes on the line itself.

**Mutations:** `ci/mutation_test.py sweep:`, 73 of them: 6 for a thread that's ended and still on its stack, 7 for
LoRaWAN, 7 for mesh, 6 for the shootdowns, 14 for Modbus, 5 for MQTT, 10 for WebSocket, 4 for what those two share, 5 for
CoAP, 2 for TLS, 2 for PPP, and 1 each for HTTP/2, MCUmgr, the i.MX UART, a disk's transfers and the relay. `user-smp:` has
lost the one nothing caught.

## 8. Physical boards

None yet. The nearest are the real boards of §7.47, §7.62 and §7.78, built for the boards themselves and run on Renode's models of their SoCs and QEMU's of whole boards.

## 9. The `native_sim` simulator

`native_sim` is a real `Arch` implementation, which also proves the port path, and runs the full
kernel as a host process:

- Context switch uses the same hand-written stack swap as a real port, with thin asm for
  x86_64 and aarch64 Linux hosts.
- **Time is virtual.** It advances only when every thread is idle, jumping to the next timeout,
  so a test that sleeps for an hour takes microseconds.
- **Interrupts are injected at defined preemption points** (`irq_unlock`, idle, explicit test
  calls) from a queue, not from signals.
- **A seeded PRNG** can inject them at any of those points to explore interleavings. A failing
  test prints its seed, and `--test_env=HERMES_SIM_SEED=<n>` replays the exact run.

**Limitation:** because interrupts arrive only at preemption points, the simulator cannot find
a bug caused by a missing `irq_lock` around a critical section. QEMU with randomized timer
interrupts and repeat runs (§11) covers that gap, though only probabilistically.

## 10. Test architecture

### 10.1 Levels

| Level | What | Runs on | Speed | Catches |
|---|---|---|---|---|
| **L0** | `kcore` unit, property and conformance; Python tool tests (golden files) | Host | ms | Algorithm errors, state machine errors, generator errors |
| **L0+** | `cargo-fuzz` over `kcore` operation sequences (needs a nightly toolchain, CI only) | Host | min | Panics and broken invariants that `proptest` missed |
| **L1** | Full kernel on `native_sim` | Host | ms–s | Kernel semantics, integration, interleavings at preemption points |
| **L2** | Same tests under QEMU on five boards | QEMU | s | Asm, context switch, real controllers, boot, linker layout |
| **L3** | Same tests on physical boards | Lab | min | Timing and silicon. Out of scope until there are boards. |

The same test source runs at L1, L2 and L3, so most tests list `boards = ALL_QEMU_BOARDS +
["native_sim"]`.

### 10.2 Writing tests

Stable Rust has no `custom_test_frameworks`, so `#[ktest]` registers each test in a linker
section and `ktest_main!()` iterates over it:

```rust
#![no_std] #![no_main]
use hermes::test::*;

#[ktest]
fn higher_priority_preempts() {
    static RAN: AtomicBool = AtomicBool::new(false);
    thread!(HI, stack = 1024, priority = 1, || RAN.store(true, SeqCst));
    HI.start();
    assert!(RAN.load(SeqCst));
}

#[ktest(should_panic, timeout_ms = 500)]
fn double_unlock_panics() { /* ... */ }

ktest_main!();
```

Each case runs in a fresh thread where threads exist. The kernel objects it creates must be
reset by a per-suite `before_each`, since the image isn't rebooted between cases. Tests that
need a clean boot use one image each.

### 10.3 Output protocol

```
HERMES-TEST-BEGIN suite=sched_preempt cases=12
HERMES-CASE name=higher_priority_preempts result=PASS cycles=18234
HERMES-CASE name=mutex_pi result=FAIL file=mutex.rs line=88 msg="..."
HERMES-TEST-END passed=11 failed=1 skipped=0
```

### 10.4 Runner

`tools/qemu_runner` starts the emulator from the board registry and enforces the following:

**Passing requires all of these:**
- Exit code means success. The runner decodes each mechanism, such as `isa-debug-exit` where
  QEMU exits with `(value << 1) | 1`.
- `HERMES-TEST-END` is present with `failed=0`.
- The case count matches `cases=`.

**It also:**
- Enforces a wall-clock timeout and kills QEMU, dumping the last output and registers.
- Runs with `-icount` so runs are deterministic in guest time. Cycle counts become comparable
  between commits (§11.3). It runs a separate non-icount config in nightly, since icount hides
  some timing races.
- Writes `$XML_OUTPUT_FILE` as JUnit, so each case shows up individually in Bazel and CI.
- Finds QEMU through a Bazel toolchain, never through `PATH`.

**Meta-tests guard the harness itself.** `//tests/meta` contains deliberately bad images that
must be reported as failures: a failing case, a hang, a crash before output, exit success with
no end line, and a case count mismatch. A harness that quietly passes everything is the worst
failure a test system can have, and these catch it.

### 10.5 Arch conformance suite

`//tests/arch_conformance` is the definition of a working port:

| Test | Asserts |
|---|---|
| `context_regs` | Every callee-saved register survives a voluntary switch (asm fills them with patterns). |
| `preempt_regs` | **Every** register survives an asynchronous preemption, with an ISR clobbering all of them. |
| `stack_align` | ABI stack alignment at thread entry and in ISRs. |
| `irq_lock_nest` | Nested lock and unlock restore prior state; masked IRQs stay pending and fire on unlock. |
| `irq_all_lines` | Each configured line dispatches to the correct handler via `Controller::raise`. |
| `irq_preempt_exit` | An ISR that readies a higher-priority thread switches at ISR exit. |
| `irq_stack` | ISRs run on the IRQ stack, and a thread with a small stack survives a deep one. |
| `timer_monotonic` | Time never decreases; alarms fire no early and within a bound. |
| `thread_exit` | Entry return, abort and restart behave correctly. |
| `exception_report` | Illegal access produces a fatal report rather than a hang. |
| `exit_codes` | `Arch::exit` delivers both success and failure to the runner. |

Kernel semantic suites sit alongside it: `tests/kernel/{sched,sync,workq,timeout,irq,boot}`,
run against each scheduler and with `MULTITHREADING` on and off where it applies.

## 11. CI

Every CI step is a Bazel target, so a developer can reproduce it locally with the same command.
Workflow files only call Bazel. A pinned OCI image (`ci/Containerfile`) supplies QEMU and also
serves as the devcontainer, because emulator versions change guest-visible behaviour. The
pipeline assumes GitHub Actions, but nothing else depends on that.

### 11.1 Pipeline

| Stage | Trigger | Contents | Target time |
|---|---|---|---|
| **Fast** | Every push | `rustfmt` and `clippy` aspects, `buildifier`, `ruff`, L0, L1, and the samples, run on all their boards (§7.30) | < 5 min with cache |
| **Pre-merge** | PR / merge queue | Fast, plus L2 arch conformance and kernel suites on five boards, tiny config, size budgets, meta-tests | < 15 min |
| **Nightly** | Schedule | Fuzz, repeat runs of L2 without icount, seed sweep on L1, seeded randconfig | Hours |
| **Release** | Tag | Full matrix, plus L3 where available; publish size and latency report | - |

- **Matrix.** Parallelism comes from Bazel, or from CI shards generated from
  `boards/registry.bzl`. A registered board is automatically tested.
- **Caching.** A shared remote cache (`bazel-remote` or a hosted equivalent). Remote execution
  is optional and can come later because actions are sandboxed and QEMU is a declared toolchain.
- **Affected targets.** `target-determinator` narrows PR test runs once the suite is large
  enough to need it.
- **No retries.** `flaky = True` is banned by a lint. A test that fails intermittently is a
  kernel or test bug, and nightly repeat runs exist to find it.

### 11.2 Configuration coverage

Kconfig multiplies the configuration space, so coverage is chosen deliberately:

| Set | Contents | When |
|---|---|---|
| Profiles | `default`, `tiny` (no threads), `max` (everything, asserts on), one per scheduler | Pre-merge |
| Randconfig | Seeded random configs, build and run the smoke test; seed logged | Nightly, 50 per board |

A failing randconfig seed gets committed as a regression profile.

### 11.3 Non-functional gates

- **Size budgets:** `hermes_size_test` reads `.text`, `.data` and `.bss` from the ELF with
  pyelftools, and fails when a section exceeds `ci/size_budgets.toml`. Raising a budget is then
  a visible change in review.
- **Latency:** benchmarks for context switch, IRQ-to-thread, semaphore round trip and work
  submit-to-run. Under `-icount`, the counts are deterministic instruction-based numbers. They
  aren't real time, but they do reveal regressions. Pre-merge fails above a threshold, and
  results are stored per commit for trends. Built so far: `tests/timing:latency`, interrupt to handler and to
  thread, deadline to thread and periodic jitter, under `-icount` on every board but those with several CPUs,
  gated at a median of 2 ms (§7.31). Context switch, semaphore round trip and work submit aren't measured, and
  nothing stores results.
- **Unsafe report:** per-crate `unsafe` counts, held to an exact budget by `//tools/safety:repo_test` (§7.51);
  `kcore` stays at zero by `forbid`, but for an attribute in a macro it exports.
- **Coverage:** `ci/coverage.sh`, kcore's host tests against per-module thresholds (§7.51).

### 11.4 Host prerequisites

CI uses the container. Local development needs Bazelisk, plus either the container or the QEMU
system packages. On the machine used for this design, the local setup needs attention before L2
tests will run outside the container:

- Bazel/Bazelisk are not installed.
- `qemu-system-riscv*` is not installed.
- `/usr/local/sbin/qemu-system-arm` shadows the distro path and fails to start because
  `libsystemc-2.3.3.so` is missing.

The toolchain rule (§10.4) prevents these from affecting builds silently.

`tests/boot:imgtool_test` and `:imgtool_images_*` need MCUboot's imgtool for the host's `/usr/bin/python3`, with its
`cryptography`, `click` and `intelhex` (`pip install --user imgtool`), found where pip puts it or at
`HERMES_IMGTOOL_PATH`. Without it they fail, saying so (§7.38).

Renode (§7.47) needs nothing of the host: its portable package has its own .NET, Bazel fetches it, and the runner turns off
.NET's use of ICU. It does need `/dev/ptmx` and `/dev/pts`, for the console's pseudo-terminal, which Bazel's sandbox has.

C (§7.46) needs the host's clang, 18 or later, with `llvm-ar` and `llvm-objcopy`, found on `PATH` by
`build/toolchains/c/host_clang.bzl`, which fails the build without them rather than taking another compiler. What C
compiles to is that clang's, with its freestanding headers; Fedora 43's clang 21.1.8 is what's been run. No host libc,
crt files, compiler-rt or linker is used.

Core dump tests (§7.39, §7.54) need the host's GDB with the AArch64, Arm, RISC-V, i386 and x86_64 targets in it, as Fedora's
`gdb` has, and fail without it rather than pass with less checked.

## 12. Implementation plan

Each phase ends with a CI-enforced exit criterion. Architectures come in the order RV64, arm64,
Cortex-M, x86_64, RV32: RV64 is simplest, Cortex-M tests the PendSV variation of the switch
contract early, and x86_64 has the most complicated boot.

| Phase | Scope | Exit criterion |
|---|---|---|
| **0. Toolchain spike** | Bazel with no CC toolchain, `rust-lld`, the two unlisted triples (§6.1), `@cfg.args`, multi-board transition, QEMU exit on all boards | `bazel test //tests/smoke/...` prints hello and exits correctly on five boards in one invocation, in CI |
| **1. Config** | DTS and Kconfig pipelines, generated crates, linker generation, `menuconfig`, strict mode, CLI | Golden-file tests pass; `check-cfg` rejects a typo; a DTS change alters the image |
| **2. kcore + sim** | Schedulers, lists, timeouts, work FSM; `native_sim`; `#[ktest]`, runner, meta-tests | L0 and L1 running in CI; conformance runs against all three schedulers |
| **3. Interrupts + time** | IRQ core, controllers, timers, tickless, single-thread mode on RV64, arm64 | `irq_*`, `timer_*`, `exit_codes` pass; `tiny` profile boots |
| **4. Threads** | Context switch, preemption, stack checks, sync primitives on RV64, arm64, then Cortex-M | `context_regs` and `preempt_regs` pass; kernel suites pass on three boards |
| **5. Work queues** | System and user queues, delayable work | `tests/kernel/workq` passes on all boards, in both threading modes |
| **6. Remaining ports** | x86_64 (PVH, long mode, APIC), RV32 | Full arch conformance on five boards |
| **7. Hardening** | Nightly tier, randconfig, size and latency gates, docs | Two weeks of clean nightly runs |

## 13. Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| rules_rust's handling of unlisted triples or `@argfile` falls short | Medium | Medium | Found in Phase 0, before any kernel work. Fallbacks in §6.1. |
| Vendored Python tools (kconfiglib, dtlib) are effectively frozen | Low | Low | Language and format are stable. `edt.json` isolates dtlib. Kconfiglib is a small dependency and could be vendored. |
| Icount hides real timing races | Medium | Medium | Nightly non-icount repeats; L3 later. |
| Kernel rebuild cost across configs grows | Medium | Low | Shared profiles; remote cache. §5.6. |
| Compile-time `MAX_THREADS` wastes RAM on tiny targets | Low | Low | Table size is one Kconfig int; IDs narrow to `u8` under 256. |
| Safe `kcore` boundary leaks: shell grows unsafe logic | Medium | Medium | Review rule: decisions go in `kcore`, and the shell only applies them. The unsafe budget fails on any new site until it's recorded (§7.51). |
| Cortex-M's asynchronous PendSV breaks the switch contract | Low | High | Cortex-M in Phase 4, not last, so the contract can still change cheaply. |

## 14. Designed-in future work

| Feature | What v1 does to keep the door open | What will be needed |
|---|---|---|
| SMP | Done: see §7.25, user mode alongside it in §7.60, and `MM` and demand paging in §7.80 | Power management alongside it |
| FPU | Done: hard-float board variants of Cortex-M, Cortex-A, arm64, RISC-V and 32-bit x86 (§7.19 to §7.21, §7.55) | Xtensa and SPARC, whose targets here are soft-float |
| Scoped kernel objects | `'static` APIs stay valid | Additional scoped constructors |

## 15. Decisions recap

| Decision | Choice | Rejected alternative | Reason |
|---|---|---|---|
| Config resolution | Actions under a transition | Module extension generating repos | Multi-config in a single invocation, sandboxing |
| Optional code | `#![cfg]` in always-listed crates | `select()` on config | Analysis cannot read `.config` |
| Tool language | Python | Rust | Mature libs exist; no benefit to rewriting them |
| Kconfig engine | kconfiglib | Rust crates | Ships `menuconfig`; proven in Zephyr |
| DTS front end | Vendored edtlib + pcpp | `dtc`, or a custom parser | Zephyr bindings work as-is; no C compiler |
| Thread references | Integer IDs | Intrusive pointers | Lets `kcore` forbid `unsafe` and test on the host |
| Kernel objects | `'static` | Scoped with `Pin` | Avoids soundness traps in v1 |
| Scheduler dispatch | Monomorphized alias | `dyn` | Zero overhead; selection is static anyway |
| Float | Soft-float | Eager FP save | Smaller frames, simpler ISRs |
| Sim interrupts | Injected at preemption points | Async signals | Determinism and replayable seeds |
| Manifest | Bazel only | Cargo + Bazel | One source of truth; fuzz-only exception for `kcore` |

## 16. Implementation status

The test suite passed from a clean clone in the `ci/Containerfile` image when it was 2,617 targets. The
GitHub Actions workflow itself has not yet run on GitHub. Nothing has run on physical hardware.

| Phase (§12) | State |
|---|---|
| 0. Toolchain spike | Done |
| 1. Config | Done |
| 2. kcore + sim | Done |
| 3. Interrupts + time | Done |
| 4. Threads | Done |
| 5. Work queues | Done |
| 6. Remaining ports | Done |
| 7. Hardening | Partly: see "Not built yet" |
| Shared interrupts (§7.6) | Done |
| Dynamic memory (§7.7) | Done |
| Memory protection and user mode (§7.8) | Done |
| Loadable modules (§7.9) | Done |
| Storage and files (§7.10) | Done for what isn't tied to a SoC; see there |
| Synchronization (§7.11) | Done |
| Devices and power (§7.12) | Done, but Standby and SuspendToRam save nothing: see below |
| Logging and telemetry (§7.13) | Done |
| GPIO and buses (§7.14) | Done |
| Clocks and watchdogs (§7.15) | Done |
| Virtio (§7.16) | Done, by polling, but sound by interrupt (§7.34); no `virtio-console` |
| Audio and DSP (§7.34) | Done; capture only of silence on QEMU, and no DMIC |
| Shell, settings and NVS (§7.17) | Done |
| Services and libraries (§7.18) | Done |
| Libraries and thread controls (§7.29) | Done; compiler TLS and stack protectors need nightly Rust |
| Cryptography, TLS and signed modules (§7.37) | Done as listed there; no RSA or resumption, and nothing checked for timing |
| Bluetooth Mesh (§7.74) | Done on the advertising bearer against Zephyr v4.5's mesh; no IV Update, Friend, Low Power, GATT or persistence |
| TLS 1.2, DTLS 1.2, LwM2M and MCUmgr over DTLS (§7.69) | Done against OpenSSL and Leshan; no RSA, connection IDs, LwM2M certificate mode or bootstrap |
| Industrial networking (§7.42) | PTP and gPTP against `ptp4l`, OPC UA against asyncua, Modbus TCP against pymodbus, on four boards; software timestamps, one PTP port, one OPC UA session, SecurityPolicy None only |
| Cortex-M (§7.19), Cortex-A and R (§7.20) | Done |
| AArch64 variants (§7.21) | Done; no PAN |
| Caches (§7.22) | Done; QEMU has no cache contents, so correctness is shown on the `native_sim` model |
| Paging (§7.23) | Done on every MMU board; kernel-only API |
| DMA (§7.24) | Done; no peripheral pacing |
| Interrupt-driven I/O and RTIO (§7.32) | Done; no DMA under it, and no I2C controller here interrupts |

### Where the code differs from this document

| Design said | Code does | Why |
|---|---|---|
| `Arch::switch(from, to, key)` (§6.2) | `Arch::reschedule()`, which calls back into `hermes_pick_switch` | Cortex-M defers the switch to PendSV, and an interrupt can get in first, so a pair chosen in advance can be stale. The decision has to be made at the moment of the switch. |
| Proc macros: `#[ktest]`, `thread!`, `irq_connect!` (§3, §10.2) | `macro_rules!`, so `ktest! { fn name() { ... } }` | Enough for the job, and proc macros would need a host C linker for every board's build. |
| One driver crate per class (§3) | One `drivers` crate with a module per class | Crates would add nothing while every driver is compiled out by `cfg` anyway. |
| Handlers take an argument (§7.1) | `fn()`; handlers use statics directly | Everything is static, so an argument would only add casts. |
| Generic `Scheduler<const N>` (§7.3) | `Scheduler` with no parameter; each implementation carries its own capacity | The trait doesn't need `N`. |
| `proptest` (§7.3) | A seeded generator in `kcore`'s tests | Keeps `kcore` free of dependencies. Failures replay by seed, but aren't shrunk. |
| `sim` interrupts injected "at any preemption point" (§9) | Seeds inject early timer interrupts | Other sources fire only when raised. |
| Arm64 and x86_64 page tables generated from the devicetree (§5.4) | Built at boot from the devicetree and linker symbols | The boot assembly still holds a coarse map that lasts until then. |
| `CONFIG_TICKLESS` (§7.2) | `CONFIG_TICKLESS_KERNEL`, Zephyr's name | Every timer is one-shot now, so it's a choice: without it, the kernel asks for an interrupt each tick. §7.31. |
| `CONFIG_IRQ_NESTING`, `CONFIG_STACK_USAGE`, `CONFIG_WORK_WATCHDOG` (§7) | Not symbols | Nesting happens natively on Cortex-M and nowhere else, which a test now holds to (§7.1). `CONFIG_STACK_USAGE` isn't built; Zephyr's `WORKQUEUE_WORK_TIMEOUT` is what a work watchdog became (§7.70). |
| Single-threaded images hold no switch code (§7.5) | True except on Cortex-M | PendSV stays in the vector table with a stub `hermes_pick_switch`. |

### Findings worth keeping

- **Mutation testing changed the conformance suite.** A dropped register restore passed
  whenever the compiler didn't use that register in a handler. An interrupt hook
  (`CONFIG_IRQ_TEST_HOOK`) now clobbers every caller-saved register, and each mutation tried
  since is caught.
- **Repeated runs under load found real problems.** One was a kernel ordering bug that only
  occurs when the switch is deferred; the other was a test that could fail to test anything.
  The nightly job exists to keep finding these.
- **A clean container found what a developer machine hid**: a missing `libstdc++`.

Beyond those targets, `ci/config_matrix.sh` runs them with features turned off, and
`ci/mutation_test.py` breaks each of over 3,100 protections and behaviours, one at a time, and checks that a test fails.

### What the merged paging and DMA work found

Each of these passed every test on its own branch, and only showed up in the full lint and matrix on the merged tree.

- **A fresh time slice paid for the time before it.** Slices were charged the ticks since the last alarm, not since
  the switch, so a thread switched in just before an alarm lost the CPU at once. One failure in a 91-line matrix
  run, and none in 400 repeats: it was found by reading the code from `1324`, and `tests/kernel/threads/slice.rs` now
  holds it, with a mutation.
- **The SiFive UART loses its last 8 bytes when the machine stops**, about 1 run in 100. QEMU's model sends on a timer,
  and neither the watermark nor a wait was enough under load, so `Uart::drain` queues blank lines behind them.
  Tests that call `Cpu::exit` or `Cpu::reset` themselves must drain first.
- **SysTick's pending flag has no test of its own.** Going backwards is caught, by masking for three ticks. But reading
  the flag only helps a reading be right by a whole period, and QEMU sets it late, so no test can tell. Since §7.31 the
  clock reads `COUNTFLAG` and the counter instead, and what QEMU does with them is modelled in `kcore::clock`'s tests.
- **`qemu_cortex_m0` can't link with a shell or logging, and `qemu_cortex_r52` can't wait for console input.** The
  matrix now leaves those out by tag, rather than a run stopping at a link error.

### What the new features found

- **Mutation testing keeps paying.** It showed that "run from data" tests jumped to zeros, which fault
  whether or not no-execute works on most CPUs, and that nothing tested a reply buffer the caller
  can read but not write. Both tests were then fixed.
- **Reading the system calls as an attacker** found: a huge sleep value overflowing a deadline; a long
  console write holding off interrupts throughout; repeated lookups using up handles; and on Cortex-M,
  an `svc` with a bad stack left pending, to run after the fault that should have ended it.
- **A section nobody named broke x86_64** when the heap arrived: the GOT from precompiled `core` was an
  orphan, placed after the stacks, right at the start of the heap.

### What the second round of work found

- **The compiler could move memory accesses out of critical sections.** `irq_lock` and its kin were
  marked `nomem` on arm64 and Cortex-M, and in part on x86_64. Polled waits hung forever on the
  first two, and only a test that really waited showed it.
- **Priority inheritance missed waiters.** A blocked thread that inherited priority kept its old place
  in its wait list, so the wrong waiter could wake next.
- **`Thread::kill` could leave a lock held for good**, once a system call could hold a mutex across a block.
- **Power-loss testing found a recovery bug in NVS** that takes two cuts in a row to appear.
- **Harness holes.** An image expected to fail passed if any problem matched, so one that lost its log
  still counted as failing as planned, and panic-flush tests couldn't see a missing flush.
- **Merging found what no one branch could.** The simulator's clocks took the line its stdin uses, and
  session scripts assumed the console was the first device.
- **The 16550's FIFO was never in use.** Its trigger was left at one byte, so each byte was an interrupt,
  and the test that said otherwise passed because one interrupt in 213 happened to carry two. It failed
  about one run in thirty, when none did.
- **A timing test hid a backwards clock.** Cortex-M's cycle count could go back under load, which looked
  like a host stall until the test could tell the two apart.
- **Two branches had each written an IOAPIC driver, and both ran.** Mutation testing found it, as neither
  one's unmask made any difference.
- **Load exposes tests and limits.** A virtio limit of about a second of polling was close to what a
  busy host can stall QEMU's I/O thread for, and one test asserted a random byte wasn't zero. Tests
  with 30-second limits can still fail at very high load, so CI shouldn't run them oversubscribed.

### Limits of synchronization

- `hermes_user::Mutex` has no owner: a holder that dies leaves it locked, for waiters to time out of, and
  there's no priority inheritance for it. It isn't recursive.
- A message, semaphore unit or consumed event handed to a thread killed before it returns to user mode is
  lost. Futex wakes pass to the next waiter.
- `RwLock` has no priority inheritance, steady writers can starve readers, and reading twice can deadlock
  against a waiting writer. Mutexes held by a kernel thread that exits are never released. A cycle of
  mutexes deadlocks undetected. A `Timer` callback runs with the kernel lock held, and pipe writes from
  several threads can interleave.
- `SCHED_FIFO` is unverified for the new primitives: their tests assume a woken urgent thread preempts.

### Limits of devices and power

- **Standby and SuspendToRam do what SuspendToIdle does.** Nothing saves CPU state or RAM, and their
  residency numbers are placeholders. Real states need a port hook that doesn't exist yet. Soft-off is
  real on each board, except that on Cortex-M it's a semihosting exit.
- Tickless sleep is real (§7.31): an idle second is two to four timer interrupts on every board. But residency
  numbers are still placeholders, as above.
- Device suspend and resume run with interrupts masked, unmeasured. Without threads, only `time::sleep` goes
  through the policy.
- `boot::reason()` comes from retained RAM alone, as no machine here has a cause register. It can't tell a
  power cycle from a reset that loses RAM, and a watchdog bite during a retained write reads as cold.
- A device's init level isn't checked against its domain's. `power-domains` takes one entry only.
- `CPU_RESETS_*` in `build/registry.bzl` were measured on QEMU 10.1.5, so an upgrade could fail reset tests.

### Limits of logging and telemetry

- Anything spinning above the log thread, a user thread included, stops delivery. Messages then overflow and
  are counted. The rate limit covers `LOG_WRITE` per domain, and `CONSOLE_WRITE` bypasses it.
- Anything that can reach the console can print a valid-looking binary log line: the CRC finds damage, not
  forgery. Nothing ties a stream to its ELF but the sites matching.
- String mode formats at the call, in interrupt handlers too, with a stack buffer of
  `CONFIG_LOG_MAX_MESSAGE` + 39 bytes. Immediate mode masks interrupts during the console write.
- Binary mode takes integers up to 64 bits, `bool`, `char` and `str`, in `{}` or `{:spec}` in order, and refuses
  the rest at build time. User mode and drivers always log text.
- Telemetry values are `u32`, pages aren't an atomic snapshot, CPU time is charged in ticks at switch-away,
  and it costs `4 * NUM_IRQS` bytes.

### Limits of device classes

- **Most of these poll.** All virtio devices and I2C transfers do, and SPI's unless the PL022's interrupt is asked
  for, so a waiting thread spins, and threads below it don't run. Serial input is by interrupt on every board, and
  with `UART_ASYNC_API` output too, on the six UARTs of §7.32. QEMU's controllers finish a transfer inside the write
  that starts it, so even by interrupt, nothing else gets to run during one.
- **The RISC-V boards and `native_sim` have no real GPIO, I2C or SPI** to test against, only simulations written
  by the same hand as the code. `qemu_arm64` has no I2C or SPI, and `qemu_x86_64` no GPIO or SPI.
- QEMU's EEPROMs have no pages or write cycle, and it's only its model of the PL061 that's met the GPIO driver.
- Sensor triggers have only come from simulated ports, whose callbacks run in the thread that moved the line,
  and only from emulators of the parts. Their timestamps are as fine as the kernel's tick.
- PCI's INTx isn't routed by the walk of §7.28 or by the virtio drivers of the time, which look on bus 0: a node in the devicetree
  says where the slot's line comes in. The IOAPIC driver does edge-triggered, active-high pins only, which QEMU's lines suit and a
  board's level-triggered, shared ones wouldn't. Masking one of those at the controller while its device has something to say can lose the interrupt: an edge
  that comes while masked doesn't count, and the device's line stays up with no new one. The same was seen on the
  16550 under QEMU's PLIC. Have the device stop interrupting instead.
- Barriers, bus mastering's effect, and non-coherent DMA can't be verified under QEMU. There's no IOMMU, so virtio's
  checks catch bugs and corruption, not a malicious device. `virtio-console` isn't built.
- Watchdogs: the 6300ESB's first stage isn't used, a CMSDK callback runs in an NMI, and the simulated one can't
  catch a `loop {}`, as virtual time needs kernel activity. RTCs work in whole seconds of UTC.
- Timer accuracy is only checked against other QEMU timers on the same host clock. x86's kernel clock is the TSC,
  measured against the LAPIC at boot to a few parts per million (§7.31), and no longer loses ticks under load.

### Limits of DMA

- **Cache correctness is only shown on the `native_sim` model.** QEMU has no cache contents, so virtio's
  non-coherent layout is backed by a host layout test alone.
- **Peripheral pacing isn't implemented.** No QEMU model here connects a request line. PL081 paced channels
  wait, and a test holds to that; PL330 to a UART FIFO round-trips unpaced, limited to the model's 16 bytes. So
  the asynchronous UART of §7.32 moves its bytes by interrupt, not DMA.
- **QEMU's PL081, PL330, ZDMA and PDMA finish inside the register write.** So stopping mid-transfer works only on
  `emul`, and "two channels at once" doesn't truly overlap on them.
- **Error reporting is partly untested.** PL081 and `edu` have no error callback, as their models never report one.
  PL330 faults come from programs, not the bus. The ZDMA error needs a test-only `misalign_next_chain`, and PDMA's
  relies on unequal sizes, whose behaviour on real hardware the manual doesn't state.
- `Thread::kill` on a thread inside `scope` or `copy` is unprotected. `wait` polls once per tick. An unpaced
  cyclic transfer on an instant model starves everything unless its callback stops it. `edu` has no
  memory-to-memory copy, and ZDMA no fixed addresses.

### Limits of paging

- **QEMU can't show** whether break-before-make is really needed, cache behaviour, Armv7-A table cleaning, or the
  cost of the RISC-V TLB flushes. Those are written to the architecture manuals, and unverified.
- **Virtio disks don't really block.** `kcore::virtio` polls with interrupts on, so a thread reading from disk is
  preempted rather than blocked. The blocking case is proven only with a store held on a semaphore, and
  `paging_disk` proves that pages reach the disk and return, not that two threads overlapped on a read.
- **`mm` is kernel-only**, with no system calls. Kernel threads can't touch a domain's mappings directly, and IPC
  returns `BadAddress` for buffers in a window.
- **These panic rather than return an error:** a store I/O error, a table pool exhausted during a fault, and
  unmapping a domain's memory while its thread is mid-copy.
- **Sizing isn't enforced.** Copies across a page boundary need about 2 frames per faulting thread. Each Armv7-A
  domain using a window takes 16 tables at the default size, and `CONFIG_MM_FRAMES` comes out of the heap.
- `map_stack` is opt-in, user threads' kernel stacks have no guards, and a frame larger than a page can jump a guard.
- **No PAN on AArch64.** The kernel runs on a domain's map, where the image is reachable from EL0, so PAN would fault
  it. Only RISC-V has separate kernel maps, and `SUM` is always on in its kernel.
- `MM=y` being refused on boards with no MMU was checked by hand, not by a test.

### Limits of services

- **The shell has no login.** Whoever reaches the serial port runs every command in the image as the kernel.
  `kernel reboot`, `fs write/rm/mkdir` and `module load/unload` are off unless asked for, but `device suspend`
  is on with the shell. Commands can't be cancelled, and an echo masks interrupts as `println!` does.
- **NVS has only met power loss on a host model.** QEMU's reset leaves flash alone. Marginal cells and erases that
  look complete but aren't aren't modelled. A rotted newest slot looks like a torn one, so that key silently
  returns its older value, and entries older than damage are lost as collection passes them.
- `hermes::random` isn't cryptographic, whatever seeds it: `hermes::crypto::rng` is (§7.37), on a board with a real
  entropy device. The simulator's entropy isn't used to seed it, as it's
  the same on every run.
- `Poll` has no system call and doesn't consume, so callers can lose a race and must retry. zbus and the task watchdog
  need threads. Task watchdog callbacks run in the timer interrupt with the kernel lock held. Its hardware watchdog
  runs on real devices, but only a missed feed by stopped interrupts is tested, not by a stalled channel.
- `Arch::cycle_count` returns 0 on QEMU's M3, whose `timing` falls back to SysTick. The DWT path has never run.
- `hermes::tracing`'s own ring covers switches, interrupts and markers. CTF adds semaphores and mutexes, with decoders on the host
  (§7.76), and none of Zephyr's other hooks.

### Limits of storage and files

- **FAT doesn't survive losing power during a write.** Files can end up with the wrong size, and
  clusters can be lost. `sync` narrows the window, and nothing closes it. NVS (§7.17), ZMS and littlefs
  (§7.39) are what's built to survive that.
- **Flash as a disk wears out, and can lose a block.** `FlashDisk` keeps blocks in fixed places, with
  no wear levelling, and a power cut between erase and rewrite loses that whole block. It suits data
  that changes rarely. littlefs (§7.39) is what's built for flash, and survives both.
- **eMMC has never met a real or emulated device**, only a model written from the standard by the same
  hand as the code. Expect it to need work on first contact with hardware. SPI NOR has met QEMU's chip
  models, but those don't wrap pages or clear write enable, so those rules are only checked against
  a model of ours, and its chip select came from the test bench.
- **Everything polls.** Transfers keep the CPU busy, with no DMA and no interrupts, one block per
  command. Fine for a thread that can wait, but a low-priority one will hold up nothing else only because
  it's preemptible.
- **Files are for kernel code.** User mode and modules have no system call for them.
- **One lock covers all volumes**, across disk time, so a slow card holds up the fastest disk.
- **Disks must have 512-byte sectors.** Names are 8.3, and long names from elsewhere can only be
  reached by their short form. Timestamps are only as good as the board's `rtc0`, and stay at 1980
  without one.

### Limits of user mode and the loader

- **The kernel doesn't protect itself on PMP or MPU boards**, only user mode from it and it from user
  mode. A kernel bug or a loaded driver can write anything there. On MMU boards, its code and read-only
  data at least can't be overwritten by accident.
- **Image code is readable and executable from user mode**, as in Zephyr's default. Nothing in it should
  be secret, and it does give an attacker gadgets.
- **No isolation of the kernel from user pages.** No SMEP, SMAP, PAN or similar is enabled, so the
  kernel's checks on addresses from user mode are done in software alone.
- **Threads of a domain trust each other**, including with their stacks.
- **A module has one thread.** There's no system call to make more, and no way for a module to share
  memory with another except messages. A module's heap is its own, of fixed size (`hermes_user::heap!`).
- **Latency.** Page table changes and IPC copies are bounded, but happen with interrupts masked, so the
  worst case depends on `CONFIG_IPC_MAX_MESSAGE` and the number of domains. None of this has been
  measured.
- **Reloading the same domain's tables is a full TLB flush.** There are no ASIDs or PCIDs.
- **`kill` is only safe for what the loader uses it for**: the thread must not be holding a kernel
  `Mutex`, which no system call path does.

### Not built yet

**Hardening (Phase 7):**
- Size budgets, the latency gates of §11.3 but the four of §7.31, and the `unsafe` report.
- Seeded randconfig (§11.2).
- `cargo-fuzz` over `kcore` (§10.1).
- `-icount` in the runner (§10.4). Tests currently rely on wall-clock tolerances, and have
  stayed stable under repeated runs, but are not deterministic in guest time.
- QEMU comes from `--//build:qemu_dir`, not a Bazel toolchain (§10.4), so its version isn't
  part of test cache keys.

**Kernel:**
- Console, interrupt controller, timer and memory protection are still initialized directly, ahead
  of the device model's levels.
- Autostarting threads.
- A RAM filesystem. Zephyr has none either; FAT on a `ram_disk` is what there is. User-mode access to files.
- Revocation, expiry or rollback protection for signed modules (§7.37): an old module, properly signed, still loads.
- Loading a module from a network. From a file works, by reading it to memory first.

**Ports and drivers:**
- x86_64: the APIC timer's rate is taken from the devicetree rather than calibrated.
- Everything of Zephyr's that's tied to a SoC Hermes has no port to, which is most of its drivers, and whole
  classes no emulator here can exercise, such as Wi-Fi. `ZEPHYR_PORT.md` lists them, each with what stops it.
- The `exit` mechanisms are hard-coded to the QEMU machines.
- Only x86_64 Linux hosts are supported: for `native_sim`, and in the `repository_set`.

**Tooling:**
- rust-analyzer integration (§5.6).
