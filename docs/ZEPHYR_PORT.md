# Porting from Zephyr: what's here and what isn't

Measured against Zephyr mainline `0534e997e` (2026-10-30). "Ported" means a Hermes implementation that a
test runs, not a copy of Zephyr's code or a Kconfig name with nothing behind it.

## Scale

| | Zephyr | Hermes at the start of this port |
|---|---|---|
| Boards | 1,148 | 29 directories under `boards/`, and now 7 more (§7.26 of the design) |
| Boards QEMU runs | 22 | all of them |
| Architectures | 13 | 5 (`posix`, `x86`, `arm`, `arm64`, `riscv`), and now 3 more, and 32-bit `x86` |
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
| `x86` (32) | `q35`, `qemu32` | `i586-unknown-linux-gnu`'s prebuilt `core`, on stable: no nightly, no target file | runs, with no user mode |
| `mips` | `malta`, 24Kc | `mipsel-unknown-none`; `core` from source | runs, with no user mode |
| `sparc` | `leon3_generic` | `sparc-unknown-none-elf`; `core` from source; GNU ld, as LLD has no 32-bit SPARC | runs, with no user mode |
| `xtensa` | `sim`, dc233c | `xtensa-esp32-none-elf` with the call0 ABI; `core` from source; Espressif's GNU ld, as LLD has none and Fedora's is big-endian | runs, with no user mode |
| `hexagon` | `virt` | `hexagon-unknown-none-elf`; Fedora has no `qemu-system-hexagon` | absent: nothing to run it on |
| `arc`, `openrisc`, `rx`, `tricore` | various | **no Rust compiler target at all** | absent |

## Boards QEMU runs in Zephyr but Hermes doesn't have

`qemu_cortex_a53` is what `qemu_arm64` is, under another name, so it isn't another board. All of these now run (§7.26
of the design has what each passes): `qemu_cortex_a72` (`raspi4b`), `qemu_riscv32e`, `qemu_riscv32_xip` (`sifive_e`),
`qemu_x86`, `qemu_malta`, `qemu_leon3`, `qemu_xtensa`.

Still absent:

- `qemu_cortex_r5`: Fedora's QEMU has no `arm-generic-fdt`, which is Xilinx's fork, and on `xlnx-zcu102`, which does
  have R5s and can start one with `-smp 6 -global xlnx-zynqmp.boot-cpu=rpu-cpu[0]`, the GIC isn't wired to them. Run,
  an R5 with a GIC set up and an SGI raised to itself takes no interrupt, and an R5 has no timer of its own either.
  With no interrupts, nothing a port is responsible for can pass.
- `qemu_x86_lakemont`: no more than a different `-cpu` to `qemu_x86`, which hasn't been tried.
- `qemu_kvm_arm64` can't run on an x86 host. `qemu_arc`, `qemu_or1k`, `qemu_rx`, `qemu_tricore` and `qemu_hexagon`
  follow the table above.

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

**Hermes had at the start:** `counter`, `dma`, `eeprom`, `entropy`, `ethernet`, `gpio`, `hwinfo`, `i2c`, interrupt controllers,
memory protection, `power_domain`, `rtc`, `serial`, `spi`, storage (flash, SD, eMMC, disk), `timer`, `virtio`,
`watchdog`, `cache` (in `arch/`).

**Ported from the next list.** *runs* is on QEMU's model of the thing, and the rest is said as it is. Everything here
is off unless a devicetree asks for it, with a Kconfig symbol for the class and one per driver. See `docs/DESIGN.md` §7.28.

