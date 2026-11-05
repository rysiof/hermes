//! Thread, natively, between two nRF52840s: the child attaches to the leader by MLE's Parent Request,
//! Parent Response, Child ID Request and Child ID Response, each secured with the MLE key that comes from the
//! network key, and then talks UDP to the leader's routing locator on the mesh-local prefix, compressed by
//! context 0. This is a subset of Thread written here, not OpenThread: see docs/DESIGN.md §7.50.
//!
//! This is the child, node 0; leader.rs is node 1. The runner decrypts every MLE message it hears on the air
//! with pyca's AES-CCM under the key that it works out from the network key itself: see
//! tools/lowpan_peer/air_check.py.
//!
//!     bazel test //samples/thread:thread_test_nrf52840dk
#![no_std]
#![no_main]

mod common;

use common::*;
use core::net::{IpAddr, Ipv6Addr, SocketAddr};
use hermes::net::socket::UdpSocket;
use hermes::net::{ieee802154, thread_native};
use hermes::time::Timeout;
use hermes::{ExitCode, println};

fn fail(what: &str) -> ! {
    println!("FAILED: {}", what);
    hermes::exit(ExitCode::Failure);
}

fn entry() {
    if ieee802154::start().is_err() {
        fail("no 802.15.4 interface");
    }
    thread_native::start_child(DATASET);
    let Some(rloc16) = thread_native::wait_attached(Timeout::from_millis(30_000)) else {
        fail("never attached");
    };
    let Some(parent) = thread_native::parent() else {
        fail("no parent");
    };
    println!("child: attached as {:#06x}, to the leader {:#06x}", rloc16, parent);
    let leader = thread_native::rloc(&DATASET, parent);
    println!(
        "child: at {}, the leader at {}",
        thread_native::rloc(&DATASET, rloc16),
        leader
    );

    let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)).unwrap();
    let message = b"hello over Thread's mesh-local prefix";
    let mut buffer = [0; 128];
    let to = SocketAddr::new(IpAddr::V6(leader), ECHO_PORT);
    let mut echoed = false;
    for _ in 0..10 {
        if socket.send_to(message, to, Timeout::from_millis(5000)).is_err() {
            fail("send");
        }
        if let Ok((count, from)) = socket.recv_from(&mut buffer, Timeout::from_millis(1000))
            && from == to
            && buffer[..count] == message[..]
        {
            echoed = true;
            break;
        }
    }
    if !echoed {
        fail("no echo");
    }
    println!("child: {} bytes to {}, and back", message.len(), to);
    println!("child: {} MLE messages refused", thread_native::refused());
    let stats = ieee802154::stats();
    println!(
        "radio: {} frames out, {} in, {} with a bad FCS",
        stats.radio.tx_frames, stats.radio.rx_frames, stats.radio.rx_bad_fcs
    );
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
