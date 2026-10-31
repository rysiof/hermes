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
check PM=n //tests/smoke/... //tests/kernel/threads/... //tests/device:device //tests/pm:reboot
check PM=n,MULTITHREADING=n //tests/device:device //tests/kernel/single/... //tests/pm:reboot
check WORKQUEUE=n,LOADER=n //tests/device:device //tests/pm:device //tests/pm:system
check MULTITHREADING=n,WORKQUEUE=n //tests/device:device_single //tests/pm:device_single //tests/pm:system_single
check HEAP=n //tests/device:device //tests/pm:device //tests/pm:reboot
check USERSPACE=n //tests/device:device //tests/pm:device //tests/pm:domain //tests/pm:system
check SCHED_FIFO=y //tests/pm:device //tests/pm:system
check SCHED_EDF=y //tests/user/... //tests/loader/... //tests/kernel/irq_shared/...
exit "${status}"
