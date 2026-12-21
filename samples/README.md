# Samples

Each sample is an application to read and to run, and each is also a test: `hermes_sample` builds it for every board it
can run on, as `<name>_<board>`, and runs it there under QEMU or the simulator as `<name>_test_<board>`. A run passes by
ending as a test does, having printed the lines of the sample's `transcript.txt` in order. That has one regular expression
per line, and only what has to come in that order is in it, as threads print as they go.

```sh
bazel run //samples/app_store:app_store_qemu_riscv64     # run one on a board
bazel test //samples/...                                 # all of them, on all their boards
bazel test //samples/smp:smp_test                        # one, on all its boards
```

A board is left out only for what it lacks, and each `BUILD.bazel` says why. The three real boards on Renode, `stm32f4_disco`,
`nrf52840dk` and `hifive1_revb`, are only in the samples that name them, so far `hello_world` and `shell` (docs/DESIGN.md §7.47), and Bluetooth's two, which are
for the nRF52840 DK alone, as it's the one with a radio, and whose tests are several machines in one Renode (§7.49). There are 42 boards: Cortex-M0 to M55, R52,
A7 to A76 in 32 and 64 bits, Versal's A72s, RISC-V from RV32E to RV64 with page tables, x86 and x86_64, Xtensa, SPARC, MIPS, four with
several CPUs, and the host simulator, which runs each sample again under 10 seeds that move its interrupts around.

