#!/usr/bin/bash
# /init of the Linux machine for tests/cellular's PPP: Linux's own pppd and ppp_async at the other end of the line from
# a Hermes image (ppp_linux.rs), as the network's end, which gives out addresses and has its caller prove who it is.
# Five links, one after another. pppd is left to offer all it has, IPv6CP, CCP and Van Jacobson's compression among
# them, which are Hermes's to refuse. See tools/linux_host and docs/DESIGN.md §7.82.
export PATH=/usr/bin:/usr/sbin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev

fail() {
    echo "LINUX: FAIL $*"
    cat /tmp/pppd.out /tmp/pppd.log
    echo o > /proc/sysrq-trigger
    sleep 30
}

while read -r module; do
    insmod "$module" || fail "insmod $module"
done < /modules
[ -c /dev/ppp ] || fail "no /dev/ppp"

mkdir -p /etc/ppp /run/pppd /var/log/ppp /var/lock
: > /etc/ppp/options
# Any address will do for who gives the right secret, which is the test's alone.
secret() {
    echo "hermes * $1 *" > /etc/ppp/chap-secrets
    echo "hermes * $1 *" > /etc/ppp/pap-secrets
}

pppd_with() {
    pppd /dev/ttyS1 115200 nodetach local nocrtscts debug logfile /tmp/pppd.log auth \
        lcp-echo-interval 1 lcp-echo-failure 10 "$@" > /tmp/pppd.out 2>&1 &
    pid=$!
}

# Waits for pppd to say something, for as long as it runs.
said() {
    for _ in {1..600}; do
        grep -q "$1" /tmp/pppd.log && return 0
        kill -0 "$pid" || return 1
        sleep 0.1
    done
    return 1
}

ended() {
    timeout 60 tail --pid="$pid" -f /dev/null
    wait "$pid"
    status=$?
    [[ "$status" = $1 ]] || fail "pppd ended with $status, not $1"
}

# Pings that all have to be answered, two a second, as 1500 bytes take an eighth of one each way at 115200 baud.
pinged() {
    ping -c 5 -i 0.5 -W 5 "$@" > /tmp/ping
    grep -q " 0% packet loss" /tmp/ping || fail "ping $*: $(cat /tmp/ping)"
}

# 64 KiB by TCP to the image's echo server at $1, and back.
echoed() {
    head -c 65536 /dev/urandom > /tmp/sent
    exec 3<> "/dev/tcp/$1/7" || fail "connect"
    cat /tmp/sent >&3 &
    local writer=$!
    timeout 60 head -c 65536 <&3 > /tmp/back || fail "the echo stopped after $(stat -c %s /tmp/back) bytes"
    wait $writer
    exec 3>&-
    cmp /tmp/sent /tmp/back || fail "what came back isn't what was sent"
}

echo "LINUX: 1: CHAP with MD5, and an address and a DNS server given; ended by pppd"
: > /tmp/pppd.log
secret secret
pppd_with require-chap ms-dns 10.64.0.53 10.64.0.1:10.64.0.2
said "remote IP address 10.64.0.2" || fail "no link"
pinged 10.64.0.2
pinged -s 1472 10.64.0.2
echoed 10.64.0.2
said "rcvd \[LCP EchoRep" || fail "no answer to LCP's echo"
# It has no IPv6CP and no CCP, and says so.
said "rcvd \[LCP ProtRej" || fail "no Protocol-Reject"
sleep 2
kill -TERM "$pid"
ended 5
grep -q "rcvd \[LCP TermAck" /tmp/pppd.log || fail "no Terminate-Ack"

echo "LINUX: 2: PAP, and no more than 296 bytes at a time, though IPv6 is built in; ended by Hermes"
: > /tmp/pppd.log
pppd_with require-pap mru 296 10.64.1.1:10.64.1.2
said "remote IP address 10.64.1.2" || fail "no link"
pinged 10.64.1.2
# Answered in pieces.
pinged -s 1400 10.64.1.2
echoed 10.64.1.2
echo stop > /dev/udp/10.64.1.2/7000
# With the link down already, pppd may read an end of the line and call it a hangup, 16.
ended "@(0|16)"
grep -q "LCP terminated by peer" /tmp/pppd.log || fail "no Terminate-Request"

echo "LINUX: 3: MS-CHAPv2 or nothing, which Hermes hasn't got"
: > /tmp/pppd.log
pppd_with require-mschap-v2 10.64.0.1:10.64.0.2
ended 11

echo "LINUX: 4: CHAP, with another secret"
: > /tmp/pppd.log
secret another
pppd_with require-chap 10.64.0.1:10.64.0.2
ended 11

echo "LINUX: 5: and the right one again"
: > /tmp/pppd.log
secret secret
pppd_with require-chap ms-dns 10.64.0.53 10.64.0.1:10.64.0.2
said "remote IP address 10.64.0.2" || fail "no link"
pinged 10.64.0.2
sleep 1

echo "LINUX: PASS"
echo o > /proc/sysrq-trigger
sleep 30
