//! The server of `samples/lowpan`: a UDP echo on port 4242 and a CoAP resource, `/lowpan`, on 6LoWPAN over
//! the nRF52840's 802.15.4 radio. It runs until the client's done. See client.rs.
#![no_std]
#![no_main]

#[allow(dead_code)]
mod common;

use common::*;
use hermes::net::socket::UdpSocket;
use hermes::time::Timeout;
use hermes::{ExitCode, println};
use hermes_kcore::net::coap::{Builder, Code, Kind, Message};

fn echo() {
    let socket = UdpSocket::bind(anywhere(ECHO_PORT)).unwrap();
    let mut buffer = [0; 1280];
    loop {
        let Ok((count, from)) = socket.recv_from(&mut buffer, Timeout::Forever) else {
            continue;
        };
        println!("echo: {} bytes from {}", count, from);
        let _ = socket.send_to(&buffer[..count], from, Timeout::from_millis(5000));
    }
}

hermes::thread!(ECHO, stack = 8192, priority = 10, echo);

/// Answers GET /lowpan, and nothing else.
fn coap(socket: &UdpSocket) {
    let mut request = [0; 256];
    let mut answer = [0; 256];
    loop {
        let Ok((count, from)) = socket.recv_from(&mut request, Timeout::Forever) else {
            continue;
        };
        let Ok(message) = Message::parse(&request[..count]) else {
            continue;
        };
        let path = message
            .options()
            .find(|(number, _)| *number == hermes_kcore::net::coap::OPTION_URI_PATH);
        let found = message.code == Code(0, 1) && path.is_some_and(|(_, value)| value == b"lowpan");
        let (code, payload): (Code, &[u8]) = if found {
            (Code(2, 5), b"hello from the server, over 6LoWPAN")
        } else {
            (Code(4, 4), b"")
        };
        println!("coap: {}.{:02} from {}", code.0, code.1, from);
        let Ok(builder) = Builder::new(&mut answer, Kind::Acknowledgement, code, message.id, message.token) else {
            continue;
        };
        if let Ok(length) = builder.finish(payload) {
            let _ = socket.send_to(&answer[..length], from, Timeout::from_millis(5000));
        }
    }
}

fn entry() {
    let interface = match hermes::net::ieee802154::start() {
        Ok(interface) => interface,
        Err(error) => {
            println!("no 802.15.4 interface: {:?}", error);
            hermes::exit(ExitCode::Failure);
        }
    };
    let ext = hermes::net::ieee802154::extended_address().unwrap_or(0);
    println!("lowpan server {:016x} at {:?}", ext, interface.ipv6());
    let socket = UdpSocket::bind(anywhere(COAP_PORT)).unwrap();
    ECHO.start();
    coap(&socket);
}

hermes::main!(entry);