| Class | Driver | Label | Against |
|---|---|---|---|
| `pcie` | Walking the hierarchy: bridges numbered, windows set, regions placed, capabilities | *runs* | `q35` and `virt`: `pcie-root-port`, `pcie-pci-bridge`, `edu` behind both |
| `can` | `can_kvaser_pci`, an SJA1000 | *runs* | `kvaser_pci`, two on one `can-bus`, on `q35` and `virt`, by interrupt. Self test mode, bus-off and remote frames asking for data are *model*: QEMU's has none of them right |
| `can` | Xilinx CAN | *runs* | `xlnx-zcu102`, its two on one `can-bus`, and its loopback |
| `can` | `can_loopback` | *runs* | Every board, and all software |
| `sensor` | `tmp105`, `tmp421`, `lsm303dlhc` magnetometer | *runs* | QEMU's models, on its SBCon, with values set by QOM |
| `sensor` | `bme280`, `lis3dh`, `sht3x`, `ina219` | *model* | Emulators by the same hand on a simulated bus, on every board. Not claimed to work on a part |
| `adc` | Xilinx XADC | *runs*, in its interface | `xilinx-zynq-a9`. QEMU's converts nothing, so the values are put in its registers by the test |
| `adc` | `adc_emul` | *runs* | Every board, and all software |
| `dac` | `dac_emul` | *runs* | Every board, and all software. QEMU has no DAC that does anything |
| `pwm` | SiFive | *runs* | `sifive_u`, its counter and compares. There's no output to look at |
| `pwm` | Fake, that remembers | *runs* | Every board, and all software |
| `pwm` capture | Period, pulse or both, single or continuous, to a callback; `capture_cycles` waiting for one | *model* | The emulator, fed edges or its own output, on every board. No timer QEMU has can capture an input |
| `qdec` | A class of its own, with an emulator whose lines software moves: count, rotation from the index, rpm | *model* | Every board. Zephyr's are sensors; here it's two channels short of being one |
| `gnss` | NMEA 0183 (GGA, RMC, GSV, GSA) and u-blox UBX (NAV-PVT, NAV-SAT, ACK, CFG-RATE and CFG-MSG), `hermes::gnss` on the console's input | *runs*, against published sentences and pyubx2's frames on the host, and a Python-generated stream down the console's UART | 37 boards. No receiver: the console stands in for a second UART. No CFG-VALSET |
| `mbox` | BCM2835 | *runs* | `raspi3b`, its property channel and QEMU's model of the firmware |
| `clock_control` | The firmware's clocks; `fixed-clock` | *runs* | `raspi3b` |
| `input` | virtio | *runs* | `virtio-keyboard`, on both transports, with keys pressed from the monitor |
| `input` | Keys on GPIO | *runs* | `virt`'s power button on its PL061. No debouncing |
| `display` | virtio's GPU | *runs* | `virtio-gpu`, on both transports, read back by `screendump` |
| `crypto` | virtio | *runs* | `virtio-crypto` with its built-in backend, against NIST's AES-CBC vectors. It offers no other mode |
| `otp` | SiFive | *runs* | `sifive_u`, with `serial=` |
| `bbram` | CMOS RAM | *runs* | `q35`, across a reset |
| `mdio` | Cadence GEM | *runs* | `sifive_u`'s PHY |
| `reset` | Zynq's FPGA lines | *runs* | `xilinx-zynq-a9`, with its lock |
| `syscon` | MMIO | *runs* | `mps2-an385`'s FPGAIO |
| `led` | On GPIO | *runs* | `mps2-fpgaio`, which only remembers |
| `regulator` | `regulator-fixed` | *runs* | `mps2-fpgaio`, which only remembers |
| `fuel_gauge`, `charger` | Smart battery | *model* | Emulators on the simulated bus |
| `retained_mem` | `hermes::boot::retained_mem` | *runs* | From before: not a separate class here, as it's the same thing |
| `smbus` | Under `i2c`, on `ich9` | *runs* | From before: there's no separate class |
| `sdhc` | Under `storage`, on `sdhci-pci` | *runs* | From before: there's no separate class |

**Ported since.** A protocol's label says who's on the other end, as a stack that only agrees with itself proves little. `docs/DESIGN.md` has the detail: §7.25 for SMP, §7.27 for
networking, §7.29 for the rest.

