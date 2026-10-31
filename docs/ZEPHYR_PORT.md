# Porting from Zephyr: what's here and what isn't

Measured against Zephyr mainline `0534e997e` (2026-10-30). "Ported" means a Hermes implementation that a
test runs, not a copy of Zephyr's code or a Kconfig name with nothing behind it.

## Scale

| | Zephyr | Hermes at the start of this port |
|---|---|---|
| Boards | 1,148 | 29 directories under `boards/` |
| Boards QEMU runs | 22 | all of them |
| Architectures | 13 | 5 (`posix`, `x86`, `arm`, `arm64`, `riscv`) |
| Driver classes | 104 | 18 |
| Kconfig symbols | 26,238 | 228 |

Most of Zephyr's Kconfig symbols describe particular hardware: 8,790 are under `soc/`, 8,159 under `drivers/`
and 3,189 under `boards/`. The numbers worth tracking are `kernel/` (184 symbols, 10 shared by name), `lib/`
(246, 1) and `subsys/` (4,787).

So this port can't and doesn't try to reach all of Zephyr. Everything below is in the order in which it can be
shown to work.

## Rules

1. **Run it or say so.** Every entry is one of:
   - *runs*: exercised on QEMU's model of the device or on `native_sim`;
   - *model*: the logic is tested against a host model of the device, and the driver has only been compiled;
   - *absent*.
   A driver no emulator can run is never described as working.
2. **A Kconfig symbol must change what gets built.** Use Zephyr's name where the meaning is the same. Don't add
   a symbol just for parity.
3. **Written for Hermes, from the hardware's documentation and Zephyr's behaviour.** Zephyr is Apache-2.0, so
   reading it is fine; the APIs stay Rust-shaped rather than transliterated C.

## Architectures

| Zephyr | QEMU machine | Rust target | Plan |
|---|---|---|---|
| `posix`, `x86` (64), `arm`, `arm64`, `riscv` | | prebuilt `core` | runs |
| `x86` (32) | `pc`, `qemu32` | none bare-metal; needs a target file | try |
| `mips` | `malta`, 24Kc | `mipsel-unknown-none`, `mipsel-mti-none-elf`; `core` from source | try |
| `sparc` | `leon3_generic` | `sparc-unknown-none-elf`; `core` from source | try |
| `xtensa` | `sim` | `xtensa-esp32-none-elf`, if this compiler's LLVM has the backend | try |
| `hexagon` | `virt` | `hexagon-unknown-none-elf`; Fedora has no `qemu-system-hexagon` | compile only, if at all |
| `arc`, `openrisc`, `rx`, `tricore` | various | **no Rust compiler target at all** | absent |

## Boards QEMU runs in Zephyr but Hermes doesn't have

`qemu_cortex_a53`, `qemu_cortex_a72` (`raspi4b`), `qemu_cortex_r5`, `qemu_riscv32e`, `qemu_riscv32_xip`,
`qemu_x86`, `qemu_x86_lakemont`, `qemu_malta`, `qemu_leon3`, `qemu_xtensa`. `qemu_kvm_arm64` can't run on an x86
host. `qemu_arc`, `qemu_or1k`, `qemu_rx`, `qemu_tricore` and `qemu_hexagon` follow the table above.

## Kernel and libraries

Absent at the start: SMP (`SMP`, `MP_MAX_NUM_CPUS`, `SCHED_CPU_MASK`, IPIs, ticket spinlocks), tickless timing
(`TICKLESS_KERNEL`), per-priority time slices, stack canaries, thread-local storage, thread names and runtime
statistics (`THREAD_RUNTIME_STATS`), object cores (`OBJ_CORE`), `k_mbox`, `k_fifo`/`k_lifo`/`k_stack`,
`p4wq`, RTIO, `mem_blocks`, `onoff`, `notify`, `ring_buffer`, `spsc_pbuf`/`mpsc_pbuf`, hash maps, JSON, base64,
COBS, red-black tree, bitarray, `timeutil`, `getopt`, POSIX and CMSIS-RTOS layers.

## Subsystems

Absent at the start: networking (`net/ip`, L2s, sockets, DHCP, DNS, SNTP, MQTT, CoAP, HTTP, TFTP, WebSocket),
CAN bus protocols and ISO-TP, Modbus, input, sensing, display, USB, Bluetooth, DFU and MCUmgr, coredump, retention,
secure storage, `nvmem`, `kvss`, `mpipe`, IPC service, `dsp`, CPU frequency scaling.

## Driver classes

**Hermes has:** `counter`, `dma`, `eeprom`, `entropy`, `ethernet`, `gpio`, `hwinfo`, `i2c`, interrupt controllers,
memory protection, `power_domain`, `rtc`, `serial`, `spi`, storage (flash, SD, eMMC, disk), `timer`, `virtio`,
`watchdog`, `cache` (in `arch/`).

**Zephyr classes with an emulator of its own, or a device QEMU models, so next:** `adc`, `dac`, `pwm`, `can`, `sensor`
(framework and emulated parts), `regulator`, `reset`, `clock_control`, `pinctrl`, `mbox`/`ipm`, `input`, `led`,
`display`, `crypto`, `crc`, `bbram`, `otp`, `retained_mem`, `fuel_gauge`, `charger`, `gnss`, `mdio`, `syscon`,
`pcie`, `sdhc`, `i3c`, `w1`, `smbus`, `video`, `audio`.

**No emulator here, so *model* at best:** `espi`, `peci`, `usb`, `usb_c`, `wifi`, `bluetooth`, `modem`, `lora`,
`ieee802154`, `memc`, `mspi`, `mipi_dsi`, `mipi_dbi`, `fpga`, `xen`, and vendor parts of every class above.

## Not attempted

The roughly 1,100 boards with no emulator, and SoC support for them. With nothing to run a board on, adding one
here would claim more than it could show.
