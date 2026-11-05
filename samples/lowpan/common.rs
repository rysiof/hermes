//! What both nodes know: their ports, and each other's extended addresses, which Renode's FICR gives them
//! by the order the runner made their machines in: node 0, the client, is ...01, and node 1, the server,
//! ...02. On boards of their own they'd come from each chip's DEVICEID, and the server's would have to be told.

use core::net::{Ipv6Addr, SocketAddr};

pub const ECHO_PORT: u16 = 4242;
pub const COAP_PORT: u16 = hermes_kcore::net::coap::PORT;
/// Where the frames scapy made are sent.
pub const SCAPY_PORT: u16 = 4243;
pub const CLIENT: u64 = 0xf4ce_3600_0000_0001;
pub const SERVER: u64 = 0xf4ce_3600_0000_0002;
/// Nobody: frames to it are never acknowledged.
pub const NOBODY: u64 = 0xf4ce_3600_0000_0063;

pub fn at(extended: u64, port: u16) -> SocketAddr {
    SocketAddr::new(
        core::net::IpAddr::V6(hermes::net::ieee802154::link_local_of(extended)),
        port,
    )
}

pub fn anywhere(port: u16) -> SocketAddr {
    SocketAddr::new(core::net::IpAddr::V6(Ipv6Addr::UNSPECIFIED), port)
}
