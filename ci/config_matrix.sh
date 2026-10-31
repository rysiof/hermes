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

ALL_THREADED=(//tests/smoke/... //tests/kernel/threads/... //tests/user/...)

check HEAP=n "${ALL_THREADED[@]}"
check LOADER=n "${ALL_THREADED[@]}"
check LOADER_AUTOSTART=n "${ALL_THREADED[@]}"
check WORKQUEUE=n,LOADER=n "${ALL_THREADED[@]}"
check USERSPACE=n //tests/smoke/... //tests/kernel/threads/... //tests/kernel/heap/...
check MULTITHREADING=n //tests/smoke/... //tests/kernel/single/...
check STORAGE=n //tests/smoke/... //tests/kernel/threads/...
check SCHED_EDF=y //tests/user/... //tests/loader/... //tests/kernel/irq_shared/...

# Logging and telemetry are off by default, so these are what's turned on. Everything must carry on
# as before, with the log thread running alongside, and in both ways of logging. Tests of what they
# do are in their own suites, with their own settings, so these don't tell those apart from the rest.
LOGGING=(//tests/logging:logging_native_sim //tests/logging:logging_qemu_riscv64 //tests/logging:roundtrip_string_native_sim)
check LOG=y,TELEMETRY=y //tests/smoke/... //tests/kernel/... //tests/user/... //tests/loader/...
check LOG=y,LOG_DICTIONARY_SUPPORT=y,TELEMETRY=y //tests/smoke/... //tests/kernel/threads/... //tests/user/...
check LOG=y,LOG_MODE_IMMEDIATE=y //tests/smoke/... //tests/kernel/threads/...
check LOG=y,LOG_DICTIONARY_SUPPORT=y,LOG_MODE_IMMEDIATE=y //tests/smoke/...
check LOG=y,TELEMETRY=y,HEAP=n //tests/smoke/... //tests/kernel/threads/...
check LOG=y,TELEMETRY=y,MULTITHREADING=n //tests/smoke/... //tests/kernel/single/...
check LOG=y,TELEMETRY=y,USERSPACE=n //tests/smoke/... //tests/kernel/threads/...
check LOG=y,TELEMETRY=y,WORKQUEUE=n,LOADER=n //tests/smoke/... //tests/kernel/threads/...
check SCHED_EDF=y "${LOGGING[@]}" //tests/telemetry:telemetry_qemu_arm64
check SCHED_FIFO=y //tests/logging:roundtrip_string_qemu_arm64 //tests/logging:roundtrip_binary_native_sim //tests/telemetry:telemetry_native_sim
exit "${status}"
