//! The server against a whole session asyncua's client had with it, replayed, and against requests changed
//! from those and made here, for what a client that behaves wouldn't send.

use super::asyncua_session::MESSAGES;
use super::binary::{Identifier, NodeId, Reader, Value, Writer};
use super::ids;
use super::server::{BUFFER, Config, Event, Outcome, Server};
use super::space::{AddressSpace, Handle, Key, SpaceError, Stored, Text};
use super::status;
use crate::testutil::Rng;
use std::vec::Vec;

const CONFIG: Config = Config {
    endpoint_url: "opc.tcp://127.0.0.1:4840",
    application_name: "Hermes OPC UA server",
    product_uri: "urn:hermes",
    manufacturer: "Hermes",
    software_version: "0.0.0",
};
/// tools/opcua_host's.
const SEED: u64 = 0x1234_5678;
/// Some time in November 2026, in DateTime's hundreds of nanoseconds.
const START: i64 = 134_065_000_000_000_000;
const MS: i64 = 10_000;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

/// samples/opcua_server's plant, as `plant.rs` builds it.
fn plant() -> AddressSpace<48> {
    let mut space = AddressSpace::new("urn:hermes:samples:opcua_server", "urn:hermes:opcua");
    let objects = NodeId::numeric(0, ids::OBJECTS_FOLDER);
    let plant = NodeId::string(1, "Plant");
    space.add_folder(&objects, 1, Key::String("Plant"), "Plant").unwrap();
    for (id, name, value, writable) in [
        ("Plant.Temperature", "Temperature", Stored::Double(15.0), false),
        ("Plant.Setpoint", "Setpoint", Stored::Double(20.0), true),
        ("Plant.HeaterOn", "HeaterOn", Stored::Boolean(false), false),
        ("Plant.Mode", "Mode", Stored::String(Text::new("auto").unwrap()), true),
        ("Plant.Writes", "Writes", Stored::UInt32(0), false),
    ] {
        space
            .add_variable(&plant, 1, Key::String(id), name, value, writable)
            .unwrap();
    }
    space
}

fn server() -> Server<48> {
    Server::new(plant(), CONFIG, START, SEED)
}

/// A MSG's answer: its type, the service result, and the body after the response header.
struct Response {
    kind: u32,
    result: u32,
    body: Vec<u8>,
}

fn response(bytes: &[u8]) -> Response {
    assert_eq!(&bytes[..4], b"MSGF", "{:?}", &bytes[..4]);
    let mut r = Reader::new(&bytes[24..]);
    let kind = r.node_id().unwrap().ns0().unwrap();
    let _timestamp = r.i64().unwrap();
    let _handle = r.u32().unwrap();
    let result = r.u32().unwrap();
    assert_eq!(r.u8().unwrap(), 0);
    let _strings = r.i32().unwrap();
    r.extension_object().unwrap();
    Response {
        kind,
        result,
        body: r.rest().to_vec(),
    }
}

/// Status codes in an array, such as a Write's results.
fn codes(body: &[u8]) -> Vec<u32> {
    let mut r = Reader::new(body);
    let count = r.i32().unwrap();
    (0..count).map(|_| r.u32().unwrap()).collect()
}

/// A Read's results' status codes, Good for those with a value.
fn read_codes(body: &[u8]) -> Vec<u32> {
    let mut r = Reader::new(body);
    let count = r.i32().unwrap();
    let mut out = Vec::new();
    for _ in 0..count {
        let mask = r.u8().unwrap();
        let mut code = status::GOOD;
        if mask & 0x01 != 0 {
            skip_variant(&mut r);
        }
        if mask & 0x02 != 0 {
            code = r.u32().unwrap();
        }
        if mask & 0x04 != 0 {
            r.i64().unwrap();
        }
        if mask & 0x08 != 0 {
            r.i64().unwrap();
        }
        out.push(code);
    }
    out
}

fn skip_variant(r: &mut Reader<'_>) {
    let mask = r.u8().unwrap();
    let count = if mask & 0x80 != 0 { r.i32().unwrap() } else { 1 };
    for _ in 0..count {
        match mask & 0x3f {
            1..=3 => {
                r.u8().unwrap();
            }
            4 | 5 => {
                r.u16().unwrap();
            }
            6 | 7 | 19 => {
                r.u32().unwrap();
            }
            8 | 9 | 11 | 13 => {
                r.i64().unwrap();
            }
            10 => {
                r.f32().unwrap();
            }
            12 => {
                r.string().unwrap();
            }
            17 => {
                r.node_id().unwrap();
            }
            20 => {
                r.qualified_name().unwrap();
            }
            21 => {
                r.localized_text().unwrap();
            }
            22 => {
                r.extension_object().unwrap();
            }
            other => panic!("variant type {other}"),
        }
    }
}

