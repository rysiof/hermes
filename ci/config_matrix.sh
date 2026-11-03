#!/bin/bash
# Features that are on by default have to keep working when they're off. Each line turns some
# off and runs what's still meaningful, as a build alone wouldn't notice an image failing to boot.
set -uo pipefail
cd "$(dirname "$0")/.."

status=0

check() {
    local settings="$1"
    shift
    echo "=== ${settings}"
    # A Cortex-M0 has 16 KiB of RAM, which the kernel's own tests only just fit in. The shell and
    # logging need buffers that don't, and that's a failure to link rather than anything to learn.
    local filters=()
    if [[ "${settings}" =~ (SHELL|LOG|TELEMETRY)=y ]]; then
        filters+=(-small_ram)
    fi
    # And the shell and console input wait for an interrupt that some consoles don't have.
    if [[ "${settings}" =~ (SHELL|CONSOLE_INPUT)=y ]]; then
        filters+=(-no_console_irq)
    fi
    local excluded=()
    if ((${#filters[@]})); then
        excluded=(--build_tests_only "--test_tag_filters=$(IFS=,; echo "${filters[*]}")")
    fi
    bazel test "--//build:kconfig_extra=${settings}" --keep_going --test_output=errors "${excluded[@]}" "$@" || status=1
}

ALL_THREADED=(//tests/smoke/... //tests/kernel/threads/... //tests/user/... //tests/kernel/sync_primitives:sync_primitives //tests/user_sync/...)

check HEAP=n "${ALL_THREADED[@]}"
check LOADER=n "${ALL_THREADED[@]}"
check LOADER_AUTOSTART=n "${ALL_THREADED[@]}"
check WORKQUEUE=n,LOADER=n "${ALL_THREADED[@]}"
check USERSPACE=n //tests/smoke/... //tests/kernel/threads/... //tests/kernel/heap/... //tests/kernel/sync_primitives:sync_primitives
check MULTITHREADING=n //tests/smoke/... //tests/kernel/single/... //tests/kernel/sync_single/...
check ASSERT=n //tests/kernel/sync_primitives:sync_primitives //tests/user_sync/... //tests/kernel/sync_single/...
check STORAGE=n //tests/smoke/... //tests/kernel/threads/...
check PM=n //tests/smoke/... //tests/kernel/threads/... //tests/device:device //tests/pm:reboot
check PM=n,MULTITHREADING=n //tests/device:device //tests/kernel/single/... //tests/pm:reboot
check WORKQUEUE=n,LOADER=n //tests/device:device //tests/pm:device //tests/pm:system
check MULTITHREADING=n,WORKQUEUE=n //tests/device:device_single //tests/pm:device_single //tests/pm:system_single
check HEAP=n //tests/device:device //tests/pm:device //tests/pm:reboot
check USERSPACE=n //tests/device:device //tests/pm:device //tests/pm:domain //tests/pm:system
check SCHED_FIFO=y //tests/pm:device //tests/pm:system
check ASSERT=n //tests/smp:smp
check SCHED_EDF=y //tests/user/... //tests/loader/... //tests/kernel/irq_shared/... //tests/kernel/sync_primitives:sync_primitives //tests/user_sync/...

# Caches off, each way, with threads, user mode and modules on it. Off is the same to the rest of the kernel.
check CACHE_MANAGEMENT=n //tests/smoke/... //tests/kernel/threads/...
check DCACHE=n //tests/smoke/... //tests/kernel/threads/... //tests/user/... //tests/loader/...
check ICACHE=n //tests/smoke/... //tests/kernel/threads/... //tests/loader/...

# Device classes that are on by default. Without them, their nodes in the boards' trees do nothing.
BUSES_SIM=(//tests/drivers/gpio:sim //tests/drivers/i2c:sim //tests/drivers/eeprom:sim)
BUSES_SINGLE=(//tests/drivers/gpio:sim_single //tests/drivers/i2c:sim_single //tests/drivers/eeprom:sim_single //tests/drivers/spi:sim_single)
check GPIO=n //tests/smoke/... //tests/kernel/threads/... //tests/device:device //tests/drivers/spi:sim_single
check I2C=n //tests/smoke/... //tests/kernel/threads/... //tests/device:device //tests/drivers/gpio:sim //tests/drivers/spi:sim_single
check SPI=n //tests/smoke/... //tests/kernel/threads/... //tests/device:device //tests/drivers/gpio:sim //tests/drivers/eeprom:sim
check EEPROM=n //tests/smoke/... //tests/kernel/threads/... //tests/drivers/i2c:sim
check GPIO=n,I2C=n,SPI=n //tests/smoke/... //tests/kernel/single/... //tests/kernel/threads/...
check MULTITHREADING=n "${BUSES_SINGLE[@]}" //tests/drivers/gpio:fpgaio
check HEAP=n "${BUSES_SIM[@]}" //tests/drivers/i2c:versatile //tests/drivers/gpio:pl061 //tests/drivers/spi:pl022 //tests/drivers/i2c:ich9
check HEAP=n,MULTITHREADING=n "${BUSES_SINGLE[@]}"
check PM=n "${BUSES_SIM[@]}" //tests/drivers/spi:pl022
check WORKQUEUE=n,LOADER=n "${BUSES_SIM[@]}" //tests/drivers/spi:nor_pl022
check USERSPACE=n "${BUSES_SIM[@]}" //tests/drivers/gpio:pl061
# Clocks, counters and watchdogs, each with what they might be without, and without them at all.
check RTC=n,COUNTER=n,WATCHDOG=n,HWINFO=n //tests/smoke/... //tests/kernel/threads/... //tests/device:device //tests/pm:reboot //tests/storage:storage
check RTC=n //tests/drivers/rtc:no_clock //tests/drivers/rtc:fat_no_clock
check MULTITHREADING=n //tests/drivers/rtc:rtc_single //tests/drivers/counter:counter_single //tests/drivers/watchdog:bite_single //tests/drivers/watchdog:callback_single
check HEAP=n //tests/drivers/rtc:rtc //tests/drivers/counter:counter //tests/drivers/watchdog:bite //tests/drivers/watchdog:bite_esb //tests/drivers/hwinfo:hwinfo
check MULTITHREADING=n,HEAP=n //tests/drivers/counter:counter_single //tests/drivers/hwinfo:reset_cause
check PM=n //tests/drivers/rtc:rtc //tests/drivers/counter:counter //tests/drivers/watchdog:bite
check USERSPACE=n,LOADER=n //tests/drivers/counter:counter //tests/drivers/watchdog:callback

# Driver classes that came from Zephyr's list, each off with something using what's next to it.
check PCIE=n //tests/smoke/... //tests/drivers/virtio:rng_pci_qemu_x86_64 //tests/drivers/i2c:ich9
check CAN=n //tests/smoke/... //tests/device:device //tests/drivers/pcie:enumerate_qemu_x86_64
check SENSOR=n //tests/smoke/... //tests/device:device //tests/drivers/i2c:versatile
check ADC=n,DAC=n,PWM=n //tests/smoke/... //tests/device:device
check MBOX=n,CLOCK_CONTROL=n //tests/smoke/...
check INPUT=n,DISPLAY=n,CRYPTO=n //tests/smoke/... //tests/drivers/virtio:rng_pci
check OTP=n,BBRAM=n,MDIO=n,LED=n,REGULATOR=n,FUEL_GAUGE=n,CHARGER=n,RESET=n //tests/smoke/... //tests/device:device
check MULTITHREADING=n //tests/drivers/can:loopback //tests/drivers/sensor:emulated //tests/drivers/adc:emul //tests/drivers/pwm:emul
check HEAP=n,USERSPACE=n //tests/drivers/can:kvaser_q35_qemu_x86_64 //tests/drivers/sensor:qemu_qemu_cortex_m3 //tests/drivers/pwm:sifive_qemu_sifive_u

# DMA's free unless a controller's enabled, and has to be able to go altogether. Each way of being without
# something its tests aren't about. With no threads there's no simulated controller, so they're the real ones.
DMA_REAL=(//tests/dma:pl08x_qemu_cortex_m33 //tests/dma:pl330_qemu_zynq_a9 //tests/dma:zdma_qemu_zcu102 //tests/dma:pdma_qemu_sifive_u //tests/dma:edu_qemu_x86_64)
check DMA=n //tests/smoke/... //tests/kernel/threads/...
check CACHE_MANAGEMENT=n //tests/smoke:smoke_qemu_cortex_a9
check HEAP=n //tests/dma:emul "${DMA_REAL[@]}"
check PM=n //tests/dma:emul "${DMA_REAL[@]}"
check USERSPACE=n //tests/dma:emul "${DMA_REAL[@]}"
check WORKQUEUE=n,LOADER=n //tests/dma:emul "${DMA_REAL[@]}"
check SCHED_EDF=y //tests/dma:emul_qemu_arm64 "${DMA_REAL[@]}"
check DCACHE=n //tests/dma:emul_qemu_arm64 //tests/dma:pl330_qemu_zynq_a9 //tests/dma:zdma_qemu_zcu102
check DMA_COHERENT=y //tests/dma:emul_qemu_arm64 //tests/dma:pl330_qemu_zynq_a9 //tests/dma:zdma_qemu_zcu102

# Logging and telemetry are off by default, so these are what's turned on. Everything must carry on
# as before, with the log thread running alongside, and in both ways of logging. Tests of what they
# do are in their own suites, with their own settings, so these don't tell those apart from the rest.
LOGGING=(//tests/logging:logging_native_sim //tests/logging:logging_qemu_riscv64 //tests/logging:roundtrip_string_native_sim)
check LOG=y,TELEMETRY=y //tests/smoke/... //tests/kernel/... //tests/user/... //tests/loader/...
check LOG=y,LOG_DICTIONARY_SUPPORT=y,TELEMETRY=y //tests/smoke/... //tests/kernel/threads/... //tests/user/...
check LOG=y,LOG_MAX_LEVEL=0 //tests/smoke/... //tests/kernel/threads/...
check LOG=y,LOG_MODE_IMMEDIATE=y //tests/smoke/... //tests/kernel/threads/...
check LOG=y,LOG_DICTIONARY_SUPPORT=y,LOG_MODE_IMMEDIATE=y //tests/smoke/...
check LOG=y,TELEMETRY=y,HEAP=n //tests/smoke/... //tests/kernel/threads/...
check LOG=y,TELEMETRY=y,MULTITHREADING=n //tests/smoke/... //tests/kernel/single/...
check LOG=y,TELEMETRY=y,USERSPACE=n //tests/smoke/... //tests/kernel/threads/...
check LOG=y,TELEMETRY=y,WORKQUEUE=n,LOADER=n //tests/smoke/... //tests/kernel/threads/...
check SCHED_EDF=y "${LOGGING[@]}" //tests/telemetry:telemetry_qemu_arm64
check SCHED_FIFO=y //tests/logging:roundtrip_string_qemu_arm64 //tests/logging:roundtrip_binary_native_sim //tests/telemetry:telemetry_native_sim

# Virtio's devices are enabled by an overlay, so their tests say what's asked of each, without threads
# and without a heap, on each board the setting doesn't remove them from. Each transport is optional too.
VIRTIO_NO_STORAGE=(//tests/drivers/virtio:rng_mmio_qemu_riscv32 //tests/drivers/virtio:rng_pci_qemu_x86_64 //tests/drivers/virtio:net_mmio_qemu_arm64 //tests/drivers/virtio:net_pci_qemu_riscv64)
check MULTITHREADING=n "${VIRTIO_NO_STORAGE[@]}" //tests/drivers/virtio:blk_read_only_qemu_riscv64
check HEAP=n "${VIRTIO_NO_STORAGE[@]}"
check PM=n "${VIRTIO_NO_STORAGE[@]}"
check USERSPACE=n "${VIRTIO_NO_STORAGE[@]}"
check WORKQUEUE=n,LOADER=n "${VIRTIO_NO_STORAGE[@]}"
check VIRTIO_MMIO=n //tests/drivers/virtio:rng_pci_qemu_arm64 //tests/drivers/virtio:net_pci_qemu_riscv64 //tests/drivers/virtio:blk_pci_qemu_riscv32
check VIRTIO_PCI=n //tests/drivers/virtio:rng_mmio_qemu_arm64 //tests/drivers/virtio:net_mmio_qemu_riscv64 //tests/drivers/virtio:blk_format_qemu_riscv32
# Services and libraries are off by default too, or free unless used. Everything has to carry on with
# them on, and they have to work without what they don't need.
SERVICES=(//tests/services:zbus //tests/services:task_wdt //tests/services:task_wdt_hw //tests/services:task_wdt_reset //tests/services:poll //tests/services:buf //tests/services:random //tests/services:timing //tests/services:cpu_load //tests/services:tracing)
check ZBUS=y,TASK_WDT=y,POLL=y,TELEMETRY=y,CPU_LOAD=y,TRACING=y "${ALL_THREADED[@]}" //tests/kernel/irq_shared/... //tests/kernel/workq/... //tests/kernel/sync/... //tests/loader/...
check POLL=y,TRACING=y,MULTITHREADING=n //tests/smoke/... //tests/kernel/single/... //tests/kernel/sync_single/...
check HEAP=n "${SERVICES[@]}"
check USERSPACE=n "${SERVICES[@]}"
check WORKQUEUE=n,LOADER=n "${SERVICES[@]}"
check PM=n "${SERVICES[@]}"
check ASSERT=n "${SERVICES[@]}" //tests/services:zbus_user
check SCHED_EDF=y "${SERVICES[@]}" //tests/services:zbus_user
check LOG=y,TELEMETRY=y "${SERVICES[@]}" //tests/services:zbus_user
check HEAP=n,USERSPACE=n //tests/services:random_single //tests/services:timing_single //tests/services:poll_single //tests/services:tracing_single
check WORKQUEUE=n //tests/services:random_single //tests/services:timing_single //tests/services:tracing_single
# The shell, NVS, the flash map and settings are off by default, so these are what's turned on. The
# shell takes the console's interrupt, and everything else has to carry on around it with its thread.
SERVICES=(//tests/services:serial //tests/services:flash_map)
check SHELL=y //tests/smoke/... //tests/kernel/threads/... //tests/user/... //tests/loader/...
check SHELL=y,LOG=y,TELEMETRY=y //tests/smoke/... //tests/kernel/threads/... //tests/logging:logging
check SHELL=y,LOG=y,LOG_DICTIONARY_SUPPORT=y //tests/logging:binary
check SHELL=y,LOG=y,LOG_MODE_IMMEDIATE=y //tests/smoke/...
check SHELL=y,HEAP=n //tests/smoke/... //tests/kernel/threads/...
check SHELL=y,USERSPACE=n //tests/smoke/... //tests/kernel/threads/...
check SHELL=y,PM=n //tests/smoke/...
check SHELL=y,SCHED_FIFO=y //tests/smoke/...
check SHELL=y,SCHED_EDF=y //tests/smoke/...
check CONSOLE_INPUT=y //tests/smoke/... //tests/kernel/threads/...
check CONSOLE_INPUT=y,HEAP=n //tests/services:serial
check CONSOLE_INPUT=y,MULTITHREADING=n //tests/kernel/single/...
check FLASH_MAP=y,NVS=y,SETTINGS=y //tests/smoke/... //tests/kernel/threads/...
check FLASH_MAP=y,NVS=y,SETTINGS=y,HEAP=n //tests/smoke/...
check FLASH_MAP=y,NVS=y,SETTINGS=y,MULTITHREADING=n //tests/kernel/single/...
check FLASH_MAP=y,NVS=y,HEAP=n,STORAGE=n "${SERVICES[1]}"
# Networking's off unless asked for, and has to stay out of the way, with each of its options off in turn, and each
# of what's on top of it on by itself. //tests/net:config asks for it all and has what's off say so.
NET_CONFIG=(//tests/net:config_native_sim //tests/net:config_qemu_riscv64)
check NET_IPV4=n,NET_IPV4_FRAGMENT=n,NET_DHCPV4=n "${NET_CONFIG[@]}"
check NET_IPV6=n,NET_IPV6_FRAGMENT=n,NET_IPV6_DAD=n "${NET_CONFIG[@]}"
check NET_TCP=n "${NET_CONFIG[@]}"
check NET_UDP=n,NET_DHCPV4=n "${NET_CONFIG[@]}"
check NET_UDP=n,NET_TCP=n,NET_SOCKETS=n,NET_DHCPV4=n "${NET_CONFIG[@]}"
check NET_SOCKETS=n "${NET_CONFIG[@]}"
check NET_LOOPBACK=n "${NET_CONFIG[@]}"
check NET_DHCPV4=n "${NET_CONFIG[@]}"
check NET_IPV4_FRAGMENT=n,NET_IPV6_FRAGMENT=n "${NET_CONFIG[@]}"
check NET_IPV6_DAD=n "${NET_CONFIG[@]}"
check DNS_RESOLVER=y "${NET_CONFIG[@]}"
check SNTP=y "${NET_CONFIG[@]}"
check MQTT_LIB=y "${NET_CONFIG[@]}"
check COAP=y "${NET_CONFIG[@]}"
check HTTP_CLIENT=y "${NET_CONFIG[@]}"
check HTTP_SERVER=y "${NET_CONFIG[@]}"
check TFTP_LIB=y "${NET_CONFIG[@]}"
check WEBSOCKET_CLIENT=y "${NET_CONFIG[@]}"
check MODBUS=y "${NET_CONFIG[@]}"
check USERSPACE=n //tests/net:modbus //tests/kernel/objects:objects
check SCHED_EDF=y //tests/kernel/objects:objects
check LOADER=n,HEAP=n //tests/kernel/objects:libs
check MULTITHREADING=n //tests/kernel/objects:libs_single
check WORKQUEUE=n,LOADER=n //tests/net:loopback_qemu_riscv64
check USERSPACE=n //tests/net:loopback_qemu_riscv64 //tests/net:slirp_qemu_x86_64
check PM=n //tests/net:loopback_qemu_riscv64
check POLL=n,HEAP=n //tests/net:config_qemu_riscv64
check SCHED_EDF=y //tests/net:loopback_qemu_riscv64
check SCHED_FIFO=y //tests/net:config_qemu_riscv64

exit "${status}"
