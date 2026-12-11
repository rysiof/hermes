#!/usr/bin/bash
# /init of the Linux host for tests/usbd's CDC ACM device with room for 8 waiting INs: Linux's own cdc_acm keeps
# 16 reads waiting on its bulk IN, and each line written has to get past them to the device, which answers in
# capitals. See tools/linux_host and docs/DESIGN.md §7.77.
export PATH=/usr/bin:/usr/sbin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev

fail() {
    echo "LINUX: FAIL $*"
    echo o > /proc/sysrq-trigger
    sleep 30
}

while read -r module; do
    insmod "$module" || fail "insmod $module"
done < /modules
for _ in {1..600}; do
    [ -e /dev/ttyACM0 ] && break
    sleep 0.1
done
[ -e /dev/ttyACM0 ] || fail "no /dev/ttyACM0"
stty -F /dev/ttyACM0 raw -echo 115200 || fail "stty"
exec 3<>/dev/ttyACM0
echo "LINUX: cdc_acm has the device"
for i in {1..50}; do
    line="line $i of fifty, through cdc_acm"
    echo "$line" >&3
    read -r -t 10 back <&3 || fail "no answer to line $i"
    [ "$back" = "${line^^}" ] || fail "line $i came back as '$back'"
done
echo "LINUX: 50 lines echoed"
exec 3>&-
sleep 2
echo "LINUX: PASS"
echo o > /proc/sysrq-trigger
sleep 30
