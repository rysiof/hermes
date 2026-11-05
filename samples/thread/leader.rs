//! The leader of `samples/thread`: it forms the partition, takes the child that asks, and echoes UDP on the
//! mesh-local prefix. See child.rs.
#![no_std]
#![no_main]

mod common;

use common::*;
use core::net::{IpAddr, Ipv6Addr, SocketAddr};
use hermes::net::socket::UdpSocket;
use hermes::net::{ieee802154, thread_native};
use hermes::time::Timeout;
use hermes::{ExitCode, println};

fn entry() {
    if ieee802154::start().is_err() {
        println!("no 802.15.4 interface");
        hermes::exit(ExitCode::Failure);
    }
    thread_native::start_leader(DATASET);
    let Some(rloc16) = thread_native::wait_attached(Timeout::from_millis(5000)) else {
        println!("not a leader");
        hermes::exit(ExitCode::Failure);
    };
    println!(
        "leader: rloc16 {:#06x}, at {}",
        rloc16,
        thread_native::rloc(&DATASET, rloc16)
    );
    let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), ECHO_PORT)).unwrap();
    if thread_native::wait_children(1, Timeout::from_millis(60_000)) {
        println!("leader: a child has attached");
    }
    let mut buffer = [0; 512];
    loop {
        let Ok((count, from)) = socket.recv_from(&mut buffer, Timeout::Forever) else {
            continue;
        };
        println!("leader: echo {} bytes to {}", count, from);
        let _ = socket.send_to(&buffer[..count], from, Timeout::from_millis(5000));
    }
}

hermes::main!(entry);
