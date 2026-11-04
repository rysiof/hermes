# Hermes safety manual

**Hermes is not certified to any standard, and this manual doesn't claim it is.** It sets out what an integrator would
need in order to use the Hermes kernel in a system developed under IEC 61508, ISO 26262 or IEC 62304: the scope, the
assumptions the evidence rests on, the configuration it covers, the evidence itself, and what's missing. Every artifact
it names is generated from the repository or checked by CI. `docs/DESIGN.md` §7.51 describes how.

## 1. The element

The kernel core, as a safety element out of context (ISO 26262-10 §9; a compliant item in IEC 61508-3 §7.4.2.12; SOUP in
IEC 62304 §8.1.2 terms, for a manufacturer evaluating it as such):

- scheduling (`kernel/kcore/src/sched`, `preempt.rs`) and threads (`kernel/src/thread.rs`), on one CPU;
- mutexes with priority inheritance (`kernel/src/sync.rs`, `kernel/kcore/src/sync/pi.rs`) and semaphores;
- time, timeouts and timers (`kernel/src/time.rs`, `kernel/src/sync/timer.rs`, `kernel/kcore/src/timeout.rs`);
- interrupts (`kernel/src/irq.rs`, `kernel/kcore/src/irq.rs`) and the ports' context switch;
- user mode, memory domains and system calls (`kernel/src/syscall.rs`, `drivers/src/memprot`, `kernel/kcore/src/mem.rs`);
- stack protection, fatal error handling, and the task watchdog with a hardware watchdog behind it.

Its requirements are `docs/safety/requirements/*.toml`; each says how it's verified, and
[TRACE_MATRIX.md](TRACE_MATRIX.md) lists the tests, targets and boards that verify it.

Everything else in the repository, from networking to the GUI, is outside the element. The safety profile (§3) keeps it
out of the image.

## 2. Assumptions of use

An integrator who can't meet one of these can't rely on the evidence for the part it concerns.

| ID | Assumption |
|---|---|
| AoU-01 | The image is built with the safety profile, `tests/safety/safety.conf`, plus only what the application itself adds. Anything the profile turns off is outside the evidence. |
| AoU-02 | One CPU. `SMP` is off: several CPUs *run* only on QEMU (`docs/ZEPHYR_PORT.md`), and the requirements don't cover them. |
| AoU-03 | Code whose failure could interfere with a safety function runs in user mode, in a memory domain of its own (HRM-MPU-*). The kernel, drivers and anything run in kernel mode are trusted: nothing in the kernel protects it from them. |
| AoU-04 | The application installs a fatal error handler with `hermes::on_fatal_error` that puts the system in its safe state. The default handler ends the image, which on hardware is a stop, not a safe state (HRM-FATAL-002). |
| AoU-05 | A hardware watchdog, independent of the CPU's clock, is enabled and fed by the task watchdog's fallback (HRM-WDT-004), so that a kernel that stops still ends in a reset. |
| AoU-06 | Stack sizes are worked out by the integrator for the deepest path, with interrupts on their own stack (HRM-IRQ-003). The stack sentinel (HRM-STACK-001) detects an overflow after the fact, at the next switch, and not one that skips the sentinel's word. |
| AoU-07 | Timing is the integrator's to measure on the target. The latency tests (HRM-TIME-006) run under QEMU's `-icount`, in instructions, not cycles: they catch regressions and bound nothing on hardware. |
| AoU-08 | Priorities: interrupt handlers do the least they can and defer to threads; a safety function's threads have priorities above anything it doesn't depend on. Priority inheritance (HRM-MUTEX-003 to 008) bounds inversion through mutexes only, not through semaphores or other objects. |
| AoU-09 | Random hardware faults are the integrator's: Hermes has no RAM, CPU or clock self-tests, and assumes ECC, lockstep or similar where the integrity level asks for them. |
| AoU-10 | The application uses the kernel's API as documented, and doesn't use `unsafe` to reach into kernel state. |

## 3. The safety profile

`tests/safety/safety.conf` is the configuration the evidence is for. `//tests/safety:profile_symbols_test` builds an
application with it on four boards (one each of MPU, PMP and MMU, and the simulator) and fails if any image holds a symbol
of a module the profile turns off, or of Rust's `alloc` crate; it also builds the same application on the default
configuration, as a control, and fails unless the check finds those modules there. `//tests/safety:sync` and
`:threads` run the kernel's suites on the profile on the same boards. `//tools/safety:repo_test` checks that this table
and the `.conf` agree.