#[test]
fn asyncua_s_whole_session_is_answered_as_it_was() {
    let mut server = server();
    let mut out = [0; BUFFER];
    let mut now = START;
    let mut writes = Vec::new();
    let mut unknown_reads = 0;
    for (name, data) in MESSAGES {
        now += 10 * MS;
        let message = hex(data);
        let outcome = server.receive(now, &message, &mut out);
        match *name {
            "HEL:-" => {
                let Outcome::Reply(n) = outcome else {
                    panic!("{outcome:?}")
                };
                assert_eq!(&out[..4], b"ACKF");
                let mut r = Reader::new(&out[8..n]);
                // Version, buffers, then one chunk to a message.
                assert_eq!(r.u32().unwrap(), 0);
                assert_eq!(r.u32().unwrap(), BUFFER as u32);
                assert_eq!(r.u32().unwrap(), BUFFER as u32);
                assert_eq!(r.u32().unwrap(), BUFFER as u32);
                assert_eq!(r.u32().unwrap(), 1);
            }
            "OPN:-" => {
                let Outcome::Reply(_) = outcome else {
                    panic!("{outcome:?}")
                };
                assert_eq!(&out[..4], b"OPNF");
            }
            "CLO:-" => assert_eq!(outcome, Outcome::Close(0)),
            "MSG:826" => assert_eq!(outcome, Outcome::Nothing, "a Publish waits"),
            _ => {
                let Outcome::Reply(n) = outcome else {
                    panic!("{name}: {outcome:?}")
                };
                let r = response(&out[..n]);
                let request: u32 = name[4..].parse().unwrap();
                assert_eq!(r.kind, request + 3, "{name}");
                assert_eq!(r.result, status::GOOD, "{name}");
                if request == ids::WRITE_REQUEST {
                    writes.extend(codes(&r.body));
                }
                if request == ids::READ_REQUEST {
                    unknown_reads += read_codes(&r.body)
                        .iter()
                        .filter(|c| **c == status::BAD_NODE_ID_UNKNOWN)
                        .count();
                }
            }
        }
    }
    // The setpoint, an Int64 for it, the temperature, the mode, the setpoint back, and the mode to stop.
    assert_eq!(
        writes,
        [
            status::GOOD,
            status::BAD_TYPE_MISMATCH,
            status::BAD_NOT_WRITABLE,
            status::GOOD,
            status::GOOD,
            status::GOOD
        ]
    );
    assert_eq!(unknown_reads, 1);
    // What the application's told, in the order it happened: only writes that were taken.
    let setpoint = Handle(server.space.find(&NodeId::string(1, "Plant.Setpoint")).unwrap());
    let mode_node = Handle(server.space.find(&NodeId::string(1, "Plant.Mode")).unwrap());
    let mut events = Vec::new();
    while let Some(event) = server.take_event() {
        events.push(event);
    }
    let Event::Subscribed { subscription, items: 2 } = events[1] else {
        panic!("{events:?}")
    };
    assert_eq!(
        events,
        [
            Event::SessionActivated,
            Event::Subscribed { subscription, items: 2 },
            Event::Written(setpoint),
            Event::Written(mode_node),
            Event::Unsubscribed { subscription },
            Event::Written(setpoint),
            Event::Written(mode_node),
            Event::SessionClosed,
        ]
    );
    let mode = server.space.find(&NodeId::string(1, "Plant.Mode")).unwrap();
    assert!(matches!(server.space.get(Handle(mode)), Some(Stored::String(t)) if t.as_str() == "stop"));
}

/// The secure channel's ID, its token, and the session's authentication token, from what the server said.
struct Opened {
    channel: u32,
    token: u32,
    auth: [u8; 16],
}

fn open_session() -> (Server<48>, Opened, i64) {
    let mut server = server();
    let mut out = [0; BUFFER];
    let mut now = START;
    let mut opened = Opened {
        channel: 0,
        token: 0,
        auth: [0; 16],
    };
    for (name, data) in &MESSAGES[..4] {
        now += MS;
        let Outcome::Reply(n) = server.receive(now, &hex(data), &mut out) else {
            panic!()
        };
        match *name {
            "OPN:-" => {
                opened.channel = u32::from_le_bytes(out[8..12].try_into().unwrap());
                let body = &out[..n];
                // The token's after the policy, two null strings, the sequence header and the response header.
                let mut r = Reader::new(&body[12..]);
                r.string().unwrap();
                r.byte_string().unwrap();
                r.byte_string().unwrap();
                r.u32().unwrap();
                r.u32().unwrap();
                r.node_id().unwrap();
                r.i64().unwrap();
                r.u32().unwrap();
                r.u32().unwrap();
                r.u8().unwrap();
                r.i32().unwrap();
                r.extension_object().unwrap();
                r.u32().unwrap();
                assert_eq!(r.u32().unwrap(), opened.channel);
                opened.token = r.u32().unwrap();
            }
            "MSG:461" => {
                let r = response(&out[..n]);
                let mut body = Reader::new(&r.body);
                body.node_id().unwrap();
                let NodeId {
                    id: Identifier::Opaque(token),
                    ..
                } = body.node_id().unwrap()
                else {
                    panic!()
                };
                opened.auth.copy_from_slice(token);
            }
            _ => {}
        }
    }
    (server, opened, now)
}

