#!/usr/bin/bash
# /init of the Linux host for tests/usbd's RAM disk: Linux's own usb-storage and sd take it, and vfat mounts the
# filesystem the device made, which fsck.fat finds nothing wrong with. Then one that mkfs.fat makes. See
# tools/linux_host and docs/DESIGN.md §7.82.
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
    [ "$(cat /sys/block/sda/size 2>/dev/null)" = 512 ] && break
    sleep 0.1
done
[ "$(cat /sys/block/sda/size)" = 512 ] || fail "no disk of 256 KiB"
echo "LINUX: usb-storage has $(cat /sys/block/sda/device/vendor) $(cat /sys/block/sda/device/model)"

fsck.fat -n /dev/sda || fail "fsck.fat of what the device made"
mkdir -p /mnt
mount -t vfat /dev/sda /mnt || fail "mount"
[ "$(cat /mnt/DEVICE.TXT)" = "written by the device" ] || fail "the device's file says $(cat /mnt/DEVICE.TXT)"
echo "LINUX: the device's file read"

# Reads and writes of many blocks, and nothing of what's compared from Linux's own cache.
head -c 100000 /dev/urandom > /tmp/long
cat /tmp/long > /mnt/LONG.BIN || fail "writing"
umount /mnt || fail "umount"
echo 3 > /proc/sys/vm/drop_caches
fsck.fat -n /dev/sda || fail "fsck.fat after writing"
mount -t vfat /dev/sda /mnt || fail "mount again"
cmp /tmp/long /mnt/LONG.BIN || fail "what came back isn't what was written"
echo "LINUX: 100000 bytes written and read"
umount /mnt || fail "umount again"

mkfs.fat -F 12 -n HERMES /dev/sda || fail "mkfs.fat"
mount -t vfat /dev/sda /mnt || fail "mount of Linux's own"
echo "written by Linux" > /mnt/HOST.TXT
sync
umount /mnt || fail "the last umount"
# Its end, and nothing past it.
dd if=/dev/sda of=/tmp/last bs=512 skip=511 count=2 2> /tmp/dd || fail "reading the last block"
grep -q "^1+0 records in" /tmp/dd || fail "past the end: $(cat /tmp/dd)"

sleep 2
echo "LINUX: PASS"
echo o > /proc/sysrq-trigger
sleep 30
