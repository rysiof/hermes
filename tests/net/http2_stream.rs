//! `hermes::net::http2`'s client and server over a stream of the test's own, which says what the other end would, and stops
//! taking bytes where it's told to.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::net::http2::{self, Client, ErrorCode, Http2StreamError, Response, Responses, Service};

include!("wire.rs");

const LONG: Timeout = Timeout::from_millis(60_000);

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const SETTINGS: u8 = 4;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const END_STREAM: u8 = 1;
const END_HEADERS: u8 = 4;

/// The server says a frame.
fn say(server: &RefCell<Peer>, kind: u8, flags: u8, stream: u8, payload: &[u8]) {
    let says = &mut server.borrow_mut().says;
    says.extend_from_slice(&[0, 0, payload.len() as u8, kind, flags, 0, 0, 0, stream]);
    says.extend_from_slice(payload);
}

/// What kinds of frames the server's been sent, each whole, with nothing between them, and what was in those of data.
fn frames(server: &RefCell<Peer>) -> (Vec<u8>, Vec<u8>) {
    let heard = &server.borrow().heard;
    let mut rest = &heard[..];
    let (mut kinds, mut data) = (Vec::new(), Vec::new());
    while !rest.is_empty() {
        let length = usize::from(rest[0]) << 16 | usize::from(rest[1]) << 8 | usize::from(rest[2]);
        assert!(rest.len() >= 9 + length, "not where a frame starts: {rest:x?}");
        if rest[3] == DATA {
            data.extend_from_slice(&rest[9..9 + length]);
        }
        kinds.push(rest[3]);
        rest = &rest[9 + length..];
    }
    (kinds, data)
}

/// Whether time ran out. After a pause of the host's there may be none left to wait for, which is `WouldBlock`.
fn out_of_time<T>(result: Result<T, Http2StreamError<SocketError>>) -> bool {
    matches!(
        result,
        Err(Http2StreamError::Io(SocketError::TimedOut | SocketError::WouldBlock))
    )
}

#[derive(Default)]
struct Seen {
    done: u32,
}

impl Responses for Seen {
    fn field(&mut self, _stream: u32, name: &[u8], value: &[u8]) {
        assert_eq!((name, value), (&b":status"[..], &b"200"[..]));
    }
    fn data(&mut self, _stream: u32, _data: &[u8]) {}
    fn done(&mut self, stream: u32) {
        assert_eq!(stream, 1);
        self.done += 1;
    }
    fn reset(&mut self, _stream: u32, code: ErrorCode) {
        panic!("{code:?}");
    }
}

/// The byte at `at` of the server's answer.
fn body_at(at: usize) -> u8 {
    (at % 251) as u8
}

/// Answers with `LENGTH` bytes, which it can make once each and in order.
#[derive(Default)]
struct Once {
    made: usize,
}

const LENGTH: usize = 60_000;
/// Fewer than there's room to read at once.
const PINGS: usize = 800;

impl Service for Once {
    fn field(&mut self, _stream: u32, _name: &[u8], _value: &[u8]) {}
    fn data(&mut self, _stream: u32, _data: &[u8]) {}
    fn respond(&mut self, _stream: u32) -> Response {
        Response {
            status: 200,
            content_type: "text/plain",
            length: LENGTH,
        }
    }
    fn body(&mut self, _stream: u32, offset: usize, out: &mut [u8]) -> usize {
        assert_eq!(offset, self.made, "asked for twice");
        for (at, byte) in out.iter_mut().enumerate() {
            *byte = body_at(offset + at);
        }
        self.made += out.len();
        out.len()
    }
}

