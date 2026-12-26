//! `hermes::net::http2`'s client over a stream of the test's own, which says what a server would, and stops taking bytes
//! where it's told to.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::net::http2::{Client, ErrorCode, Http2StreamError, Responses};

include!("wire.rs");

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const SETTINGS: u8 = 4;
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
            assert_eq!(client.finish(&mut seen, SOON), Err(Http2StreamError::Io(SocketError::TimedOut)));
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
}

hermes::ktest_main!("net_http2_stream");
