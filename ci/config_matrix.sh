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
    bazel test "--//build:kconfig_extra=${settings}" --keep_going --test_output=errors "$@" || status=1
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
check SCHED_EDF=y //tests/user/... //tests/loader/... //tests/kernel/irq_shared/... //tests/kernel/sync_primitives:sync_primitives //tests/user_sync/...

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
exit "${status}"
