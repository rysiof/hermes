//! A peer made of raw frames against each end, for what curl and nghttp2 would never send; the kernel's tests
//! have them as the other end.

extern crate std;

use super::*;
use crate::net::hpack;
use std::string::String;
use std::vec;
use std::vec::Vec;

type Server = Connection<Vec<u8>, 4>;

fn buffers() -> Buffers<Vec<u8>> {
    Buffers {
        tx: vec![0; 40_000],
        block: vec![0; 4096],
        field: vec![0; 1024],
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
enum Event {
    Field(u32, String, String),
    Headers(u32, bool),
    Data(u32, Vec<u8>, bool),
    Reset(u32, ErrorCode),
    GoAway(u32, ErrorCode),
}

#[derive(Default)]
struct Recorder(Vec<Event>);

impl Handler for Recorder {
    fn field(&mut self, stream: u32, name: &[u8], value: &[u8]) {
        self.0.push(Event::Field(
            stream,
            String::from_utf8_lossy(name).into_owned(),
            String::from_utf8_lossy(value).into_owned(),
        ));
    }
    fn headers(&mut self, stream: u32, end_stream: bool) {
        self.0.push(Event::Headers(stream, end_stream));
    }
    fn data(&mut self, stream: u32, data: &[u8], end_stream: bool) {
        self.0.push(Event::Data(stream, data.to_vec(), end_stream));
    }
    fn reset(&mut self, stream: u32, code: ErrorCode) {
        self.0.push(Event::Reset(stream, code));
    }
    fn goaway(&mut self, last: u32, code: ErrorCode) {
        self.0.push(Event::GoAway(last, code));
    }
}

fn frame(kind: FrameType, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = FrameHeader {
        length: payload.len() as u32,
        kind,
        flags,
        stream,
    }
    .encode()
    .to_vec();
    out.extend_from_slice(payload);
    out
}

/// Every frame in what a connection has to send, taken from it.
fn frames_of(connection: &mut Server) -> Vec<(FrameHeader, Vec<u8>)> {
    let mut data = connection.outgoing().to_vec();
    connection.sent(data.len());
    if data.starts_with(PREFACE) {
        data.drain(..PREFACE.len());
    }
    let mut frames = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let header = FrameHeader::decode(data[at..at + 9].try_into().unwrap());
        let end = at + 9 + header.length as usize;
        frames.push((header, data[at + 9..end].to_vec()));
        at = end;
    }
    frames
}

/// A client of raw frames, with its own HPACK encoder.
struct RawClient {
    encoder: hpack::Encoder<4096>,
}

impl RawClient {
    fn new() -> Self {
        Self {
            encoder: hpack::Encoder::new(true),
        }
    }

    fn block(&mut self, fields: &[(&str, &str)]) -> Vec<u8> {
        let mut buffer = vec![0; 4096];
        let mut out = hpack::Out::new(&mut buffer);
        self.encoder
            .encode(
                fields
                    .iter()
                    .map(|(n, v)| (n.as_bytes(), v.as_bytes(), Indexing::Incremental)),
                &mut out,
            )
            .unwrap();
        let length = out.len();
        buffer.truncate(length);
        buffer
    }

    fn get(&mut self, stream: u32, path: &str, end_stream: bool) -> Vec<u8> {
        let block = self.block(&[
            (":method", "GET"),
            (":scheme", "http"),
            (":path", path),
            (":authority", "h"),
        ]);
        let flags = FLAG_END_HEADERS | if end_stream { FLAG_END_STREAM } else { 0 };
        frame(FrameType::Headers, flags, stream, &block)
    }
}

/// A server that's had a client's preface and empty SETTINGS, with what it answered taken away.
fn open_server() -> (Server, Recorder) {
    let mut server = Server::server(buffers());
    let mut recorder = Recorder::default();
    let mut hello = PREFACE.to_vec();
    hello.extend(frame(FrameType::Settings, 0, 0, &[]));
    assert_eq!(server.receive(&hello, &mut recorder), Ok(hello.len()));
    assert!(server.is_open());
    let frames = frames_of(&mut server);
    // Its SETTINGS, then its acknowledgment of the client's.
    assert_eq!(frames[0].0.kind, FrameType::Settings);
    assert_eq!(frames[0].0.flags, 0);
    assert_eq!((frames[1].0.kind, frames[1].0.flags), (FrameType::Settings, FLAG_ACK));
    (server, recorder)
}

fn feed(server: &mut Server, recorder: &mut Recorder, data: &[u8]) -> Result<usize, Http2Error> {
    server.receive(data, recorder)
}

fn goaway_code(frames: &[(FrameHeader, Vec<u8>)]) -> Option<ErrorCode> {
    frames
        .iter()
        .find(|(header, _)| header.kind == FrameType::GoAway)
        .map(|(_, payload)| ErrorCode::from_code(u32::from_be_bytes(payload[4..8].try_into().unwrap())))
}

fn rst_code(frames: &[(FrameHeader, Vec<u8>)], stream: u32) -> Option<ErrorCode> {
    frames
        .iter()
        .find(|(header, _)| header.kind == FrameType::RstStream && header.stream == stream)
        .map(|(_, payload)| ErrorCode::from_code(u32::from_be_bytes(payload[..4].try_into().unwrap())))
}

#[test]
fn frame_headers_both_ways() {
    let header = FrameHeader {
        length: 0x12_3456,
        kind: FrameType::Headers,
        flags: 0x25,
        stream: 0x7fff_fffe,
    };
    assert_eq!(FrameHeader::decode(&header.encode()), header);
    // The reserved bit is ignored.
    let mut bytes = header.encode();
    bytes[5] |= 0x80;
    assert_eq!(FrameHeader::decode(&bytes).stream, 0x7fff_fffe);
    assert_eq!(ErrorCode::from_code(0xb), ErrorCode::EnhanceYourCalm);
    assert_eq!(ErrorCode::Http11Required.code(), 0xd);
}

#[test]
fn a_request_and_its_response() {
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    let request = client.get(1, "/hello", true);
    feed(&mut server, &mut recorder, &request).unwrap();
    assert_eq!(
        recorder.0,
        vec![
            Event::Field(1, ":method".into(), "GET".into()),
            Event::Field(1, ":scheme".into(), "http".into()),
            Event::Field(1, ":path".into(), "/hello".into()),
            Event::Field(1, ":authority".into(), "h".into()),
            Event::Headers(1, true),
        ]
    );
    assert_eq!(server.stream_state(1), StreamState::HalfClosedRemote);
    server.send_headers(1, &[(b":status", b"200")], false).unwrap();
    assert_eq!(server.send_data(1, b"hi", true), Ok(2));
    assert_eq!(server.stream_state(1), StreamState::Closed);
    let frames = frames_of(&mut server);
    assert_eq!(frames[0].0.kind, FrameType::Headers);
    // :status 200 is the static table's 8th entry.
    assert_eq!(frames[0].1, [0x88]);
    assert_eq!(
        (frames[1].0.kind, frames[1].0.flags, &frames[1].1[..]),
        (FrameType::Data, FLAG_END_STREAM, &b"hi"[..])
    );
}

#[test]
fn the_preface_and_first_settings_are_required() {
    let mut server = Server::server(buffers());
    let mut recorder = Recorder::default();
    assert_eq!(
        feed(&mut server, &mut recorder, b"GET / HTTP/1.1\r\n"),
        Err(Http2Error::Sent(ErrorCode::Protocol))
    );
    let mut server = Server::server(buffers());
    let mut hello = PREFACE.to_vec();
    hello.extend(frame(FrameType::Ping, 0, 0, &[0; 8]));
    assert_eq!(
        feed(&mut server, &mut recorder, &hello),
        Err(Http2Error::Sent(ErrorCode::Protocol))
    );
    // Half a preface waits for the rest.
    let mut server = Server::server(buffers());
    assert_eq!(feed(&mut server, &mut recorder, &PREFACE[..10]), Ok(0));
}

#[test]
fn settings_are_checked_and_acknowledged() {
    for (payload, stream, flags, code) in [
        (vec![0u8; 5], 0, 0, ErrorCode::FrameSize),
        (vec![0u8; 6], 1, 0, ErrorCode::Protocol),
        (vec![0u8; 6], 0, FLAG_ACK, ErrorCode::FrameSize),
        // ENABLE_PUSH of 2, INITIAL_WINDOW_SIZE past 2^31-1, MAX_FRAME_SIZE below 16384 and past 2^24-1.
        (vec![0, 2, 0, 0, 0, 2], 0, 0, ErrorCode::Protocol),
        (vec![0, 4, 0x80, 0, 0, 0], 0, 0, ErrorCode::FlowControl),
        (vec![0, 5, 0, 0, 0x3f, 0xff], 0, 0, ErrorCode::Protocol),
        (vec![0, 5, 0x01, 0, 0, 0], 0, 0, ErrorCode::Protocol),
    ] {
        let (mut server, mut recorder) = open_server();
        let result = feed(
            &mut server,
            &mut recorder,
            &frame(FrameType::Settings, flags, stream, &payload),
        );
        assert_eq!(result, Err(Http2Error::Sent(code)), "{payload:?}");
        assert_eq!(goaway_code(&frames_of(&mut server)), Some(code));
    }
    let (mut server, mut recorder) = open_server();
    assert!(!server.settings_acknowledged());
    feed(
        &mut server,
        &mut recorder,
        &frame(FrameType::Settings, FLAG_ACK, 0, &[]),
    )
    .unwrap();
    assert!(server.settings_acknowledged());
    // An unknown setting is ignored, and acknowledged with the rest.
    feed(
        &mut server,
        &mut recorder,
        &frame(FrameType::Settings, 0, 0, &[0, 0x99, 0, 0, 0, 1, 0, 5, 0, 0, 0x80, 0]),
    )
    .unwrap();
    assert_eq!(server.peer_settings().max_frame_size, 0x8000);
    assert_eq!(frames_of(&mut server)[0].0.flags, FLAG_ACK);
}

#[test]
fn ping_is_answered_with_its_data() {
    let (mut server, mut recorder) = open_server();
    feed(&mut server, &mut recorder, &frame(FrameType::Ping, 0, 0, b"12345678")).unwrap();
    let frames = frames_of(&mut server);
    assert_eq!(
        (frames[0].0.kind, frames[0].0.flags, &frames[0].1[..]),
        (FrameType::Ping, FLAG_ACK, &b"12345678"[..])
    );
    assert_eq!(
        feed(&mut server, &mut recorder, &frame(FrameType::Ping, 0, 0, b"1234567")),
        Err(Http2Error::Sent(ErrorCode::FrameSize))
    );
    let (mut server, mut recorder) = open_server();
    assert_eq!(
        feed(&mut server, &mut recorder, &frame(FrameType::Ping, 0, 1, b"12345678")),
        Err(Http2Error::Sent(ErrorCode::Protocol))
    );
}

/// §5.2 and §6.9: DATA past a stream's window resets it; past the connection's ends it.
#[test]
fn received_data_is_held_to_the_windows() {
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    feed(&mut server, &mut recorder, &client.get(1, "/", false)).unwrap();
    // The server says SETTINGS_MAX_FRAME_SIZE 16384, so the window's filled four frames at a time.
    let chunk = vec![7u8; 16_384];
    let mut sent = 0u32;
    let mut updates = 0u32;
    while sent + 16_384 <= DEFAULT_WINDOW {
        feed(&mut server, &mut recorder, &frame(FrameType::Data, 0, 1, &chunk)).unwrap();
        sent += 16_384;
        for (header, payload) in frames_of(&mut server) {
            if header.kind == FrameType::WindowUpdate && header.stream == 1 {
                updates += u32::from_be_bytes(payload[..4].try_into().unwrap());
            }
        }
    }
    // Given back as it went, so there's room for all of that and more.
    assert!(updates >= 32_768, "{updates}");
    // Padding counts against the windows, and isn't handed over.
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    feed(&mut server, &mut recorder, &client.get(3, "/", false)).unwrap();
    let mut data = Vec::new();
    data.extend(frame(FrameType::Data, FLAG_PADDED, 3, &{
        // 255 of padding, which counts too.
        let mut padded = vec![255u8];
        padded.extend(vec![1u8; 16_384 - 256]);
        padded.extend(vec![0u8; 255]);
        padded
    }));
    feed(&mut server, &mut recorder, &data).unwrap();
    assert!(recorder.0.contains(&Event::Data(3, vec![1u8; 16_384 - 256], false)));
}

#[test]
fn data_past_a_streams_window_resets_the_stream() {
    // A server with a small window: SETTINGS can't make it small without an acknowledgment, so it's set here.
    let (mut server, mut recorder) = open_server();
    server.ours.initial_window_size = 1000;
    let mut client = RawClient::new();
    feed(&mut server, &mut recorder, &client.get(1, "/", false)).unwrap();
    // 400 is less than half, so none of it's given back yet, and 600 is left: 601 is past it.
    feed(&mut server, &mut recorder, &frame(FrameType::Data, 0, 1, &[0; 400])).unwrap();
    assert!(frames_of(&mut server).is_empty());
    feed(&mut server, &mut recorder, &frame(FrameType::Data, 0, 1, &[0; 601])).unwrap();
    assert_eq!(rst_code(&frames_of(&mut server), 1), Some(ErrorCode::FlowControl));
    assert!(recorder.0.contains(&Event::Reset(1, ErrorCode::FlowControl)));
    assert!(server.is_open());
}

#[test]
fn data_past_the_connections_window_ends_it() {
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    // Streams that each take some of the connection's window, which is given back by halves: a peer
    // sending past it is one that ignored a window it was never given more of.
    server.unacknowledged = 0;
    server.receive_window = 100;
    feed(&mut server, &mut recorder, &client.get(1, "/", false)).unwrap();
    assert_eq!(
        feed(&mut server, &mut recorder, &frame(FrameType::Data, 0, 1, &[0; 101])),
        Err(Http2Error::Sent(ErrorCode::FlowControl))
    );
    assert_eq!(goaway_code(&frames_of(&mut server)), Some(ErrorCode::FlowControl));
}

#[test]
fn window_updates_of_nothing_or_past_the_limit() {
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    feed(&mut server, &mut recorder, &client.get(1, "/", false)).unwrap();
    frames_of(&mut server);
    // 0 on a stream resets it; past 2^31-1 on a stream resets it too.
    feed(
        &mut server,
        &mut recorder,
        &frame(FrameType::WindowUpdate, 0, 1, &[0, 0, 0, 0]),
    )
    .unwrap();
    assert_eq!(rst_code(&frames_of(&mut server), 1), Some(ErrorCode::Protocol));
    feed(&mut server, &mut recorder, &client.get(3, "/", false)).unwrap();
    feed(
        &mut server,
        &mut recorder,
        &frame(FrameType::WindowUpdate, 0, 3, &0x7fff_ffffu32.to_be_bytes()),
    )
    .unwrap();
    assert_eq!(rst_code(&frames_of(&mut server), 3), Some(ErrorCode::FlowControl));
    // On the connection, either ends it.
    assert_eq!(
        feed(
            &mut server,
            &mut recorder,
            &frame(FrameType::WindowUpdate, 0, 0, &0x7fff_ffffu32.to_be_bytes())
        ),
        Err(Http2Error::Sent(ErrorCode::FlowControl))
    );
    let (mut server, mut recorder) = open_server();
    assert_eq!(
        feed(
            &mut server,
            &mut recorder,
            &frame(FrameType::WindowUpdate, 0, 0, &[0, 0, 0, 0])
        ),
        Err(Http2Error::Sent(ErrorCode::Protocol))
    );
}

/// What's sent is held to the peer's windows, and SETTINGS_INITIAL_WINDOW_SIZE moves the streams' (§6.9.2).
#[test]
fn sent_data_is_held_to_the_peers_windows() {
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    feed(&mut server, &mut recorder, &client.get(1, "/", true)).unwrap();
    server.send_headers(1, &[(b":status", b"200")], false).unwrap();
    let body = vec![9u8; 100_000];
    let mut sent = 0;
    loop {
        let count = server.send_data(1, &body[sent..], true).unwrap();
        frames_of(&mut server);
        if count == 0 {
            break;
        }
        sent += count;
    }
    assert_eq!(sent, DEFAULT_WINDOW as usize);
    assert_eq!(server.send_window(1), 0);
    // The peer shrinks the initial window by 1000: the stream's goes to -1000, and a stream update of 1000
    // still leaves nothing to send.
    feed(
        &mut server,
        &mut recorder,
        &frame(FrameType::Settings, 0, 0, &[0, 4, 0, 0, 0xfc, 0x17]),
    )
    .unwrap();
    assert_eq!(server.streams[server.slot(1).unwrap()].send_window, -1000);
    feed(
        &mut server,
        &mut recorder,
        &frame(FrameType::WindowUpdate, 0, 1, &1000u32.to_be_bytes()),
    )
    .unwrap();
    assert_eq!(server.send_data(1, &body[sent..], true), Ok(0));
    // The stream's 10 more, the connection's none: still nothing; then the connection's 5.
    feed(
        &mut server,
        &mut recorder,
        &frame(FrameType::WindowUpdate, 0, 1, &10u32.to_be_bytes()),
    )
    .unwrap();
    assert_eq!(server.send_data(1, &body[sent..], true), Ok(0));
    feed(
        &mut server,
        &mut recorder,
        &frame(FrameType::WindowUpdate, 0, 0, &5u32.to_be_bytes()),
    )
    .unwrap();
    assert_eq!(server.send_data(1, &body[sent..], true), Ok(5));
}

#[test]
fn streams_past_the_limit_are_refused() {
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    // Fewer than it has slots for, so that it's the setting that refuses.
    server.ours.max_concurrent_streams = 3;
    for id in [1, 3, 5] {
        feed(&mut server, &mut recorder, &client.get(id, "/", false)).unwrap();
    }
    frames_of(&mut server);
    feed(&mut server, &mut recorder, &client.get(9, "/", false)).unwrap();
    assert_eq!(rst_code(&frames_of(&mut server), 9), Some(ErrorCode::RefusedStream));
    assert_eq!(server.active_streams(), 3);
    // Its block still went through the table: the next one, which refers to it, decodes.
    server.reset(1, ErrorCode::Cancel).unwrap();
    feed(&mut server, &mut recorder, &client.get(11, "/", false)).unwrap();
    assert_eq!(server.stream_state(11), StreamState::Open);
    assert!(recorder.0.contains(&Event::Field(11, ":path".into(), "/".into())));
}

#[test]
fn stream_ids_only_go_up_and_are_odd() {
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    feed(&mut server, &mut recorder, &client.get(5, "/", true)).unwrap();
    // 2 is the server's, and an idle one.
    assert_eq!(
        feed(&mut server, &mut recorder, &client.get(2, "/", true)),
        Err(Http2Error::Sent(ErrorCode::Protocol))
    );
    // DATA on an idle stream.
    let (mut server, mut recorder) = open_server();
    assert_eq!(
        feed(&mut server, &mut recorder, &frame(FrameType::Data, 0, 1, b"x")),
        Err(Http2Error::Sent(ErrorCode::Protocol))
    );
    // DATA on one that's half closed by the peer is STREAM_CLOSED.
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    feed(&mut server, &mut recorder, &client.get(1, "/", true)).unwrap();
    frames_of(&mut server);
    feed(&mut server, &mut recorder, &frame(FrameType::Data, 0, 1, b"x")).unwrap();
    assert_eq!(rst_code(&frames_of(&mut server), 1), Some(ErrorCode::StreamClosed));
}

#[test]
fn nothing_comes_between_a_blocks_frames() {
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    let block = client.block(&[
        (":method", "GET"),
        (":scheme", "http"),
        (":path", "/split"),
        (":authority", "h"),
    ]);
    let mut data = frame(FrameType::Headers, FLAG_END_STREAM, 1, &block[..3]);
    data.extend(frame(FrameType::Continuation, 0, 1, &block[3..5]));
    data.extend(frame(FrameType::Continuation, FLAG_END_HEADERS, 1, &block[5..]));
    feed(&mut server, &mut recorder, &data).unwrap();
    assert!(recorder.0.contains(&Event::Field(1, ":path".into(), "/split".into())));
    assert!(recorder.0.contains(&Event::Headers(1, true)));

    let block = client.block(&[
        (":method", "GET"),
        (":scheme", "http"),
        (":path", "/"),
        (":authority", "h"),
    ]);
    let mut data = frame(FrameType::Headers, 0, 3, &block[..3]);
    data.extend(frame(FrameType::Ping, 0, 0, &[0; 8]));
    assert_eq!(
        feed(&mut server, &mut recorder, &data),
        Err(Http2Error::Sent(ErrorCode::Protocol))
    );
    // CONTINUATION with no block going on.
    let (mut server, mut recorder) = open_server();
    assert_eq!(
        feed(
            &mut server,
            &mut recorder,
            &frame(FrameType::Continuation, FLAG_END_HEADERS, 1, &[0x82])
        ),
        Err(Http2Error::Sent(ErrorCode::Protocol))
    );
}

#[test]
fn malformed_requests_reset_their_streams() {
    for fields in [
        &[(":method", "GET"), (":path", "/"), ("Upper", "x")][..],
        &[(":method", "GET"), ("x", "y"), (":path", "/")],
        &[(":method", "GET"), (":path", "/"), ("connection", "close")],
        &[(":method", "GET"), (":path", "/"), ("te", "gzip")],
        &[(":method", "GET")],
        &[(":method", "GET"), (":path", "/"), (":status", "200")],
    ] {
        let (mut server, mut recorder) = open_server();
        let mut client = RawClient::new();
        let block = client.block(fields);
        feed(
            &mut server,
            &mut recorder,
            &frame(FrameType::Headers, FLAG_END_HEADERS | FLAG_END_STREAM, 1, &block),
        )
        .unwrap();
        assert_eq!(
            rst_code(&frames_of(&mut server), 1),
            Some(ErrorCode::Protocol),
            "{fields:?}"
        );
        assert!(recorder.0.contains(&Event::Reset(1, ErrorCode::Protocol)));
    }
}

#[test]
fn bad_hpack_ends_the_connection() {
    let (mut server, mut recorder) = open_server();
    // Index 70 of an empty dynamic table.
    assert_eq!(
        feed(
            &mut server,
            &mut recorder,
            &frame(FrameType::Headers, FLAG_END_HEADERS, 1, &[0xc6])
        ),
        Err(Http2Error::Sent(ErrorCode::Compression))
    );
    assert_eq!(goaway_code(&frames_of(&mut server)), Some(ErrorCode::Compression));
}

#[test]
fn frames_past_the_max_size_end_the_connection() {
    let (mut server, mut recorder) = open_server();
    let mut big = FrameHeader {
        length: MIN_MAX_FRAME_SIZE + 1,
        kind: FrameType::Data,
        flags: 0,
        stream: 1,
    }
    .encode()
    .to_vec();
    big.extend(vec![0; 10]);
    assert_eq!(
        feed(&mut server, &mut recorder, &big),
        Err(Http2Error::Sent(ErrorCode::FrameSize))
    );
}

#[test]
fn goaway_and_rst_stream_from_the_peer() {
    let (mut server, mut recorder) = open_server();
    let mut client = RawClient::new();
    feed(&mut server, &mut recorder, &client.get(1, "/", false)).unwrap();
    feed(
        &mut server,
        &mut recorder,
        &frame(FrameType::RstStream, 0, 1, &8u32.to_be_bytes()),
    )
    .unwrap();
    assert!(recorder.0.contains(&Event::Reset(1, ErrorCode::Cancel)));
    assert_eq!(server.stream_state(1), StreamState::Closed);
    // RST_STREAM on an idle stream is wrong.
    assert_eq!(
        feed(
            &mut server,
            &mut recorder,
            &frame(FrameType::RstStream, 0, 7, &8u32.to_be_bytes())
        ),
        Err(Http2Error::Sent(ErrorCode::Protocol))
    );
    let (mut server, mut recorder) = open_server();
    let mut payload = 0u32.to_be_bytes().to_vec();
    payload.extend(0u32.to_be_bytes());
    feed(&mut server, &mut recorder, &frame(FrameType::GoAway, 0, 0, &payload)).unwrap();
    assert!(recorder.0.contains(&Event::GoAway(0, ErrorCode::NoError)));
    assert_eq!(server.peer_goaway(), Some(0));
}

/// Both ends of this module against each other: proves only that they agree, which the kernel's tests then
/// hold to curl and Python's h2.
#[test]
fn a_client_and_a_server_of_this_modules() {
    let mut client: Server = Connection::client(buffers());
    let (mut server, mut on_server) = (Server::server(buffers()), Recorder::default());
    let mut on_client = Recorder::default();
    let body = vec![3u8; 150_000];
    let stream = client
        .open(
            &[
                (b":method", b"POST"),
                (b":scheme", b"http"),
                (b":path", b"/up"),
                (b":authority", b"h"),
            ],
            false,
        )
        .unwrap();
    let mut sent = 0;
    let mut received = 0;
    for _ in 0..1000 {
        if sent < body.len() {
            sent += client.send_data(stream, &body[sent..], true).unwrap();
        }
        let out = client.outgoing().to_vec();
        let taken = server.receive(&out, &mut on_server).unwrap();
        client.sent(taken);
        let back = server.outgoing().to_vec();
        let taken = client.receive(&back, &mut on_client).unwrap();
        server.sent(taken);
        received = on_server
            .0
            .iter()
            .map(|event| {
                if let Event::Data(_, data, _) = event {
                    data.len()
                } else {
                    0
                }
            })
            .sum::<usize>();
        if received == body.len() && client.outgoing().is_empty() && server.outgoing().is_empty() {
            break;
        }
    }
    assert_eq!(received, body.len());
    assert!(
        on_server.0.contains(&Event::Data(1, Vec::new(), true))
            || matches!(on_server.0.last(), Some(Event::Data(1, _, true)))
    );
    server
        .send_headers(1, &[(b":status", b"201"), (b"x-got", b"150000")], true)
        .unwrap();
    let back = server.outgoing().to_vec();
    client.receive(&back, &mut on_client).unwrap();
    assert!(on_client.0.contains(&Event::Field(1, ":status".into(), "201".into())));
    assert!(on_client.0.contains(&Event::Headers(1, true)));
    assert_eq!(client.stream_state(1), StreamState::Closed);
    assert!(client.settings_acknowledged() && server.settings_acknowledged());
}

/// A client that's had a server's SETTINGS, with one request open: the client, what it heard, and the server's
/// encoder.
fn open_client() -> (Server, Recorder, hpack::Encoder<4096>) {
    let mut client: Server = Connection::client(buffers());
    let mut recorder = Recorder::default();
    let hello = frame(FrameType::Settings, 0, 0, &[]);
    assert_eq!(client.receive(&hello, &mut recorder), Ok(hello.len()));
    let stream = client
        .open(
            &[
                (b":method", b"GET"),
                (b":scheme", b"http"),
                (b":path", b"/"),
                (b":authority", b"h"),
            ],
            true,
        )
        .unwrap();
    assert_eq!(stream, 1);
    frames_of(&mut client);
    (client, recorder, hpack::Encoder::new(true))
}

fn response_block(encoder: &mut hpack::Encoder<4096>, status: &str) -> Vec<u8> {
    let mut buffer = vec![0; 256];
    let mut out = hpack::Out::new(&mut buffer);
    encoder
        .encode([(&b":status"[..], status.as_bytes(), Indexing::Incremental)], &mut out)
        .unwrap();
    let length = out.len();
    buffer.truncate(length);
    buffer
}

/// A stream this end resets for something the peer did is the handler's to hear of, as a reset from the peer is,
/// and the connection goes on: here a WINDOW_UPDATE of 0 on a client's request.
#[test]
fn local_resets_are_told_to_the_handler() {
    let (mut client, mut heard, mut encoder) = open_client();
    client
        .receive(&frame(FrameType::WindowUpdate, 0, 1, &[0, 0, 0, 0]), &mut heard)
        .unwrap();
    assert_eq!(rst_code(&frames_of(&mut client), 1), Some(ErrorCode::Protocol));
    assert_eq!(heard.0, vec![Event::Reset(1, ErrorCode::Protocol)]);
    assert!(client.is_open());
    // Another request on the same connection is answered.
    let stream = client
        .open(
            &[
                (b":method", b"GET"),
                (b":scheme", b"http"),
                (b":path", b"/2"),
                (b":authority", b"h"),
            ],
            true,
        )
        .unwrap();
    let block = response_block(&mut encoder, "200");
    client
        .receive(
            &frame(FrameType::Headers, FLAG_END_HEADERS | FLAG_END_STREAM, stream, &block),
            &mut heard,
        )
        .unwrap();
    assert!(heard.0.contains(&Event::Headers(stream, true)));
    // The same on a server, and for the other kinds of local reset: a window past 2^31-1, PRIORITY of the wrong
    // length, HEADERS and DATA on a stream the peer had ended.
    for (kind, payload) in [
        (FrameType::WindowUpdate, 0x7fff_ffffu32.to_be_bytes().to_vec()),
        (FrameType::Priority, vec![0; 4]),
        (FrameType::Data, b"late".to_vec()),
        (FrameType::Headers, vec![0x82]),
    ] {
        let (mut server, mut recorder) = open_server();
        let mut raw = RawClient::new();
        let end_stream = matches!(kind, FrameType::Data | FrameType::Headers);
        feed(&mut server, &mut recorder, &raw.get(1, "/", end_stream)).unwrap();
        let flags = if kind == FrameType::Headers {
            FLAG_END_HEADERS
        } else {
            0
        };
        feed(&mut server, &mut recorder, &frame(kind, flags, 1, &payload)).unwrap();
        assert!(
            recorder.0.iter().any(|event| matches!(event, Event::Reset(1, _))),
            "{kind:?}: {:?}",
            recorder.0
        );
        assert!(rst_code(&frames_of(&mut server), 1).is_some(), "{kind:?}");
        assert!(server.is_open());
    }
}

/// A 1xx response, 103 Early Hints here, comes before the final one, which is still taken (RFC 9113 §8.1).
#[test]
fn informational_responses_come_before_the_final_one() {
    let (mut client, mut heard, mut encoder) = open_client();
    let early = response_block(&mut encoder, "103");
    client
        .receive(&frame(FrameType::Headers, FLAG_END_HEADERS, 1, &early), &mut heard)
        .unwrap();
    let last = response_block(&mut encoder, "200");
    client
        .receive(&frame(FrameType::Headers, FLAG_END_HEADERS, 1, &last), &mut heard)
        .unwrap();
    client
        .receive(&frame(FrameType::Data, FLAG_END_STREAM, 1, b"body"), &mut heard)
        .unwrap();
    assert_eq!(
        heard.0,
        vec![
            Event::Field(1, ":status".into(), "103".into()),
            Event::Headers(1, false),
            Event::Field(1, ":status".into(), "200".into()),
            Event::Headers(1, false),
            Event::Data(1, b"body".to_vec(), true),
        ]
    );
    assert!(rst_code(&frames_of(&mut client), 1).is_none());
}
