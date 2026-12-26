# Hermes

A statically configured RTOS in stable Rust, in the spirit of Zephyr: Kconfig selects
features, a devicetree describes hardware at compile time, and an application links with
the kernel into one image. Bazel is the only build system.

| Board | CPU | Runs on |
|---|---|---|
| `native_sim` | host x86_64 Linux | a process, with virtual time |
| `qemu_riscv64`, `qemu_riscv32` | RV64IMAC, RV32IMAC | QEMU `virt`, machine mode with PMP |
| `qemu_riscv64_sv39`, `qemu_riscv32_sv32` | as above | QEMU `virt`, supervisor mode with page tables |
| `qemu_sifive_u` | SiFive U54 | QEMU `sifive_u` |
| `qemu_arm64` | Cortex-A53 | QEMU `virt` with GICv3 |
| `qemu_cortex_a57`, `qemu_cortex_a76` | Cortex-A57, A76 | QEMU `virt` |
| `qemu_arm64_max`, `_el2`, `_el3`, `_fp`, `_gicv2` | AArch64 variants | QEMU `virt` |
| `qemu_raspi3b`, `qemu_zcu102` | Cortex-A53 | QEMU `raspi3b`, `xlnx-zcu102` |
| `qemu_cortex_m0` | Cortex-M0 | QEMU `microbit` |
| `mps2_an385`, `qemu_cortex_m4`, `m4f`, `m7`, `m33`, `m55` | Cortex-M | QEMU MPS2 and MPS3 |
| `qemu_cortex_m3` | Cortex-M3, a Stellaris LM3S6965 | QEMU `lm3s6965evb` |
| `qemu_cortex_a7`, `a15`, `a15f`, `qemu_cortex_a9`, `qemu_zynq_a9` | Cortex-A | QEMU `virt`, `vexpress-a9`, `xilinx-zynq-a9` |
| `qemu_cortex_r52` | Cortex-R52 | QEMU `mps3-an536` |
| `qemu_x86_64` | x86_64 | QEMU `q35` |
| `hifive_unleashed_u54`, `_e51` | SiFive FU540, a U54 or the E51 | QEMU `sifive_u`, from L2LIM |
| `rpi_zero_2w` | BCM2710A1, Cortex-A53 | QEMU `raspi3ap` |
| `imx8mp_evk_a53` | i.MX 8M Plus, Cortex-A53 | QEMU `imx8mp-evk` |

It has threads with context switching, or none at all with `CONFIG_MULTITHREADING=n`;
interrupts, including several sources sharing one line; three schedulers (priority bitmap,
FIFO, EDF); semaphores and priority-inheriting mutexes; work queues with delayed work; dynamic
memory; MMU and MPU drivers; user mode, with memory domains and system calls; apps, services
and drivers that can be loaded from memory while it runs; SD cards, flash and an optional FAT
filesystem; spinlocks, futexes, barriers, events and message queues; a device model with power
domains and system power states; string and binary logging, with telemetry; GPIO, I2C, SPI,
EEPROM, RTC, counter, watchdog and virtio drivers; a shell, NVS, settings, zbus and more; cache
maintenance on every architecture; DMA, with drivers for PL08x, PL330, ZDMA, SiFive PDMA and QEMU's
`edu`; page tables that change at runtime, with demand paging to RAM or a disk; several CPUs on four
architectures; IPv4 and IPv6 with TCP, UDP, DHCP, DNS, SNTP, TFTP, HTTP, MQTT, CoAP, WebSocket and Modbus; CAN FD,
with ISO-TP, UDS and J1939 over it, tested against Linux's own; and libraries for JSON, base64, COBS, trees, hash maps and more. See
[docs/DESIGN.md](docs/DESIGN.md), its §16 for what's built and what isn't, and
[docs/ZEPHYR_PORT.md](docs/ZEPHYR_PORT.md) for how that compares with Zephyr.

## Getting started

