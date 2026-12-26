#!/usr/bin/bash
# /init of the Linux host for tests/usbd's loopback device: Linux's own usbtest driver, built against this
# kernel, takes it as Gadget Zero, whose IDs (0525:a4a0) it has, and testusb runs usbtest's tests on it through
# usbfs. Zephyr's samples/subsys/usb/testusb gives usbtest its own IDs by new_id instead, which usbtest no longer
# has (no_dynamic_id). See tools/linux_host and docs/DESIGN.md §7.77.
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

device=""
for _ in {1..600}; do
    for path in /sys/bus/usb/drivers/usbtest/*:1.0; do
        [ -e "$path" ] || continue
        usb=$(readlink -f "$path/..")
        device=$(printf "/dev/bus/usb/%03d/%03d" "$(cat "$usb/busnum")" "$(cat "$usb/devnum")")
    done
    [ -n "$device" ] && break
    sleep 0.1
done
[ -n "$device" ] || fail "usbtest never took the device"
echo "LINUX: usbtest has the device at $device"
dmesg | grep "usbtest"

# Each test of usbtest's that the device has what for, as Zephyr's sample runs them: -v 512 keeps bulk lengths
# whole packets. 0 is nothing; 1 to 8 bulk writes and reads, plain, of varying length and scatter-gather; 9 and
# 10 chapter 9's requests and a queue of control requests; 11 and 12 reads and writes unlinked part way; 13
# endpoint halts set and cleared; 14 and 21 vendor requests out and back, the second from an odd offset; 17 to
# 20 bulk from buffers not on a boundary; 25 and 26 interrupt writes and reads. 24, writes unlinked from a
# queue of them, needs QEMU's EHCI, and linux_testusb_unlink runs it there (docs/DESIGN.md §7.82).
tests=${hermes_tests:-0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,17,18,19,20,21,25,26}
for test in ${tests//,/ }; do
    # 14 varies its lengths by less than they are, as ctrl_out wants.
    vary=512
    case "$test" in 14 | 21) vary=7 ;; esac
    result=$(timeout 120 testusb -D "$device" -t "$test" -c "${hermes_count:-20}" -s 512 -v "$vary" -g 4 2>&1)
    echo "$result"
    case "$result" in *" secs"*) ;; *) fail "testusb test $test" ;; esac
done
echo "LINUX: testusb passed"

sleep 2
echo "LINUX: PASS"
echo o > /proc/sysrq-trigger
sleep 30