/// A request of type `kind` on the session, with `body` after its header.
fn request(opened: &Opened, kind: u32, auth: Option<[u8; 16]>, body: impl FnOnce(&mut Writer<'_>)) -> Vec<u8> {
    let mut buffer = [0; BUFFER];
    let mut w = Writer::new(&mut buffer);
    w.bytes(b"MSGF");
    w.u32(0);
    w.u32(opened.channel);
    w.u32(opened.token);
    w.u32(1000);
    w.u32(77);
    w.node_id(&NodeId::numeric(0, kind));
    let auth = auth.unwrap_or(opened.auth);
    w.node_id(&NodeId {
        ns: 0,
        id: Identifier::Opaque(&auth),
    });
    w.i64(START);
    w.u32(5);
    w.u32(0);
    w.null_string();
    w.u32(10_000);
    w.null_extension_object();
    body(&mut w);
    let n = w.position();
    w.patch_u32(4, n as u32);
    buffer[..n].to_vec()
}

fn read_value(w: &mut Writer<'_>, node: &NodeId<'_>, attribute: u32) {
    w.f64(0.0);
    w.u32(2);
    w.i32(1);
    w.node_id(node);
    w.u32(attribute);
    w.null_string();
    w.qualified_name(0, "");
}

fn answer(server: &mut Server<48>, now: i64, message: &[u8]) -> Response {
    let mut out = [0; BUFFER];
    let Outcome::Reply(n) = server.receive(now, message, &mut out) else {
        panic!()
    };
    response(&out[..n])
}

#[test]
fn a_session_s_token_has_to_be_its_own() {
    let (mut server, opened, now) = open_session();
    let setpoint = NodeId::string(1, "Plant.Setpoint");
    let read = request(&opened, ids::READ_REQUEST, None, |w| {
        read_value(w, &setpoint, ids::ATTRIBUTE_VALUE)
    });
    assert_eq!(answer(&mut server, now, &read).kind, ids::READ_RESPONSE);
    let mut other = opened.auth;
    other[0] ^= 1;
    let forged = request(&opened, ids::READ_REQUEST, Some(other), |w| {
        read_value(w, &setpoint, ids::ATTRIBUTE_VALUE)
    });
    let r = answer(&mut server, now, &forged);
    assert_eq!((r.kind, r.result), (ids::SERVICE_FAULT, status::BAD_SESSION_ID_INVALID));
}

#[test]
fn a_session_does_nothing_until_it_s_activated() {
    let mut server = server();
    let mut out = [0; BUFFER];
    let mut opened = Opened {
        channel: 0,
        token: 1,
        auth: [0; 16],
    };
    for (name, data) in &MESSAGES[..3] {
        let Outcome::Reply(n) = server.receive(START, &hex(data), &mut out) else {
            panic!()
        };
        if *name == "OPN:-" {
            opened.channel = u32::from_le_bytes(out[8..12].try_into().unwrap());
        }
        if *name == "MSG:461" {
            let r = response(&out[..n]);
            let mut body = Reader::new(&r.body);
            body.node_id().unwrap();
            let NodeId {
                id: Identifier::Opaque(token),
                ..
            } = body.node_id().unwrap()
            else {
                panic!()
            };
            opened.auth.copy_from_slice(token);
        }
    }
    let setpoint = NodeId::string(1, "Plant.Setpoint");
    let read = request(&opened, ids::READ_REQUEST, None, |w| {
        read_value(w, &setpoint, ids::ATTRIBUTE_VALUE)
    });
    let r = answer(&mut server, START, &read);
    assert_eq!(
        (r.kind, r.result),
        (ids::SERVICE_FAULT, status::BAD_SESSION_NOT_ACTIVATED)
    );
    assert!(!server.has_session());
}

#[test]
fn a_user_name_isn_t_taken_for_anonymous() {
    let mut server = server();
    let mut out = [0; BUFFER];
    for (_, data) in &MESSAGES[..3] {
        server.receive(START, &hex(data), &mut out);
    }
    // asyncua's ActivateSession, with its token's policy ID changed from "anonymous".
    let mut activate = hex(MESSAGES[3].1);
    let at = activate.windows(9).position(|w| w == b"anonymous").unwrap();
    activate[at] = b'A';
    let Outcome::Reply(n) = server.receive(START, &activate, &mut out) else {
        panic!()
    };
    let r = response(&out[..n]);
    assert_eq!(
        (r.kind, r.result),
        (ids::SERVICE_FAULT, status::BAD_IDENTITY_TOKEN_INVALID)
    );
    assert!(!server.has_session());
}

#[test]
fn only_security_policy_none_and_only_on_its_own_channel() {
    let mut out = [0; BUFFER];
    // A policy that isn't None.
    let mut server = server();
    server.receive(START, &hex(MESSAGES[0].1), &mut out);
    let mut open = hex(MESSAGES[1].1);
    let at = open.windows(5).position(|w| w == b"#None").unwrap();
    open[at + 4] = b'f';
    let outcome = server.receive(START, &open, &mut out);
    assert!(matches!(outcome, Outcome::Close(_)));
    assert_eq!(&out[..4], b"ERRF");
    assert_eq!(
        u32::from_le_bytes(out[8..12].try_into().unwrap()),
        status::BAD_SECURITY_POLICY_REJECTED
    );
    // A message before the channel's open.
    let mut server = server_after(1);
    let outcome = server.receive(START, &hex(MESSAGES[2].1), &mut out);
    assert!(matches!(outcome, Outcome::Close(_)));
    assert_eq!(
        u32::from_le_bytes(out[8..12].try_into().unwrap()),
        status::BAD_TCP_MESSAGE_TYPE_INVALID
    );
    // Another channel's ID, and another token's.
    let (mut server, opened, now) = open_session();
    for (channel, token) in [(opened.channel ^ 1, opened.token), (opened.channel, opened.token + 5)] {
        let other = Opened {
            channel,
            token,
            auth: opened.auth,
        };
        let read = request(&other, ids::READ_REQUEST, None, |w| read_value(w, &NodeId::NULL, 1));
        let outcome = server.receive(now, &read, &mut out);
        assert!(matches!(outcome, Outcome::Close(_)));
        assert_eq!(
            u32::from_le_bytes(out[8..12].try_into().unwrap()),
            status::BAD_SECURE_CHANNEL_ID_INVALID
        );
    }
    // A second Hello on a channel that's had one.
    let mut server = server_after(2);
    assert!(matches!(
        server.receive(START, &hex(MESSAGES[0].1), &mut out),
        Outcome::Close(_)
    ));
}

fn server_after(messages: usize) -> Server<48> {
    let mut server = server();
    let mut out = [0; BUFFER];
    for (_, data) in &MESSAGES[..messages] {
        server.receive(START, &hex(data), &mut out);
    }
    server
}

#[test]
fn a_renewed_channel_takes_its_old_token_and_its_new() {
    let (mut server, opened, now) = open_session();
    let mut out = [0; BUFFER];
    // asyncua's OPN, as a renewal of this channel.
    let mut renew = hex(MESSAGES[1].1);
    renew[8..12].copy_from_slice(&opened.channel.to_le_bytes());
    let at = renew.len() - 4 - 4 - 4 - 1 - 4;
    // RequestType is after the header and the client's protocol version, and before mode, nonce and lifetime.
    let mut fixed = false;
    for offset in at.saturating_sub(16)..renew.len() - 8 {
        if renew[offset..offset + 4] == [0, 0, 0, 0] && renew[offset + 4..offset + 8] == [1, 0, 0, 0] {
            renew[offset..offset + 4].copy_from_slice(&1u32.to_le_bytes());
            fixed = true;
            break;
        }
    }
    assert!(fixed);
    let Outcome::Reply(_) = server.receive(now, &renew, &mut out) else {
        panic!()
    };
    for token in [opened.token, opened.token + 1] {
        let with = Opened {
            token,
            channel: opened.channel,
            auth: opened.auth,
        };
        let read = request(&with, ids::READ_REQUEST, None, |w| {
            read_value(w, &NodeId::string(1, "Plant.Mode"), 13)
        });
        assert_eq!(answer(&mut server, now, &read).kind, ids::READ_RESPONSE);
    }
}

#[test]
fn attributes_read_as_part_3_has_them() {
    let (mut server, opened, now) = open_session();
    let setpoint = NodeId::string(1, "Plant.Setpoint");
    let plant = NodeId::string(1, "Plant");
    for (node, attribute, expected) in [
        (&setpoint, ids::ATTRIBUTE_VALUE, status::GOOD),
        (&setpoint, ids::ATTRIBUTE_DATA_TYPE, status::GOOD),
        (&setpoint, ids::ATTRIBUTE_ACCESS_LEVEL, status::GOOD),
        (
            &setpoint,
            ids::ATTRIBUTE_EVENT_NOTIFIER,
            status::BAD_ATTRIBUTE_ID_INVALID,
        ),
        (&plant, ids::ATTRIBUTE_EVENT_NOTIFIER, status::GOOD),
        (&plant, ids::ATTRIBUTE_VALUE, status::BAD_ATTRIBUTE_ID_INVALID),
        (&plant, 99, status::BAD_ATTRIBUTE_ID_INVALID),
        (
            &NodeId::numeric(1, 9),
            ids::ATTRIBUTE_VALUE,
            status::BAD_NODE_ID_UNKNOWN,
        ),
    ] {
        let read = request(&opened, ids::READ_REQUEST, None, |w| read_value(w, node, attribute));
        let r = answer(&mut server, now, &read);
        assert_eq!(read_codes(&r.body), [expected], "{node:?} {attribute}");
    }
    // A value's timestamps are as asked for: both here.
    let read = request(&opened, ids::READ_REQUEST, None, |w| {
        read_value(w, &setpoint, ids::ATTRIBUTE_VALUE)
    });
    let r = answer(&mut server, now, &read);
    assert_eq!(r.body[4], 0x01 | 0x04 | 0x08);
    // An array index on a scalar, and a TimestampsToReturn that's none of them.
    let ranged = request(&opened, ids::READ_REQUEST, None, |w| {
        w.f64(0.0);
        w.u32(2);
        w.i32(1);
        w.node_id(&setpoint);
        w.u32(ids::ATTRIBUTE_VALUE);
        w.string("1");
        w.qualified_name(0, "");
    });
    assert_eq!(
        read_codes(&answer(&mut server, now, &ranged).body),
        [status::BAD_INDEX_RANGE_INVALID]
    );
    let bad = request(&opened, ids::READ_REQUEST, None, |w| {
        w.f64(0.0);
        w.u32(4);
        w.i32(0);
    });
    assert_eq!(
        answer(&mut server, now, &bad).result,
        status::BAD_TIMESTAMPS_TO_RETURN_INVALID
    );
    let none = request(&opened, ids::READ_REQUEST, None, |w| {
        w.f64(0.0);
        w.u32(2);
        w.i32(0);
    });
    assert_eq!(answer(&mut server, now, &none).result, status::BAD_NOTHING_TO_DO);
}

fn browse(w: &mut Writer<'_>, node: &NodeId<'_>, direction: u32, kind: u32, subtypes: bool, max: u32) {
    w.node_id(&NodeId::NULL);
    w.i64(0);
    w.u32(0);
    w.u32(max);
    w.i32(1);
    w.node_id(node);
    w.u32(direction);
    w.node_id(&NodeId::numeric(0, kind));
    w.bool(subtypes);
    w.u32(0);
    w.u32(0x3f);
}

/// A BrowseResult's code, continuation point, and the browse names of what it refers to.
fn browse_result(body: &[u8]) -> (u32, Option<Vec<u8>>, Vec<std::string::String>) {
    let mut r = Reader::new(body);
    assert_eq!(r.i32().unwrap(), 1);
    let code = r.u32().unwrap();
    let point = r.byte_string().unwrap().map(<[u8]>::to_vec);
    let count = r.i32().unwrap();
    let mut names = Vec::new();
    for _ in 0..count {
        r.node_id().unwrap();
        r.bool().unwrap();
        r.expanded_node_id().unwrap();
        names.push(std::string::String::from(r.qualified_name().unwrap().1));
        r.localized_text().unwrap();
        r.u32().unwrap();
        r.expanded_node_id().unwrap();
    }
    (code, point, names)
}

#[test]
fn browsing_by_direction_type_and_a_few_at_a_time() {
    let (mut server, opened, now) = open_session();
    let plant = NodeId::string(1, "Plant");
    let all = ["Temperature", "Setpoint", "HeaterOn", "Mode", "Writes", "FolderType"];
    let b = request(&opened, ids::BROWSE_REQUEST, None, |w| {
        browse(w, &plant, 0, 0, false, 0)
    });
    let (code, point, names) = browse_result(&answer(&mut server, now, &b).body);
    assert_eq!((code, point), (status::GOOD, None));
    assert_eq!(names, all);
    // Only hierarchical ones, which the type definition isn't; and backwards, its parent.
    let b = request(&opened, ids::BROWSE_REQUEST, None, |w| {
        browse(w, &plant, 0, ids::HIERARCHICAL_REFERENCES, true, 0)
    });
    assert_eq!(browse_result(&answer(&mut server, now, &b).body).2, all[..5]);
    let b = request(&opened, ids::BROWSE_REQUEST, None, |w| {
        browse(w, &plant, 0, ids::HIERARCHICAL_REFERENCES, false, 0)
    });
    assert_eq!(browse_result(&answer(&mut server, now, &b).body).2.len(), 0);
    let b = request(&opened, ids::BROWSE_REQUEST, None, |w| {
        browse(w, &plant, 1, 0, false, 0)
    });
    assert_eq!(browse_result(&answer(&mut server, now, &b).body).2, ["Objects"]);
    let b = request(&opened, ids::BROWSE_REQUEST, None, |w| {
        browse(w, &plant, 3, 0, false, 0)
    });
    assert_eq!(
        browse_result(&answer(&mut server, now, &b).body).0,
        status::BAD_BROWSE_DIRECTION_INVALID
    );
    let b = request(&opened, ids::BROWSE_REQUEST, None, |w| {
        browse(w, &plant, 0, 12345, false, 0)
    });
    assert_eq!(
        browse_result(&answer(&mut server, now, &b).body).0,
        status::BAD_REFERENCE_TYPE_ID_INVALID
    );
    // Two at a time, and then the rest by BrowseNext.
    let b = request(&opened, ids::BROWSE_REQUEST, None, |w| {
        browse(w, &plant, 0, 0, false, 2)
    });
    let (_, point, names) = browse_result(&answer(&mut server, now, &b).body);
    assert_eq!(names, all[..2]);
    let mut seen = names;
    let mut point = point.unwrap();
    loop {
        let next = request(&opened, ids::BROWSE_NEXT_REQUEST, None, |w| {
            w.bool(false);
            w.i32(1);
            w.byte_string(Some(&point));
        });
        let (code, more, names) = browse_result(&answer(&mut server, now, &next).body);
        assert_eq!(code, status::GOOD);
        seen.extend(names);
        match more {
            Some(more) => point = more,
            None => break,
        }
    }
    assert_eq!(seen, all);
    // A continuation point that's been used isn't one any more.
    let again = request(&opened, ids::BROWSE_NEXT_REQUEST, None, |w| {
        w.bool(false);
        w.i32(1);
        w.byte_string(Some(&point));
    });
    assert_eq!(
        browse_result(&answer(&mut server, now, &again).body).0,
        status::BAD_CONTINUATION_POINT_INVALID
    );
}

/// Translates a path of browse names in namespace 1 from Objects, and says what code it got.
fn translate(server: &mut Server<48>, opened: &Opened, now: i64, names: &[&str]) -> u32 {
    let t = request(opened, ids::TRANSLATE_BROWSE_PATHS_REQUEST, None, |w| {
        w.i32(1);
        w.node_id(&NodeId::numeric(0, ids::OBJECTS_FOLDER));
        w.i32(names.len() as i32);
        for name in names {
            w.node_id(&NodeId::numeric(0, ids::HIERARCHICAL_REFERENCES));
            w.bool(false);
            w.bool(true);
            w.qualified_name(1, name);
        }
    });
    let r = answer(server, now, &t);
    let mut body = Reader::new(&r.body);
    body.i32().unwrap();
    body.u32().unwrap()
}

#[test]
fn browse_paths_go_by_name_and_namespace() {
    let (mut server, opened, now) = open_session();
    assert_eq!(translate(&mut server, &opened, now, &["Plant", "Mode"]), status::GOOD);
    assert_eq!(
        translate(&mut server, &opened, now, &["Plant", "Pressure"]),
        status::BAD_NO_MATCH
    );
    // "Server" is in namespace 0, not 1.
    assert_eq!(translate(&mut server, &opened, now, &["Server"]), status::BAD_NO_MATCH);
    assert_eq!(translate(&mut server, &opened, now, &[]), status::BAD_NOTHING_TO_DO);
}

fn write_one(w: &mut Writer<'_>, node: &NodeId<'_>, attribute: u32, value: Option<Value<'_>>) {
    w.i32(1);
    w.node_id(node);
    w.u32(attribute);
    w.null_string();
    match value {
        Some(value) => {
            w.u8(0x01);
            w.variant(&value);
        }
        None => w.u8(0),
    }
}

#[test]
fn writes_are_of_the_variable_s_own_type_and_only_where_allowed() {
    let (mut server, opened, now) = open_session();
    let setpoint = NodeId::string(1, "Plant.Setpoint");
    let mode = NodeId::string(1, "Plant.Mode");
    for (node, attribute, value, expected) in [
        (&setpoint, ids::ATTRIBUTE_VALUE, Some(Value::Double(30.5)), status::GOOD),
        (
            &setpoint,
            ids::ATTRIBUTE_VALUE,
            Some(Value::Float(30.5)),
            status::BAD_TYPE_MISMATCH,
        ),
        (&setpoint, ids::ATTRIBUTE_VALUE, None, status::BAD_TYPE_MISMATCH),
        (
            &setpoint,
            ids::ATTRIBUTE_DISPLAY_NAME,
            Some(Value::String("x")),
            status::BAD_NOT_WRITABLE,
        ),
        (
            &setpoint,
            99,
            Some(Value::Double(1.0)),
            status::BAD_ATTRIBUTE_ID_INVALID,
        ),
        (
            &mode,
            ids::ATTRIBUTE_VALUE,
            Some(Value::String("a mode longer than thirty-two bytes")),
            status::BAD_OUT_OF_RANGE,
        ),
        (&mode, ids::ATTRIBUTE_VALUE, Some(Value::String("manual")), status::GOOD),
        (
            &NodeId::string(1, "Plant"),
            ids::ATTRIBUTE_VALUE,
            Some(Value::Double(1.0)),
            status::BAD_NOT_WRITABLE,
        ),
        (
            &NodeId::numeric(0, ids::SERVER_STATUS_STATE),
            ids::ATTRIBUTE_VALUE,
            Some(Value::Int32(1)),
            status::BAD_NOT_WRITABLE,
        ),
        (
            &NodeId::numeric(1, 1234),
            ids::ATTRIBUTE_VALUE,
            Some(Value::Double(1.0)),
            status::BAD_NODE_ID_UNKNOWN,
        ),
    ] {
        let write = request(&opened, ids::WRITE_REQUEST, None, |w| {
            write_one(w, node, attribute, value)
        });
        assert_eq!(
            codes(&answer(&mut server, now, &write).body),
            [expected],
            "{node:?} {value:?}"
        );
    }
    let index = server.space.find(&setpoint).unwrap();
    assert_eq!(server.space.get(Handle(index)), Some(Stored::Double(30.5)));
    assert_eq!(server.space.writes(Handle(index)), 1);
}

/// Creates a subscription at `interval` ms with a keep-alive of `keepalive` intervals, and items on `nodes`, and
/// returns its ID.
fn subscribe(
    server: &mut Server<48>,
    opened: &Opened,
    now: i64,
    interval: f64,
    keepalive: u32,
    nodes: &[NodeId<'_>],
) -> u32 {
    let create = request(opened, ids::CREATE_SUBSCRIPTION_REQUEST, None, |w| {
        w.f64(interval);
        w.u32(keepalive * 3);
        w.u32(keepalive);
        w.u32(0);
        w.bool(true);
        w.u8(0);
    });
    let r = answer(server, now, &create);
    let id = u32::from_le_bytes(r.body[..4].try_into().unwrap());
    let items = request(opened, ids::CREATE_MONITORED_ITEMS_REQUEST, None, |w| {
        w.u32(id);
        w.u32(2);
        w.i32(nodes.len() as i32);
        for (handle, node) in nodes.iter().enumerate() {
            w.node_id(node);
            w.u32(ids::ATTRIBUTE_VALUE);
            w.null_string();
            w.qualified_name(0, "");
            w.u32(2);
            w.u32(handle as u32 + 100);
            w.f64(interval);
            w.null_extension_object();
            w.u32(1);
            w.bool(true);
        }
    });
    let r = answer(server, now, &items);
    let mut body = Reader::new(&r.body);
    assert_eq!(body.i32().unwrap(), nodes.len() as i32);
    assert_eq!(body.u32().unwrap(), status::GOOD);
    id
}

fn publish_request(opened: &Opened, acks: &[(u32, u32)]) -> Vec<u8> {
    request(opened, ids::PUBLISH_REQUEST, None, |w| {
        w.i32(acks.len() as i32);
        for (id, sequence) in acks {
            w.u32(*id);
            w.u32(*sequence);
        }
    })
}

/// A PublishResponse's sequence number, the client handles it has values for, and its acknowledgements' codes.
fn published(bytes: &[u8]) -> (u32, Vec<u32>, Vec<u32>) {
    let r = response(bytes);
    assert_eq!(r.kind, ids::PUBLISH_RESPONSE);
    let mut b = Reader::new(&r.body);
    b.u32().unwrap();
    for _ in 0..b.i32().unwrap() {
        b.u32().unwrap();
    }
    b.bool().unwrap();
    let sequence = b.u32().unwrap();
    b.i64().unwrap();
    let mut handles = Vec::new();
    for _ in 0..b.i32().unwrap() {
        let (kind, body) = b.extension_object().unwrap();
        assert_eq!(kind.ns0(), Some(ids::DATA_CHANGE_NOTIFICATION));
        let mut n = Reader::new(body.unwrap());
        for _ in 0..n.i32().unwrap() {
            handles.push(n.u32().unwrap());
            let mask = n.u8().unwrap();
            assert_eq!(mask & 0x01, 0x01);
            skip_variant(&mut n);
            for bit in [0x02, 0x04, 0x08] {
                if mask & bit == 0x02 {
                    n.u32().unwrap();
                } else if mask & bit != 0 {
                    n.i64().unwrap();
                }
            }
        }
    }
    let acks = codes(b.rest());
    (sequence, handles, acks)
}

#[test]
fn a_subscription_tells_of_changes_then_keeps_alive_then_lapses() {
    let (mut server, opened, mut now) = open_session();
    let temperature = NodeId::string(1, "Plant.Temperature");
    let mode = NodeId::string(1, "Plant.Mode");
    let id = subscribe(&mut server, &opened, now, 100.0, 3, &[temperature, mode]);
    let mut out = [0; BUFFER];
    // Nothing's sent without a Publish request to answer.
    now += 100 * MS;
    assert_eq!(server.poll(now, &mut out), None);
    let mut sink = [0; BUFFER];
    assert_eq!(
        server.receive(now, &publish_request(&opened, &[]), &mut sink),
        Outcome::Nothing
    );
    // The first values of both go at once, as they're new.
    now += 100 * MS;
    let n = server.poll(now, &mut out).unwrap();
    let (first, handles, _) = published(&out[..n]);
    assert_eq!(handles, [100, 101]);
    // Then only what's changed, acknowledging the first.
    let handle = Handle(server.space.find(&temperature).unwrap());
    server.space.set(handle, Stored::Double(16.5), now).unwrap();
    server.receive(now, &publish_request(&opened, &[(id, first), (id, 999)]), &mut sink);
    now += 100 * MS;
    let n = server.poll(now, &mut out).unwrap();
    let (second, handles, acks) = published(&out[..n]);
    assert_eq!(second, first + 1);
    assert_eq!(handles, [100]);
    assert_eq!(acks, [status::GOOD, status::BAD_SEQUENCE_NUMBER_UNKNOWN]);
    // Nothing changes: a keep-alive after three intervals, with no notifications, and the next number unused.
    server.receive(now, &publish_request(&opened, &[]), &mut sink);
    let mut keepalive = None;
    for _ in 0..4 {
        now += 100 * MS;
        if let Some(n) = server.poll(now, &mut out) {
            keepalive = Some(published(&out[..n]));
            break;
        }
    }
    let (sequence, handles, _) = keepalive.unwrap();
    assert_eq!((sequence, handles.len()), (second + 1, 0));
    // No Publish requests for its lifetime of nine intervals: it's gone.
    for _ in 0..12 {
        now += 100 * MS;
        assert_eq!(server.poll(now, &mut out), None);
    }
    assert_eq!(server.subscription_count(), (0, 0));
}

#[test]
fn subscriptions_and_items_are_limited_and_refused_by_name() {
    let (mut server, opened, now) = open_session();
    let temperature = NodeId::string(1, "Plant.Temperature");
    subscribe(&mut server, &opened, now, 100.0, 3, &[temperature]);
    subscribe(&mut server, &opened, now, 100.0, 3, &[temperature]);
    let third = request(&opened, ids::CREATE_SUBSCRIPTION_REQUEST, None, |w| {
        w.f64(100.0);
        w.u32(9);
        w.u32(3);
        w.u32(0);
        w.bool(true);
        w.u8(0);
    });
    assert_eq!(
        answer(&mut server, now, &third).result,
        status::BAD_TOO_MANY_SUBSCRIPTIONS
    );
    let missing = request(&opened, ids::DELETE_SUBSCRIPTIONS_REQUEST, None, |w| {
        w.i32(1);
        w.u32(424242);
    });
    assert_eq!(
        codes(&answer(&mut server, now, &missing).body),
        [status::BAD_SUBSCRIPTION_ID_INVALID]
    );
    // A Publish with no subscription at all is refused rather than kept.
    let (mut server, opened, now) = open_session();
    let r = answer(&mut server, now, &publish_request(&opened, &[]));
    assert_eq!((r.kind, r.result), (ids::SERVICE_FAULT, status::BAD_NO_SUBSCRIPTION));
}

#[test]
fn a_session_that_s_left_alone_times_out() {
    let (mut server, opened, now) = open_session();
    assert!(server.has_session());
    let mut out = [0; BUFFER];
    // asyncua asked for an hour; it's held to the most, an hour.
    assert_eq!(server.poll(now + 3_000_000 * MS, &mut out), None);
    assert!(server.has_session());
    server.poll(now + 3_700_000 * MS, &mut out);
    assert!(!server.has_session());
    let read = request(&opened, ids::READ_REQUEST, None, |w| read_value(w, &NodeId::NULL, 1));
    assert_eq!(answer(&mut server, now, &read).result, status::BAD_SESSION_ID_INVALID);
}

#[test]
fn nothing_a_client_sends_breaks_it() {
    let mut rng = Rng::new(11);
    let mut out = [0; BUFFER];
    for _ in 0..300 {
        let mut server = server();
        let mut now = START;
        for (_, data) in MESSAGES {
            now += MS;
            let mut message = hex(data);
            match rng.pick(6) {
                0 => {
                    let at = rng.pick(message.len());
                    message[at] ^= 1 << rng.pick(8);
                }
                1 => {
                    let at = 8 + rng.pick(message.len() - 8);
                    message.truncate(at);
                    let n = message.len() as u32;
                    message[4..8].copy_from_slice(&n.to_le_bytes());
                }
                2 => {
                    let at = 8 + rng.pick(message.len() - 8);
                    message[at] = 0xff;
                }
                _ => {}
            }
            let _ = server.receive(now, &message, &mut out);
            let _ = server.poll(now, &mut out);
        }
    }
}

#[test]
fn the_address_space_keeps_what_it_has_straight() {
    let mut space = plant();
    let plant = NodeId::string(1, "Plant");
    let objects = NodeId::numeric(0, ids::OBJECTS_FOLDER);
    assert_eq!(
        space.add_variable(&plant, 1, Key::String("Plant.Mode"), "Mode", Stored::Int32(0), false),
        Err(SpaceError::Duplicate)
    );
    assert_eq!(
        space.add_variable(
            &NodeId::string(1, "Plant.Mode"),
            1,
            Key::Numeric(7),
            "Under",
            Stored::Int32(0),
            false
        ),
        Err(SpaceError::NoParent)
    );
    assert_eq!(
        space.add_variable(&objects, 0, Key::Numeric(7), "Mine", Stored::Int32(0), false),
        Err(SpaceError::ReservedNamespace)
    );
    let handle = space
        .add_variable(&plant, 1, Key::Numeric(7), "Count", Stored::Int32(0), false)
        .unwrap();
    assert_eq!(space.set(handle, Stored::Double(1.0), 0), Err(SpaceError::Mismatch));
    space.set(handle, Stored::Int32(5), 0).unwrap();
    assert_eq!(space.get(handle), Some(Stored::Int32(5)));
    // Numeric and string identifiers in the same namespace aren't confused.
    assert!(space.find(&NodeId::numeric(1, 7)).is_some());
    assert!(space.find(&NodeId::string(1, "7")).is_none());
    // It fills up.
    let mut added = 0;
    while space
        .add_variable(
            &plant,
            1,
            Key::Numeric(100 + added),
            "More",
            Stored::Boolean(true),
            false,
        )
        .is_ok()
    {
        added += 1;
    }
    assert_eq!(space.len(), 48);
    assert_eq!(
        space.add_variable(&plant, 1, Key::Numeric(9999), "More", Stored::Boolean(true), false),
        Err(SpaceError::Full)
    );
    assert_eq!(Text::new(&"x".repeat(33)), None);
}

#[test]
fn reference_types_are_subtypes_as_part_5_has_them() {
    assert!(ids::is_reference(
        ids::HAS_COMPONENT,
        ids::HIERARCHICAL_REFERENCES,
        true
    ));
    assert!(ids::is_reference(ids::HAS_PROPERTY, ids::AGGREGATES, true));
    assert!(ids::is_reference(ids::ORGANIZES, ids::REFERENCES, true));
    assert!(!ids::is_reference(
        ids::HAS_COMPONENT,
        ids::HIERARCHICAL_REFERENCES,
        false
    ));
    assert!(!ids::is_reference(
        ids::HAS_TYPE_DEFINITION,
        ids::HIERARCHICAL_REFERENCES,
        true
    ));
    assert!(!ids::is_reference(ids::ORGANIZES, ids::HAS_CHILD, true));
}

#[test]
fn values_encode_as_part_6_has_them() {
    let mut buffer = [0; 64];
    let mut w = Writer::new(&mut buffer);
    w.node_id(&NodeId::numeric(0, 85));
    w.node_id(&NodeId::numeric(1, 2253));
    w.node_id(&NodeId::numeric(3, 70_000));
    w.node_id(&NodeId::string(1, "ab"));
    w.variant(&Value::Double(1.5));
    w.localized_text(Some("x"));
    let n = w.position();
    assert_eq!(
        buffer[..n],
        [
            0x00, 85, // two bytes
            0x01, 1, 0xcd, 0x08, // four bytes
            0x02, 3, 0, 0x70, 0x11, 0x01, 0x00, // numeric
            0x03, 1, 0, 2, 0, 0, 0, b'a', b'b', // string
            11, 0, 0, 0, 0, 0, 0, 0xf8, 0x3f, // Double 1.5
            0x02, 1, 0, 0, 0, b'x'
        ]
    );
    let mut r = Reader::new(&buffer[..n]);
    assert_eq!(r.node_id().unwrap(), NodeId::numeric(0, 85));
    assert_eq!(r.node_id().unwrap(), NodeId::numeric(1, 2253));
    assert_eq!(r.node_id().unwrap(), NodeId::numeric(3, 70_000));
    assert_eq!(r.node_id().unwrap(), NodeId::string(1, "ab"));
    assert_eq!(r.variant().unwrap(), Some(Value::Double(1.5)));
    // Strings that aren't UTF-8, arrays too long to be anything, and running off the end.
    assert!(Reader::new(&[2, 0, 0, 0, 0xff, 0xfe]).string().is_err());
    assert!(Reader::new(&0x7fff_ffffu32.to_le_bytes()).array_len().is_err());
    assert!(Reader::new(&[10, 0, 0, 0, 1]).byte_string().is_err());
    let mut small = [0; 3];
    let mut w = Writer::new(&mut small);
    w.u32(1);
    assert!(w.full());
}