<!-- profile-table: checked against tests/safety/safety.conf by tools/safety/repo_test.py -->
| Symbol | In the profile | Why |
|---|---|---|
| `ASSERT` | on | A broken invariant is a fatal error, not a wrong result (§5, panics) |
| `MULTITHREADING` | on | Threads are what the element schedules |
| `SCHED_BITMAP` | on | The default, which every kernel suite runs on; FIFO and EDF have suites of their own, not run on the profile |
| `STACK_SENTINEL` | on | HRM-STACK-001 |
| `USERSPACE` | on | HRM-MPU-*: freedom from interference |
| `MUTEX_DEADLOCK_DETECT` | on | A wait that could never end is refused (HRM-MUTEX-008) |
| `TASK_WDT` | on | HRM-WDT-003, HRM-WDT-004 |
| `LOADER` | off | Code arriving at run time is outside any static argument |
| `HEAP` | off | The kernel never allocates; with no heap nothing can |
| `DYNAMIC_THREAD` | off | Needs the heap |
| `STORAGE` | off | Not in the element |
| `RETAINED_MEM` | off | Not in the element |
| `PM` | off | Not in the element; suspending devices changes timing |
| `WORKQUEUE` | off | No requirements yet; a candidate for the next set |
| `LOG` | off | Not in the element; deferred logging adds a thread and a buffer |
| `SHELL` | off | A command line into a safety system |
| `TELEMETRY` | off | Not in the element |
| `TRACING` | off | Not in the element |
| `NETWORKING` | off | Not in the element |
| `FILE_SYSTEM` | off | Not in the element |
| `DEBUG_COREDUMP` | off | Its tests run, but it isn't in the requirements |
| `MM` | off | Paging is *runs* on QEMU only, and not in the requirements |
| `DEMAND_PAGING` | off | As `MM` |
| `VIRTIO` | off | QEMU's devices, not hardware's |
| `PCIE` | off | Not in the element |
| `GUI` | off | Not in the element |
| `SMP` | off | AoU-02 |
<!-- end profile-table -->

## 4. Hardware assumptions

- **Memory protection.** An MPU (Armv7-M, Armv8-M, PMSAv8-R), a RISC-V PMP, or an MMU, programmed by the drivers under
  `drivers/src/memprot`, with at least as many regions as `MAX_DOMAINS` and `DOMAIN_MAX_REGIONS` need. The evidence
  is from QEMU's models of these (*runs* in `docs/ZEPHYR_PORT.md` terms), never from silicon.
- **A watchdog** that resets the whole system and can't be turned off by software once started, clocked independently
  of the CPU. QEMU's CMSDK, TCO and i6300ESB watchdogs are the ones tested (HRM-WDT-001, 002).
- **A timer** that keeps counting while the CPU sleeps, and interrupt controllers as each port's conformance suite
  exercises them.
- **No hardware diagnostics are assumed or provided** (AoU-09).

## 5. Coding standard

Rust replaces most of what MISRA C restricts with what the compiler refuses. What's left is these rules, each enforced
where the right-hand column says.

| Rule | Enforced by |
|---|---|
| Stable Rust, edition 2024, `no_std`, no `build-std` on the five primary targets | `MODULE.bazel` pins the toolchain |
| Every warning is an error; clippy's default lints apply | `--config=lint`: `clippy -Dwarnings` over every board's kernel, `ci/lint.sh` |
| Every `unsafe` block has a `// SAFETY:` comment arguing why it's sound | clippy's `undocumented_unsafe_blocks`, denied in `--config=lint` |
| An `unsafe fn` still marks each unsafe operation inside it | `unsafe_op_in_unsafe_fn`, denied in `--config=lint` |
| The kernel's decisions are in `kcore`, which has no `unsafe` code at all | `#![forbid(unsafe_code)]` in `kernel/kcore/src/lib.rs` |
| Each crate's `unsafe` sites are recorded, and the record is exact: a new site raises its budget in the same change | `docs/safety/unsafe_budget.toml`, `tools/safety/unsafe_audit.py`, `//tools/safety:repo_test` |
| The kernel doesn't allocate | It builds and passes its suites with `HEAP` off; the profile test finds no `alloc` in the image |
| No `dyn` on kernel paths; the scheduler is a type chosen by Kconfig | Design rule (§1 of the design), by review |
| A broken invariant panics; a panic masks interrupts, reports, runs the fatal error handler, and never returns | `kernel/src/lib.rs`'s panic handler; `panic = abort` on every target; HRM-FATAL-002 |
| Formatting | rustfmt, in `--config=lint` |

The unsafe budget is the counterpart of a MISRA deviation record: it doesn't argue each site, which the `// SAFETY:`
comment does, but it makes sure every new one is seen. `bazel run //tools/safety:unsafe_audit` prints the
per-crate report, cargo-geiger's columns plus `asm!`.

## 6. Verification evidence