| Zephyr | Hermes | Label | Notes |
|---|---|---|---|
| `SMP`, `MP_MAX_NUM_CPUS`, `SCHED_CPU_MASK`, IPIs, ticket spinlocks | `CONFIG_SMP` and those | *runs* | `-smp 4` with one host thread per CPU, on four boards. Never on hardware |
| `k_fifo`, `k_lifo`, `k_mbox` | `sync::fifo`, `sync::Mailbox` | *runs* | `tests/libs` |
| `lib/os/onoff`, `sys_notify`, `lib/mem_blocks`, `OBJ_CORE` | `onoff`, `notify`, `mem_blocks`, `obj_core` | *runs* | `tests/libs` |
| `lib/os/p4wq` | `hermes::p4wq` | *runs* | Declared threads, and a fixed queue |
| `k_thread_suspend`, `_resume`, `k_wakeup`, `k_thread_priority_set` | `Thread::suspend`, `resume`, `wakeup`, `set_priority` | *runs* | Across CPUs too. A priority change keeps what a mutex lends |
| `THREAD_NAME`, `INIT_STACKS`, `THREAD_RUNTIME_STATS` | The same options, and `thread::name`, `stack_unused`, `runtime_stats` | *runs* | And in the shell |
| Per-thread data | `thread::local::ThreadLocal` | *runs* | Not compiler TLS, which stable Rust doesn't have |
| `k_thread_create` from the heap | `thread::dynamic` | *runs* | |
| Per-thread and per-priority slices | `thread::slice` | *runs*, one CPU only | Kconfig refuses it with SMP |
| `sys_hashmap`, `sys_hash32` | `hash_map`, `hash` | *runs* | Open addressing, fixed capacity. FNV-1a, djb2 and MurmurHash3 against known answers |
| `lib/utils/json` | `json` | *runs* | A reader and a writer. Refuses what RFC 8259 does |
| `base64`, `cobs`, `hex`, `utf8` | Same names | *runs* | RFC 4648's vectors; the published COBS examples |
| `lib/utils/rb`, `bitarray`, `min_heap`, `winstream` | Same names | *runs* | |
| `timeutil`, `getopt`, `lib/uuid` | Same names | *runs* | `uuid` has text and version 4; version 5 needs SHA-1, which isn't here |
| ARP, IPv4, IPv6, ICMP, NDP, SLAA, UDP, TCP, sockets | `hermes::net` | *runs* | QEMU's libslirp, the host's sockets behind it, and hand-written frames. Loss and congestion control are *model*. `virtio-net` and loopback only |
| DHCPv4 | `Interface::start_dhcp` | *runs* | libslirp's server. Renewal, rebinding and NAKs are *model* |
| HTTP, TFTP | `net::http`, `net::tftp` | *runs* | Python's HTTP server and client; libslirp's TFTP server |
| DNS, SNTP, MQTT, CoAP, WebSocket | `net::dns` and so on | *runs*, against servers in `tools/net_peer` | No third-party implementation here |
| Modbus TCP | `net::modbus` | *runs*, against itself | The standard's worked examples on the host |
| Modbus RTU | `kcore::modbus` | *model* | Known CRCs. There's nothing on a serial line to talk to |
| ISO-TP | `hermes::isotp` | *runs*, against itself | On `can_loopback`, on every threaded board |
| SBUS, as Zephyr's `input_sbus` reads it; CRSF | `kcore::rc`, `hermes::rc` on the console's input | *runs*, against streams `tools/flight_frames` makes from the protocols' descriptions, fed by the host | 39 boards. The line's rate, parity and inversion are a UART's, which QEMU doesn't model, so only the bytes are shown. PPM from PWM capture is *model* |
| DShot, OneShot125, OneShot42, Multishot (not in Zephyr) | `kcore::esc`, `hermes::esc` | Analog ones *runs* on QEMU's SiFive PWM, by its registers; DShot *model* | DShot's frames, DMA burst buffers and bidirectional GCR answers are held to the protocol's own example and a model of the line. No timer here has DMA to its compares |
| MAVLink 2 (not in Zephyr) | `kcore::mavlink`, messages generated from MAVLink's XML by `tools/mavgen` | *runs*, against pymavlink 2.4.50's frames on every board, and a Python ground station in `tools/net_peer` over slirp | Signing, with replays refused. Version 1 read, not written. No serial transport, no routing |
| DroneCAN, UAVCAN v0 (not in Zephyr) | `kcore::can::dronecan`, `hermes::dronecan` | *runs*, against itself | Two nodes on `can_loopback` on 39 boards, and across QEMU's two SJA1000s on q35 and virt. Encoding held to pydronecan 1.0.27's frames on the host. NodeStatus, GetNodeInfo, ESC RawCommand only |
| Failsafe (not in Zephyr) | `kcore::failsafe`, `hermes::failsafe` on `task_wdt` | *runs* | Hold, land and stop on a lost link, a receiver's flag or lost GNSS; stop on a late loop from the watchdog's interrupt. Every board |

**Still absent, of `kernel/`, `lib/` and `subsys/`:** RTIO. `LOG_HEXDUMP`. TLS, and so HTTPS and MQTTS, and the rest of §7.27's list. Stack canaries and compiler TLS, which are nightly only.
POSIX and CMSIS-RTOS, as C APIs with no C threads to give them to. USB, Bluetooth, DFU and MCUmgr, coredump, retention, secure storage, `nvmem`, `kvss`, `mpipe`, IPC service, `dsp`, CPU frequency scaling.

**Still absent from that list:** `pinctrl`, as QEMU's models have no pins to move; `led_strip`, `crc` as a device class
(`kcore::crc` is the library), `w1` and `i3c`, which QEMU only has as register stubs on Aspeed; `video`, `audio`; `ipm`.

**No emulator here, so *model* at best:** `espi`, `peci`, `usb`, `usb_c`, `wifi`, `bluetooth`, `modem`, `lora`,
`ieee802154`, `memc`, `mspi`, `mipi_dsi`, `mipi_dbi`, `fpga`, `xen`, and vendor parts of every class above.

## Not attempted

The roughly 1,100 boards with no emulator, and SoC support for them. With nothing to run a board on, adding one
here would claim more than it could show.
