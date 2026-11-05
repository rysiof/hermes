//! UDP and CoAP between two nRF52840s, on 6LoWPAN over their 802.15.4 radios: Zephyr's `echo_client` and
//! `echo_server` over `NET_L2_IEEE802154`, in the least that shows it. This is the client, node 0; server.rs
//! is node 1, in another machine on the same Renode 802.15.4 medium.
//!
//! It sends the server a datagram that fits in a frame, then one that takes RFC 4944's fragments, each echoed
//! back, makes a CoAP request of it, and then sends to a node that isn't there, whose frames are never
//! acknowledged, so that the MAC gives up after macMaxFrameRetries. Every frame on the air is captured by
//! the runner and decoded on the host, by scapy, for what's said here to be held to more than these two
//! agreeing with each other: see tools/lowpan_peer/air_check.py.
//!
//!     bazel test //samples/lowpan:lowpan_test_nrf52840dk
#![no_std]
#![no_main]

mod common;

use common::*;
use hermes::net::coap::{Client, GET};
use hermes::net::ieee802154;
use hermes::net::socket::UdpSocket;
use hermes::time::{self, Timeout};
use hermes::{ExitCode, println};

/// Fits in one frame, compressed.
const SHORT: &[u8] = b"hello over 802.15.4";
/// Takes four fragments.
const LONG: usize = 300;

fn fail(what: &str) -> ! {
    println!("FAILED: {}", what);
    hermes::exit(ExitCode::Failure);
}

/// Sends a datagram and waits for it back, again until the server's up.
fn echo(socket: &UdpSocket, data: &[u8]) -> usize {
    let server = at(SERVER, ECHO_PORT);
    let mut buffer = [0; 1280];
    for _ in 0..20 {
        if socket.send_to(data, server, Timeout::from_millis(5000)).is_err() {
            fail("send");
        }
        match socket.recv_from(&mut buffer, Timeout::from_millis(1000)) {
            Ok((count, from)) if from == server => {
                if buffer[..count] != *data {
                    fail("the echo isn't what was sent");
                }
                return count;
            }
            _ => {}
        }
    }
    fail("no echo");
}

fn entry() {
    if ieee802154::start().is_err() {
        fail("no 802.15.4 interface");
    }
    let ext = ieee802154::extended_address().unwrap_or(0);
    println!(
        "lowpan client {:016x}, channel {}, PAN {:#06x}",
        ext,
        ieee802154::CHANNEL,
        ieee802154::PAN_ID
    );
    if ext != CLIENT {
        fail("this isn't node 0");
    }
    let socket = UdpSocket::bind(anywhere(0)).unwrap();

    let count = echo(&socket, SHORT);
    println!("udp: {} bytes to {}, and back", count, at(SERVER, ECHO_PORT));
    let long: [u8; LONG] = core::array::from_fn(|i| (i * 7 + 1) as u8);
    let before = ieee802154::stats();
    let count = echo(&socket, &long);
    let after = ieee802154::stats();
    println!(
        "udp: {} bytes, in {} fragments, and back",
        count,
        after.fragments_out - before.fragments_out
    );

    let mut client = Client::new(at(SERVER, COAP_PORT)).unwrap_or_else(|_| fail("coap socket"));
    let mut answer = [0; 64];
    match client.request(GET, "lowpan", &[], &mut answer, Timeout::from_millis(20_000)) {
        Ok((code, length)) => println!(
            "coap: GET /lowpan: {}.{:02} \"{}\"",
            code.0,
            code.1,
            core::str::from_utf8(&answer[..length]).unwrap_or("?")
        ),
        Err(error) => {
            println!("coap: {:?}", error);
            fail("coap");
        }
    }

    // Two frames scapy made, which the runner puts on the air when it sees each line below: a datagram from
    // a node of its own with its FCS wrong, which is dropped, and then the same as it should be, compressed
    // by scapy's IPHC.
    let scapy = UdpSocket::bind(anywhere(SCAPY_PORT)).unwrap();
    let before = ieee802154::stats();
    println!("inject: a bad FCS");
    let mut buffer = [0; 64];
    if scapy.recv_from(&mut buffer, Timeout::from_millis(500)).is_ok() {
        fail("a frame with a bad FCS was taken");
    }
    let after = ieee802154::stats();
    println!(
        "scapy: {} frame with a bad FCS dropped",
        after.radio.rx_bad_fcs - before.radio.rx_bad_fcs
    );
    println!("inject: a good one");
    match scapy.recv_from(&mut buffer, Timeout::from_millis(5000)) {
        Ok((count, from)) => println!(
            "scapy: \"{}\" from {}",
            core::str::from_utf8(&buffer[..count]).unwrap_or("?"),
            from
        ),
        Err(_) => fail("nothing from scapy"),
    }

    // Nobody's there: the frame goes out four times, and is given up on.
    let before = ieee802154::stats();
    let _ = socket.send_to(b"anyone?", at(NOBODY, ECHO_PORT), Timeout::from_millis(5000));
    let deadline = time::uptime_millis() + 5000;
    while ieee802154::stats().no_ack == before.no_ack && time::uptime_millis() < deadline {
        hermes::thread::sleep(10);
    }
    let after = ieee802154::stats();
    if after.no_ack != before.no_ack + 1 {
        fail("a frame to nobody was acknowledged");
    }
    println!(
        "unreachable: no acknowledgement, after {} retries",
        after.retries - before.retries
    );

    let stats = ieee802154::stats();
    println!(
        "radio: {} frames out, {} in, {} acknowledgements sent, {} received, {} with a bad FCS",
        stats.radio.tx_frames,
        stats.radio.rx_frames,
        stats.radio.acks_sent,
        stats.radio.acks_received,
        stats.radio.rx_bad_fcs
    );
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