/// The client says its preface, and asks for `/`.
fn ask(client: &RefCell<Peer>) {
    client
        .borrow_mut()
        .says
        .extend_from_slice(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
    say(client, SETTINGS, 0, 0, b"");
    // `:method: GET`, `:scheme: http` and `:path: /`, from HPACK's static table.
    say(client, HEADERS, END_STREAM | END_HEADERS, 1, &[0x82, 0x86, 0x84]);
}

/// Whether the client's been sent all of the answer, once.
fn is_answered(client: &RefCell<Peer>) -> bool {
    let (_, data) = frames(client);
    data.len() == LENGTH && data.iter().enumerate().all(|(at, byte)| *byte == body_at(at))
}

hermes::ktest! {
    fn a_frame_cut_short_is_gone_on_with() {
        let server = RefCell::default();
        say(&server, SETTINGS, 0, 0, b"");
        let mut client = Client::new(Wire(&server), SOON).unwrap();
        server.borrow_mut().heard.clear();
        client.request("POST", "peer.test", "/", "http", b"a body to send").unwrap();
        let mut seen = Seen::default();
        let mut heard = 0;
        // Part way through the head, and then through the body.
        for room in [5, 25] {
            server.borrow_mut().room = Some(room);
            assert!(out_of_time(client.finish(&mut seen, SOON)));
            heard += room;
            assert_eq!(server.borrow().heard.len(), heard);
        }
        server.borrow_mut().room = None;
        // `:status: 200`, from HPACK's static table.
        say(&server, HEADERS, END_STREAM | END_HEADERS, 1, &[0x88]);
        client.finish(&mut seen, SOON).unwrap();
        assert_eq!(seen.done, 1);
        assert_eq!(frames(&server), (Vec::from([HEADERS, DATA]), b"a body to send".to_vec()));
    }

    fn an_answer_that_has_come_is_not_waited_for_again() {
        let server = RefCell::default();
        say(&server, SETTINGS, 0, 0, b"");
        let mut client = Client::new(Wire(&server), SOON).unwrap();
        client.request("GET", "peer.test", "/", "http", b"").unwrap();
        let mut seen = Seen::default();
        assert!(out_of_time(client.finish(&mut seen, SOON)));
        // The PING's to be answered, which there's no room for.
        server.borrow_mut().room = Some(0);
        server.borrow_mut().heard.clear();
        say(&server, HEADERS, END_STREAM | END_HEADERS, 1, &[0x88]);
        say(&server, PING, 0, 0, b"are you?");
        // Whether time running out on that is an error or left to the next call isn't what matters here.
        let _ = client.finish(&mut seen, SOON);
        assert_eq!(seen.done, 1);
        server.borrow_mut().room = None;
        client.finish(&mut seen, SOON).unwrap();
        client.close(SOON).unwrap();
        assert_eq!(seen.done, 1);
        assert_eq!(frames(&server).0, [PING, GOAWAY]);
    }

    fn a_client_reads_what_a_server_has_to_say_before_it_takes_more() {
        let server = RefCell::default();
        say(&server, SETTINGS, 0, 0, b"");
        let mut client = Client::new(Wire(&server), SOON).unwrap();
        server.borrow_mut().heard.clear();
        client.request("POST", "peer.test", "/", "http", b"a body to send").unwrap();
        server.borrow_mut().room = Some(0);
        let mut seen = Seen::default();
        assert!(out_of_time(client.finish(&mut seen, SOON)));
        server.borrow_mut().room = None;
        server.borrow_mut().stubborn = true;
        say(&server, PING, 0, 0, b"are you?");
        say(&server, HEADERS, END_STREAM | END_HEADERS, 1, &[0x88]);
        let from = hermes::time::uptime_millis();
        client.finish(&mut seen, LONG).unwrap();
        assert!(hermes::time::uptime_millis() - from < 30_000, "it read only once time had run out");
        assert_eq!(seen.done, 1);
        assert_eq!(frames(&server), (Vec::from([HEADERS, DATA, PING]), b"a body to send".to_vec()));
    }

    fn a_server_reads_what_a_client_has_to_say_before_it_takes_more() {
        let client = RefCell::default();
        ask(&client);
        say(&client, GOAWAY, 0, 0, &[0; 8]);
        client.borrow_mut().stubborn = true;
        // Less at a time than a frame.
        client.borrow_mut().pace = Some(5000);
        let stats = http2::serve(&mut Wire(&client), &mut Once::default(), SOON).unwrap();
        assert_eq!(stats.requests, 1);
        assert!(is_answered(&client));
    }

    fn a_client_with_nothing_more_to_say_still_gets_its_answer() {
        let client = RefCell::default();
        ask(&client);
        client.borrow_mut().ended = true;
        client.borrow_mut().pace = Some(5000);
        http2::serve(&mut Wire(&client), &mut Once::default(), SOON).unwrap();
        assert!(is_answered(&client));
    }

    fn what_came_while_there_was_no_room_to_answer_it_is_answered() {
        let client = RefCell::default();
        ask(&client);
        // These come with most of a frame still to go, and nothing comes after them.
        let pings = RefCell::default();
        for _ in 0..PINGS {
            say(&pings, PING, 0, 0, b"are you?");
        }
        client.borrow_mut().later = Some((500, pings.take().says));
        client.borrow_mut().pace = Some(1000);
        let result = http2::serve(&mut Wire(&client), &mut Once::default(), SOON);
        assert!(out_of_time(result), "it's still connected, and quiet");
        assert!(is_answered(&client));
        let (kinds, _) = frames(&client);
        assert_eq!(kinds.iter().filter(|kind| **kind == PING).count(), PINGS);
    }
}

hermes::ktest_main!("net_http2_stream");
