#!/usr/bin/bash
# /init of the Linux host for tests/usbd's DFU device: dfu-util, built from its own source against this host's
# libusb, downloads a signed image into the device's secondary slot through Linux's usbfs, and uploads it back.
# See tools/linux_host and docs/DESIGN.md §7.77.
export PATH=/usr/bin:/usr/sbin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev

fail() {
    echo "LINUX: FAIL $*"
    echo o > /proc/sysrq-trigger
    sleep 30
}

# The device, once it's enumerated.
for _ in {1..600}; do
    dfu-util -l 2>/dev/null | grep -q "Found" && break
    sleep 0.1
done
dfu-util -l || fail "dfu-util -l"
# In the run-time mode: DFU_DETACH, then the bus reset dfu-util gives a device that won't detach itself.
dfu-util -l | grep -q "Found Runtime" || fail "not in the run-time mode"
dfu-util -e || fail "detach"
for _ in {1..600}; do
    dfu-util -l 2>/dev/null | grep -q 'Found DFU.*name="slot1_image"' && break
    sleep 0.1
done
dfu-util -l | grep -q 'Found DFU.*name="slot1_image"' || fail "no slot1_image in the DFU mode"
echo "LINUX: dfu-util detached the device, and found it in the DFU mode"

size=$(stat -c %s /image.bin)
dfu-util -a slot1_image -D /image.bin || fail "download"
echo "LINUX: downloaded $size bytes"

# An upload is of the whole slot, until the device's short block at its end; what was downloaded starts it.
dfu-util -a slot1_image -U /tmp/back.bin || fail "upload"
slot=$(stat -c %s /tmp/back.bin)
[ "$slot" = 4194304 ] || fail "the upload was $slot bytes, not the slot's 4 MiB"
cmp -n "$size" /image.bin /tmp/back.bin || fail "what came back isn't what went"
echo "LINUX: uploaded the slot, $slot bytes, starting with what was downloaded"

sleep 2
echo "LINUX: PASS"
echo o > /proc/sysrq-trigger
sleep 30
