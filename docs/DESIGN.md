# Hermes RTOS: Design

Status: implemented through Phase 6 of §12, plus shared interrupts, dynamic memory, memory
protection, user mode, loadable modules and storage (§7.6 to §7.10), on QEMU and the simulator. §16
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

SMP, FPU context, separate address spaces, and networking. The design leaves
room for SMP and FPU (§14), but v1 pays no cost for them.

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
  riscv/  arm64/  cortex_m/  x86_64/  sim/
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

Bazel's module graph is authoritative. The only `Cargo.toml` in the tree is for `kcore`,
used for `cargo-fuzz` (§10.1), and CI enforces that it declares no dependencies.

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
after all ISRs unwind. `irq_lock` uses `BASEPRI` so that a future zero-latency IRQ tier stays
possible. Each CPU has a dedicated interrupt stack, using `MSP` on M and IST via TSS on x86_64.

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
- **Nesting.** Natural on Cortex-M. On the others it is off by default, behind
  `CONFIG_IRQ_NESTING`, since it reopens interrupts inside the handler.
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
- **Time:** `Timer` driver with `now()` and `set_alarm()`. `TimeoutQueue` is a sorted delta
  list. `CONFIG_TICKLESS` programs the next deadline instead of a periodic tick.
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
default. Each handler should return promptly, so `CONFIG_WORK_WATCHDOG` can log long handlers.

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
| `qemu_arm64` | VMSA, 39-bit, 4 KiB pages | `memprot/arm64_mmu.rs` | limited by the table pool | Yes: code is read-only, data doesn't execute, null faults |
| `qemu_x86_64` | 4-level paging, NX, WP | `memprot/x86_64_paging.rs` | limited by the table pool | Yes: as above, and MMIO is uncached |
| `native_sim` | none | `memprot/sim.rs` | no limit | No: see below |

The MMU drivers share `memprot/mmu.rs`, over `kcore::pagetable`, in safe code. A domain's map is a
copy-on-write clone of the kernel's, which is built from the devicetree and linker symbols, so a new
domain costs about 6 tables from a static pool. Replacing a map builds the new one first and only then
frees the old, so a failure changes nothing and no live table is ever edited, which also keeps to
Arm's break-before-make rule.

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
load, within the limits of §16. It doesn't make a hostile *driver* safe, and **nothing here checks who
built an image**: there are no signatures, so whatever feeds `loader::load` decides what runs in the
kernel. User mode has no system call to load anything.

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
| `drivers/flash/spi_nor.c`, `jesd216.c` | `kcore::storage::spi_nor`, with SFDP for the size | **A model only.** No board here has an SPI controller driver or a usable chip. |
| `drivers/flash/flash_simulator.c` | `kcore::storage::sim::SimFlash`, enforcing flash's rules | Every board |
| `drivers/disk/ramdisk.c`, `flashdisk.c` | `RamDisk`, and `FlashDisk` with an LRU of erase blocks | Every board, and QEMU's flash |
| `subsys/fs/fat_fs.c` | `kcore::fs::fat`, 8.3 names only | A model, corruption, and the host's `mkfs.fat`, `fsck.fat` and `mtools` |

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
NAND and its FTL (`ftl_dhara`), SD over SPI (`sdhc_spi`), SDIO, NVMe, virtio-blk, LittleFS, long file
names, and DMA or interrupt-driven transfers.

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
and finding it held can only mean this CPU holds it, which would be a deadlock. The flag and the loop are
there anyway, so that SMP needs a CPU number for `holder_tag` and little else. Under `CONFIG_ASSERT` it's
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
### 7.13 Logging and telemetry

Zephyr has `subsys/logging`, `subsys/stats` and `subsys/tracing`. Hermes has the first two, and takes
from the third only the idea of a compact stream for a host tool to decode.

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
| `PreKernel2` | After the timer starts | As above, though the time may not move yet, as SysTick and the LAPIC count by interrupt |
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

## 8. Physical boards

