//! The Rust half of `net.c`'s image: it puts the interface on the tap device's network, 192.0.2.2/24 and
//! 2001:db8::2/64, with the peer's dnsmasq as its DNS server, and then starts C's `main`. C has no API here for
//! configuring interfaces, as POSIX hasn't one.
#![no_std]
#![no_main]

extern crate hermes_c;

use core::net::{Ipv4Addr, Ipv6Addr};
use hermes::net::Ipv4Config;
use hermes::time::Timeout;

const V6: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2);

fn entry() {
    let interface = hermes::net::attach("eth0").unwrap();
    interface
        .set_ipv4(Some(Ipv4Config {
            address: Ipv4Addr::new(192, 0, 2, 2),
            prefix: 24,
            gateway: None,
            dns: Some(Ipv4Addr::new(192, 0, 2, 1)),
        }))
        .unwrap();
    interface.add_ipv6(V6, 64).unwrap();
    interface
        .wait_for_ipv6(Timeout::from_millis(10_000), |address| address == V6)
        .unwrap();
    hermes_c::run_main(&[c"net"]);
}

hermes::main!(entry);
