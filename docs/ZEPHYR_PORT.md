# Porting from Zephyr: what's here and what isn't

Measured against Zephyr mainline `0534e997e` (2026-10-30). "Ported" means a Hermes implementation that a
test runs, not a copy of Zephyr's code or a Kconfig name with nothing behind it.

## Scale

| | Zephyr | Hermes at the start of this port |
|---|---|---|
| Boards | 1,148 | 29 directories under `boards/`, and now 16 more (§7.26 of the design, and `qemu_versal` for its CANFD in §7.35, `qemu_cortex_m33_ns` in Non-secure state in §7.40, three real boards on Renode in §7.47, `qemu_x86_lakemont` and `qemu_riscv64_hyp` in §7.48, `qemu_riscv64_fp`, `qemu_cortex_m33f` and `qemu_cortex_m55f` with floating point in §7.55, and seven real boards on QEMU in §7.62) |
| Boards QEMU runs | 22 | all of them but the 3 on Renode |
| Real boards, run on Renode | (Renode 1.17.0 describes some 120 SoCs and 60 boards) | 3: `stm32f4_disco`, `nrf52840dk`, `hifive1_revb` (§7.47) |
| Real boards, run on QEMU's models of whole boards | (QEMU 10.1.5's machines that are whole boards Zephyr has) | 7: `disco_l475_iot1`, `olimex_stm32_h405`, `stm32vl_disco`, `mps2_an385`, `mps2_an521_cpu0`, `max78000fthr`, `rpi_4b` (§7.62) |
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
   - *runs*: exercised on QEMU's model of the device, Renode's (§7.47), or on `native_sim`;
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
| `x86` (32) | `q35`, `qemu32,+nx` | `i586-unknown-linux-gnu`'s prebuilt `core`, on stable: no nightly, no target file | runs, with user mode and demand paging by PAE paging, `X86_MMU` (§7.52) |
| `x86` (32), Lakemont: `qemu_x86_lakemont` | `q35`, `pentium,+apic,+pae,+nx` | as `x86` (32) | runs (§7.48), with user mode and demand paging as `x86` (32), given the PAE and XD a Lakemont has (§7.52). QEMU has no Lakemont; a Pentium refuses i686's instructions, as a Lakemont would, and qemu32 doesn't |
| `riscv` with the hypervisor extension (H) and Sstc: `qemu_riscv64_hyp` | `virt`, `rv64,h=true,sstc=true` | as `riscv` | runs: the kernel in HS-mode as a hypervisor of guests in VS-mode (§7.48) |
| `riscv` with F and D (`RISCV_ISA_EXT_F`, `RISCV_ISA_EXT_D`, `FPU`): `qemu_riscv64_fp` | `virt`, `rv64,f=true,d=true` | `riscv64gc-unknown-none-elf`'s prebuilt `core` | runs: each thread's f0 to f31 and fcsr its own, saved by a trap only when `mstatus.FS` is Dirty or it's from user mode (§7.55). Not with SMP or the H extension |
| `arm`, Cortex-M33 and M55 with their FPUs (`FPU`): `qemu_cortex_m33f`, `qemu_cortex_m55f` | `mps2-an505`, `mps3-an547` | `thumbv8m.main-none-eabihf`'s prebuilt `core` | runs: lazy stacking as on the M4F, in Secure state; MVE's VPR is in the hardware's frame, and nothing built uses MVE (§7.55) |
| `mips` | `malta`, 24Kc | `mipsel-unknown-none`; `core` from source | runs, with no user mode |
| `sparc` | `leon3_generic` | `sparc-unknown-none-elf`; `core` from source; GNU ld, as LLD has no 32-bit SPARC | runs, with no user mode |
| `xtensa` | `sim`, dc233c | `xtensa-esp32-none-elf` with the call0 ABI; `core` from source; Espressif's GNU ld, as LLD has none and Fedora's is big-endian | runs, with user mode and demand paging by its MMU, `XTENSA_MMU` (§7.59): ring 3, `syscall`, the TLB refilled from Zephyr's two levels by the hardware. No loadable modules |
| `hexagon` | `virt` | `hexagon-unknown-none-elf`; Fedora has no `qemu-system-hexagon` | absent: nothing to run it on |
| `arc`, `openrisc`, `rx`, `tricore` | various | **no Rust compiler target at all** | absent |

## Boards QEMU runs in Zephyr but Hermes doesn't have

`qemu_cortex_a53` is what `qemu_arm64` is, under another name, so it isn't another board. All of these now run (§7.26
of the design has what each passes): `qemu_cortex_a72` (`raspi4b`), `qemu_riscv32e`, `qemu_riscv32_xip` (`sifive_e`),
`qemu_x86`, `qemu_malta`, `qemu_leon3`, `qemu_xtensa`, and `qemu_x86_lakemont` (§7.48), which passes the 86 tests and
samples that `qemu_x86` does, and found the CMOV that `qemu_x86`'s Pentium Pro had let through.

Still absent:

- `qemu_cortex_r5`: Fedora's QEMU has no `arm-generic-fdt`, which is Xilinx's fork, and on `xlnx-zcu102`, which does
  have R5s and can start one with `-smp 6 -global xlnx-zynqmp.boot-cpu=rpu-cpu[0]`, the GIC isn't wired to them. Run,
  an R5 with a GIC set up and an SGI raised to itself takes no interrupt, and an R5 has no timer of its own either.
  With no interrupts, nothing a port is responsible for can pass. Looked at again with this host's QEMU 10.1.5
  (§7.48): `xlnx-zynqmp.c` and `xlnx-versal.c` both connect their GIC's outputs to the A-profile CPUs alone and create
  the R5Fs with no interrupt line at all; `-machine none -cpu cortex-r5` starts one with nothing else, as no GIC,
  timer or UART is a device `-device` can add there; `virt` and `mps3-an536` refuse `-cpu cortex-r5`; QEMU has no
  Cortex-R4 or R7. `qemu_cortex_r52` (`mps3-an536`) runs, and is Armv8-R, with the PMSAv8 MPU, not an R5's PMSAv7, so it
  shows nothing of an R5's port. Still absent.
- `qemu_kvm_arm64` can't run on an x86 host. `qemu_arc`, `qemu_or1k`, `qemu_rx`, `qemu_tricore` and `qemu_hexagon`
  follow the table above.

## Kernel and libraries

