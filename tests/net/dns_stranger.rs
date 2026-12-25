//! `hermes::net::dns` and the DHCPv4 client against dnsmasq: `tools/net_peer/dns_stranger.py`, on a tap device in a
//! namespace of the run's own.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::net::dns::{self, Family, ResolveError};
use hermes_kcore::net::dns::DnsError;

include!("stranger_common.rs");

const SERVER: SocketAddr = SocketAddr::new(PEER, 53);

fn v4(name: &str) -> Result<IpAddr, ResolveError> {
    dns::resolve_at(SERVER, name, Family::V4, LONG)
}

fn v6(name: &str) -> Result<IpAddr, ResolveError> {
    dns::resolve_at(SERVER, name, Family::V6, LONG)
}

const HOST: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));
const HOST6: IpAddr = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x10));

/// What dnsmasq gave the interface by DHCP, asked the first time.
fn lease() -> hermes::net::Ipv4Config {
    static ASKED: AtomicBool = AtomicBool::new(false);
    if !ASKED.swap(true, Ordering::Relaxed) {
        let interface = hermes::net::attach("eth0").unwrap();
        interface.start_dhcp().unwrap();
        interface.wait_for_ipv4(LONG).unwrap();
        add_ipv6(interface);
    }
    hermes::net::interface(0).unwrap().wait_for_ipv4(LONG).unwrap()
}

hermes::ktest! {
    fn dnsmasq_gives_an_address_and_itself_to_ask_for_names() {
        let lease = lease();
        assert!((50..100).contains(&lease.address.octets()[3]), "{lease:?}");
        assert_eq!(lease.prefix, 24);
        assert_eq!(lease.dns.map(IpAddr::V4), Some(PEER));
        // The server it was told of.
        assert_eq!(dns::resolve("host.test", Family::V4, LONG), Ok(HOST));
        ended(5);
    }

    fn a_name_has_an_address_of_each_kind_asked_over_either() {
        lease();
        assert_eq!(v4("host.test"), Ok(HOST));
        assert_eq!(v6("host.test"), Ok(HOST6));
        let over_ipv6 = SocketAddr::new(PEER6, 53);
        assert_eq!(dns::resolve_at(over_ipv6, "host.test", Family::V4, LONG), Ok(HOST));
        assert_eq!(dns::resolve_at(over_ipv6, "host.test", Family::V6, LONG), Ok(HOST6));
        ended(5);
    }

    fn names_as_long_and_as_odd_as_they_come() {
        lease();
        assert_eq!(v4("HoSt.TeSt."), Ok(HOST));
        let mut longest = [b'a'; 68];
        longest[63..].copy_from_slice(b".test");
        assert_eq!(v4(core::str::from_utf8(&longest).unwrap()), Ok(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 12))));
        assert_eq!(v4("whatever.at.all.wild.test"), Ok(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 77))));
        ended(5);
    }

    fn an_alias_of_an_alias_is_followed() {
        lease();
        assert_eq!(v4("alias.test"), Ok(HOST));
        assert_eq!(v6("alias.test"), Ok(HOST6));
        ended(5);
    }

    fn what_there_is_not_is_told_apart() {
        lease();
        assert_eq!(v4("nothing.test"), Err(ResolveError::Dns(DnsError::NotFound)));
        assert_eq!(v6("v4only.test"), Err(ResolveError::Dns(DnsError::NoAddress)));
        // Not dnsmasq's to answer, with nobody to ask in turn: REFUSED.
        assert_eq!(v4("elsewhere.example"), Err(ResolveError::Dns(DnsError::Server(5))));
        // Forty addresses don't fit, and there's no asking again over TCP here.
        assert_eq!(v4("many.test"), Err(ResolveError::Dns(DnsError::Truncated)));
        ended(5);
    }
}

hermes::ktest_main!("net_dns_stranger");
