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
check SCHED_EDF=y //tests/user/... //tests/loader/... //tests/kernel/irq_shared/... //tests/kernel/sync_primitives:sync_primitives //tests/user_sync/...
exit "${status}"