You need [Bazelisk](https://github.com/bazelbuild/bazelisk), a C compiler for host tools
(`gcc` and `gcc-c++`), the `qemu-system-*` packages, and `dosfstools` and `mtools` for the
storage tests. Bazel fetches Rust and Python
itself. Alternatively use the image from `ci/Containerfile`.

```sh
bazel run //samples/sensor:sensor_qemu_riscv64    # run a sample on a board: see samples/README.md
bazel test //...                                  # everything, on every board
bazel test //tests/kernel/threads                 # one suite, on every board
bazel test //tests/kernel/threads:threads_native_sim   # one suite on one board
ci/lint.sh                                        # clippy and rustfmt, per board
```

Some tests have software of the host's at the other end, or judging what happened. In Fedora's packages:

| What for | What's needed |
|---|---|
| Linux as a USB host, and its `pppd` | `kernel-core`, `kernel-modules`, `kernel-devel`, `kmod`, `make`, `diffutils`, `iputils`, `ppp`. `/lib/modules/<release>/vmlinuz` has to be readable |
| DNS, DHCP and time | `dnsmasq`, `chrony` |
| Networks of a test's own, and what's on them | `iproute`, `iputils`, `util-linux-core`, `tcpdump`, `curl`, `nmap-ncat`, `openssh`, `openssl` |
| A TPM, a debugger, LwM2M's server, MCUboot's signing | `swtpm`, `gdb`, `java-21-openjdk-headless`, and `pip install --user imgtool` |

Without something of the first two rows a test prints `SKIP:` and what's missing, and passes, as Bazel has nothing between
a pass and a failure. `--test_env=HERMES_NO_SKIP=1` makes that a failure, and `ci/test.sh` has it. Without the others' a
test fails.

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

## Dynamic memory

`Box`, `Vec` and the rest of `alloc` work once a crate says `extern crate alloc`. The heap is all
the RAM the image doesn't use. `hermes::mem::alloc` returns a `Result` rather than panicking.

## Shared interrupts

```rust
fn on_interrupt(unit: usize) -> IrqClaim {
    if DEVICES[unit].is_asserting() { DEVICES[unit].service(); IrqClaim::Handled } else { IrqClaim::NotMine }
}

// Two devicetree nodes wired to the same pin. Both handlers run on each interrupt.
hermes::irq_connect_shared!(hermes_dt::labels::dev0, on_interrupt, 0);
hermes::irq_connect_shared!(hermes_dt::labels::dev1, on_interrupt, 1);
```

## User mode

A thread can run unprivileged in a memory domain. If it faults, it ends, and nothing else is
disturbed. It reaches the kernel only by the system calls in `hermes::user`.

```rust
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::domain::{MemDomain, UserData};

static DOMAIN: MemDomain = MemDomain::new();
static COUNT: UserData<AtomicU32> = UserData::new(AtomicU32::new(0));

fn worker() {
    COUNT.fetch_add(1, SeqCst);        // its own memory
    hermes::user::write(b"hi\n").unwrap(); // a system call
}

hermes::user_thread!(WORKER, stack = 8192, domain = &DOMAIN, priority = 5, worker);

fn entry() {
    DOMAIN.add_data(&COUNT).unwrap();
    WORKER.start();
    WORKER.join();
    hermes::println!("{:?}", WORKER.end());  // Some(Exited(0)), or Some(Faulted { .. })
}
```

The simulator runs all of this, but can't stop a thread doing what it shouldn't.

## Loadable modules

Apps, services and drivers can be built apart from the kernel and loaded from any memory. It's on
by default, and modules embedded in an image start by themselves during boot:

```starlark
load("//build:defs.bzl", "hermes_image", "hermes_module")

hermes_module(name = "hello", srcs = ["hello.rs"])

hermes_image(name = "app", srcs = ["main.rs"], modules = [":hello"])
```

```rust
// hello.rs
#![no_std]
#![no_main]

fn main() {
    hermes_user::uprintln!("hello");
}

hermes_user::app!(name = "hello", stack = 8192, priority = 12, main);
```

The kernel can also load any image it gets hold of, with `hermes::loader::load(bytes)`. Apps and
services run in user mode, and a service answers others' requests through
`hermes_user::ipc_receive` and `ipc_reply`. Drivers use `hermes_driver` and run in the kernel, with
all its privileges, so **only load drivers you trust as much as the kernel**: the loader checks that
an image is well formed, not who built it. `samples/modules` shows all three kinds working together, and
`samples/app_store` installs apps and services as files, restarts what crashes, and replaces a service while it's in use:

```sh
bazel run //samples/modules:modules_qemu_arm64
```

## Storage and files

```sh
# prj.conf: files are optional, and off by default
CONFIG_FILE_SYSTEM=y
```

```rust
use hermes::{fs, storage};

let mut card = storage::sd_card().unwrap();
fs::format(&mut card).unwrap();                // only for a blank card
fs::mount("sd", card).unwrap();
fs::write("/sd/LOG.TXT", b"hello").unwrap();   // 8.3 names only
let data = fs::read("/sd/LOG.TXT").unwrap();
```

| | `sd_card()` | `cfi_flash()` | `sim_flash()`, `ram_disk()` |
|---|---|---|---|
| `qemu_arm64`, `qemu_riscv64`, `qemu_riscv32` | Yes | Yes | Yes |
| `qemu_x86_64` | Yes | No | Yes |
| `mps2_an385`, `native_sim` | No | No | Yes |

Flash goes on a disk with `storage::flash_as_disk`, which is only suited to data that changes
rarely; for settings and the like, NVS (`CONFIG_NVS`) is built to survive losing power. Other than
these, Zephyr's flash and SD drivers are for SoCs Hermes has no port to, and eMMC is tested only
against a model: see §7.10 and §16 of the design for exactly what's there, and what FAT does if
the power goes.

## Device classes

| Class | Real drivers, against QEMU's models | Simulated on |
|---|---|---|
| GPIO | PL061 (arm64), MPS2 FPGA (Cortex-M3) | every board |
| I2C and EEPROM | SBCon, AT24 (Cortex-M3), ICH9 SMBus (x86_64) | every board |
| SPI | PL022 (Cortex-M3) | every board |
| RTC | PL031 (arm64), Goldfish (RISC-V), MC146818 (x86_64) | `native_sim` |
| Counter | CMSDK timers (Cortex-M3), HPET and i8254 (x86_64) | `native_sim` |
| Watchdog | 6300ESB (arm64, RISC-V, x86_64), TCO (x86_64), CMSDK (Cortex-M3) | `native_sim` |
| Entropy, disk, network | virtio over MMIO (arm64, RISC-V) and PCI (those, and x86_64) | entropy, `native_sim` |

Each has a devicetree binding and Kconfig symbol, and is reached through the device model:
`hermes::device::get("label")`. Most transfers poll. See §7.12 and §7.14 to §7.16 of the design.

## Synchronization

`hermes::sync` has `SpinLock`, `Mutex`, `Locked`, `Semaphore`, `Futex`, `Barrier`, `Event`, `CondVar`,
`RwLock`, `MsgQueue`, `Pipe`, `Queue`, `Stack`, `MemSlab` and `Timer`. User mode has `hermes_user::Mutex`
over futexes, and events and message queues by handle. See §7.11.

## Power

`hermes::pm` has device states, runtime reference counts, power domains from the devicetree's
`power-domains`, and system states chosen in the idle thread by a policy. `hermes::boot::reason()` tells
a warm boot from a cold one, and `sys_reboot` does either. Standby and SuspendToRam are placeholders for
now, with no more effect than SuspendToIdle. See §7.12.

## Logging and telemetry

```sh
CONFIG_LOG=y
CONFIG_LOG_DICTIONARY_SUPPORT=y   # binary logging: format strings stay out of the image
CONFIG_TELEMETRY=y
```

```rust
hermes::log_module!(sensor, Info);
hermes::log_info!("read {} from {}", value, name);
```

Binary output is read with `tools/log_decode`, given the ELF. See §7.13.

## Services

Off by default, each with its own Kconfig symbol: a shell over the console (`CONFIG_SHELL`, with no
login), NVS and settings (`CONFIG_NVS`, `CONFIG_SETTINGS`), flash partitions (`CONFIG_FLASH_MAP`), zbus
(`CONFIG_ZBUS`), a task watchdog (`CONFIG_TASK_WDT`), `k_poll`-style polling (`CONFIG_POLL`), and tracing
(`CONFIG_TRACING`). State machines, ring buffers, CRC and `hermes::random` (not cryptographic) cost nothing
unless used. See §7.17 and §7.18.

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
- **`tests/arch_conformance`**: what makes a port correct, with `tests/user` and `tests/loader`.
- **`tests/user`**: what user mode can and can't do, on every board. Most of it is hostile on
  purpose: wild pointers, bad stack pointers, privileged instructions, bad system call arguments.
- **`tests/loader`**: modules of all kinds, and what happens when they crash, leak or are corrupt.
- **`tests/memprot`**: on MMU boards, the kernel is held to its own rules too.
- **`tests/drivers`**, **`tests/services`**, **`tests/pm`**, **`tests/device`**, **`tests/logging`**: each driver
  against QEMU's model of its device, real resets counted from QEMU's own log, and shell sessions over
  real serial input.
- **`tests/storage`**: disks and files, on real controller models under QEMU. The host's `mkfs.fat`
  prepares disks, and its `fsck.fat` and `mtools` judge what Hermes did to them.
- **`ci/mutation_test.py`**: breaks each protection on purpose, and checks that a test notices.
- **`tests/cache`**, **`tests/dma`**, **`tests/mm`**: cache and DMA correctness against a cache model on
  `native_sim`, each DMA driver on QEMU's model of its device, and paging's races on every MMU board.
- **`tests/meta`**: deliberately broken images, which the harness must report as broken.

Write tests with `hermes::ktest!` and finish with `hermes::ktest_main!("suite")`.

## Adding an architecture

1. Add `arch/<name>/` implementing `Arch` from `arch/api`, with boot and trap assembly.
2. Add the Rust target to `MODULE.bazel`, a platform to `build/platforms`, and the crate
   to the `select` in `arch/BUILD.bazel`.
3. Add `ARCH_<NAME>` to `arch/Kconfig`.
4. Add `boards/<board>/` with a devicetree and defconfig, and any missing interrupt
   controller, timer, UART or memory protection driver in `drivers/`.
5. Add the board to `build/registry.bzl`. Tests pick it up from there.
6. For modules, add the target to `build/module.bzl`, and its machine and relocations to
   `kernel/kcore/src/elf.rs`.

The port is done when `//tests/arch_conformance`, `//tests/user` and `//tests/loader` pass.
