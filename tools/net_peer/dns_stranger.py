"""dnsmasq, the host's, as the DHCP and DNS server of tests/net:dns_stranger, unprivileged in the run's namespace.
See stranger.py.
"""

import stranger
from stranger import TAP, Program, check

LONGEST_LABEL = "a" * 63


def main():
    stranger.add_ipv6()
    dnsmasq = Program(
        "dnsmasq",
        [
            "dnsmasq",
            "--no-daemon",
            "--conf-file=/dev/null",
            "--pid-file=",
            "--user=root",
            "--group=root",
            f"--interface={TAP}",
            "--bind-interfaces",
            "--no-resolv",
            "--no-hosts",
            "--local=/test/",
            "--host-record=host.test,192.0.2.10,2001:db8::10",
            "--host-record=v4only.test,192.0.2.11",
            f"--host-record={LONGEST_LABEL}.test,192.0.2.12",
            "--cname=middle.test,host.test",
            "--cname=alias.test,middle.test",
            "--address=/wild.test/192.0.2.77",
            # More than 512 bytes of them, which is all there's room for over UDP with no EDNS.
            *[f"--host-record=many.test,198.51.100.{host}" for host in range(1, 41)],
            "--dhcp-range=192.0.2.50,192.0.2.99,255.255.255.0,2m",
            "--no-ping",
            "--dhcp-leasefile=/dev/null",
            "--log-dhcp",
            "--log-queries",
            "--log-facility=-",
        ],
    )
    try:
        stranger.converse()
        acks = dnsmasq.logged("DHCPACK(")
        check(acks, "dnsmasq gave the image an address")
        words = acks[-1].split()
        address = words[[word.startswith("DHCPACK(") for word in words].index(True) + 1]
        for kind, name in [("A", "host.test"), ("AAAA", "host.test"), ("A", "alias.test"), ("A", "many.test")]:
            check(dnsmasq.logged(f"query[{kind}] {name} from {address}"), f"and was asked for {name}'s {kind} from it")
        check(dnsmasq.logged("query[A] host.test from 2001:db8::"), "and over IPv6")
    finally:
        dnsmasq.stop()


if __name__ == "__main__":
    stranger.run(main)