Absent at the start: SMP (`SMP`, `MP_MAX_NUM_CPUS`, `SCHED_CPU_MASK`, IPIs, ticket spinlocks), tickless timing
(`TICKLESS_KERNEL`, now ported: see below), per-priority time slices, stack canaries, thread-local storage, thread names and runtime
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
| `can` | Xilinx CANFD, as on Versal | *runs* | `xlnx-versal-virt`'s two on one `can-bus`, classic and CAN FD frames, by interrupt, and Linux's own CAN stack through `can-host-socketcan`. Bus errors, error states, bus-off, taking a frame back and ESI are *model*: QEMU's has none of them |
| `can` | `can_loopback` | *runs* | Every board, and all software, with CAN FD too |
| `can` | CAN FD (`CAN_FD_MODE`), RX timestamps (`CAN_RX_TIMESTAMP`), data phase timing, capabilities | *runs* | Versal's CANFD and the loopback controller. §7.35 of the design |
| `sensor` | `tmp105`, `tmp421`, `lsm303dlhc` magnetometer | *runs* | QEMU's models, on its SBCon, with values set by QOM |
| `sensor` | `bme280`, `lis3dh`, `sht3x`, `ina219` | *model* | Emulators by the same hand on a simulated bus, on every board. Not claimed to work on a part |
| `sensor` | `lsm6dso`, an accelerometer and gyroscope with a FIFO | *model* | An emulator by the same hand, on the simulated SPI controller, on every board. Without its own FIFO timestamps, or its motion and tap engines |
| `sensor` | SPI for `bme280`, `lis3dh` and `lsm6dso` | *model* | `hermes,sim-sensor-spi`, with chip selects on GPIO pins that the emulators see, on every board |
| `sensor` | `sensor_trigger_set`: data ready, threshold, FIFO watermark and full, from a part's interrupt line to a thread | *model* | Emulators driving a simulated GPIO port's lines, on every board. A simulated port calls back in the thread that moved the line, not an interrupt. *absent* on QEMU: no sensor model's line can be wired to a GPIO controller from the command line. No motion trigger |
| `sensor` | `sensor_read` and decoders: raw, timestamped buffers, a FIFO's worth at a time | *model* | Against the same emulators. Synchronous, with no RTIO backend and no `SENSOR_STREAM` submission: `hermes::sensor::Stream` stands in. Timestamps are as fine as the kernel's tick |
| `adc` | Xilinx XADC | *runs*, in its interface | `xilinx-zynq-a9`. QEMU's converts nothing, so the values are put in its registers by the test |
| `adc` | `adc_emul` | *runs* | Every board, and all software |
| `dac` | `dac_emul` | *runs* | Every board, and all software. QEMU has no DAC that does anything |
| `pwm` | SiFive | *runs* | `sifive_u`, its counter and compares. There's no output to look at |
| `pwm` | Fake, that remembers | *runs* | Every board, and all software |
| `pwm` capture | Period, pulse or both, single or continuous, to a callback; `capture_cycles` waiting for one | *model* | The emulator, fed edges or its own output, on every board. No timer QEMU has can capture an input |
| `qdec` | A class of its own, with an emulator whose lines software moves: count, rotation from the index, rpm | *model* | Every board. Zephyr's are sensors; here it's two channels short of being one |
| `gnss` | NMEA 0183 (GGA, RMC, GSV, GSA) and u-blox UBX (NAV-PVT, NAV-SAT, ACK, CFG-RATE and CFG-MSG), `hermes::gnss` on the console's input | *runs*, against published sentences and pyubx2's frames on the host, and a Python-generated stream down the console's UART | 37 boards. No receiver: the console stands in for a second UART. No CFG-VALSET |
| `mbox` | BCM2835 | *runs* | `raspi3b`, its property channel and QEMU's model of the firmware |
| `mbox` | On an ivshmem doorbell, `MBOX_IVSHMEM` (not in Zephyr), with Zephyr's `register_callback` and `set_enabled` now in the class | *runs* | QEMU's `ivshmem-doorbell` between two machines: channel `n` is vector `n`, the other machine found through a table in the shared memory. §7.65 |
| `virtualization` | QEMU's ivshmem, `IVSHMEM`, `IVSHMEM_DOORBELL`: `ivshmem-plain` and `ivshmem-doorbell`, by MSI-X | *runs*, against QEMU's ivshmem and another Hermes machine | `q35` and `virt`, each with itself and with the other. On `virt`, with no ITS here, a vector's MSI-X message is a word in RAM that's looked at. `IVSHMEM_V2` *absent*. §7.65 |
| `ipm` | On ivshmem, `IPM_IVSHMEM`, as Zephyr's | *runs*, against another Hermes machine through QEMU's ivshmem | A ring of a peer's vector 0, no data. Every SoC's own IPM, *absent*. §7.65 |
| `clock_control` | The firmware's clocks; `fixed-clock` | *runs* | `raspi3b` |
| `input` | virtio | *runs* | `virtio-keyboard`, on both transports, with keys pressed from the monitor |
| `input` | Keys on GPIO | *runs* | `virt`'s power button on its PL061. No debouncing |
| `display` | virtio's GPU | *runs* | `virtio-gpu`, on both transports, read back by `screendump` |
| `display` | `bochs-display`, by the Bochs VBE registers, in RGB565 or XRGB8888 (not in Zephyr) | *runs* | `bochs-display` on `virt` and `q35`, its screen held to golden images by QMP's `screendump`. QEMU's standard VGA has the same registers and hasn't been tried. No blanking. §7.45 |
| `display` | `PIXEL_FORMAT_RGB_565` | *runs* | `bochs-display` at 16 bits. `MONO01` and `ARGB_8888` are *model*: the GUI draws them on the host, and no display here takes them |
| `input` | A virtio tablet, as a pointer | *runs* | `virtio-tablet`, on both transports, by QMP's `input-send-event`, through the GUI. Its axes' range is taken to be QEMU's, not read from `ABS_INFO`. Touchscreen controllers are *absent*: QEMU has none |
| `crypto` | virtio | *runs* | `virtio-crypto` with its built-in backend, against NIST's AES-CBC vectors. It offers no other mode |
| `i2s` | virtio's sound device | *runs* | `virtio-sound`, on both transports, by interrupt. Playing recorded by `-audiodev wav` and checked on the host. Capture *runs* only against `-audiodev none`'s silence: nothing here can feed QEMU a signal to capture |
| `i2s` | `hermes,i2s-emul` | *runs* | Every board, and all software: a loopback, and nothing about timing |
| `audio_codec` | Volume and mute, in software, on each device | *runs* | QEMU's sound device has no controls to send them to |
| `audio/dmic` | | *absent* | Nothing in QEMU captures |
| `otp` | SiFive | *runs* | `sifive_u`, with `serial=` |
| `bbram` | CMOS RAM | *runs* | `q35`, across a reset |
| `mdio` | Cadence GEM | *runs* | `sifive_u`'s PHY |
| `ethernet` | Intel 82574L (`ETH_E1000E`, `intel,e1000e`), descriptor rings, MSI-X, MSI and INTx, link from `STATUS`, address from receive address 0 | *runs* | QEMU's `e1000e` on `q35` (64- and 32-bit) and `virt` (arm64, RISC-V 64) over PCIe: all of `tests/net`'s slirp and raw tests. Its address from the EEPROM by EERD is *model*: QEMU always loads receive address 0. Zephyr's `ETH_E1000` is the older 82540EM. §7.61 |
| `ethernet` | Intel 82576 (`ETH_IGB`, `intel,igb`), advanced descriptors, autonegotiation restarted after reset | *runs* | QEMU's `igb`, the same boards and tests. QEMU's drops what overruns its ring, where `e1000e` holds QEMU back |
| `ethernet` | Cadence GEM (`ETH_XLNX_GEM`, `cdns,gem`), Zephyr's `eth_xlnx_gem` | *runs* | `sifive_u`, `xilinx-zynq-a9` and `xlnx-zcu102` (its GEM 0, with its second queue idled): slirp and raw. Zephyr's `xlnx,gem` binding's clocks and buffer sizes aren't taken |
| `ethernet` | SMSC LAN9118 family (`ETH_SMSC911X`, `smsc,lan9220`), Zephyr's `eth_smsc911x` | *runs* | `mps2-an385`'s, on `qemu_cortex_m3`: slirp and raw, so a Cortex-M board has networking |
| `ethernet` | More than one controller in one image | *runs* | `tests/net:two_nics`: the 82574L and virtio-net on two slirp networks, on `q35` and `virt` |
| `ethernet` | Multicast filters: the 82574L's and 82576's multicast table array, the GEM's hash, the LAN9118's hash filter (`Ethernet::set_multicast_filter`) | *runs* | QEMU's models of each, on `tests/net:multicast`: 41 frames to groups the image isn't in kept out by the device, where virtio-net, which has none, lets them all in for the stack to drop. A device lets every multicast frame in until the stack says, so PTP's own device is as it was. §7.66 |
| `ethernet` | Checksum and segmentation offload, VLANs, several queues, jumbo frames, flow control, Wake-on-LAN | *absent* | |
| `reset` | Zynq's FPGA lines | *runs* | `xilinx-zynq-a9`, with its lock |
| `syscon` | MMIO | *runs* | `mps2-an385`'s FPGAIO |
| `led` | On GPIO | *runs* | `mps2-fpgaio`, which only remembers |
| `regulator` | `regulator-fixed` | *runs* | `mps2-fpgaio`, which only remembers |
| `fuel_gauge`, `charger` | Smart battery | *model* | Emulators on the simulated bus |
| `retained_mem` | `hermes::boot::retained_mem` (`RETAINED_MEM`) | *runs* | The application's share of the retained block, not a separate class here; `zephyr,retained-ram` in the devicetree is where retention areas go. §7.39 |
| `smbus` | Under `i2c`, on `ich9` | *runs* | From before: there's no separate class |
| `sdhc` | Under `storage`, on `sdhci-pci` | *runs* | From before: there's no separate class |
| `disk` | NVMe (`NVME`, `nvme-controller`, Zephyr's `drivers/disk/nvme`): admin queue, Identify, one I/O queue pair, Read, Write, Flush, PRPs and PRP lists, namespaces of 512-byte blocks as disks, `NVME_IO_ENTRIES`, `NVME_MAX_NAMESPACES`, `NVME_REQUEST_TIMEOUT` | *runs* | QEMU's `nvme` on `q35` by MSI-X and on arm64's and riscv64's `virt` by INTx, and polled on all three, with FAT the host made and checks, and two `null-co` namespaces. Late completions, a fatal or slow controller and doorbell strides are *model*. Several queue pairs, SGLs, the CMB, namespace management, Write Zeroes and Dataset Management *absent*; QEMU's `nvme` has no MSI. §7.68 |
| `disk` | A semihosted file (`DISK_DRIVER_SEMIHOST`, `zephyr,semihost-disk`) | *runs* | QEMU's semihosting on `qemu_arm64`, `qemu_cortex_a9`, `qemu_cortex_m3`, `qemu_cortex_r52`, `qemu_riscv64` and `qemu_sifive_u`, FAT the host made in QEMU's directory and checks. Not tried on Xtensa. §7.68 |
| `sdhc` | SD over SPI (`SPI_SDHC`, `zephyr,sdhc-spi-slot`): CRC7 and CMD59, R1/R2/R3/R7, data tokens, CRC16 checked on reads and sent on writes | *runs* | QEMU's `ssi-sd` and `sd-card-spi` on `sifive_u`'s QSPI2, 64 MiB and 4 GiB cards with FAT, and an empty slot. QEMU checks no CRC7 or written CRC16, and its R1 doesn't say idle, so readiness is the OCR's: bad CRCs, error tokens, refused writes and endless busy are *model*. CMD18 and CMD25 *absent*. §7.68 |
| `spi` | SiFive (`SPI_SIFIVE`, `sifive,spi0`), polled, with its own chip selects held by `SpiController::hold_cs` and let go by CSMODE's OFF | *runs* | `sifive_u`'s QSPI2, through the SD card above. QEMU keeps a line active under OFF, so a card deselected is *model*. QSPI0's flash isn't tried |
| `sdhc` | BCM2835 SDHost (`SDHC_BCM2835_SDHOST`, `brcm,bcm2835-sdhost`), polled | *runs* | QEMU's `bcm2835-sdhost` on `raspi4b`, the card moved to it by GPIO 48 to 53's function select, with FAT at 64 MiB and 4 GiB. FIFO pacing, busy waits, CRC16 errors and timeouts are *model*: QEMU's has none. §7.68 |
| `sdhc` | Xilinx (`XLNX_SDHC`, `xlnx,versal-8.9a`): the SDHCI driver at its own address, by programmed I/O, so `XLNX_SDHC_PIO` | *runs* | QEMU's `sysbus-sdhci` on `xlnx-zcu102` and `xlnx-versal-virt`, FAT at 64 MiB and 4 GiB. ADMA2, UHS-I, eMMC, and Zynq-7000's `arasan,sdhci-8.9a` *absent*. §7.68 |

**Ported since.** A protocol's label says who's on the other end, as a stack that only agrees with itself proves little. `docs/DESIGN.md` has the detail: §7.25 for SMP, §7.27 for
networking, §7.31 for the time base, §7.32 for interrupt-driven I/O and RTIO, §7.33 for sensors, §7.34 for audio, §7.35 for CAN FD and vehicles, §7.36 for flight, §7.37 for cryptography and TLS, §7.38 for the bootloader and MCUmgr, §7.39 for core dumps, retention, littlefs and ZMS, §7.40 for TrustZone-M and PSA's services, §7.41 for CANopen and EtherCAT, §7.42 for PTP, gPTP, OPC UA and Modbus TCP against strangers, §7.43 for PPP, the modem subsystem and LwM2M, §7.44 for the USB host, §7.45 for the GUI and its displays, §7.46 for C, POSIX and CMSIS-RTOS v2, §7.47 for Renode and real boards, §7.48 for Lakemont, the RISC-V hypervisor and CPU frequency scaling, §7.49 for Bluetooth LE, §7.50 for IEEE 802.15.4, 6LoWPAN and Thread, §7.51 for functional-safety evidence, §7.52 for user mode and paging on 32-bit x86, §7.53 for stack guards by the MPU and PMP, §7.54 for core dumps on Armv6-M, RV32E, 32-bit x86 and Xtensa, §7.55 for floating point on RISC-V, the Cortex-M33 and the Cortex-M55, §7.56 for semihosting, §7.57 for zero-latency and direct interrupts, §7.58 for the GDB stub on 32-bit x86 and Cortex-A, §7.59 for memory protection, user mode and paging on Xtensa, §7.60 for user mode with SMP, §7.61 for Ethernet controllers and the PTP hardware clock, §7.62 for real boards on QEMU, §7.63 for nested interrupts on RISC-V and the GIC, §7.64 for the USB device stack, §7.65 for ivshmem, IPM and the IPC service between machines, §7.66 for multicast groups and filters, mDNS and DNS-SD, DHCPv6, and C's `poll`, `select` and `getaddrinfo`, §7.67 for Bluetooth LE's encryption, bonding, several connections, and a CCM for Renode, §7.68 for NVMe, SD over SPI, the BCM2835 SDHost, a semihosted disk and Xilinx's SDHCI, §7.69 for TLS 1.2, DTLS 1.2, and LwM2M and MCUmgr over DTLS, §7.70 for the kernel's fourth round, §7.29 for the rest.

| Zephyr | Hermes | Label | Notes |
|---|---|---|---|
| `SMP`, `MP_MAX_NUM_CPUS`, `SCHED_CPU_MASK`, IPIs, ticket spinlocks | `CONFIG_SMP` and those | *runs* | `-smp 4` with one host thread per CPU, on four boards. Never on hardware |
| `USERSPACE` with `SMP`: each CPU's memory domain, `arch_mem_domain_*` on every CPU in the domain, the TLB shootdown (`z_x86_tlb_ipi`) | `hermes::domain` per CPU, its `shootdown`; `MemProtect::reload` and `retire` | *runs* | `qemu_arm64_smp`, `qemu_x86_64_smp`, `qemu_riscv64_smp` (PMP per hart) and `qemu_cortex_a15_smp`: `tests/user`, `tests/user_smp`, `tests/loader`, and `tests/user_sync` on one CPU. A shootdown is a reload of the domain's new root or PMP entries, waited for before the old tables go: no ASIDs, no TLBI IS. `MM` and `DEMAND_PAGING` with `SMP`: *absent*. §7.60 |
| `k_fifo`, `k_lifo`, `k_mbox` | `sync::fifo`, `sync::Mailbox` | *runs* | `tests/libs` |
| `lib/os/onoff`, `sys_notify`, `lib/mem_blocks`, `OBJ_CORE` | `onoff`, `notify`, `mem_blocks`, `obj_core` | *runs* | `tests/libs` |
| `lib/os/p4wq` | `hermes::p4wq` | *runs* | Declared threads, and a fixed queue |
| `k_thread_suspend`, `_resume`, `k_wakeup`, `k_thread_priority_set` | `Thread::suspend`, `resume`, `wakeup`, `set_priority` | *runs* | Across CPUs too. A priority change keeps what a mutex lends |
| `HW_STACK_PROTECTION`: `ARM_STACK_PROTECTION`, `BUILTIN_STACK_GUARD`, `MPU_STACK_GUARD`, `MPU_STACK_GUARD_MIN_SIZE_FLOAT`, `PMP_STACK_GUARD`, `PMP_STACK_GUARD_MIN_SIZE` | PSPLIM on Armv8-M; an MPU region on Armv7-M; a PMP entry under `mstatus.MPRV` on RISC-V in machine mode | *runs* | A thread's overflow faults at its stack's bottom, on 3 + 4 + 4 boards, where without it `STACK_SENTINEL` finds it later (`tests/arch_conformance:stack_guard_*`). Kernel threads only: user threads' kernel stacks, Cortex-R52's MPU, arm64 and RISC-V in S-mode *absent*. §7.53 |
| `THREAD_NAME`, `INIT_STACKS`, `THREAD_RUNTIME_STATS` | The same options, and `thread::name`, `stack_unused`, `runtime_stats` | *runs* | And in the shell |
| Per-thread data | `thread::local::ThreadLocal` | *runs* | Not compiler TLS, which stable Rust doesn't have |
| `k_thread_create` from the heap | `thread::dynamic` | *runs* | |
| Per-thread and per-priority slices, `TIMESLICE_PER_THREAD`, `TIMESLICE_PRIORITY`, with `SMP` too | `thread::slice` | *runs* | Each CPU charges its own thread's own length: `tests/smp:slices`, three CPUs at once. An expiry function runs on the boot CPU, in the timer's interrupt, where Zephyr's runs on the thread's CPU. §7.70 |
| Meta-IRQ threads, `NUM_METAIRQ_PRIORITIES` | `kcore::metairq`, the scheduler | *runs* | Preempting cooperative and locked threads, going back to the thread taken from, and with SMP no other CPU taking it: every board, four SMP boards, and kcore's model of several CPUs. Not with `SCHED_FIFO`. §7.70 |
| Triggered work, `k_work_poll_init`, `_submit`, `_submit_to_queue`, `_cancel` | `hermes::poll::TriggeredWork` | *runs* | Every board. Its events' states are as looked at when the wait ends: nothing's taken, as for `poll`. §7.70 |
| `k_work_queue_config.no_yield`, `SYSTEM_WORKQUEUE_NO_YIELD`, `WORKQUEUE_WORK_TIMEOUT`, `SYSTEM_WORKQUEUE_WORK_TIMEOUT_MS` | `hermes::workq::WorkQueueConfig`, `WorkQueue::overran` | *runs* | A queue now yields between items, as Zephyr's do. An item over its time is printed and its queue's thread ended, from the timer's interrupt. Not on the simulator, where no time passes while a thread runs. Zephyr's dedicated-workqueue template is *absent*. §7.70 |
| `k_heap`: `K_HEAP_DEFINE`, `k_heap_alloc` and `_aligned_alloc` and `_calloc` with a timeout, `k_heap_realloc`, `k_heap_free`; `sys_heap_runtime_stats_get`, `_reset_max` | `hermes::kheap`, `k_heap_define!` | *runs* | Every board. Statistics are always kept, so `SYS_HEAP_RUNTIME_STATS` would change nothing and isn't added. §7.70 |
| `sys_multi_heap`, `MULTI_HEAP` | `hermes::kheap::multi` | *runs* | Every board, with a chooser by number. §7.70 |
| `SYS_HEAP_HARDENING_BASIC`, `_FULL`, `_EXTREME` | `kcore::heap::Hardening` | *runs* | Canaries in each chunk, checked on free and realloc; a write past the end stops the kernel at the free, on every board. `_NONE` and `_MODERATE` would change nothing here, and `SYS_HEAP_CANARIES_RANDOM` is *absent*: the canary is the chunk's place and size, mixed. §7.70 |
| `DEVICE_DEPS`: `device_required_handles_get`, `device_supported_handles_get` | `device::required`, `supported`, `order_violations` | *runs* | From edtlib's dependencies; a device that starts before what it requires is printed at boot. `DEVICE_DEPS_DYNAMIC` and injected handles are *absent*. §7.70 |
| `DEVICE_DEINIT_SUPPORT`: `device_deinit`, `device_init` | `device::deinit`, `init`, `device_define!`'s `deinit` | *runs* | Every board. With `DEVICE_DEPS`, refused while a device that depends on it is ready, which Zephyr leaves to the caller. §7.70 |
| `ARCH_STACKWALK`, `arch_stack_walk`; `EXCEPTION_STACK_TRACE`; `FRAME_POINTER` | `hermes::stackwalk` | *runs* | On `qemu_arm64`, `qemu_riscv32`, `qemu_riscv64`, `qemu_x86_64` and their SMP boards: a fault's and a panic's backtrace, looked up by the runner in the ELF's symbols. 32-bit Arm, x86, MIPS, SPARC and Xtensa *absent*. §7.70 |
| `NULL_POINTER_EXCEPTION_DETECTION_MPU`, `CORTEX_M_NULL_POINTER_EXCEPTION_PAGE_SIZE` | `drivers/src/memprot/armv7m_mpu.rs` | *runs* | On Cortex-M3, M4 and M7: a region no one may touch at 0, the image's code above it. Not on Armv8-M, or with `SRAM_VECTOR_TABLE`; `_DWT` *absent*. §7.70 |
| `NULL_POINTER_EXCEPTION_DETECTION_PMP`, `NULL_POINTER_EXCEPTION_REGION_SIZE` | `drivers/src/memprot/pmp.rs` | *runs* | RISC-V 32, 64 and 64 SMP: a locked entry 0, so machine mode is held to it. §7.70 |
| `ZVFS_EVENTFD`: `eventfd`, `eventfd_read`, `eventfd_write` | `lib/c/src/posix/eventfd.rs` | *runs* | Not in `poll`. §7.70 |
| C11 threads, `COMMON_LIBC_THRD` | `<threads.h>`, `lib/c/libc/threads.c` | *runs* | Over the pthreads. §7.70 |
| `uname` | `lib/c/src/posix/api.rs` | *runs* | With `POSIX_API`. §7.70 |
| `POSIX_THREAD_CPUTIME`: `CLOCK_THREAD_CPUTIME_ID`, `pthread_getcpuclockid` | `lib/c/src/posix/clock.rs` | *runs* | By `THREAD_RUNTIME_STATS`. `POSIX_CPUTIME` *absent*. §7.70 |
| `BOOTARGS`, `BOOTARGS_STRING`, `DYNAMIC_BOOTARGS` | `lib/c/src/bootargs.rs`, `arch/x86_64/src/cmdline.rs` | *runs* | A string on every board; QEMU's `-append` by PVH on x86-64. Other loaders *absent*. §7.70 |
| `sys_hashmap`, `sys_hash32` | `hash_map`, `hash` | *runs* | Open addressing, fixed capacity. FNV-1a, djb2 and MurmurHash3 against known answers |
| `lib/utils/json` | `json` | *runs* | A reader and a writer. Refuses what RFC 8259 does |
| `base64`, `cobs`, `hex`, `utf8` | Same names | *runs* | RFC 4648's vectors; the published COBS examples |
| `lib/utils/rb`, `bitarray`, `min_heap`, `winstream` | Same names | *runs* | |
| `timeutil`, `getopt`, `lib/uuid` | Same names | *runs* | `uuid` has text and version 4; version 5 needs SHA-1, which isn't here |
| ARP, IPv4, IPv6, ICMP, NDP, SLAA, UDP, TCP, sockets | `hermes::net` | *runs* | QEMU's libslirp, the host's sockets behind it, and hand-written frames. Loss and congestion control are *model*. On `virtio-net`, loopback, and §7.61's four controllers |
| DHCPv4 | `Interface::start_dhcp` | *runs* | libslirp's server. Renewal, rebinding and NAKs are *model* |
| HTTP, TFTP | `net::http`, `net::tftp` | *runs* | Python's HTTP server and client; libslirp's TFTP server |
| DNS, SNTP, MQTT, CoAP, WebSocket | `net::dns` and so on | *runs*, against servers in `tools/net_peer` | No third-party implementation here |
| `NET_IPV4_IGMP`, `NET_IPV4_IGMPV3`, `NET_IPV4_IGMP_ROBUSTNESS`, `NET_IF_MCAST_IPV4_ADDR_COUNT`: IGMPv2 and v3, a host's | `kcore::net::mcast`, `Interface::join`, `UdpSocket::join_multicast` | *runs*, against scapy and Linux | scapy 2.8.0's layers reading every report and writing the queries, Linux's sockets on both ends of a group, on a tap device; 10 runs over virtio-net and §7.61's four controllers. Any-source only: no source lists or source-specific queries, no report suppression. §7.66 |
| `NET_IPV6_MLD`, `NET_IPV6_MLD_V1_COMPAT`, `NET_IPV6_MLD_ROBUSTNESS`, `NET_IF_MCAST_IPV6_ADDR_COUNT`: MLDv2, and v1 with a v1 querier | The same | *runs*, against scapy and Linux | The same. Solicited-node groups reported only in answer to a general query |
| `MDNS_RESPONDER`, `DNS_SD` | `kcore::net::mdns`, `hermes::net::mdns` | *runs*, against python-zeroconf | zeroconf 0.154.0 browses for and resolves the image's service, its type by the meta-query, its host's A and AAAA, on 4 boards and the 82574L. No probing or conflicts, known-answer suppression, NSEC or goodbyes. §7.66 |
| `MDNS_RESOLVER` | `hermes::net::dns::resolve` for `.local` | *runs*, against python-zeroconf | One-shot queries from an ordinary port, answered to it |
| `NET_DHCPV6`: Solicit, Advertise, Request, Reply, Renew, Rebind, IA_NA and IA_PD | `kcore::net::dhcpv6`, `Interface::start_dhcpv6` | IA_NA and its renewal *runs*, against dnsmasq; IA_PD *runs*, against our own server; Rebind, expiry and NoBinding *model* | dnsmasq 2.92, unprivileged in the run's namespace; dnsmasq has no prefix delegation, so a server written with scapy's DHCPv6 layers gives a /56. No rapid commit, Confirm, Release, Reconfigure or information-request. §7.66 |
| Modbus TCP | `net::modbus` | *runs*, against pymodbus | pymodbus 3.16.2's client on the PLC by function codes 1 to 6, 15 and 16 and its exceptions, and the image's client on pymodbus's server, on four boards |
| Modbus RTU | `kcore::modbus` | *model* | Known CRCs. There's nothing on a serial line to talk to |
| `PTP`: an ordinary clock, BMCA, E2E delay, two-step Sync, in UDP over IPv4 (`PTP_UDP_IPv4_PROTOCOL`) and on Ethernet (`NET_L2_PTP`) | `kcore::ptp`, `hermes::ptp` | *runs*, against linuxptp's `ptp4l` | linuxptp 4.2, built from source by Bazel, on a tap device: the image follows it as grandmaster, then serves time to a second `ptp4l` as slave, which measures it. Four boards. Software timestamps at both ends. One port, ordinary clock only; no unicast, IPv6, management or boundary clock. §7.42 |
| `NET_GPTP`: 802.1AS-2020, Pdelay, P2P, asCapable, Follow_Up information and path trace | `Config::GPTP` | *runs*, against `ptp4l` with linuxptp's `gPTP.cfg` | The same, but with a neighbour delay threshold of 10 ms rather than 800 ns, which software timestamps on QEMU don't meet. One domain; no `syncReceiptTimeout` |
| `PTP_CLOCK`, `ptp_clock_get`, `_set`, `_adjust`, `_rate_adjust` | `hermes::ptp_clock` | *runs* | A software clock over the system timer's counter, or with `NET_PKT_TIMESTAMP` a device's own, below |
| `ptp_clock` drivers: `ptp_clock_adjust_rate` in scaled ppm (Zephyr's newest), `_rate_adjust`'s ratio over it, set, get, adjust | `hermes_drivers::ptp_clock`, the 82574L's and 82576's SYSTIM (`ETH_E1000E_PTP_CLOCK`, `ETH_IGB_PTP_CLOCK`) | *runs* | QEMU's SYSTIM against the system timer: +200 ppm seen as +199.8 to +200.1 on both parts on `q35` and `virt`. Rate in hardware, set and stepped as an offset in software, as Linux's timecounter does: QEMU ignores writes to SYSTIM, and moves it the wrong way when TIMINCA is written, which the driver takes out. §7.61 |
| Hardware timestamps (`NET_PKT_TIMESTAMP`) | `Ethernet::send_timestamped`, `receive_timestamped`; `hermes::ptp` | *runs*, on QEMU's model of the 82576 | Every event message sent, and on arrival PTP on Ethernet of one message type at a time, which is all QEMU's `igb` stamps: never UDP on arrival. QEMU's `e1000e` stamps nothing. A stamp is QEMU's virtual clock as its model handles the frame, not a PHY's. Against `ptp4l` on a tap device, gPTP and UDP, on `q35` and `virt` |
| PTP and the IP stack on one device, transparent and boundary clocks, `PTP_UDP_IPv6_PROTOCOL` | | *absent* | Transparent clocks' corrections are taken off, and *model*: only hand-written messages have had them |
| OPC UA server (not in Zephyr): UA TCP, UA Binary, SecurityPolicy None, anonymous sessions, GetEndpoints, FindServers, Browse, BrowseNext, TranslateBrowsePathsToNodeIds, Read, Write, data change subscriptions | `kcore::opcua`, `hermes::opcua` (`OPCUA_SERVER`) | *runs*, against asyncua's client | asyncua 2.1.0 on a tap device, on four boards, and against the same server on the host. After the Micro Embedded Device Server profile, but one session at a time, not two; no security policies, chunking, methods, events or history |
| ISO-TP | `hermes::isotp` | *runs*, against itself and Linux's | On `can_loopback`, on every threaded board; the 2016 edition's CAN FD frames and 32-bit lengths too, between Versal's two CANFD controllers, and against Linux's `CAN_ISOTP` on Versal and a Kvaser |
| UDS, ISO 14229-1: not in Zephyr | `hermes::uds` | *runs*, the server against a tester on Linux's ISO-TP, and against its own client | Sessions, S3, security access with a pluggable algorithm, data by identifier, routines, reset, response pending, and downloads into a flash partition. The client's only met this server. §7.35 |
| SAE J1939: not in Zephyr | `hermes::j1939` | *runs*, against itself and Linux's `CAN_J1939` | Address claiming with contention, BAM and RTS/CTS. Linux's is a stranger for the transport protocol only, as its addresses here are static |
| `drivers/lin.h` | `kcore::lin` | *model* | Schedule tables, master and slaves, both checksums, over a UART abstraction. The protocol, not a controller class like Zephyr's, and there's no LIN bus to run on |
| `TICKLESS_KERNEL`, `sys_clock_set_timeout` | `CONFIG_TICKLESS_KERNEL`, a one-shot `Timer::set_alarm` on every timer | *runs* | Every board, SMP ones too: an idle second is 1 to 4 timer interrupts, and without the symbol one a tick. `tests/timing:tickless`, `tickful`. See `docs/DESIGN.md` §7.31 |
| `cortex_m_systick`, tickless | `drivers/src/timer/systick.rs` over `kcore::clock::Reloading` | *runs*, and *model* for what QEMU can't be made to do | Six M boards. A host held up across a reload is tested only against the model, in `kcore`'s tests |
| `apic_timer`, one-shot | The LAPIC as alarm, the TSC as clock, measured against it at boot | *runs* | `q35` on 32 and 64 bits, and with 4 CPUs. Zephyr's `apic_tsc` TSC-deadline mode is *absent*: QEMU's TCG doesn't offer it |
| nRF TIMER as the system timer | `drivers/src/timer/nrf_timer.rs`, free-running with a capture and a compare | *runs* | `microbit`. Zephyr uses the RTC, which QEMU's nRF51 hasn't got |
| `K_USEC`, `K_TICKS`, `K_TIMEOUT_ABS_TICKS`, `k_usleep` | `Timeout::from_micros`, `from_ticks`, `from_duration`, `time::sleep_us`, `sleep_until`, `sync::Timer::start_us` | *runs* | Rounded up to ticks, a millisecond each unless the image raises the rate, as `tests/timing:micros` does to 100,000 |
| `k_busy_wait`, `k_cycle_get_64`, `sys_clock_hw_cycles_per_sec` | `time::busy_wait_us`, `cycles`, `cycles_per_sec` | *runs* | On the system timer's own counter. On `native_sim` it's ticks |
| Interrupt nesting | Cortex-M's NVIC by itself; `NESTED_INTERRUPTS` elsewhere | *runs* | `tests/timing:nesting` holds every port to whether the timer gets into a handler, and `tests/irq:nesting` to more urgent in, same or less urgent waiting, a line's own raise waiting, rescheduling at the outermost end only, and the interrupt stack holding a handler at every priority. Off unless asked, as handlers ran masked before. §7.63 |
| `RISCV_NESTED_INTERRUPTS`, `RISCV_HAS_NESTED_INTERRUPTS` | `drivers/src/intc/plic.rs`: the PLIC's threshold, and `mie`/`sie` for the mode's own lines | *runs* | 10 RISC-V boards, M-mode and S-mode, and `qemu_riscv64_smp`. Local lines go by the priority they're connected with, not Zephyr's fixed MEI > MSI > MTI. `RISCV_HAS_CUSTOM_NESTED_INTERRUPTS` *absent*: no SoC here brings its own controller. §7.63 |
| Nesting on a GIC (Zephyr's arm64 and Cortex-A/R, always) | `NESTED_INTERRUPTS`, by the running priority | *runs* | 16 boards with GICv1, v2 and v3, AArch64 and Cortex-A/R, and 2 SMP ones. Not AArch64 with FP, whose handlers have nowhere to keep FP registers. §7.63 |
| `NESTED_INTERRUPTS` on x86 | | *absent* | A line's vector is its number, so the LAPIC's classes order lines by number, not priority: vectors would have to be given out by priority, as Zephyr's are. §7.63 |
| `CPU_CORTEX_M_HAS_BASEPRI`: irq_lock by BASEPRI, at `_EXC_IRQ_DEFAULT_PRIO` | `arch/arm32/src/cortex_m.rs` | *runs* | Every M core but v6-M, which keeps PRIMASK. Priorities moved down by `_IRQ_PRIO_OFFSET`, as Zephyr's. Everything of `tests/kernel`, `arch_conformance`, `fpu`, `user`, `timing` and `trustzone` on those boards. §7.57 |
| `ZERO_LATENCY_IRQS`, `ZERO_LATENCY_LEVELS`, `IRQ_ZERO_LATENCY` | `irq::connect_with_flags`, `irq::IRQ_ZERO_LATENCY` | *runs* | `tests/irq:zero_latency`: taken under irq_lock, nested, and inside a handler holding it, where an ordinary line waits, on 9 boards, and with 2 levels on 2. Nothing checks that such a handler keeps out of the kernel. §7.57 |
| `IRQ_DIRECT_CONNECT`, `ISR_DIRECT_DECLARE`, `ISR_DIRECT_HEADER`, `_FOOTER`, `_PM`; `SRAM_VECTOR_TABLE` | `irq::connect_direct`, `isr_direct_declare!`, `irq::direct_pm` | *runs*, on Cortex-M | Into a vector table in RAM, at run time, where Zephyr's is written at build time. `tests/irq:direct`: no common handler in between, by `IRQ_TEST_HOOK`'s count; a reschedule only if asked. Entry overhead not measured: no cycle counter on QEMU's M profile. RISC-V *absent*: one `mtvec` for every PLIC line and no CLIC on QEMU. Cortex-R, 32-bit x86 and posix *absent* |
| Interrupt and timer latency | `tests/timing:latency`, `latency_realtime` | *runs*, on QEMU | Under `-icount`, in QEMU's instructions, not a CPU's: no cycle-accurate emulator here, and no hardware |
| `uart_irq_*` | `UartIrq`, `uart::Port::irq_driven` (`UART_INTERRUPT_DRIVEN`) | *runs* | PL011, NS16550 by memory and port, CMSDK, SiFive, Cadence, as each board's console: 22 boards. §7.32 |
| `uart_tx`, `uart_rx_enable` and the rest of the asynchronous API | `uart::Port` (`UART_ASYNC_API`) | *runs* | The same 22, with the runner writing down the line at full rate; a buffer swap loses nothing. Not over DMA: nothing on QEMU paces one. Line errors are *model* |
| `CONFIG_SPI_PL022_INTERRUPT` | The same | *runs* | QEMU's PL022, whose frames all move inside the write that sends them, so nothing else runs during a transaction there |
| Interrupt-driven I2C | | *absent* | Versatile's SBCon has no interrupt; ICH9's is PCI INTx, which isn't routed here |
| `subsys/rtio`: SQEs, CQEs, chains, transactions, mempool reads, multishot, cancelling, callback, delay, NOP, tiny writes | `hermes::rtio` (`RTIO`), rules in `kcore::rtio` | *runs* | 39 boards with threads, and the host. `RTIO_OP_AWAIT`, I3C and the I2C configure and recover ops aren't here |
| `rtio_workq`, I2C and SPI iodevs | `RTIO_WORKQ`, `I2cIodev`, `SpiIodev` | *runs* | QEMU's SBCon with a TMP105 and an AT24, and its PL022 in loopback, on `qemu_cortex_m3`; the simulated buses on 39 boards |
| A UART iodev | `rtio_uart_iodev!` | *runs* | 22 consoles, and `samples/serial_rtio` |
| Sensor fusion, which Zephyr leaves to its sensing subsystem's sensors | `kcore::sensor::fusion`: quaternions, fixed-rate integration, Madgwick's filter | *runs* | Host tests against known rotations and a simulated flight; `samples/attitude` on 39 boards, fed by the LSM6DSO's emulator. No magnetometer, so yaw drifts |
| `subsys/dsp` | `hermes::dsp`: Q15/Q31, FIR, biquads, real FFT, Goertzel, mixer, rate converter, oscillator | *runs* | Host tests against NumPy with stated bounds; `samples/synth` on 41 boards, in fixed point on those with no FPU |
| SBUS, as Zephyr's `input_sbus` reads it; CRSF | `kcore::rc`, `hermes::rc` on the console's input | *runs*, against streams `tools/flight_frames` makes from the protocols' descriptions, fed by the host | 39 boards. The line's rate, parity and inversion are a UART's, which QEMU doesn't model, so only the bytes are shown. PPM from PWM capture is *model* |
| DShot, OneShot125, OneShot42, Multishot (not in Zephyr) | `kcore::esc`, `hermes::esc` | Analog ones *runs* on QEMU's SiFive PWM, by its registers; DShot *model* | DShot's frames, DMA burst buffers and bidirectional GCR answers are held to the protocol's own example and a model of the line. No timer here has DMA to its compares |
| MAVLink 2 (not in Zephyr) | `kcore::mavlink`, messages generated from MAVLink's XML by `tools/mavgen` | *runs*, against pymavlink 2.4.50's frames on every board, and a Python ground station in `tools/net_peer` over slirp | Signing, with replays refused. Version 1 read, not written. No serial transport, no routing |
| DroneCAN, UAVCAN v0 (not in Zephyr) | `kcore::can::dronecan`, `hermes::dronecan` | *runs*, against itself | Two nodes on `can_loopback` on 39 boards, and across QEMU's two SJA1000s on q35 and virt. Encoding held to pydronecan 1.0.27's frames on the host. NodeStatus, GetNodeInfo, ESC RawCommand only |
| Failsafe (not in Zephyr) | `kcore::failsafe`, `hermes::failsafe` on `task_wdt` | *runs* | Hold, land and stop on a lost link, a receiver's flag or lost GNSS; stop on a late loop from the watchdog's interrupt. Every board |
| Software crypto (mbedTLS's or PSA's): SHA-2, HMAC, HKDF, AES-GCM, ChaCha20-Poly1305, X25519, Ed25519, ECDSA P-256 verify, and P-256 signing for the Secure image | `hermes::crypto`, from RustCrypto's and dalek's crates | *runs* | Against the RFCs' and NIST's vectors on all 37 boards, SPARC's big end included; Ed25519 and P-256 not on the two with 16 KiB of RAM. Not checked for timing anywhere |
| `CSPRNG_ENABLED`, `sys_csrand_get`, `TEST_RANDOM_GENERATOR` | `CSPRNG`, `crypto::rng`, the same | *runs* | HMAC-DRBG, against NIST's DRBGVS, seeded by virtio-rng on PCI and MMIO. Refuses with no entropy device |
| TLS 1.3 on sockets (`NET_SOCKETS_SOCKOPT_TLS`) | `NET_TLS`, `net::tls::TlsStream` | *runs*, against OpenSSL | Python's `ssl`, both as server and as client, on four boards. Two AEAD suites, X25519, Ed25519 and P-256 certificates, no RSA, no resumption. RFC 8448's trace on the host |
| TLS 1.2 on `NET_SOCKETS_SOCKOPT_TLS`: ECDHE_ECDSA (X25519, P-256; Ed25519 and P-256 keys) with AES-128/256-GCM, ChaCha20-Poly1305, AES-128-CCM-8; PSK with AES-128-GCM and CCM-8; extended master secret required; renegotiation refused; 1.3 and 1.2 on one connection | `NET_TLS`, `TlsStream`, `hermes_crypto::tls::v12` | *runs*, against OpenSSL | `openssl s_server`/`s_client` on the host, both roles, every suite; Python's `ssl` through QEMU on four boards, both roles. PRF held to the TLS list's vectors and OpenSSL's `TLS1-PRF`. No RSA, resumption or client certificates. §7.69 |
| `TLS_CREDENTIALS`, `TLS_MAX_CREDENTIALS_NUMBER`; `TLS_SEC_TAG_LIST`, `TLS_HOSTNAME`, `TLS_CIPHERSUITE_LIST`, `TLS_PEER_VERIFY` | `hermes::net::tls_credentials`, `Credentials::from_tags`, `ClientConfig`'s fields | *runs* | Certificates checked against the tags' anchors through QEMU; a server's chain, key (PKCS #8 or SEC 1 DER) and PSK from tags. Fields, not socket options: C's sockets have no TLS, *absent*. §7.69 |
| DTLS 1.2 (`NET_SOCKETS_ENABLE_DTLS`): epochs, the replay window, stateless cookies, fragments, flights retransmitted with `TLS_DTLS_HANDSHAKE_TIMEOUT_MIN`/`MAX`, `TLS_DTLS_ROLE` | `hermes::net::dtls::DtlsSocket`, `hermes_crypto::tls::dtls` | *runs*, against OpenSSL | `openssl s_server -dtls1_2` and `s_client -dtls1_2`, on the host and through QEMU on four boards, with a relay losing datagrams on purpose. One peer a socket. `TLS_DTLS_CID` *absent*. §7.69 |
| HTTPS, `MQTT_LIB_TLS` | `http::request_tls`, `MQTT_LIB_TLS` | *runs*, against OpenSSL | Python's HTTP server and the peer's broker, on TLS |
| Signed loadable modules (llext has none) | `MODULE_SIG`, `MODULE_SIG_FORCE`, `MODULE_SIG_KEY` | *runs*, against itself | Ed25519, signed at build time by `tools/module_sign`; changed, unsigned and other-key modules refused |
| MCUboot: signed images, swap using scratch, test and confirm, revert | `boot/mcuboot` (`MCUBOOT`), `hermes_dfu::{image, trailer, swap}` | *runs*, against MCUboot's imgtool 2.1.0 | `qemu_arm64`, `qemu_riscv32`, `qemu_riscv64`, whose CFI flash QEMU keeps in a file; QEMU killed mid-swap and resumed. MCUboot's image format and trailers; progress in a log in the scratch partition rather than the trailers. RAM load only, Ed25519 only, one image. Swap using move, direct-XIP, encryption, ECDSA, RSA: *absent*. Not on SMP boards or hardware |
| `MCUBOOT_DOWNGRADE_PREVENTION` | The same | *runs* | By major, minor and revision |
| `imgtool sign` | `tools/image_sign`, `hermes_signed_image` | *runs*, against imgtool | The same bytes as imgtool's, `--pad` and `--confirm` too |
| `BOOTLOADER_MCUBOOT`, `dfu/mcuboot.h`: `boot_request_upgrade`, `boot_write_img_confirmed` and the rest | `hermes::dfu::mcuboot` | *runs* | Under the bootloader, on the same three boards |
| `IMG_MANAGER` (`flash_img`), `STREAM_FLASH` | `hermes::dfu::{flash_img, stream_flash}` | *runs* | Erasing as it goes, as with `STREAM_FLASH_ERASE` |
| `MCUMGR`, `MCUMGR_GRP_IMG`, `MCUMGR_GRP_OS`: list, upload, test, confirm, erase, echo, reset, parameters | `hermes::mcumgr`, `hermes_dfu::{cbor, smp, mgmt}` | *runs*, against a client written from the SMP documentation | `tools/mcumgr`, Python's standard library, as no third-party client is on this host. Zephyr's error numbers in `rc`, not SMP 2's `err`. Filesystem, shell, statistics and settings groups *absent* |
| `MCUMGR_TRANSPORT_UART` | `mcumgr::uart` | *runs* | On the console, sharing it with text. `samples/dfu` |
| `MCUMGR_TRANSPORT_UDP` | `mcumgr::udp` | *runs* | Port 1337, through QEMU's user network from the host |
| `MCUMGR_TRANSPORT_UDP_DTLS`, `MCUMGR_TRANSPORT_UDP_DTLS_TLS_TAG` | `mcumgr::udp` | *runs*, against OpenSSL | `tools/mcumgr` with `openssl s_client -dtls1_2` as its pipe, a PSK: an image uploaded, tested, reset into and confirmed on the three bootloader boards; SMP in the clear unanswered, and a client with no PSK refused though the tag has a certificate. PSK suites only, and a tag without a PSK isn't served, as client certificates (`_CLIENT_AUTH`) are *absent*. §7.69 |
| DFU over USB, `USBD_DFU` | | *absent* | The device side runs now (§7.64), but nothing here is a DFU host: neither the host stack of §7.44 nor QEMU speaks it |
| `subsys/debug/coredump`: Zephyr's format, the logging backend's `#CD:` lines | `hermes::coredump` (`DEBUG_COREDUMP`, `DEBUG_COREDUMP_BACKEND_LOGGING`, `DEBUG_COREDUMP_MEMORY_DUMP_MIN`, `_LINKER_RAM`, `DEBUG_COREDUMP_THREAD_STACK_TOP_LIMIT_FOR_CURRENT`) | *runs*, against Zephyr's own `coredump_serial_log_parser.py`, parser and GDB stubs, and GDB through `coredump_gdbserver.py` | Registers saved by RISC-V (32 and 64, M and S mode, and RV32E), AArch64, x86_64, 32-bit x86 (and Lakemont), Xtensa (dc233c) and every Cortex-M, Armv6-M included, on 15 boards (§7.54, and RISC-V's and the M33's with FP in §7.55). GDB doesn't read Xtensa's, as no GDB on the host has the dc233c's register numbers: Zephyr's parser and `tools/coredump` do. 32-bit Arm A and R, MIPS and SPARC, which Zephyr has no target code for, save none: *absent* there. No thread metadata block, no `MEMORY_DUMP_THREADS`, no SMP snapshots |
| `DEBUG_COREDUMP_BACKEND_FLASH_PARTITION` | `coredump::stored`, on `coredump_partition` | *runs* | A header of its own, written last, with a CRC-32, so a dump cut short is never found: power cut at every operation on the host. QEMU's CFI flash on 3 boards, flash in retained RAM on 12 (4 KiB of it on the Cortex-M0; not Xtensa's `sim`, which can't reset). No in-memory, UDP or shell backend |
| `SEMIHOST`, `arch/common/semihost.h`: `semihost_exec`, `semihost_open`, `_close`, `_read`, `_write`, `_seek`, `_flen`, `_poll_in`, `_poll_out` | `hermes::semihost`, on each port's `semihost_exec` (`ARCH_HAS_SEMIHOST`) | *runs*, with QEMU answering and the test's runner putting and checking files on the host | `bkpt 0xab` on Cortex-M, `svc 0x123456` in Arm state on Cortex-A and R, `hlt 0xf000` on arm64, `slli`/`ebreak`/`srai` on RISC-V, `simcall` on Xtensa with Arm's calls mapped onto the simulator's, on 9 boards (§7.56). Results are Rust's: `read` answers what it read, `Error::EndOfFile` at the end. QEMU's Arm semihosting writes an `a` mode file from the start, so append isn't tested; Xtensa has no `SYS_ERRNO`, its `open` takes the host's flags, so Linux's, and Zephyr's `break 1, 14` isn't answered by QEMU. Other calls (`clock`, `time`, `remove`, ...) only by `exec` |
| `SEMIHOST_CONSOLE` | The console by `SYS_WRITEC` instead of the chosen UART | *runs* | `qemu_cortex_m3`, `r52`, `arm64`: the test's lines reach the runner through QEMU's standard error. Output only, so not with `CONSOLE_INPUT` or the shell |
| `subsys/debug/gdbstub`, `GDBSTUB`, `GDBSTUB_SERIAL_BACKEND`, `GDBSTUB_BUF_SZ`, `GDBSTUB_ENTER_IMMEDIATELY`; `arch/x86/core/ia32/gdbstub.c`, `arch/arm/core/gdbstub.c` | `hermes::gdbstub`, `kcore::gdbstub`, each port's `gdb` (`ARCH_HAS_GDBSTUB`) | *runs*, against the host's GDB 17 | On the UART chosen as `hermes,gdbstub-uart`, QEMU's second `-serial`: `qemu_x86`, `qemu_x86_lakemont`, `qemu_cortex_a9`, `qemu_cortex_a15` and `qemu_cortex_a15f`. A breakpoint, registers read, memory read and written, a step of an instruction and of a return, in `tests/gdbstub`. Software breakpoints only (`Z0`); a step is x86's TF; GDB steps an Arm by breakpoints of its own, and the stub's own Arm step, by breakpoints where the instruction goes (QEMU has no mismatch breakpoint), is *model*. No Xtensa, no hardware breakpoints or watchpoints, no SMP, no Ctrl-C while running. §7.58 |
| `k_sys_fatal_error_handler` | `hermes::on_fatal_error` | *runs* | Rebooting from it, in `samples/crash_report` on 25 boards |
| `subsys/retention`, `zephyr,retention` | `hermes::retention` (`RETENTION`) | *runs* | Zephyr's layout, prefix, data, CRC-8/16/32; through a reset the image asks for and one from QEMU's `system_reset`, on 32 boards, and the second alone on 5 that can't reset themselves. Not on LEON3, whose QEMU crashes with qtest |
| `RETENTION_BOOT_MODE`, `bootmode_set`, `bootmode_check` | `retention::boot_mode` | *runs*, with no bootloader to read it | The area `zephyr,boot-mode` chooses. No `blinfo`: there's no MCUboot |
| `FILE_SYSTEM_LITTLEFS`, littlefs | `hermes::littlefs`, `kcore::fs::littlefs` | *runs*, against littlefs 2.11's C | littlefs 2.1's own format, written here, not littlefs's C linked in: images made by C read here and by this read in C, 150 operations each way in five geometries, on the host and on QEMU's CFI flash on 3 boards. Power cut at every program and erase on the host, and QEMU killed mid-write 10 times on each of 3 boards. No user attributes set or read, no bad-block relocation, no littlefs 1 |
| `subsys/kvss/zms`, `ZMS` | `hermes::zms`, `kcore::storage::zms` | *runs*, against itself | ZMS's layout with 32-bit IDs: ATEs with CRC-8 and cycle counts, values of 8 bytes in their ATE, data CRCs always on, memory written in place. Power cut at every operation four ways on the host, and QEMU killed mid-write 6 times on each of 3 boards' CFI flash. No lookup cache, no 64-bit IDs. Nothing else reads its flash here, so the format is held to Zephyr's code as read, not as run |
| `SETTINGS_ZMS` | `settings::use_zms` | *runs*, against itself | `settings_zms.c`'s hashed names, collision chain and linked list, repaired after a cut. Across real resets on 6 boards |
| `hwinfo_get_reset_cause` | `hwinfo::reset_cause` | *model* of a reset cause register, from retained RAM | No QEMU machine here models one; power-on, software, watchdog (by its own flag) and unknown, which a reset button or `system_reset` is. QEMU's resets never lose RAM, so a power failure is only ever the image wiping its own block |
| `TRUSTED_EXECUTION_SECURE`, `ARM_TRUSTZONE_M`: a Secure image that sets up the SAU, the SoC's MPCs and PPCs, NSCCFG and ITNS, and starts Non-secure state by BXNS | `boards/qemu_cortex_m33_ns/secure` on `hermes_tz::secure` | *runs* | QEMU's `mps2-an505`, every address from AN505 and checked in the guest by its ID registers. Not TF-M, which Zephyr uses and which isn't ported. QEMU's PPCs don't raise the bus error SECRESPCFG asks for, so a PPC's refusal is reported by its interrupt |
| `TRUSTED_EXECUTION_NONSECURE`, a `_ns` board | `qemu_cortex_m33_ns`, EXC_RETURN per thread | *runs* | The arch conformance suite and the stack limit test in Non-secure state. Not in `EVERY_BOARD` |
| Faults from Non-secure state taken by the Secure image | SecureFault, BusFault, and the PPCs' interrupt | *runs* | `tests/trustzone:isolation`: the IDAU, the SAU, an MPC and a PPC, each where it decides |
| CMSE entry functions, `cmse_check_address_range` | Veneers in assembly; `hermes_tz::cmse` | *runs* | Stable Rust has no `cmse-nonsecure-entry`. TT knows no MPC, so pointers are also checked against what was given away |
| `ARM_NONSECURE_PREEMPTIBLE_SECURE_CALLS` | `hermes::tz`: a mutex, or without the symbol the scheduler lock | *runs* | A thread switched out in Secure state and back; three threads calling at once. Not from interrupts or user mode |
| FF-M's SFN model: `psa_call` with in and out vectors, PSA's status codes | `Call::Psa`, `hermes_psa::abi`, `hermes::psa` | *runs* | Every array and buffer checked by TT and against the memory given away, copied in before use and out after; one call at a time. No IPC model, no client identity beyond "Non-secure", services not isolated from each other |
| `PSA_CRYPTO_CLIENT`, `TFM_PARTITION_CRYPTO`: keys by ID, import, generate, destroy, export, export public; ECDSA P-256 and Ed25519 sign and verify; AES-GCM, ChaCha20-Poly1305; SHA-2; `psa_generate_random` | `hermes::psa::crypto`, `hermes_psa::crypto` in the Secure image | *runs* | `tests/trustzone:psa_crypto`: RFC 6979 and RFC 8032 signatures, no secret ever exported. Persistent keys survive a reset. No derivation, MACs, ciphers, multipart operations or RSA. Entropy is the host's `/dev/urandom` by semihosting, *model*: the AN505 has no TRNG |
| `TFM_PARTITION_INTERNAL_TRUSTED_STORAGE`, `SECURE_STORAGE`: `psa_its_*` | `hermes::psa::its`, ITS in the last 64 KiB of SSRAM2 | *runs*; across power off *model* | Faults from Non-secure state at either alias. Kept across a reset that keeps power, by `psa_persist`; QEMU's SSRAM doesn't outlive QEMU, and a semihosted file would be the Non-secure image's to open too |
| `TFM_PARTITION_PROTECTED_STORAGE`: `psa_ps_*` | `hermes::psa::ps`, on the last 64 KiB of SSRAM3 | *runs* | AES-256-GCM under a key from the HUK, with a rollback counter in ITS: each byte changed, and an old copy put back, refused, from Non-secure state. The HUK is made at first boot, *model* |
| `TFM_PARTITION_INITIAL_ATTESTATION`: `psa_initial_attest_get_token` | `hermes::psa::initial_attestation` | *runs*, verified on the host by its own CBOR, COSE and P-256 in Python | EAT as COSE_Sign1 with ES256, profile `PSA_2_0_0`, the challenge, instance ID, boot seed, implementation ID and both images' hashes. The IAK is a development key built in, *model* of provisioning |
| TF-M itself, PSA Firmware Update, MCUboot ahead of the Secure image | | *absent* | The services are Hermes' own Secure image's, not TF-M's code; §7.38's MCUboot doesn't run on the AN505 |
| `CANOPENNODE`, a module: CiA 301's NMT slave, heartbeat producer and consumer, SDO server, PDOs, SYNC and EMCY | `CANOPEN`, `kcore::can::canopen`, `hermes::canopen` | *runs*, against python-canopen 2.4.1 on Linux's CAN stack | Versal's CANFD and a Kvaser on `q35` and `virt`; a master of kcore's on the loopback controller on 40. SDO expedited, segmented and block, both ways with CRCs. Not on ZynqMP's Xilinx CAN, which `can-host-socketcan` got no frames to or from. §7.41 |
| The dictionary from an EDS (CANopenNode generates C from one) | `kcore::can::canopen::od` | *runs* | The same file python-canopen is given. Limits to 32 bits; no 24, 40, 48 or 56-bit types |
| `CANOPENNODE_STORAGE`: 0x1010 and 0x1011 | `CANOPEN_STORAGE`, through `settings` | *runs*, against python-canopen | NVS on flash in RAM, across NMT resets |
| Node guarding; producing SYNC, its counter and start value; RPDO event timers | `kcore::can::canopen` | *model* | Host tests only: QEMU's controllers don't do remote frames right, and python-canopen doesn't consume SYNC |
| CANopen LSS (CiA 305), TIME, SDO client, `CANOPENNODE_LEDS`, program download (CiA 302) | | *absent* | An SDO client for expedited and segmented transfers only, in kcore, for tests and the sample |
| EtherCAT master (not in Zephyr) | `ETHERCAT`, `kcore::ethercat`, `hermes::ethercat` | *runs*, against this repository's own simulator of ETG.1000's slaves | `tools/ethercat_sim`, on QEMU's `-netdev socket` to virtio-net, on the four boards that have it and on the MMIO transport. Scan, SII, the state machine, sync managers and FMMUs, LRW cycles held to the working counter, distributed clocks' delays and offsets. No real slave or third-party one has met it |
| EtherCAT mailboxes, CoE, FoE, EoE, redundancy, DC's SYNC signals | | *absent* | Slaves with fixed process data on a line only |
| `NET_L2_PPP`, `NET_PPP`: LCP with MRU, ACCM, magic number, PFC, ACFC and echo; PAP; CHAP-MD5; IPCP with DNS; RFC 1662's framing and FCS | `hermes::net::ppp`, `kcore::net::ppp`, the stack's point-to-point interfaces | *runs*, against our own Python PPP | `tools/modem_peer/ppp.py`, written from RFCs 1661, 1662, 1332, 1334 and 1994, as the host's pppd needs root for `/dev/ppp`. On the modem UART of 3 boards: ping, UDP of every byte value, a bad FCS dropped, Terminate and up again. Client side only; no IPV6CP, VJ compression or multilink |
| `MODEM_MODULES`, `MODEM_PIPE`, `MODEM_BACKEND_UART` | `hermes::modem::pipe`, `hermes::modem::uart` on `chosen { hermes,modem-uart }` | *runs* | QEMU's second `-serial`: COM2 on `qemu_x86_64`, `virt`'s second PL011 on `qemu_arm64`, UART 1 on `qemu_cortex_m3`, by its receive interrupt |
| `MODEM_CHAT` | `hermes::modem::chat`, `kcore::modem::chat` | *runs*, against our own modem simulator | Requests, responses with arguments and wildcards, aborts, step and script timeouts, unsolicited lines |
| `MODEM_CMUX`: 27.010's basic option | `hermes::modem::cmux`, `kcore::modem::cmux` | *runs*, against our own modem simulator | `tools/modem_peer/modem.py`, written from 27.010: SABM/UA, DISC, UIH, MSC both ways, CLD, a bad FCS dropped. No advanced option, FCon/FCoff or PN |
| `MODEM_CELLULAR` | `hermes::modem::cellular` | *runs*, against our own modem simulator | AT identity (+CGMI, +CGMM, +CGSN, +CIMI), +CFUN, +CGDCONT, +CEREG/+CREG polled, +CSQ, `AT+CMUX=0`, `ATD*99***1#` on channel 2, then PPP with PAP; shut down and up again, on 3 boards. A simulator, not any vendor's modem: no power or reset lines, no vendor quirks |
| `LWM2M`, `LWM2M_IPSO_TEMP_SENSOR`: registration, Update, De-register; Read, Write, Execute, Discover, Write-Attributes, Observe; TLV, SenML-JSON, text; objects 0, 1, 3, 3303 | `hermes::net::lwm2m`, `kcore::lwm2m` | *runs*, against Eclipse Leshan | Leshan's demo server 2.0.0-M18, fetched with its sha256, driven by its REST API: by slirp on 3 boards, and through the modem and PPP on 3 more, Cortex-M3 among them (`samples/cellular`). NoSec, or DTLS with a PSK (`LWM2M_DTLS_SUPPORT`, below): no bootstrap, queue mode, Send, composite operations, Create or Delete, CBOR or block-wise transfer |
| `LWM2M_DTLS_SUPPORT`: PSK mode | `lwm2m::Client::new_secure` | *runs*, against Eclipse Leshan | Leshan given the endpoint's PSK by its REST API, the same checks as NoSec over its CoAP-over-DTLS port on 3 boards, Leshan saying the registration is secure; Scandium chose PSK_WITH_AES_128_CCM_8. §7.69 |
| LwM2M certificate mode, `LWM2M_RD_CLIENT_SUPPORT_BOOTSTRAP`, `LWM2M_DTLS_CID` | | *absent* | No test gives Leshan a certificate to check; the bootstrap server is `leshan-demo-bsserver`, not the artefact fetched, and the client has no bootstrap state machine. §7.69 |
| `LVGL`, a module: label, button, slider, checkbox, bar, list, chart and image widgets; flex layout; styles and themes; invalidation and partial rendering; anti-aliased drawing and fonts; pointer and keypad input with groups; animations | `GUI`, `hermes_gui` (`kernel/gui`), `hermes::gui` | *runs* | Pixel-exact golden images: on the host, and on QEMU's `bochs-display` and virtio GPU by `screendump`, before and after a tablet and keyboard driven by QMP, on `virt`, `q35` and RISC-V's `virt`. Rust of Hermes' own, not LVGL's code or API. §7.45 |
| `LV_Z_VDB_SIZE`, `LV_Z_POINTER_INPUT`, `LV_Z_KEYPAD_INPUT` | `GUI_BUFFER_SIZE`, in bytes; `hermes::gui::Indev` | *runs* | Drawing through one buffer, a strip of rows at a time, with no framebuffer in RAM; any input device's events as pointer or keys |
| LVGL's other widgets (text areas, keyboards, tables, menus, tabs, arcs, spinners, rollers, dropdowns), scrolling, grid layout, shadows, gradients, transforms, image decoders, bidirectional text, fonts loaded at run time | | *absent* | Fonts are bitmaps made from DejaVu Sans by `tools/gui_font`, at 14 and 28 pixels |
| `usb/host`, `USB_HOST_STACK`: enumeration, descriptors and strings, class matching, hot-plug | `hermes::usb`, `hermes_kcore::usb::{desc, enumerate}` | *runs*, against QEMU's USB devices | Devices found when asked for, by port status change events, with no thread of the stack's own. Up to 8 devices, configuration 1, alternate setting 0. Malformed descriptors on the host only. §7.44 |
| `uhc`, `UHC_DRIVER`; an xHCI driver, which Zephyr hasn't got (`UHC_XHCI`) | `hermes_drivers::usb::xhci` over `hermes_kcore::usb::xhci` | *runs* | `qemu-xhci` and `nec-usb-xhci` on q35 by MSI-X and MSI, and on arm64's and riscv64's `virt` by INTx: command and event rings, slots, contexts, control, bulk and interrupt transfers, STALL recovery, `device_add` and `device_del`. A transfer taken back after a timeout is *model*: nothing QEMU has holds one up. Isochronous, streams and a TT are *absent* |
| `USBH_MSC_CLASS`: Bulk-Only Transport and SCSI | `hermes::usb::UsbDisk`, a `BlockDevice` | *runs*, against `usb-storage` and the host's `mkfs.fat`, `mtools` and `fsck.fat` | FAT the host made, read and written, at super speed and behind a hub at full speed. BOT's error recovery is *model*: on the host, against a disk that gets each step wrong, as QEMU's doesn't. LUN 0, 512-byte blocks, READ(10) and WRITE(10) only |
| `USBH_HID`: a keyboard's boot protocol | `hermes::usb::UsbKeyboard`, `input::get("usbkbd0")` | *runs*, against `usb-kbd` | Keys from the monitor's `sendkey`, at high and full speed. Report protocol, mice and other HID devices *absent* |
| FTDI's FT232 (`USBH_FTDI`, not in Zephyr) | `hermes::usb::UsbSerial`, a `Uart` | *runs*, against `usb-serial` and a peer on the host | `tools/qemu_runner/echo_peer.py` on its chardev, answering each line; 115200 8N1 by FTDI's divisor encoding |
| `USBH_CDC_ACM` | `hermes::usb::UsbSerial` | *runs*, against a Hermes CDC ACM device in another machine, through QEMU's `usb-redir` | QEMU has no CDC ACM function of its own: §7.64's device is the other end, with QEMU's xHCI and usbredir between. It found the host reading 64 bytes of a 512-byte packet, now whole packets |
| Hubs (`USBH_HUB`) | `hermes::usb` | *runs*, against `usb-hub` | Its ports by GET_STATUS, not its status change endpoint; route strings. QEMU's hub is full speed, so a TT for a slower device behind a high speed hub is *absent* |
| `usb/device_next`, `USB_DEVICE_STACK_NEXT`: descriptors and strings, chapter 9's requests, the control pipe, halts, classes | `hermes::usbd`, `hermes_kcore::usbd::{device, desc}` | *runs*, against QEMU's `usb-redir` and xHCI and the host stack of §7.44 in another machine | Enumerated and configured at high speed on three host boards, with devices on three others. BOS, the device qualifier, the other speed's configuration, SET_INTERFACE, data toggles, SET_ADDRESS and remote wakeup are *model*: no host here asks, and usbredir carries no packets or addresses. §7.64 |
| `udc`: Zephyr's virtual controller and host, `UDC_VIRTUAL`, `UHC_VIRTUAL` | `hermes::usbd::virtual_bus`, `hermes_kcore::usbd::host` | *runs*, against itself | The host side's class drivers from `hermes_kcore::usb` on the other end, on 41 boards |
| A device controller on usbredir's protocol, `UDC_USBREDIR` (not in Zephyr) | `hermes::usbd::usbredir`, `hermes_kcore::usbd::usbredir` | *runs*, against QEMU 10.1.5's `usb-redir` and libusbredirparser 0.15 | On a second UART, `hermes,usbredir-uart`. Isochronous, bulk streams and buffered bulk receiving *absent*; cancels, alternate settings and a guest without the capabilities *model*: nothing here has QEMU send them |
| `USBD_CDC_ACM_CLASS` | `hermes::usbd::cdc_acm`, a `Uart` | *runs*, against the host stack's `USBH_CDC_ACM` through `usb-redir` | Line coding, control lines, data both ways. SERIAL_STATE and SEND_BREAK *model* |
| `USBD_HID_SUPPORT`: a boot keyboard | `hermes::usbd::hid` | *runs*, against the host stack's `USBH_HID` and SeaBIOS through `usb-redir` | Report protocol, GET_REPORT, SET_REPORT's LEDs and the report descriptor *model* (and on the virtual bus); idle repeats, mice and other reports *absent* |
| `USBD_MSC_CLASS`: Bulk-Only Transport and SCSI | `hermes::usbd::msc`, a RAM disk (`DISK_RAM_VOLUME_SIZE`) | *runs*, against the host stack's `USBH_MSC_CLASS` and FAT through `usb-redir` | BOT's thirteen cases, reset recovery and write protection *model*. One LUN; disks other than RAM *absent* |
| `USBD_CDC_ECM_CLASS`, `USBD_CDC_NCM_CLASS`, `USBD_DFU`, UAC2, UVC, MIDI 2.0, Bluetooth over USB, loopback | | *absent* | No host here for any of them: neither §7.44 nor QEMU has those classes |
| Real device controllers, `UDC_DWC2`, `UDC_NRF` and the rest | | *absent* | No emulator here has one with a host on the other end: Renode's nRF52840 USBD has no OUT path, §7.50 |
| `IPC_SERVICE`: instances, endpoints, `open_instance`, `register_endpoint`, `send`, bound, unbound and received | `hermes::ipc_service` | *runs*, against another Hermes machine through QEMU's ivshmem | One thread for every instance, signalled by the mailbox and nothing else, calling back with nothing held. `send_nocopy`, held receive buffers, `deregister_endpoint` and `close_instance` *absent*. Not `hermes::ipc`. §7.65 |
| `IPC_SERVICE_BACKEND_ICMSG`, Zephyr's `pbuf`: `unbound` `enable`, `detect` and `disable` | `hermes_kcore::ipc_service::{pbuf, icmsg}` | *runs*, against another Hermes machine through QEMU's ivshmem | Zephyr's layout and magic, sessions both ends, and detect falling back to a magic-only end. Indexes from the other end checked, which Zephyr's reader doesn't. A session started again is *model* |
| `IPC_SERVICE_BACKEND_RPMSG` (OpenAMP's RPMsg on static vrings): virtio's split rings, RPMsg's header, the name service | `hermes_kcore::ipc_service::rpmsg` | *runs*, against another Hermes machine, and a host written in Python from the virtio and RPMsg specs | Written from the specs, not by linking OpenAMP, in Zephyr's layout. Descriptors' addresses as both ends call the region, `hermes,device-address`. Corrupt rings refused: *model*. OpenAMP itself, Linux's rpmsg and `remoteproc` *absent*: neither is on this host |
| ICBMsg, `icmsg_me`, RPMsg-Lite | | *absent* | |
| `IEEE802154`, `IEEE802154_NRF5`: the nRF52840's RADIO in its 802.15.4 mode | `hermes_drivers::ieee802154::nrf5`, on `nordic,nrf-ieee802154` | *runs*, on Renode's `NRF52840_Radio`, with another nRF52840 on its medium | EasyDMA, SHORTS, acknowledgements from the interrupt, the FCS in software, as Renode's CRCSTATUS is always 1. CCA is carrier sense from the receiver, as Renode's RADIO has no CCA or energy detection: *model*. No RSSI, LQI or TX power that means anything. §7.50 |
| `NET_L2_IEEE802154`: frames, FCS, PAN ID and short and extended addresses, unslotted CSMA-CA, acknowledgements, retransmission, duplicates | `kcore::ieee802154`, `hermes::net::ieee802154` | *runs*, between two Hermes nodes, every frame on the air held to scapy 2.8.0's `Dot15d4FCS` | A node that isn't there gets four transmissions and is given up on; a frame scapy made with a bad FCS is dropped. A busy channel is host-tested only: Renode's medium has no collisions. Backoffs are in ticks. No beacons, superframe, association, scanning, frame security, 2015's frames, CSL |
| `NET_6LO`: RFC 6282's IPHC with 16 contexts and UDP's NHC | `kcore::net::sixlowpan::iphc` | *runs*, against scapy's IPHC both ways | Frames scapy compressed, on the host and put on Renode's air, and every frame Hermes sends decoded by scapy; context 0 by the air check's own reading, which scapy lacks. No multicast by context, no NHC for extension headers |
| `NET_L2_IEEE802154_FRAGMENT`: RFC 4944's fragments and reassembly | `kcore::net::sixlowpan::frag` | *runs*, against the air check | Bounded: too big, past the end, not in eighths and overlaps refused, 5 s to finish. No mesh or broadcast headers, so no forwarding; RFC 6775's registration absent |
| UDP and CoAP between two nodes, `echo_client` and `echo_server` | `samples/lowpan` | *runs* | Two `nrf52840dk` machines on one Renode, `tools/qemu_runner/renode_radio.py` |
| `NET_L2_OPENTHREAD`, OpenThread | | *absent* | OpenThread is C++, and Hermes' C (§7.46, on `agent/capi`) has no C++ library, mbedTLS or OpenThread platform layer: a port of its own |
| Thread natively (`NET_L2_THREAD`, not Zephyr's): the network key and its MLE and MAC keys, MLE's security, a child's attach to a leader, the mesh-local prefix as context 0 | `kcore::net::thread`, `hermes::net::thread_native` | *runs*, between two Hermes nodes, every MLE message decrypted on the host by pyca from the network key | Not OpenThread, and not Thread: no routers but the leader, so no mesh or routing; no MAC frame security, key rotation, child supervision, sleepy children, commissioning or MeshCoP. `samples/thread` |
| A hypervisor on RISC-V's H extension (Zephyr has none; its `xen` is a guest's side): VMs in VS-mode, Sv39x4 G-stage tables, VMIDs | `RISCV_ISA_EXT_H`, `hermes::hyp`, `kcore::riscv_gstage` | *runs* | `qemu_riscv64_hyp`. Two guests, each a small program copied into its own memory, not Hermes images. A guest's load, store or jump to the other's memory, by its host address, is a guest-page fault to the hypervisor at that address; its pages' permissions hold. No two VMs can be given the same bytes |
| Virtual interrupts: software and external by `hvip`, each guest's own across switches | `hyp::Lines` | *runs* | A line raised for one guest is never taken by another, even with both pending in the hart's CSRs at a switch. External lines are level, raised from the host's timer interrupt here, until the guest's hypercall lowers them: no virtual PLIC or AIA |
| A guest's own timer and clock: Sstc's `vstimecmp`, `htimedelta` | `RISCV_ISA_EXT_SSTC`, and with it the kernel's own `stimecmp` | *runs* | A guest's `wfi` traps (`hstatus.VTW`) and blocks its thread until its timer is due, so a critical guest at 1 ms periods and one counting for ever share a hart: 50 periods met, within the host's tick, with the other running in between |
| Hermes images as guests, a guest's VS-stage paging, SBI for guests, several harts of guests, device pass-through, IOMMU | | *absent* | The guests run bare, with `vsatp` off, and talk by `ecall` to the hypervisor's own functions, not SBI |
| `CPU_FREQ`, `CPU_FREQ_INTERVAL_MS`, `CPU_FREQ_POLICY_ON_DEMAND`, `CPU_FREQ_POLICY_PRESSURE`, `zephyr,pstate`'s `load-threshold` | `hermes::cpu_freq`, `kcore::cpu_freq`, `hermes,pstate` | *runs*, as policy | On five boards, by real load and real threads. Zephyr's order of P-states is checked, when the devicetree is compiled and at boot. The driver is asked only for a change; a cap stands in for `CPU_FREQ_THERMAL_CAP`'s limit |
| `CPU_FREQ_PSTATE_SET_SOC`, `CPU_FREQ_PSTATE_SET_STUB` | The FU540's core PLL by its PRCI on `sifive_u`, and a stub | *model*, for the frequency | The driver runs against QEMU's PRCI, which keeps what's written and always says it's locked; QEMU's CPUs run no faster or slower for it, and nothing here measures power. Divider choice is held to the FU540 manual's VCO and reference limits on the host |
| A C toolchain per board (Zephyr's SDK, `CMAKE_C_COMPILER`) | `build/toolchains/c`: the host's clang, `--target=` each Rust target's, Hermes' headers, no host libc | *runs* | 40 boards: all but `native_sim` (glibc's names), `qemu_leon3` (GNU ld's one pass) and `qemu_xtensa` (no clang target). Not hermetic: §11.4 |
| C in an application (`target_sources`) | `.c` in `hermes_image`, `hermes_test` and `hermes_sample`'s `srcs`, or `c = {"deps"}` | *runs* | All C, or C and Rust in one image. `hermes/autoconf.h` is Kconfig's, as `autoconf.h` is |
| `MINIMAL_LIBC`, `PICOLIBC` | `lib/c`: Hermes' own C library, strings to stdio, `printf` by eyalroz/printf 6.2.0, `malloc` on the kernel's heap, `errno` per thread | *runs* | `tests/c:libc`, against what glibc prints, on 40 boards, and CoreMark's CRCs on 38. No `math.h`, `setjmp`, locales, wide characters or C++ |
| `k_` threads, mutexes, semaphores, condition variables, message queues, timers; `printk`, `LOG_*`; `device_get_binding`, GPIO, I2C, UART polling | `hermes.h` | *runs* | `tests/c:api`, on the 5 boards of `ALL_QEMU_BOARDS`, GPIO and I2C on the simulated devices; UART is the console's alone |
| `POSIX_API`, `POSIX_THREADS`: threads, attributes, mutexes, condition variables, keys, once, barriers, read-write locks, spin locks | `lib/c/src/posix`, `POSIX_THREAD_KEYS_MAX`, `DYNAMIC_THREAD_STACK_SIZE` | *runs*, against the Open POSIX Test Suite | 363 of its programs pass on 5 boards (`tests/c:opts_*`), and `tests/c:posix`. `PTHREAD_PRIO_PROTECT`, cancellation, `pthread_atfork` and CPU affinity *absent* |
| `POSIX_SEMAPHORES`, `POSIX_SEM_NAMED_MAX` | `sem_init` and the rest, `sem_open` | *runs*, against the Open POSIX Test Suite | 47 of its programs |
| `POSIX_CLOCK`, `POSIX_TIMERS`, `POSIX_TIMER_MAX` | `clock_gettime` and the rest, `timer_create` with `SIGEV_THREAD` and `SIGEV_NONE` | *runs*, against the Open POSIX Test Suite | CLOCK_REALTIME from `rtc0` where there is one. CPU-time clocks and `SIGEV_SIGNAL` *absent* |
| `POSIX_MESSAGE_PASSING`, `POSIX_MQ_OPEN_MAX` | `mq_open` and the rest | *runs*, against the Open POSIX Test Suite | 81 of its programs. `mq_notify` *absent* |
| `POSIX_FILE_SYSTEM`, `POSIX_OPEN_MAX` | `open`, `read`, `stat`, `opendir` and stdio's streams, on FAT | *runs*, against itself | `tests/c:files`, on a RAM disk. 8.3 names, a file open once at a time |
| `NET_SOCKETS_POSIX_NAMES` | BSD sockets on the descriptors files have, TCP and UDP, IPv4 and IPv6 | *runs*, against itself | `tests/c:sockets`, both ends over loopback |
| `ZVFS_POLL`, `ZVFS_POLL_MAX`, `ZVFS_SELECT`: `poll`, `select`; a nonblocking `connect` and `SO_ERROR`; `getaddrinfo`, `freeaddrinfo`, `gai_strerror` | `lib/c/src/posix/{poll, netdb, socket}.rs` | *runs*, against Python's servers and dnsmasq | `tests/c:net`, on a tap device: Python's TCP and UDP echo servers, a late one, a closed port, Linux connecting in, and dnsmasq answering for `.test`, on 3 boards. Sockets wait on their kernel events by `hermes::poll`. Ports are numbers only: no services database. §7.66 |
| POSIX signals, processes, shared memory, `mmap`, asynchronous I/O | | *absent* | With one process and no signals there's nothing for them to be. Not declared, so code that wants them doesn't compile |
| `CMSIS_RTOS_V2` | `cmsis_os2.h` over hermes.h | *runs*, against itself | `tests/c:cmsis`, a CMSIS application as one's written. Not from interrupt handlers, but a semaphore's release; `osThreadTerminate`, `osThreadSuspend` and `osThreadResume` are `osError`. Not Arm's validation suite |
| `CMSIS_RTOS_V1` | | *absent* | |
| Third-party C, unchanged | EEMBC's CoreMark 1.01, its Linux port with pthreads | *runs* | "Correct operation validated" on 5 boards, and its CRCs for 200 iterations on 38 (`samples/coremark`) |

**Still absent, of `kernel/`, `lib/` and `subsys/`:** The sensing subsystem (`subsys/sensing`): its sensor manager and virtual sensors. `LOG_HEXDUMP`. DTLS, TLS 1.2, RSA, PSA's API beyond §7.40's subset (its API and key storage run, through the Secure image on `qemu_cortex_m33_ns`), and the rest of §7.27's list. Stack canaries and compiler TLS, which are nightly only.
POSIX's signals, processes, cancellation, shared memory and asynchronous I/O, and CMSIS-RTOS v1: C runs on Hermes threads now, with POSIX's threads, synchronization, clocks, timers, message queues, files and sockets, and CMSIS-RTOS v2 (§7.46). DFU over USB, CDC ECM and NCM, and every USB device class but CDC ACM, HID and mass storage, which run against the host of §7.44 through QEMU's usb-redir (§7.64). Bluetooth's BR/EDR, Mesh and LE Audio (LE runs on Renode, §7.49), Zephyr's own `secure_storage` for boards without TF-M (PSA's ITS and PS run, served by the Secure image), `nvmem`, `kvss` as a layer over stores, `mpipe`. The IPC service runs now, between two machines on ivshmem (§7.65), but for ICBMsg, `icmsg_me` and RPMsg-Lite. CPU frequency scaling is a *model* now (§7.48), and
`CPU_FREQ_THERMAL_CAP` and `CPU_FREQ_POLICY_TIMING_NOISE`, with no thermal sensor here and no point to noise in an
emulator, are absent. User mode on MIPS and SPARC: neither is cheap (§7.48). On 32-bit x86 it runs now (§7.52), and on Xtensa (§7.59), but for loadable modules there.

**Still absent from that list:** `pinctrl`, as QEMU's models have no pins to move; `led_strip`, `crc` as a device class
(`kcore::crc` is the library), `w1` and `i3c`, which QEMU only has as register stubs on Aspeed; `video`. (`ipm` runs on ivshmem now, §7.65.)

**No emulator here, so *model* at best:** `espi`, `peci`, `usb`'s real device controllers (`udc`; its host controllers run, §7.44, the device stack runs on a controller of usbredir's protocol against QEMU's usb-redir, §7.64, and Renode's nRF52840 USBD has no OUT path, §7.50), `usb_c`, `wifi`, `bluetooth`'s controllers but the nRF52's RADIO (which runs on Renode, §7.49), `lora`,
`memc`, `mspi`, `mipi_dsi`, `mipi_dbi`, `fpga`, `xen`, and vendor parts of every class above. `modem` runs against our own simulator of 3GPP's AT commands and CMUX (§7.43), as no
emulator here has a modem; every vendor's modem driver is absent.

## Real boards, on Renode

Renode 1.17.0 models whole SoCs, so a real board's image runs there as built for the board, at its addresses, with its
peripherals: see §7.47 of the design. Each runs `smoke`, `arch_conformance`, the meta-tests of failure, the kernel's suites of
threads, scheduling, sync, work queues and shared interrupts, `timing` but `long` and `rate`, `timing:emulator_rate`, which holds the
kernel's clock to Renode's own, `samples/hello_world` and
`samples/shell` with its session; the Cortex-M two `irq_priority` too.

| Zephyr | Hermes | Label | Notes |
|---|---|---|---|
| `stm32f4_disco`, `SOC_STM32F407XG` | `boards/stm32f4_disco`, `BOARD_STM32F4_DISCO` | *runs* | Renode's `stm32f4_discovery`, its SVD left out. On the HSI's 16 MHz: no PLL is set up, *absent* |
| `uart_stm32` (`UART_STM32`), F1, F2 and F4 layout | `serial/stm32_usart.rs` | *runs*, polled, with its receive interrupt | Its divider is worked out from the bus clock but Renode doesn't pace by it, so a wrong one would go unseen, and Renode sends with TE off too: neither is checked. Line errors are dropped as the manual says, which nothing has been seen to send: *model*. No `UART_INTERRUPT_DRIVEN` or async API, *absent*. The L4's layout, which is the F7's and H7's, runs on QEMU (§7.62); the F7 and H7 themselves, *absent* |
| `clock_control_stm32` gates, `pinctrl_stm32` | `soc/stm32.rs`: `clock-gate` and `pinmux` | compiled, and *not checked* | Renode's USART works unclocked and with its pins as inputs, so these are done as the manual says and nothing here can tell if they're right |
| `nrf52840dk/nrf52840`, `SOC_NRF52840` | `boards/nrf52840dk`, `BOARD_NRF52840DK` | *runs* | Renode's `nrf52840dk_nrf52840`, with its NVIC held to the chip's 3 bits of priority |
| `uart_nrfx_uarte` (`UART_NRFX_UARTE`) | `serial/nrf_uarte.rs` | *runs*, polled, with its receive interrupt | EasyDMA from a byte of RAM each way. BAUDRATE is from the product specification's table, and PSEL isn't modelled: neither is checked. Errors *model*, as for STM32 |
| `nrf_rtc_timer` (`NRF_RTC_TIMER`) | `timer/nrf_rtc.rs`, RTC1 | *runs*, tickless | 24-bit wraps and the N+2 rule held to `kcore::clock`'s host tests; a wrap, at 512 s, isn't reached on Renode, *model* |
| `clock_control_nrf`, `CLOCK_CONTROL_NRF_K32SRC_XTAL` | `soc/nrf.rs`, the same symbol | *runs* | LFCLK started and waited for. The HFCLK, *absent* |
| `hifive1_revb`, FE310-G002 | `boards/hifive1_revb`, `BOARD_HIFIVE1_REVB`, `SOC_SIFIVE_FREEDOM_FE310_G002` | *runs* | Renode's `sifive-fe310`, with mtime at 32768 Hz. Ends by a finisher of the harness's own where QEMU's `virt` has one, as Renode has no RISC-V semihosting. PRCI and the UART's divider are left as the bootloader leaves them |
| `stm32h7`, `mimxrt1064_evk`, `nucleo_f767zi` and Renode's other Cortex-M boards | | *absent* | Renode has them; each needs its series' clocks, NXP's LPUART, and so on. The USART layout they share is the L4's, which runs (§7.62) |
| `esp32c3_devkitm` | | *absent* | Renode 1.17.0 has no ESP32-C3 |
| 802.15.4 between nRF52840 nodes: `nrf52840dk` machines on `CreateIEEE802_15_4Medium` | `tools/qemu_runner/renode_radio.py`, `samples/lowpan`, `samples/thread` | *runs* | A machine per node, each with its own FICR DEVICEID, and a SLIP radio of Renode's as the sniffer, whose capture scapy decodes: §7.50 |
| BLE between nRF52 nodes | `drivers/src/bluetooth/nrf_radio.rs`, `BT_CTLR` | *runs* | Several machines in one Renode on its BLE medium, against Zephyr's own: see Bluetooth LE below, §7.49 and §7.67 |

## Real boards on QEMU

QEMU models a few of Zephyr's boards whole, not only its idealised machines, so these are built for the board, at its
addresses, by Zephyr's names and compatibles, and run on QEMU's model of it: see §7.62 of the design. Each runs what the Renode
boards do, but with `timing:host_rate`, which holds the kernel's clock to the host's by semihosting's `SYS_ELAPSED`, in place of
`emulator_rate`. `stm32vl_disco` runs what fits in its 8 KiB.

| Zephyr | Hermes | Label | Notes |
|---|---|---|---|
| `disco_l475_iot1`, `SOC_STM32L475XX` | `boards/disco_l475_iot1`, `BOARD_DISCO_L475_IOT1` | *runs* | QEMU's `b-l475e-iot01a`. SysTick, as QEMU has no LPTIM1, which is Zephyr's timer here: *absent* |
| `uart_stm32`, the L4 layout (the F7's and later) | `serial/stm32_usart.rs`, on `SOC_SERIES_STM32L4X` | *runs*, polled, with its receive interrupt | ISR, ICR, RDR and TDR; TEACK and REACK waited for. Errors cleared by ICR; QEMU's model never overruns from its chardev, so *model* |
| `clock_control_stm32` on the L4: SYSCLK from the PLL | `soc/stm32.rs`, `CLOCK_STM32_SYSCLK_PLL`, `kcore::stm32_clock` | *runs* | HSI, PLL at 80 MHz (M 1, N 20, R 4), flash wait states, SW. QEMU models the clock tree and its SysTick follows it, which `host_rate` checks. The PLL's ranges are host-tested and checked as the image builds. Other sources (MSI, HSE), *absent*. Flash's ACR is unimplemented in QEMU, *not checked* |
| `pinctrl_stm32` and clock gates on the L4 | `soc/stm32.rs` | *runs*, unchecked | QEMU's GPIO takes the alternate functions and logs that it doesn't model them; its USART sends unclocked |
| `olimex_stm32_h405`, `SOC_STM32F405XX` | `boards/olimex_stm32_h405`, `BOARD_OLIMEX_STM32_H405` | *runs* | QEMU's `olimex-stm32-h405`, at its fixed 168 MHz, which is the rate Zephyr's PLL sets. The PLL isn't set up, as QEMU's RCC never says it's ready: on the board, *absent* |
| `stm32vl_disco`, `SOC_STM32F100XB` | `boards/stm32vl_disco`, `BOARD_STM32VL_DISCO` | *runs*, what fits in 8 KiB | QEMU's `stm32vldiscovery`, at its fixed 24 MHz, Zephyr's PLL rate. No RCC in QEMU, so the PLL isn't set up: *absent*. No MPU, as the F100 has none |
| `pinctrl_stm32` on the F1: CRL and CRH | `soc/stm32.rs`, on `SOC_SERIES_STM32F1X` | compiled, and *not checked* | QEMU has no F1 GPIO |
| `mps2/an385`, `SOC_AN385` | `boards/mps2_an385`, `BOARD_MPS2_AN385` | *runs* | `qemu_cortex_m3`'s devicetree, which was always this board's; Zephyr's `qemu_cortex_m3` is an LM3S6965 |
| `mps2/an521/cpu0`, `SOC_AN521_CPU0` | `boards/mps2_an521_cpu0`, `BOARD_MPS2_AN521_CPU0` | *runs* | QEMU's `mps2-an521`, CPU 0 in Secure state; `qemu_cortex_m33`'s devicetree, as what CPU 0 sees is AN505's. CPU 1 and `mps2/an521/cpu0/ns`, *absent* |
| `max78000fthr/max78000/m4`, `SOC_MAX78000_M4` | `boards/max78000fthr`, `BOARD_MAX78000FTHR` | *runs* | QEMU's `max78000fthr`, on the 60 MHz ISO, which reset leaves and QEMU fixes; Zephyr's 100 MHz IPO, *absent*. The RISC-V core, *absent* |
| `uart_max32` (`UART_MAX32`) | `serial/max32_uart.rs`, `adi,max32-uart` | *runs*, polled, with its receive interrupt | The divider, which QEMU ignores, and the FIFO's errors, *model* |
| `clock_control_max32` gates, `pinctrl_max32` | `soc/max32.rs`, `SOC_FAMILY_MAX32` | *runs*, gates; pins *not checked* | QEMU's GCR keeps PCLKDIS0 but its UART works ungated; its GPIO is unimplemented |
| `counter_max32_timer`, the MAX32's TMR | | *absent* | QEMU doesn't model it; SysTick is the timer |
| `rpi_4b`, `SOC_BCM2711` | `boards/rpi_4b`, `BOARD_RPI_4B` | *runs* | QEMU's `raspi4b`, as `qemu_cortex_a72`, but with Zephyr's console, the mini UART, by `ns16550` with a register shift of 2, and RAM from 0x200000. One CPU of four. The mini UART's baud rate is the firmware's |
| `mps3/an524` | | *absent* | Zephyr has no board for it |
| `v2m_musca_b1` | | *absent* | QEMU's `musca-b1` boots from QSPI, Zephyr's board from eFlash at 0x1A000000, which QEMU can't start from |
| `imx8mp_evk` | | *absent* | Needs NXP's UART, the GPT and the A53 with a GICv3 there: three drivers, left for time |

## Bluetooth LE, on Renode

A link layer on the nRF52840's RADIO, a controller behind HCI, and a host with GAP, L2CAP, ATT, GATT and SMP, with
encryption, bonding and several connections at once, between nRF52840 DKs on Renode's BLE medium, several machines in
one run: see §7.49 and §7.67 of the design. The other end is Zephyr's own `central_hr` and `peripheral_hr`, v2.6.0,
controller and host, prebuilt for the nRF52840 by Antmicro and fetched with their sha256, and what goes on air is held
to the Core Specification by `tools/qemu_runner/ble_air_check.py`, a reading of it of its own, which decrypts it too.
Renode computes and checks no CRC, ignores whitening, matches no access address, ramps up at once and reports a
packet's end 32 µs early, so those are set up as the specification says and not checked. It has no CCM, which Zephyr's
controller encrypts with: `tools/qemu_runner/renode/NRF52840_CCM.cs` is a model of it, held to the specification's sample
data and pyca's AES-CCM, so that Zephyr's encrypts on Renode (§7.67).

| Zephyr | Hermes | Label | Against |
|---|---|---|---|
| `BT_CTLR`, Nordic's nRF5 link layer | `hermes_kcore::bluetooth::ll`, `drivers/src/bluetooth/nrf_radio.rs` | *runs* | Zephyr's controller, in both roles |
| `BT_BROADCASTER`: ADV_IND, ADV_NONCONN_IND, scan responses | `hermes::bluetooth::advertise` | *runs* | Zephyr's `central_hr`, scanning actively, and a passive observer of Hermes's. ADV_SCAN_IND is built and *model*; ADV_DIRECT_IND and extended and periodic advertising *absent* |
| `BT_OBSERVER`: passive and active scanning, duplicate filtering | `scan` | *runs* | Zephyr's `peripheral_hr`, and a beacon of Hermes's. Filter accept lists *absent* |
| `BT_CENTRAL`, `BT_PERIPHERAL`: initiating, a connection in either role | `connect`, connectable `advertise` | *runs* | each of Zephyr's |
| `BT_MAX_CONN`: several connections at once, the link layer scheduling their events | `ll.rs`, `host.rs`, `hermes::bluetooth::Conn` | *runs* | a central holding two of Zephyr's `peripheral_hr` at once; a peripheral to Zephyr's `central_hr` and a central to a sensor of Hermes's at once. Up to four |
| `BT_CTLR_CHAN_SEL_2`, and channel selection #1 | `hermes_kcore::bluetooth::chsel` | *runs* | Zephyr, either way, each event's channel checked on air |
| SN and NESN, MD, flow control | `ll.rs` | *runs* | checked on air; loss and bad CRCs *model*, on a simulated air, as Renode loses nothing |
| Supervision timeout | `ll.rs` | *runs* | Hermes's peer's machine stopped mid-connection. Six events with nothing, 0x3E, *model* |
| LL_CONNECTION_UPDATE_IND and LL_CHANNEL_MAP_IND, at their instants | `ll.rs` | *runs* | Zephyr's master updating, and Zephyr's slave following Hermes's update and map; a map as slave, between Hermes's |
| LL_FEATURE_REQ, LL_PERIPHERAL_FEATURE_REQ | `ll.rs` | *runs* | Zephyr, from either role |
| LL_VERSION_IND, LE Ping, LL_UNKNOWN_RSP | `ll.rs` | *model* | Zephyr didn't use them with this link layer |
| `BT_CTLR_LE_ENC`: LL_ENC_REQ, LL_START_ENC_*, LL_PAUSE_ENC_*, AES-CCM, MIC, packet counters | `hermes_kcore::bluetooth::{ccm, ll}`, AES on the nRF52840's ECB | *runs* | Zephyr's controller, master and slave, encrypting on Renode's model of its CCM; the air check decrypting both ends with pyca's AES-CCM. A wrong MIC, a replay or a PDU in the clear ends the link, *model*, as nothing on Renode forges |
| `BT_CTLR_CONN_PARAM_REQ`, Data Length Extension, LE Ping on air, 2M and Coded PHYs, privacy, filter accept lists, ADV_DIRECT_IND, isochronous channels | | *absent* | LL_UNKNOWN_RSP answers each. Renode's medium times every packet at 1M, so 2M would be a model of a model |
| CRC and whitening | `nrf_radio.rs` | *model* | set as the specification says; Renode neither computes nor checks them |
| RSSI | `nrf_radio.rs` | *runs* | Renode's is always −10 dBm |
| HCI, with the controller in the same image | `hermes_kcore::bluetooth::{hci, controller}` | *runs* | itself: H4's packets by function call. LE Start Encryption, the LTK request and its replies, Encryption Change and Key Refresh among it. HCI over UART, IPC or USB *absent* |
| L2CAP's fixed channels, LE signalling's connection parameter update | `hermes_kcore::bluetooth::l2cap` | *runs* | Zephyr's request taken, and Zephyr's answer to Hermes's. Credit-based channels *absent* |
| ATT, and a GATT server: services, characteristics, CCCDs, notifications | `hermes_kcore::bluetooth::{att, gatt}` | *runs* | Zephyr's GATT client discovering, subscribing and notified, encrypted too. Each client's CCCDs its own, *model*. Indications *model*; prepared writes, Read Multiple, Service Changed and caching *absent* |
| `BT_GATT_CLIENT`: Exchange MTU, discovery, reads, writes, subscriptions | `hermes::bluetooth::client` | *runs* | Zephyr's GATT server, its refusal of a write among it. Confirming indications *model* |
| GAP's advertising data | `hermes_kcore::bluetooth::gap` | *runs* | Zephyr's |
| `BT_SMP`: LE Secure Connections, Just Works | `hermes_kcore::bluetooth::smp`, on `kernel/crypto`'s AES-CMAC and P-256 ECDH | *runs* | Zephyr's SMP from either end, each checking the other's commitment and DHKey check, and the link encrypted with the LTK. Legacy pairing, passkeys, numeric comparison and OOB *absent* |
| `BT_BONDABLE`, `BT_MAX_PAIRED`: key distribution and bonding, encrypting again from a bond | `smp.rs`, `host.rs` | *runs* | Zephyr taking this end's identity key, either end; Zephyr encrypting from its bond as central after a Security Request, and as peripheral asked by Hermes's central. Zephyr's samples have no privacy, so the identity key coming the other way is between Hermes's, *model* |
| `BT_SETTINGS`: bonds and the IRK kept | `kernel/src/bluetooth.rs` | *runs* | Zephyr's `central_hr` encrypting from its bond with a sensor that's reset and loaded its own from settings |
| `BT_L2CAP_DYNAMIC_CHANNEL`: credit-based channels; GATT indications confirmed by a peer | | *absent* | Indications between Hermes's ends *model* |
| BR/EDR, Mesh, LE Audio | | *absent* | |

## Functional safety

Zephyr's safety committee works toward certifying a subset of its kernel to IEC 61508, with requirements kept apart from the
code, coding guidelines drawn from MISRA C, and static analysis in CI. Hermes has the evidence below for its kernel core
(`docs/DESIGN.md` §7.51, `docs/safety/SAFETY_MANUAL.md`). Here *runs* means a CI check produces or holds it; nothing is
certified.

| Zephyr's safety work | Hermes | Label | Notes |
|---|---|---|---|
| Requirements, traced to tests | `docs/safety/requirements/*.toml`, `// verifies:` tags, `docs/safety/TRACE_MATRIX.md` | *runs* | `//tools/safety:repo_test` fails on an untested requirement, an unknown ID, a tagged file no target builds, or a stale matrix |
| A failure modes analysis | `docs/safety/fmea.toml`, each row's detection shown by entries of `ci/mutation_test.py` | *runs* | The same test holds each entry to exist and to fail a test of the row's requirements |
| Statement coverage of the kernel | `ci/coverage.sh` over kcore's host tests, thresholds in `docs/safety/coverage.toml` | *runs* | Line and function coverage, test code left out |
| Coverage on the target, of the kernel shell and the ports | | *absent* | Images built through the board transition aren't instrumented, and bare-metal targets have no profiler runtime |
| Branch coverage, MC/DC | | *absent* | Nightly rustc only |
| Coding guidelines and their deviations | clippy `-Dwarnings`, `undocumented_unsafe_blocks`, `unsafe_op_in_unsafe_fn`; `docs/safety/unsafe_budget.toml` | *runs* | Every `unsafe` site per crate held to an exact budget |
| A safety manual, and a configuration for certification | `docs/safety/SAFETY_MANUAL.md`, `tests/safety/safety.conf` | *runs* | Kernel suites on the profile on four boards; its images' symbols checked against a control; the manual's profile table against the `.conf` |
| Tool qualification | | *absent* | Classified in the manual's §8, with what would qualify each tool; `tests/meta` is the start for the runner |
| Certification | | *absent* | |

## Not attempted

The roughly 1,100 boards with no emulator, and SoC support for them, less the three Renode runs and the seven QEMU runs above. With nothing to run a
board on, adding one here would claim more than it could show. Renode makes the line between the two its own list of SoCs, not
QEMU's machines: its tree describes some 120 SoCs and 60 boards, many of them Zephyr's, and those are what could come next, one
driver at a time.