Hardware testing is optional, at L3 (§10). Because all board facts live in the registry, a
physical board differs from a QEMU board only in its runner (flash and serial capture instead of
QEMU). The test format stays identical.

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
| **Fast** | Every push | `rustfmt` and `clippy` aspects, `buildifier`, `ruff`, L0, L1, `bazel build //samples/...` for all boards | < 5 min with cache |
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
  results are stored per commit for trends.
- **Unsafe report:** per-crate `unsafe` counts appear in the PR summary; `kcore` stays at zero
  by `forbid`.

### 11.4 Host prerequisites

CI uses the container. Local development needs Bazelisk, plus either the container or the QEMU
system packages. On the machine used for this design, the local setup needs attention before L2
tests will run outside the container:

- Bazel/Bazelisk are not installed.
- `qemu-system-riscv*` is not installed.
- `/usr/local/sbin/qemu-system-arm` shadows the distro path and fails to start because
  `libsystemc-2.3.3.so` is missing.

The toolchain rule (§10.4) prevents these from affecting builds silently.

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
| Safe `kcore` boundary leaks: shell grows unsafe logic | Medium | Medium | Review rule: decisions go in `kcore`, and the shell only applies them. Unsafe report makes growth visible. |
| Cortex-M's asynchronous PendSV breaks the switch contract | Low | High | Cortex-M in Phase 4, not last, so the contract can still change cheaply. |

## 14. Designed-in future work

| Feature | What v1 does to keep the door open | What will be needed |
|---|---|---|
| SMP | `KernelLock` is the single access point; per-CPU data struct; `cpu_id()` slot | Spinlock in `KernelLock`, IPIs, CPU-aware `peek`, cross-CPU work cancel |
| FPU | Soft-float triples keep this off; frames are arch-private | Hard-float board variants, eager or lazy save in `Context` |
| Cortex-A/R arm32 | `arch/cortex_m` is named narrowly, leaving `arch/arm32` free | New port |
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

The test suite is 187 targets, and passes from a clean clone in the `ci/Containerfile`
image. The GitHub Actions workflow itself has not yet run on GitHub, since the repository
has no remote. Nothing has run on physical hardware.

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

### Where the code differs from this document

| Design said | Code does | Why |
|---|---|---|
| `Arch::switch(from, to, key)` (§6.2) | `Arch::reschedule()`, which calls back into `hermes_pick_switch` | Cortex-M defers the switch to PendSV, and an interrupt can get in first, so a pair chosen in advance can be stale. The decision has to be made at the moment of the switch. |
| `irq_lock` uses `BASEPRI` on Cortex-M (§6.3) | `PRIMASK` | Simpler while there's no zero-latency tier to protect. |
| Proc macros: `#[ktest]`, `thread!`, `irq_connect!` (§3, §10.2) | `macro_rules!`, so `ktest! { fn name() { ... } }` | Enough for the job, and proc macros would need a host C linker for every board's build. |
| One driver crate per class (§3) | One `drivers` crate with a module per class | Crates would add nothing while every driver is compiled out by `cfg` anyway. |
| Handlers take an argument (§7.1) | `fn()`; handlers use statics directly | Everything is static, so an argument would only add casts. |
| Generic `Scheduler<const N>` (§7.3) | `Scheduler` with no parameter; each implementation carries its own capacity | The trait doesn't need `N`. |
| `proptest` (§7.3) | A seeded generator in `kcore`'s tests | Keeps `kcore` free of dependencies. Failures replay by seed, but aren't shrunk. |
| `sim` interrupts injected "at any preemption point" (§9) | Seeds inject early timer interrupts | Other sources fire only when raised. |
| Arm64 and x86_64 page tables generated from the devicetree (§5.4) | Built at boot from the devicetree and linker symbols | The boot assembly still holds a coarse map that lasts until then. |
| `CONFIG_TICKLESS`, `CONFIG_IRQ_NESTING`, `CONFIG_STACK_USAGE`, `CONFIG_WORK_WATCHDOG` (§7) | Not symbols | One-shot timers are always tickless, and periodic ones (SysTick, LAPIC) never are. Nesting happens natively on Cortex-M and nowhere else. The others aren't built. |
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
`ci/mutation_test.py` breaks each of 67 protections and behaviours and checks that a test fails.

