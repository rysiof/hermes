# Hermes

A statically configured RTOS in stable Rust, in the spirit of Zephyr: Kconfig selects
features, a devicetree describes hardware at compile time, and an application links with
the kernel into one image. Bazel is the only build system.

| Board | CPU | Runs on |
|---|---|---|
| `native_sim` | host x86_64 Linux | a process, with virtual time |
| `qemu_riscv64`, `qemu_riscv32` | RV64IMAC, RV32IMAC | QEMU `virt` |
| `qemu_arm64` | Cortex-A53 | QEMU `virt` with GICv3 |
| `qemu_cortex_m3` | Cortex-M3 | QEMU `mps2-an385` |
| `qemu_x86_64` | x86_64 | QEMU `q35` |

It has threads with context switching, or none at all with `CONFIG_MULTITHREADING=n`;
interrupts; three schedulers (priority bitmap, FIFO, EDF); semaphores and
priority-inheriting mutexes; and work queues with delayed work. See
[docs/DESIGN.md](docs/DESIGN.md), and its §16 for what's built and what isn't.

## Getting started

You need [Bazelisk](https://github.com/bazelbuild/bazelisk), a C compiler for host tools
(`gcc` and `gcc-c++`), and the `qemu-system-*` packages. Bazel fetches Rust and Python
itself. Alternatively use the image from `ci/Containerfile`.

```sh
bazel run //samples/sensor:sensor_qemu_riscv64    # run a sample on a board
bazel test //...                                  # everything, on every board
bazel test //tests/kernel/threads                 # one suite, on every board
bazel test //tests/kernel/threads:threads_native_sim   # one suite on one board
ci/lint.sh                                        # clippy and rustfmt, per board
```

Tests look for QEMU in `/usr/bin` rather than on `PATH`. Point them elsewhere with
`--//build:qemu_dir=/some/dir`.

## An application

```starlark
# BUILD.bazel
load("//build:defs.bzl", "hermes_image")

hermes_image(
    name = "app",
    srcs = ["main.rs"],
    boards = ["qemu_arm64", "qemu_riscv64"],  # all boards by default
    conf = "prj.conf",                        # optional Kconfig settings
    overlay = "app.overlay",                  # optional devicetree changes
)
```

```rust
// main.rs
#![no_std]
#![no_main]

use hermes::{println, thread::sleep};

fn worker() {
    loop {
        println!("tick");
        sleep(1000);
    }
}

hermes::thread!(WORKER, stack = 2048, priority = 5, worker);

fn entry() {
    WORKER.start();
}

hermes::main!(entry);
```

## Configuration

```sh
bazel run //tools/hermes_cli -- boards
bazel run //tools/hermes_cli -- config --board qemu_arm64 --app samples/sensor
bazel run //tools/hermes_cli -- menuconfig --board qemu_arm64 --app samples/sensor
bazel build //samples/sensor --//build:kconfig_extra=TIMESLICE_TICKS=5   # one-off
```

Mistakes fail the build: an unknown symbol, a setting blocked by its dependencies, or a
misspelled `#[cfg(CONFIG_...)]`.

## Tests

- **`kernel/kcore`**: schedulers and other pure logic, compared against reference models
  under random operations, on the host.
- **`tests/kernel`**: kernel behaviour on every board. On `native_sim` each also reruns
  under 50 seeds that vary interrupt timing. A failure prints the command that replays it.
- **`tests/arch_conformance`**: what makes a port correct. See below.
- **`tests/meta`**: deliberately broken images, which the harness must report as broken.

Write tests with `hermes::ktest!` and finish with `hermes::ktest_main!("suite")`.

## Adding an architecture

1. Add `arch/<name>/` implementing `Arch` from `arch/api`, with boot and trap assembly.
2. Add the Rust target to `MODULE.bazel`, a platform to `build/platforms`, and the crate
   to the `select` in `arch/BUILD.bazel`.
3. Add `ARCH_<NAME>` to `arch/Kconfig`.
4. Add `boards/<board>/` with a devicetree and defconfig, and any missing interrupt
   controller, timer or UART driver in `drivers/`.
5. Add the board to `build/registry.bzl`. Tests pick it up from there.

The port is done when `//tests/arch_conformance` passes.
