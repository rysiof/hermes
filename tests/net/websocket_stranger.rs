//! `hermes::net::websocket` against Python's websockets: `tools/net_peer/websocket_stranger.py`, on a tap device in a
//! namespace of the run's own.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::net::websocket::{WebSocket, WebSocketError};

include!("stranger_common.rs");

/// As long as a frame gets here, whose length takes eight bytes to say.
const LARGE: usize = 70_000;

fn connect<const N: usize>(path: &str) -> Result<WebSocket<N>, WebSocketError> {
    WebSocket::connect(SocketAddr::new(PEER, 8080), "peer.test:8080", path, LONG)
}

/// The next message, whole, and whether it's text.
fn message<const N: usize>(socket: &mut WebSocket<N>, frames: usize) -> (alloc::vec::Vec<u8>, bool) {
    let mut whole = alloc::vec::Vec::new();
    for number in 1.. {
        let received = socket.receive(LONG).unwrap();
        whole.extend_from_slice(received.data);
        if received.last {
            assert_eq!(number, frames);
            return (whole, received.text);
        }
    }
    unreachable!()
}

hermes::ktest! {
    fn a_server_that_says_no_is_believed() {
        start();
        assert_eq!(connect::<1024>("/no").err(), Some(WebSocketError::Refused));
        ended(4);
    }

    fn what_is_sent_comes_back_however_long() {
        start();
        let mut socket = connect::<{ LARGE + 16 }>("/echo").unwrap();
        for length in [0, 1, 125, 126, 65_535, 65_536, LARGE] {
            let data: alloc::vec::Vec<u8> = (0..length as u32).map(|at| (at * 7 / 5) as u8).collect();
            socket.send_binary(&data, LONG).unwrap();
            let (back, text) = message(&mut socket, 1);
            assert!(!text && back == data, "{length} bytes came back as {}", back.len());
        }
        // It would close on text that isn't UTF-8.
        socket.send_text("zażółć gęślą jaźń", LONG).unwrap();
        assert_eq!(message(&mut socket, 1), ("zażółć gęślą jaźń".as_bytes().to_vec(), true));
        // It pings all the while, and gives up on what doesn't answer.
        assert_eq!(socket.receive(Timeout::from_millis(12_000)).err(), Some(WebSocketError::Socket(TIMED_OUT)));
        socket.send_text("still here", LONG).unwrap();
        assert_eq!(message(&mut socket, 1).0, b"still here");
        socket.close(LONG).unwrap();
        ended(4);
    }

    fn a_message_in_parts_is_text_or_not_in_all_of_them() {
        start();
        let mut socket = connect::<1024>("/parts").unwrap();
        for wanted in [&b"one "[..], b"two ", b"three"] {
            let received = socket.receive(LONG).unwrap();
            assert_eq!(received.data, wanted);
            assert!(received.text && !received.last, "the rest of a message of text is text");
        }
        // websockets ends one with an empty frame.
        let end = socket.receive(LONG).unwrap();
        assert!(end.last && end.text && end.data.is_empty());
        let (bytes, text) = message(&mut socket, 3);
        assert!(!text);
        assert_eq!((bytes.len(), bytes[199], bytes[200]), (500, 1, 2));
        socket.close(LONG).unwrap();
        ended(4);
    }

    fn a_close_from_the_server_is_answered() {
        start();
        let mut socket = connect::<1024>("/bye").unwrap();
        assert_eq!(socket.receive(LONG).err(), Some(WebSocketError::Closed));
        drop(socket);
        ended(4);
    }
}

const TIMED_OUT: hermes::net::socket::SocketError = hermes::net::socket::SocketError::TimedOut;

hermes::ktest_main!("net_websocket_stranger");
