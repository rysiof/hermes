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
exit "${status}"
