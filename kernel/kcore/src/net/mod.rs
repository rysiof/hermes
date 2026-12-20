//! The network stack's decisions, with no device or clock in sight, after Zephyr's `subsys/net`.
//!
//! All of it is ordinary safe code over byte slices and the time as a number, and so all of it runs on the
//! host, where it's fed what no network would politely send. The kernel holds one [`stack::Stack`] behind
//! a mutex, and runs it from a thread.

pub mod bridge;
pub mod checksum;
pub mod coap;
pub mod conn_mgr;
pub mod datagram;
pub mod dhcpv4;
pub mod dhcpv6;
pub mod dns;
pub mod forward;
pub mod hpack;
pub mod http;
pub mod http2;
pub mod mcast;
pub mod mdns;
pub mod mqtt;
pub mod neighbour;
pub mod ppp;
pub mod reassembly;
pub mod sixlowpan;
pub mod sntp;
pub mod stack;
pub mod tcp;
pub mod tftp;
pub mod thread;
pub mod websocket;
pub mod wire;
