//! `net_mgmt`'s events and the connection manager, on virtio-net with QEMU's slirp, IPv4 only, on the far side:
//! the link-local address's coming isn't connectivity, an address set by hand is, its going isn't any more,
//! and the address slirp's DHCP server gives is again.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr};
use hermes::net::Ipv4Config;
use hermes::net::mgmt::{NetEvent, is_connected, lost, next_event};
use hermes::time::Timeout;

const BY_HAND: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 99);
/// What slirp's DHCP gives first.
const FROM_DHCP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);

fn next() -> NetEvent {
    let event = next_event(Timeout::from_millis(20_000)).unwrap();
    hermes::println!("event {:?}", event);
    event
}

hermes::ktest! {
    fn address_events_and_connectivity_come_as_they_should() {
        let interface = hermes::net::attach("eth0").unwrap();
        let link_local = match next() {
            NetEvent::Ipv6Added(0, address) => address,
            other => panic!("{other:?}"),
        };
        assert!(link_local.is_unicast_link_local());
        assert!(!is_connected(), "a link-local address reaches no further than its link");

        interface.set_ipv4(Some(Ipv4Config { address: BY_HAND, prefix: 24, gateway: None, dns: None })).unwrap();
        assert_eq!(next(), NetEvent::Ipv4Added(0, BY_HAND));
        assert_eq!(next(), NetEvent::Connected);
        assert!(is_connected());

        interface.set_ipv4(None).unwrap();
        assert_eq!(next(), NetEvent::Ipv4Removed(0, BY_HAND));
        assert_eq!(next(), NetEvent::Disconnected);
        assert!(!is_connected());

        interface.start_dhcp().unwrap();
        assert_eq!(next(), NetEvent::Ipv4Added(0, FROM_DHCP));
        assert_eq!(next(), NetEvent::Connected);
        assert_eq!(interface.ipv4().map(|config| IpAddr::V4(config.address)), Some(IpAddr::V4(FROM_DHCP)));
        assert_eq!(next_event(Timeout::from_millis(500)).err(), Some(hermes::net::SocketError::TimedOut));
        assert_eq!(lost(), 0);
    }
}

hermes::ktest_main!("net_mgmt");
