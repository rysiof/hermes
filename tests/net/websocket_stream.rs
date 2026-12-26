//! `hermes::net::websocket` over a stream of the test's own, which says what a server would, and stops taking bytes where
//! it's told to.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::net::websocket::{WebSocket, WebSocketError};
use hermes_kcore::net::websocket::{
    KEY_TEXT, OPCODE_BINARY, OPCODE_CLOSE, OPCODE_PING, OPCODE_PONG, OPCODE_TEXT, accept_for,
};

include!("wire.rs");

/// The server's answer to the client's handshake.
fn agreed(request: &[u8]) -> Vec<u8> {
    let name = b"Sec-WebSocket-Key: ";
    let at = request.windows(name.len()).position(|w| w == name).unwrap() + name.len();
    let key: &[u8; KEY_TEXT] = request[at..at + KEY_TEXT].try_into().unwrap();
    let mut answer =
        b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: "
            .to_vec();
    answer.extend_from_slice(&accept_for(key));
    answer.extend_from_slice(b"\r\n\r\n");
    answer
}

fn connect(server: &RefCell<Peer>) -> WebSocket<256, Wire<'_>> {
    server.borrow_mut().greets = Some(agreed);
    let client = WebSocket::connect_over(Wire(server), "peer.test", "/", SOON).unwrap();
    server.borrow_mut().heard.clear();
    client
}

/// A frame of the server's, of no more than 125 bytes.
fn said(opcode: u8, payload: &[u8]) -> Vec<u8> {
    [&[0x80 | opcode, payload.len() as u8], payload].concat()
}

fn say(server: &RefCell<Peer>, opcode: u8, payload: &[u8]) {
    server.borrow_mut().says.extend_from_slice(&said(opcode, payload));
}

/// The frames the server's been sent, each of no more than 125 bytes and whole, with nothing between them.
fn frames(server: &RefCell<Peer>) -> Vec<(u8, Vec<u8>)> {
    let heard = &server.borrow().heard;
    let mut rest = &heard[..];
    let mut frames = Vec::new();
    while !rest.is_empty() {
        assert_eq!(rest[0] & 0x70, 0, "not where a frame starts: {rest:x?}");
        assert_eq!(rest[1] & 0x80, 0x80, "not where a frame starts: {rest:x?}");
        let length = usize::from(rest[1] & 0x7f);
        let (mask, payload) = rest[2..6 + length].split_at(4);
        frames.push((
            rest[0] & 0xf,
            payload
                .iter()
                .zip(mask.iter().cycle())
                .map(|(byte, mask)| byte ^ mask)
                .collect(),
        ));
        rest = &rest[6 + length..];
    }
    frames
}

fn frame(opcode: u8, payload: &[u8]) -> (u8, Vec<u8>) {
    (opcode, payload.to_vec())
}

/// Whether time ran out. After a pause of the host's there may be none left to wait for, which is `WouldBlock`.
fn out_of_time<T>(result: Result<T, WebSocketError>) -> bool {
    matches!(
        result,
        Err(WebSocketError::Socket(SocketError::TimedOut | SocketError::WouldBlock))
    )
}

/// What comes next, if that's a whole message of text.
fn next(client: &mut WebSocket<256, Wire<'_>>) -> Result<Vec<u8>, WebSocketError> {
    client.receive(SOON).map(|message| {
        assert!(message.text && message.last);
        message.data.to_vec()
    })
}

