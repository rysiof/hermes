//! mDNS and DNS-SD against python-zeroconf: `tools/net_peer/mdns_peer.py`, on a tap device in a namespace of
//! the run's own. The image answers for `hermes-test.local` and a `_hermes._udp` service, which zeroconf
//! browses for and resolves, and the image resolves `linux-peer.local`, which zeroconf publishes, by its mDNS
//! resolver, and tells the peer what it found.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::Ipv4Config;
use hermes::net::dns::{Family, resolve};
use hermes::net::mdns::{ResponderError, Service, start_responder};
use hermes::net::socket::UdpSocket;
use hermes::time::Timeout;

const OUR_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const PEER_IP: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
static SERVICES: [Service<'static>; 1] = [Service {
    instance: "hermes test",
    kind: "_hermes._udp",
    port: 4242,
    txt: &["path=/x", "version=1"],
}];

hermes::ktest! {
    fn zeroconf_finds_it_and_it_finds_zeroconf() {
        let interface = hermes::net::attach("eth0").unwrap();
        interface
            .set_ipv4(Some(Ipv4Config {
                address: OUR_IP,
                prefix: 24,
                gateway: None,
                dns: None,
            }))
            .unwrap();
        interface
            .wait_for_ipv6(Timeout::from_millis(10_000), |address| address.is_unicast_link_local())
            .unwrap();
        assert_eq!(start_responder(interface, "two.labels", &SERVICES), Err(ResponderError::BadName));
        start_responder(interface, "hermes-test", &SERVICES).unwrap();
        assert_eq!(start_responder(interface, "again", &SERVICES), Err(ResponderError::Running));

        // zeroconf takes a few seconds to probe for its name before it answers for it.
        let mut found = None;
        for _ in 0..60 {
            match resolve("linux-peer.local", Family::V4, Timeout::from_millis(2000)) {
                Ok(address) => {
                    found = Some(address);
                    break;
                }
                Err(error) => hermes::println!("not yet: {error:?}"),
            }
        }
        let found = found.expect("linux-peer.local never resolved");
        assert_eq!(found, IpAddr::V4(PEER_IP));

        let control = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 7001)).unwrap();
        let peer = SocketAddr::new(IpAddr::V4(PEER_IP), 7000);
        let mut reply = [0; 16];
        loop {
            control.send_to(b"resolved 192.0.2.1", peer, Timeout::from_millis(1000)).unwrap();
            if let Ok((count, _)) = control.recv_from(&mut reply, Timeout::from_millis(1000))
                && &reply[..count] == b"done"
            {
                break;
            }
        }
        hermes::println!("HERMES-MDNS-DONE");
    }
}

hermes::ktest_main!("net_mdns");