| Sample | What it shows | Boards |
|---|---|---|
| `hello_world` | What an image can tell of where it runs: port, core, word size, byte order, CPUs, tick rate, boot reason, device ID | 41 |
| `philosophers` | Threads and mutexes, with a fork order that can't deadlock | 41 |
| `synchronization` | A pipeline through a timer, message queue, pipe, FIFO, LIFO, mailbox, condition variable, event, barrier, rwlock and semaphores | 41 |
| `sensor` | An interrupt deferring to a work item, which hands a reading to a thread | 41 |
| `attitude` | An IMU's FIFO batches, each woken by its watermark interrupt, read in one go and decoded, through Madgwick's filter to roll, pitch and yaw. The IMU is an emulator on a simulated SPI bus | 39, not the two with 16 KiB of RAM |
| `smp` | Counting primes on four CPUs, pinned and then unpinned, behind a spinlock | 4 with several CPUs |
| `fpu` | Floating point in threads that take turns, bit for bit as on one, in hardware or software | 39, not the two with 16 KiB of RAM |
| `p4wq` | The priority work queue, by priority, then deadline, then age, each item at its own priority | 41 |
| `control_loop` | A PI loop every 500 microseconds at 100,000 ticks a second, preempting a busy thread, with its wake-up lateness and period jitter | 41 |
| `zbus` | Publish and subscribe: a validator, a listener, a subscriber and a message subscriber | 41 |
| `filesystem` | FAT on a RAM disk: files, appends, seeks, directories, renames, and a remount | 39 |
| `settings` | A JSON configuration with a CRC, kept in NVS on flash across boots, with a base64 backup | 41 |
| `shell` | Commands of the sample's own, help, completion, history and line editing, driven from a session file | 38, not those whose console has no interrupt, or Cortex-M0 |
| `logging` | Levels per module and at run time, from an interrupt, immediate and deferred, and dictionary mode | 40 for each of three builds, not Cortex-M0 |
| `echo_server` | TCP and UDP echo over IPv4 and IPv6 loopback, and over QEMU's network with DHCP on four | 39, and 4 |
| `http_server` | A page, JSON status and a POST, served and fetched in one image | 39 |
| `https_client` | TLS 1.3 to OpenSSL on the host: a page over HTTPS, with its chain checked, and a server nobody vouches for refused | 4 with virtio-net and virtio-rng |
| `modbus` | A thermostat as a Modbus TCP device, polled and set, with the exceptions it answers | 39 |
| `can_isotp` | CAN filters on the loopback controller, and ISO-TP's multi-frame transfers with flow control | 41 |
| `modules` | A service, an app using it, an app that crashes alone, and a driver, all embedded and started at boot | 30 with user mode |
| `telemetry` | Statistics logged by the kernel, and read by a loaded app through the telemetry service | 30 |
| `app_store` | Apps and services installed as files and run from them, by a JSON manifest: a crashed app restarted, and a service replaced by its next version while an app is using it, with nothing lost | 30 from RAM, and 4 from an SD card the host fills |
| `serial_rtio` | A line service on the serial port: a multishot RTIO read streaming into a pool, kept going by the UART's interrupt with no thread of its own, and each line written back in capitals by a separate iodev for writing | 22 whose console UART has an interrupt |
| `synth` | An arpeggio through an envelope, a low-pass filter and the device's volume, to virtio's sound device by interrupt, or the emulated one, with each note checked by Goertzel and an FFT in fixed point | 4 with virtio-sound, and 37 on the emulator |
| `lwm2m_client` | An LwM2M device managed by Eclipse Leshan on the host: registered, read, written, observed as its temperature changes, given a new lifetime, and rebooted | 3 with virtio-net |
| `cellular` | A modem brought up by AT commands and CMUX, a data call with PPP over it, and LwM2M across that to Leshan. The modem is our own simulator | 3 with a second UART: `qemu_x86_64`, `qemu_arm64`, `mps2_an385` |
| `psa` | PSA's secure services from Non-secure state: a P-256 key made and used in the TrustZone-M Secure image and never given out, Internal Trusted and Protected Storage, random bytes, and an attestation token | 1, `qemu_cortex_m33_ns`, which has a Secure image beside it |
| `usb_host` | A USB host on QEMU's xHCI: a hub with a keyboard and a stick behind it and a serial port beside it, enumerated and listed, and the stick's FAT, which the host made, mounted, read and written | 3 with PCI |
| `usb_shell` | The shell's `usb list`, driven from a session file | 3 with PCI |
| `usb_cdc_acm` | A USB device's CDC ACM serial port answering in capitals, enumerated, configured and written to by the host side's own class drivers over the virtual bus in the same image (§7.64; `tests/usbd` puts the device behind QEMU's usb-redir instead) | 41 with the RAM for it |
| `ipc_ping` | Ping over Zephyr's IPC service with ICMsg, between two machines of the same board on QEMU's ivshmem: the other machine, in a QEMU of its own, answers in capitals (§7.65) | 2 with ivshmem: `qemu_x86_64`, `qemu_arm64` |
| `bluetooth/peripheral_hr` | A heart-rate sensor: advertised, connected to, discovered, subscribed to and notifying once a second, asking its central for a longer interval by L2CAP. Its test has Zephyr's own `central_hr` as the central, in another machine on Renode's BLE medium | 1, `nrf52840dk`, on Renode |
| `bluetooth/central_hr` | A central that finds a heart-rate sensor by its advertising, connects, discovers it by GATT, subscribes, moves the connection to fewer channels and slower, and disconnects. Its tests have Zephyr's own `peripheral_hr` as the sensor, and Hermes's | 1, `nrf52840dk`, on Renode |
| `hello_world` | What an image can tell of where it runs: port, core, word size, byte order, CPUs, tick rate, boot reason, device ID | 42, and the 3 real boards on Renode |
| `philosophers` | Threads and mutexes, with a fork order that can't deadlock | 42 |
| `synchronization` | A pipeline through a timer, message queue, pipe, FIFO, LIFO, mailbox, condition variable, event, barrier, rwlock and semaphores | 42 |
| `sensor` | An interrupt deferring to a work item, which hands a reading to a thread | 42 |
| `smp` | Counting primes on four CPUs, pinned and then unpinned, behind a spinlock | 4 with several CPUs |
| `fpu` | Floating point in threads that take turns, bit for bit as on one, in hardware or software | 40, not the two with 16 KiB of RAM |
| `p4wq` | The priority work queue, by priority, then deadline, then age, each item at its own priority | 42 |
| `zbus` | Publish and subscribe: a validator, a listener, a subscriber and a message subscriber | 42 |
| `filesystem` | FAT on a RAM disk: files, appends, seeks, directories, renames, and a remount | 40 |
| `settings` | A JSON configuration with a CRC, kept in NVS on flash across boots, with a base64 backup | 42 |
| `shell` | Commands of the sample's own, help, completion, history and line editing, driven from a session file | 39, not those whose console has no interrupt, or Cortex-M0, and the 3 real boards on Renode |
| `logging` | Levels per module and at run time, from an interrupt, immediate and deferred, and dictionary mode | 41 for each of three builds, not Cortex-M0 |
| `echo_server` | TCP and UDP echo over IPv4 and IPv6 loopback, and over QEMU's network with DHCP on four | 40, and 4 |
| `http_server` | A page, JSON status and a POST, served and fetched in one image | 40 |
| `modbus` | A thermostat as a Modbus TCP device, polled and set, with the exceptions it answers | 40 |
| `can_isotp` | CAN filters on the loopback controller, and ISO-TP's multi-frame transfers with flow control | 42 |
| `can_ecu` | An engine ECU and a service tool: J1939's address claiming, engine speed broadcast and faults by BAM, then UDS over ISO-TP, with security access, a routine that answers "response pending", and firmware downloaded into flash | 40 by the loopback controller, not the two with 16 KiB of RAM; and on two controllers on Versal, with CAN FD, ZynqMP, `q35` and `virt` |
| `canopen` | A CANopen I/O module and its PLC: identity by SDO and CiA 301's aborts, heartbeats, NMT, outputs and a setpoint by RPDO, inputs and a sum by TPDO on SYNC, an EMCY, and a parameter stored through a reset and restored | 40 by the loopback controller, not the two with 16 KiB of RAM; and on two controllers on Versal, ZynqMP, `q35` and `virt` |
| `ethercat` | An EtherCAT master and a line of three slaves simulated from ETG.1000: scan, EEPROMs, the state machine with a refusal, one image by FMMUs, distributed clocks, and 300 cycles, with a cable pulled out for 20 of them | 4 with virtio-net, against `tools/ethercat_sim` |
| `thermostat` | A thermostat's HMI on `hermes::gui`: a reading, its history in a chart, a setpoint by buttons, slider or keys, a mode from a list, and the heater's power animated. The bench is its operator, by QMP's tablet and keyboard events, and holds QEMU's screen to the host's golden images by `screendump` | 4: bochs-display on `virt` and `q35`, virtio's GPU on `virt` and RISC-V's |
| `modules` | A service, an app using it, an app that crashes alone, and a driver, all embedded and started at boot | 31 with user mode |
| `telemetry` | Statistics logged by the kernel, and read by a loaded app through the telemetry service | 31 |
| `app_store` | Apps and services installed as files and run from them, by a JSON manifest: a crashed app restarted, and a service replaced by its next version while an app is using it, with nothing lost | 31 from RAM, and 4 from an SD card the host fills |
| `crash_report` | A crash kept as a core dump in flash in retained RAM, a reboot from the fatal error handler, and the next boot reading the dump, counting crashes in a retention area, and printing it for Zephyr's tools and GDB | 25 whose port saves its registers and that can reset themselves |
| `flight_controller` | A flight controller's loop: CRSF fed down the console by the host, a quad X mixer, DShot600 buffers, CRSF and MAVLink telemetry read back, a GNSS fix from NMEA, and failsafe holding, landing and stopping when the transmitter goes off | 37, not those whose console has no interrupt or with 16 KiB of RAM |
| `dfu` | An update under the bootloader: a new version uploaded by MCUmgr on the console, tested, reset into and confirmed; another never confirmed, and reverted. Run as a scenario with the host's SMP client: see `tests/boot` | 3 whose flash QEMU keeps in a file |
| `ptp` | An ordinary PTP clock in UDP over IPv4, end to end: it follows linuxptp's `ptp4l` as grandmaster, finds a crystal set 150 ppm fast, locks, and takes over when that `ptp4l` goes, for a second `ptp4l` to measure it | 4 with virtio-net, against `ptp4l` on a tap device |
| `gptp` | The same with 802.1AS's profile, on Ethernet, peer to peer, with the neighbour's delay and rate | 4 with virtio-net, against `ptp4l` with `gPTP.cfg` |
| `ptp_igb`, `gptp_igb` | Both again with QEMU's 82576 as `eth0`: its SYSTIM is the clock, and its timestamps are taken where it makes them (§7.61) | `qemu_x86_64` and `qemu_arm64`, against `ptp4l` on a tap device |
| `opcua_server` | A heated tank as an OPC UA server that asyncua's client browses, reads, writes and subscribes to, watching the tank warm and cool | 4 with virtio-net, against asyncua on a tap device |
| `modbus_pymodbus` | The Modbus PLC with pymodbus's client on it by every function code it has and the exceptions it gives, then the image's client on pymodbus's server | 4 with virtio-net, against pymodbus on a tap device |
| `c_hello` | C: what clang built it for, the heap, printf's floating point, and a thread of hermes.h's, joined | 40 with a C toolchain, all but `native_sim`, `qemu_leon3` and `qemu_xtensa` |
| `cpp_hello` | C++: a static object made before `main` and ended after it, virtual functions, a lock held by an object, a function's static shared by two threads, `new` and `delete`, with Hermes' minimal C++ library (§7.80) | 63 with a C toolchain, as `c_hello` |
| `coremark` | EEMBC's CoreMark 1.01, its own Linux port unchanged, on two pthreads: a run by its rules, ten seconds or more, "Correct operation validated" | 5, one of each main architecture |
| `coremark_crc` | The same for 200 iterations, too few to time, with every CRC CoreMark knows, and the final one the host's own build gives | 38 with a C toolchain, not the two with 16 KiB of RAM |

## The app store

`app_store` is the one to read for loadable modules. The packages are a key-value service in two versions, both of which
register as `kv`, and three apps:

- `counter` adds to a key every few milliseconds, and keeps the service's handle until a call says it's gone.
- `flaky` panics on its first run, and its manifest gives it one restart.
- `report` prints what the service holds, at the end.

The store reads `APPS.JSN` from its directory, starts what's marked to start, services first, from their files, and
watches the apps. Once `counter` is under way, it replaces `kv_v1` with `kv_v2`: it freezes the old one so that it refuses
changes, copies out what it holds, unloads it, loads the new one from its file, and adds what it copied in. An app's change
meanwhile is refused or finds the service gone, and is tried again, and adding rather than setting means one that reaches the
new version first still counts. `counter` checks at the end that the service has every visit it counted. Then everything is
unloaded, and the heap has to be as it was.

`app_store` builds the packages into the image and installs them on a RAM disk first. `app_store_sd` has none built in: the
host puts the manifest and packages on an SD card with mtools, by `disk_put_files`, and they're loaded from there.