hermes::ktest! {
    fn what_comes_after_a_frame_cut_short_comes_after_all_of_it() {
        let server = RefCell::default();
        let mut client = connect(&server);
        // Its buffer has room for one of these at a time, and not for two.
        let text = core::str::from_utf8(&[b'a'; 125]).unwrap();
        server.borrow_mut().room = Some(5);
        assert!(out_of_time(client.send_text(text, SOON)));
        // Nor is it begun again, or anything put after it, for as long as there's no room.
        assert!(out_of_time(client.send_binary(&[1; 125], SOON)));
        assert_eq!(server.borrow().heard.len(), 5);
        server.borrow_mut().room = None;
        client.send_binary(&[2; 125], SOON).unwrap();
        assert_eq!(frames(&server), [frame(OPCODE_TEXT, text.as_bytes()), frame(OPCODE_BINARY, &[2; 125])]);
    }

    fn what_has_come_is_had_while_a_frame_is_cut_short() {
        let server = RefCell::default();
        let mut client = connect(&server);
        server.borrow_mut().room = Some(5);
        assert!(out_of_time(client.send_text("cut short", SOON)));
        // Which it may want read before it takes any more.
        say(&server, OPCODE_TEXT, b"read me first");
        assert_eq!(next(&mut client).unwrap(), b"read me first");
        assert_eq!(server.borrow().heard.len(), 5);
        server.borrow_mut().room = None;
        assert!(out_of_time(next(&mut client)));
        assert_eq!(frames(&server), [frame(OPCODE_TEXT, b"cut short")]);
    }

    fn what_is_left_goes_while_the_answer_to_it_is_waited_for() {
        let server = RefCell::default();
        let mut client = connect(&server);
        server.borrow_mut().room = Some(5);
        assert!(out_of_time(client.send_text("cut short", SOON)));
        let at = hermes::time::uptime_millis() + 60;
        server.borrow_mut().then = Some((at, said(OPCODE_TEXT, b"got it")));
        let answer = client.receive(Timeout::from_millis(3000)).unwrap();
        assert_eq!(answer.data, b"got it");
        assert_eq!(frames(&server), [frame(OPCODE_TEXT, b"cut short")]);
    }

    fn a_pong_cut_short_is_sent_once_and_whole() {
        let server = RefCell::default();
        let mut client = connect(&server);
        say(&server, OPCODE_PING, b"one");
        say(&server, OPCODE_TEXT, b"after one");
        say(&server, OPCODE_PING, b"two");
        say(&server, OPCODE_TEXT, b"after two");
        server.borrow_mut().room = Some(3);
        assert_eq!(next(&mut client).unwrap(), b"after one");
        assert_eq!(next(&mut client).unwrap(), b"after two");
        assert!(out_of_time(next(&mut client)));
        assert_eq!(server.borrow().heard.len(), 3);
        server.borrow_mut().room = None;
        client.send_text("mine", SOON).unwrap();
        assert!(out_of_time(next(&mut client)));
        assert_eq!(
            frames(&server),
            [frame(OPCODE_PONG, b"one"), frame(OPCODE_PONG, b"two"), frame(OPCODE_TEXT, b"mine")]
        );
    }

    fn a_ping_there_is_no_room_to_answer_waits_for_it() {
        let server = RefCell::default();
        let mut client = connect(&server);
        // Room for two of these, at 126 bytes each, and not for a third.
        let ids = [1u8, 2, 3, 4];
        for id in ids {
            say(&server, OPCODE_PING, &[id; 120]);
        }
        say(&server, OPCODE_TEXT, b"after them");
        server.borrow_mut().room = Some(0);
        assert!(out_of_time(next(&mut client)));
        assert!(out_of_time(next(&mut client)));
        server.borrow_mut().room = None;
        assert_eq!(next(&mut client).unwrap(), b"after them");
        assert_eq!(frames(&server), ids.map(|id| frame(OPCODE_PONG, &[id; 120])));
    }

    fn a_close_answered_in_part_is_finished_by_closing() {
        let server = RefCell::default();
        let mut client = connect(&server);
        say(&server, OPCODE_CLOSE, &1001u16.to_be_bytes());
        server.borrow_mut().room = Some(3);
        assert_eq!(next(&mut client), Err(WebSocketError::Closed));
        assert_eq!(next(&mut client), Err(WebSocketError::Closed));
        assert_eq!(server.borrow().heard.len(), 3);
        server.borrow_mut().room = None;
        client.close(SOON).unwrap();
        assert_eq!(frames(&server), [frame(OPCODE_CLOSE, &1001u16.to_be_bytes())]);
    }

    fn a_close_that_cannot_be_answered_is_still_a_close() {
        let server = RefCell::default();
        let mut client = connect(&server);
        say(&server, OPCODE_TEXT, b"the last of it");
        say(&server, OPCODE_CLOSE, &1001u16.to_be_bytes());
        server.borrow_mut().gone = true;
        assert_eq!(next(&mut client).unwrap(), b"the last of it");
        assert_eq!(next(&mut client), Err(WebSocketError::Closed));
        assert_eq!(client.send_text("more", SOON), Err(WebSocketError::Closed));
        client.close(SOON).unwrap();
    }

    fn a_close_goes_after_a_frame_cut_short() {
        let server = RefCell::default();
        let mut client = connect(&server);
        server.borrow_mut().room = Some(5);
        assert!(out_of_time(client.send_text("cut short", SOON)));
        server.borrow_mut().room = None;
        say(&server, OPCODE_CLOSE, &1000u16.to_be_bytes());
        client.close(SOON).unwrap();
        // The server's is the answer to it, and has none of its own.
        assert_eq!(frames(&server), [frame(OPCODE_TEXT, b"cut short"), frame(OPCODE_CLOSE, &1000u16.to_be_bytes())]);
    }
}

hermes::ktest_main!("net_websocket_stream");
