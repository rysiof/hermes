//! The responder's answers, read back by a decoder of the tests' own, and against what RFC 6762 and RFC 6763
//! want of them.

use super::*;
use crate::testutil::Rng;
use std::string::String;
use std::vec;
use std::vec::Vec;

const V4: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const V6: [Ipv6Addr; 1] = [Ipv6Addr::new(0xfe80, 0, 0, 0, 0x5054, 0xff, 0xfe12, 0x3456)];
const SERVICES: [Service<'static>; 2] = [
    Service {
        instance: "hermes test",
        kind: "_hermes._udp",
        port: 4242,
        txt: &["path=/x", "version=1"],
    },
    Service {
        instance: "web",
        kind: "_http._tcp",
        port: 80,
        txt: &[],
    },
];
const HOST: Host<'static> = Host {
    name: "hermes-test",
    ipv4: Some(V4),
    ipv6: &V6,
    services: &SERVICES,
};

#[derive(Debug, PartialEq)]
struct Rr {
    name: String,
    kind: u16,
    class: u16,
    ttl: u32,
    data: Vec<u8>,
}

fn name_at(message: &[u8], at: usize) -> (String, usize) {
    let mut buffer = [0; 255];
    let (after, length) = dns::read_name(message, at, &mut buffer).expect("a name");
    let mut text = String::new();
    let mut i = 0;
    while i < length {
        let n = usize::from(buffer[i]);
        if !text.is_empty() {
            text.push('.');
        }
        text.push_str(core::str::from_utf8(&buffer[i + 1..i + 1 + n]).unwrap());
        i += 1 + n;
    }
    (text, after)
}

/// (id, flags, questions, answers, additional records).
type Decoded = (u16, u16, Vec<(String, u16, u16)>, Vec<Rr>, Vec<Rr>);

fn decode(message: &[u8]) -> Decoded {
    let w = |at: usize| u16::from_be_bytes([message[at], message[at + 1]]);
    let (qd, an, ns, ar) = (w(4), w(6), w(8), w(10));
    assert_eq!(ns, 0);
    let mut at = 12;
    let mut questions = Vec::new();
    for _ in 0..qd {
        let (name, after) = name_at(message, at);
        questions.push((name, w(after), w(after + 2)));
        at = after + 4;
    }
    let mut records = Vec::new();
    for _ in 0..an + ar {
        let (name, after) = name_at(message, at);
        let length = usize::from(w(after + 8));
        records.push(Rr {
            name,
            kind: w(after),
            class: w(after + 2),
            ttl: u32::from_be_bytes(message[after + 4..after + 8].try_into().unwrap()),
            data: message[after + 10..after + 10 + length].to_vec(),
        });
        at = after + 10 + length;
    }
    assert_eq!(at, message.len(), "nothing after the last record");
    let additional = records.split_off(usize::from(an));
    (w(0), w(2), questions, records, additional)
}

fn query(name: &str, kind: u16, class: u16) -> Vec<u8> {
    let mut out = vec![0; 512];
    let length = encode_query(&mut out, 0x1234, name, kind).unwrap();
    out.truncate(length);
    let at = length - 2;
    out[at..].copy_from_slice(&class.to_be_bytes());
    out
}

fn ask(name: &str, kind: u16, class: u16, port: u16) -> Option<(Reply, Vec<u8>)> {
    let mut out = vec![0; MAX_MESSAGE];
    let reply = respond(&query(name, kind, class), port, &HOST, &mut out)?;
    out.truncate(reply.length);
    Some((reply, out))
}