### What the new features found

- **Mutation testing keeps paying.** It showed that "run from data" tests jumped to zeros, which fault
  whether or not no-execute works on most CPUs, and that nothing tested a reply buffer the caller
  can read but not write. Both tests were then fixed.
- **Reading the system calls as an attacker** found: a huge sleep value overflowing a deadline; a long
  console write holding off interrupts throughout; repeated lookups using up handles; and on Cortex-M,
  an `svc` with a bad stack left pending, to run after the fault that should have ended it.
- **A section nobody named broke x86_64** when the heap arrived: the GOT from precompiled `core` was an
  orphan, placed after the stacks, right at the start of the heap.

### Limits of storage and files

- **FAT doesn't survive losing power during a write.** Files can end up with the wrong size, and
  clusters can be lost. `sync` narrows the window, and nothing closes it.
- **Flash as a disk wears out, and can lose a block.** `FlashDisk` keeps blocks in fixed places, with
  no wear levelling, and a power cut between erase and rewrite loses that whole block. It suits data
  that changes rarely. Zephyr would use LittleFS here, which Hermes doesn't have.
- **eMMC and SPI NOR have never met a real or emulated device**, only models written from the standards
  by the same hand as the code. Expect them to need work on first contact with hardware.
- **Everything polls.** Transfers keep the CPU busy, with no DMA and no interrupts, one block per
  command. Fine for a thread that can wait, but a low-priority one will hold up nothing else only because
  it's preemptible.
- **Files are for kernel code.** User mode and modules have no system call for them.
- **One lock covers all volumes**, across disk time, so a slow card holds up the fastest disk.
- **Disks must have 512-byte sectors.** Names are 8.3, and long names from elsewhere can only be
  reached by their short form. There are no real timestamps, as there's no clock to give them.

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
- **User mode has no mutex.** Semaphores by handle, and messages, are what it has: a mutex would need
  cleaning up when its holder dies.
- **Latency.** Page table changes and IPC copies are bounded, but happen with interrupts masked, so the
  worst case depends on `CONFIG_IPC_MAX_MESSAGE` and the number of domains. None of this has been
  measured.
- **Reloading the same domain's tables is a full TLB flush.** There are no ASIDs or PCIDs.
- **`kill` is only safe for what the loader uses it for**: the thread must not be holding a kernel
  `Mutex`, which no system call path does.

### Not built yet

**Hardening (Phase 7):**
- Size budgets and latency gates (§11.3), and the `unsafe` report.
- Seeded randconfig (§11.2).
- `cargo-fuzz` over `kcore` (§10.1).
- `-icount` in the runner (§10.4). Tests currently rely on wall-clock tolerances, and have
  stayed stable under repeated runs, but are not deterministic in guest time.
- QEMU comes from `--//build:qemu_dir`, not a Bazel toolchain (§10.4), so its version isn't
  part of test cache keys.

**Kernel:**
- Priority inheritance isn't transitive through chains of mutexes, and a boost is held until
  the thread's last mutex is released.
- `MsgQueue` (§7.2) and `sys_init!`/`device_define!` with init levels (§5.4, §7.2). Devices
  are initialized directly during boot.
- Autostarting threads.
- Signatures, or any other check of who built a module.
- Loading a module from a network. From a file works, by reading it to memory first.

**Ports and drivers:**
- x86_64: the IOAPIC driver, so no external device interrupts there, and with them no shared
  ones. The APIC timer's rate is taken from the devicetree rather than calibrated.
- The `exit` mechanisms are hard-coded to the QEMU machines.
- Only x86_64 Linux hosts are supported: for `native_sim`, and in the `repository_set`.

**Tooling:**
- rust-analyzer integration (§5.6).
