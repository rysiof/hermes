#!/usr/bin/bash
# /init of the Linux host for tests/usbd's network devices: Linux's own class driver, `hermes_driver` on the
# kernel's command line (cdc_ether or cdc_ncm), takes the Hermes device, and Linux's own programs use the link.
# Hermes is 192.0.2.2 on it, Linux 192.0.2.1. See tools/linux_host and docs/DESIGN.md §7.77.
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

# The device's interface, once its driver has it.
link=""
for _ in {1..600}; do
    for path in /sys/class/net/*; do
        name=${path##*/}
        [ "$name" = lo ] && continue
        driver=$(readlink "$path/device/driver")
        if [ "${driver##*/}" = "$hermes_driver" ]; then
            link=$name
        fi
    done
    [ -n "$link" ] && break
    sleep 0.1
done
[ -n "$link" ] || fail "no interface of $hermes_driver"
echo "LINUX: $hermes_driver has $link, $(cat /sys/class/net/$link/address)"

ip addr add 192.0.2.1/24 dev "$link" || fail "ip addr"
ip link set "$link" up || fail "ip link"
# Carrier, from the device's NETWORK_CONNECTION.
for _ in {1..300}; do
    [ "$(cat /sys/class/net/$link/carrier 2>/dev/null)" = 1 ] && break
    sleep 0.1
done
[ "$(cat /sys/class/net/$link/carrier 2>/dev/null)" = 1 ] || fail "no carrier"
echo "LINUX: carrier on $link"

ping -c 5 -W 5 192.0.2.2 || fail "ping"
# 982 bytes of data make a frame of 1024, two whole packets, after which Linux sends a byte of 0, and to which
# the answer is two whole packets and a zero-length one.
ping -c 3 -W 5 -s 982 192.0.2.2 || fail "ping of whole packets"
ping -c 20 -i 0.01 -W 5 -s 1400 192.0.2.2 || fail "ping of 1400 bytes"
echo "LINUX: pinged"

# TCP, both ways at once: 64 KiB to the device's echo server and back.
head -c 65536 /dev/urandom > /tmp/sent
exec 3<>/dev/tcp/192.0.2.2/7 || fail "connect"
cat /tmp/sent >&3 &
writer=$!
timeout 120 head -c 65536 <&3 > /tmp/back
wait $writer
exec 3>&-
cmp /tmp/sent /tmp/back || fail "what came back isn't what was sent"
echo "LINUX: 65536 bytes echoed over TCP"

ip -s link show "$link"
# Time for the device to say what it's counted.
sleep 2
echo "LINUX: PASS"
echo o > /proc/sysrq-trigger
sleep 30