#[test]
fn the_hosts_name_gets_its_address_to_everyone_with_the_cache_flush_bit() {
    let (reply, message) = ask("hermes-test.local", TYPE_A, CLASS_IN, PORT).unwrap();
    assert!(!reply.unicast);
    let (id, flags, questions, answers, additional) = decode(&message);
    assert_eq!((id, flags), (0, 0x8400), "ID 0, a response, authoritative");
    assert!(questions.is_empty(), "a multicast answer has no questions");
    assert_eq!(
        answers,
        vec![Rr {
            name: "hermes-test.local".into(),
            kind: TYPE_A,
            class: CLASS_IN | CACHE_FLUSH,
            ttl: 120,
            data: V4.octets().to_vec(),
        }]
    );
    assert!(additional.is_empty());
    let (_, message) = ask("HERMES-test.LOCAL.", TYPE_AAAA, CLASS_IN, PORT).unwrap();
    let (_, _, _, answers, _) = decode(&message);
    assert_eq!(answers[0].data, V6[0].octets(), "names have no case");
}

#[test]
fn what_isnt_ours_or_isnt_a_question_gets_nothing() {
    assert!(ask("someone-else.local", TYPE_A, CLASS_IN, PORT).is_none());
    assert!(
        ask("hermes-test.local", TYPE_TXT, CLASS_IN, PORT).is_none(),
        "no record of that type"
    );
    assert!(ask("hermes-test.local", TYPE_A, 3, PORT).is_none(), "the CHAOS class");
    let mut response = query("hermes-test.local", TYPE_A, CLASS_IN);
    response[2] |= 0x80;
    assert!(
        respond(&response, PORT, &HOST, &mut [0; MAX_MESSAGE]).is_none(),
        "someone's answer"
    );
    let mut opcode = query("hermes-test.local", TYPE_A, CLASS_IN);
    opcode[2] |= 0x28;
    assert!(
        respond(&opcode, PORT, &HOST, &mut [0; MAX_MESSAGE]).is_none(),
        "an update, not a query"
    );
}

#[test]
fn browsing_a_service_type_gets_its_instance_and_all_it_takes_to_reach_it() {
    let (_, message) = ask("_hermes._udp.local", TYPE_PTR, CLASS_IN, PORT).unwrap();
    let (_, _, _, answers, additional) = decode(&message);
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].class, CLASS_IN, "a PTR is shared, so no cache-flush");
    assert_eq!(answers[0].ttl, 4500);
    let (target, _) = name_at(&answers[0].data, 0);
    assert_eq!(target, "hermes test._hermes._udp.local");
    let kinds: Vec<u16> = additional.iter().map(|r| r.kind).collect();
    assert_eq!(kinds, vec![TYPE_SRV, TYPE_TXT, TYPE_A, TYPE_AAAA], "RFC 6763 §12.1");
    let srv = &additional[0];
    assert_eq!(srv.name, "hermes test._hermes._udp.local");
    assert_eq!(&srv.data[..6], &[0, 0, 0, 0, 0x10, 0x92], "priority, weight, port 4242");
    assert_eq!(name_at(&srv.data, 6).0, "hermes-test.local");
    assert_eq!(additional[1].data, b"\x07path=/x\x09version=1");
}

#[test]
fn the_meta_query_lists_each_type_once() {
    let (_, message) = ask("_services._dns-sd._udp.local", TYPE_PTR, CLASS_IN, PORT).unwrap();
    let (_, _, _, answers, additional) = decode(&message);
    let targets: Vec<String> = answers.iter().map(|r| name_at(&r.data, 0).0).collect();
    assert_eq!(targets, vec!["_hermes._udp.local", "_http._tcp.local"]);
    assert!(additional.is_empty());
}

#[test]
fn an_instance_gets_its_srv_and_txt_and_an_empty_txt_is_one_empty_string() {
    let (_, message) = ask("web._http._tcp.local", TYPE_ANY, CLASS_IN, PORT).unwrap();
    let (_, _, _, answers, additional) = decode(&message);
    assert_eq!(
        answers.iter().map(|r| r.kind).collect::<Vec<_>>(),
        vec![TYPE_SRV, TYPE_TXT]
    );
    assert_eq!(answers[1].data, vec![0]);
    assert_eq!(
        additional.iter().map(|r| r.kind).collect::<Vec<_>>(),
        vec![TYPE_A, TYPE_AAAA]
    );
}

