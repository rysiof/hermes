#!/usr/bin/bash
# /init of the Linux host for tests/usbd's keyboard: Linux's own usbhid and hid-generic read its report descriptor and
# make an input device of it, whose events are read, and whose LEDs are set, through evdev. See tools/linux_host and
# docs/DESIGN.md §7.82.
export PATH=/usr/bin:/usr/sbin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev

fail() {
    echo "LINUX: FAIL $*"
    echo o > /proc/sysrq-trigger
    sleep 30
}

event=""
for _ in {1..600}; do
    for path in /sys/class/input/event*; do
        [ "$(cat "$path/device/name" 2>/dev/null)" = "Hermes Hermes keyboard" ] && event=/dev/input/${path##*/}
    done
    [ -n "$event" ] && break
    sleep 0.1
done
[ -n "$event" ] || fail "no input device: $(cat /sys/class/input/event*/device/name)"
echo "LINUX: hid-generic has the keyboard as $event"
readlink /sys/class/input/${event##*/}/device/device/driver | grep -q hid-generic || fail "another driver has it"

# struct input_event: 16 bytes of time, a type, a code and a value. Each key is three of them, a scan code, the key
# (type 1) and a report's end, so this is two of the rounds of sixteen it types, and more.
timeout 60 od -An -v -t u2 -w24 -N $((24 * 150)) "$event" > /tmp/events
keys=""
while read -r _ _ _ _ _ _ _ _ type code value _; do
    [ "$type" = 1 ] && keys="$keys $code:$value"
done < /tmp/events
echo "LINUX: keys$keys"
# h, e, r, m, e, s and a capital a, by Linux's codes, each down and up.
word="35:1 35:0 18:1 18:0 19:1 19:0 50:1 50:0 18:1 18:0 31:1 31:0 42:1 30:1 30:0 42:0"
case "$keys" in *" $word $word"*) ;; *) fail "that isn't what was typed twice over" ;; esac
echo "LINUX: it typed hermesA"

# EV_LED, LED_CAPSL, on and then off, each with its EV_SYN.
time='\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0'
for on in 1 0; do
    printf "$time\\x11\\0\\x01\\0\\x0$on\\0\\0\\0$time\\0\\0\\0\\0\\0\\0\\0\\0" > "$event" || fail "setting an LED"
    sleep 2
done

echo "LINUX: PASS"
echo o > /proc/sysrq-trigger
sleep 30