| Evidence | Where | Checked by |
|---|---|---|
| Requirements, with rationale and verification method | `docs/safety/requirements/*.toml` | `//tools/safety:repo_test` |
| Requirement to test to board trace | [TRACE_MATRIX.md](TRACE_MATRIX.md), from `// verifies:` tags | `//tools/safety:repo_test`: no requirement untested, no unknown ID, no tagged file outside a test target, the matrix up to date |
| Failure modes, each with the mutations that inject it | `docs/safety/fmea.toml` | `//tools/safety:repo_test`: every mutation is in `ci/mutation_test.py`, and the test it must fail verifies one of the row's requirements |
| That each test can fail | `ci/mutation_test.py` | Run nightly in CI; `ci/mutation_test.py safety:` for the entries added for this evidence |
| That the test harness can't pass a failure | `tests/meta`, HRM-TOOL-001 | `bazel test //tests/meta/...` |
| Line and function coverage of the kernel's decisions | `ci/coverage.sh`, thresholds in `docs/safety/coverage.toml` | CI's coverage step |
| Unsafe code | `docs/safety/unsafe_budget.toml` | `//tools/safety:repo_test` |
| The profile holds what it says | `tests/safety` | `//tests/safety/...` |

## 7. Known limitations

Each of these is labelled as `docs/ZEPHYR_PORT.md` labels things: *runs* means a test exercises it, *model* that only
host tests against a model do, *absent* that nothing does.

- **No hardware.** Every target-level test *runs* on QEMU or the simulator. Level L3 of the test plan (physical boards)
  is *absent*, so nothing here shows the kernel on silicon: an integrator has to repeat the kernel suites on the target.
- **Coverage on the target is *absent*.** Coverage is measured for `kcore`'s host tests only. The kernel shell and the
  ports run only in images built through a board transition, which `bazel coverage` doesn't instrument, on targets
  with no profiler runtime (`minicov` could provide one; it isn't here).
- **Branch coverage and MC/DC are *absent*.** Stable rustc's `-C instrument-coverage` gives regions and lines;
  branch coverage and MC/DC are only in nightly's unstable `-Z coverage-options`, and Hermes builds with stable only. IEC 61508-3 Table B.2 and ISO 26262-6 Table 9 ask for MC/DC at the highest levels.
- **Timing is *model*.** Under `-icount`, latency is counted in QEMU's instructions (AoU-07).
- **The simulator** injects interrupts only at preemption points, so it can't find a missing `irq_lock`; QEMU's runs
  cover that, probabilistically.
- **Interrupt nesting** *runs* only on Cortex-M; elsewhere handlers run masked.
- **Several CPUs** *run* on QEMU only, and are outside the profile (AoU-02).
- **Paging, the loader, the heap** and everything else the profile turns off have tests, but no requirements here.
- **The evidence's own tools** read the source tree rather than declared inputs (`//tools/safety:repo_test` is tagged
  `external`, so it reruns every time instead of passing from a cache).

## 8. Tools

Classified as ISO 26262-8 §11 does: tool impact (TI) and tool error detection (TD) give a confidence level (TCL).
IEC 61508-3 §7.4.4 classes T1 to T3 are given alongside. None of these tools is qualified; this is what qualifying
them would rest on.

| Tool | Use | Class | What detects its errors here | What qualification would need |
|---|---|---|---|---|
| rustc 1.99.1 and its linkers (upstream, pinned in `MODULE.bazel`) | Compiles and links every image | T3; TI2 | Every test runs the compiled image, on every board in `build/registry.bzl`; mutation testing shows the tests notice changed code | A qualified compiler, such as Ferrocene (a qualified distribution of rustc), or a validation suite run against this version |
| Bazel 9 with rules_rust | Builds, selects configuration, runs tests | T2 for building; T2 for running tests | Hermetic, sandboxed actions; the profile test checks the configuration reaches the image; `tests/config` checks a conf and overlay reach the code | Evidence that sandboxing and caching can't mix configurations |
| QEMU (Fedora's packages, or `ci/Containerfile`) | Runs the target-level tests | T2; TI2 | Meta-tests and mutation testing show failures are seen; but a wrong model of a device can pass wrong code, which only hardware would show | Qualifying QEMU isn't practical; the integrator repeats the suites on hardware (§7) |
| `tools/qemu_runner` | Decides each test's verdict | T2; TI2 | `tests/meta`'s broken images (HRM-TOOL-001), and mutations of the runner that they kill | Its own requirements and tests, which HRM-TOOL-001 begins |
| `tools/safety` | Produces this evidence | T2 | `//tools/safety:safety_test`, and mutations that make each check blind | As for the runner |
| Kconfig (kconfiglib) and the devicetree tools | Generate configuration | T3; TI2 | `tools/kconfig:kconfig_test` and `tools/dts:dts_test`; the profile test | Their own tests, qualified as above |