#[test]
fn a_question_asking_for_unicast_gets_it() {
    let (reply, _) = ask("hermes-test.local", TYPE_A, CLASS_IN | UNICAST_RESPONSE, PORT).unwrap();
    assert!(reply.unicast);
}

#[test]
fn a_legacy_resolver_gets_its_id_its_question_and_short_ttls_with_no_cache_flush() {
    let (reply, message) = ask("hermes-test.local", TYPE_A, CLASS_IN, 40000).unwrap();
    assert!(reply.unicast);
    let (id, _, questions, answers, _) = decode(&message);
    assert_eq!(id, 0x1234);
    assert_eq!(questions, vec![("hermes-test.local".into(), TYPE_A, CLASS_IN)]);
    assert_eq!(answers[0].class, CLASS_IN);
    assert_eq!(answers[0].ttl, 10);
    // Which is what a resolver here reads.
    assert_eq!(
        find_address(&message, 0x1234, "hermes-test.local", TYPE_A),
        Ok(IpAddr::V4(V4))
    );
}

#[test]
fn a_resolver_takes_an_answer_with_the_cache_flush_bit_that_dns_wouldnt() {
    let (_, legacy) = ask("hermes-test.local", TYPE_A, CLASS_IN, 40000).unwrap();
    let mut flushed = legacy.clone();
    // The answer's class is the last but 8 bytes: the TTL, the length and the address follow it.
    let class = flushed.len() - 4 - 2 - 4 - 2;
    flushed[class] |= 0x80;
    assert_eq!(
        find_address(&flushed, 0x1234, "hermes-test.local", TYPE_A),
        Ok(IpAddr::V4(V4))
    );
    assert_eq!(
        dns::find_address(&flushed, 0x1234, "hermes-test.local", TYPE_A),
        Err(DnsError::NoAddress),
        "plain DNS has no such bit"
    );
}

#[test]
fn an_announcement_has_every_record() {
    let mut out = [0; MAX_MESSAGE];
    let length = announce(&HOST, &mut out).unwrap();
    let (id, flags, questions, answers, _) = decode(&out[..length]);
    assert_eq!((id, flags), (0, 0x8400));
    assert!(questions.is_empty());
    let kinds: Vec<u16> = answers.iter().map(|r| r.kind).collect();
    assert_eq!(
        kinds,
        vec![
            TYPE_A, TYPE_AAAA, TYPE_PTR, TYPE_PTR, TYPE_SRV, TYPE_TXT, TYPE_PTR, TYPE_PTR, TYPE_SRV, TYPE_TXT
        ]
    );
}

#[test]
fn local_names_are_known_as_such() {
    assert!(is_local("printer.local"));
    assert!(is_local("Printer.LOCAL."));
    assert!(!is_local("local"));
    assert!(!is_local(".local"));
    assert!(!is_local("example.com"));
    assert!(!is_local("notlocal"));
}

#[test]
fn queries_too_big_for_the_answer_get_nothing_rather_than_half() {
    let mut out = [0; 40];
    assert!(respond(&query("hermes-test.local", TYPE_A, CLASS_IN), PORT, &HOST, &mut out).is_none());
}

#[test]
fn nothing_anyone_sends_panics_it() {
    let mut rng = Rng::new(66);
    let good = query("_hermes._udp.local", TYPE_PTR, CLASS_IN);
    let mut out = [0; MAX_MESSAGE];
    for _ in 0..20_000 {
        let mut message = if rng.below(2) == 0 {
            good.clone()
        } else {
            (0..rng.pick(80)).map(|_| rng.next() as u8).collect()
        };
        for _ in 0..rng.pick(4) {
            if !message.is_empty() {
                let at = rng.pick(message.len());
                message[at] = rng.next() as u8;
            }
        }
        if let Some(reply) = respond(&message, rng.next() as u16, &HOST, &mut out) {
            decode(&out[..reply.length]);
        }
    }
}
