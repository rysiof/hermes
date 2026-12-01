//! The client against a server written here from RFC 8415: its messages read back option by option, and
//! replies built by hand, with the time run on by the millisecond.

use super::*;
use crate::testutil::Rng;
use std::vec;
use std::vec::Vec;

const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const SERVER: &[u8] = &[0, 1, 0, 1, 0x2a, 0x2b, 0x2c, 0x2d, 2, 0, 0, 0, 0, 1];
const OTHER_SERVER: &[u8] = &[0, 3, 0, 1, 2, 0, 0, 0, 0, 2];
const ADDRESS: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x123);
const PREFIX: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0x1200, 0, 0, 0, 0, 0);
const DNS: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x53);
const BOTH: Wanted = Wanted {
    address: true,
    prefix: true,
};
const ADDRESS_ONLY: Wanted = Wanted {
    address: true,
    prefix: false,
};

fn option(code: u16, body: &[u8]) -> Vec<u8> {
    let mut out = code.to_be_bytes().to_vec();
    out.extend_from_slice(&(body.len() as u16).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn ia_na(t1: u32, t2: u32, preferred: u32, valid: u32) -> Vec<u8> {
    let mut address = ADDRESS.octets().to_vec();
    address.extend_from_slice(&preferred.to_be_bytes());
    address.extend_from_slice(&valid.to_be_bytes());
    let mut body = IAID.to_be_bytes().to_vec();
    body.extend_from_slice(&t1.to_be_bytes());
    body.extend_from_slice(&t2.to_be_bytes());
    body.extend(option(OPT_IAADDR, &address));
    option(OPT_IA_NA, &body)
}

fn ia_pd(t1: u32, t2: u32, preferred: u32, valid: u32) -> Vec<u8> {
    let mut prefix = preferred.to_be_bytes().to_vec();
    prefix.extend_from_slice(&valid.to_be_bytes());
    prefix.push(56);
    prefix.extend_from_slice(&PREFIX.octets());
    let mut body = IAID.to_be_bytes().to_vec();
    body.extend_from_slice(&t1.to_be_bytes());
    body.extend_from_slice(&t2.to_be_bytes());
    body.extend(option(OPT_IAPREFIX, &prefix));
    option(OPT_IA_PD, &body)
}

fn client_id() -> Vec<u8> {
    let mut duid = vec![0, 3, 0, 1];
    duid.extend_from_slice(&MAC);
    option(OPT_CLIENTID, &duid)
}

/// A server's message, in answer to transaction `xid`.
fn reply(kind: u8, xid: u32, server: &[u8], parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![kind, (xid >> 16) as u8, (xid >> 8) as u8, xid as u8];
    out.extend(client_id());
    out.extend(option(OPT_SERVERID, server));
    out.extend(option(OPT_DNS_SERVERS, &DNS.octets()));
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

/// (type, xid, options) of what the client sent.
fn sent(message: &[u8]) -> (u8, u32, Vec<(u16, Vec<u8>)>) {
    let xid = u32::from_be_bytes([0, message[1], message[2], message[3]]);
    let parsed: Vec<(u16, Vec<u8>)> = options(&message[4..]).map(|(c, b)| (c, b.to_vec())).collect();
    let total: usize = parsed.iter().map(|(_, b)| 4 + b.len()).sum();
    assert_eq!(4 + total, message.len(), "every byte in an option");
    (message[0], xid, parsed)
}

fn find(options: &[(u16, Vec<u8>)], code: u16) -> Option<&Vec<u8>> {
    options.iter().find(|(c, _)| *c == code).map(|(_, b)| b)
}

/// Runs the clock on from `from` until the client says something, and gives it with when.
fn next_message(client: &mut Client, from: &mut u64, limit: u64) -> (u64, Vec<u8>, Vec<Change>) {
    let mut out = [0; MESSAGE];
    let mut changes = Vec::new();
    while *from <= limit {
        let (outgoing, change) = client.poll(*from, &mut out);
        if change != Change::Nothing {
            changes.push(change);
        }
        if let Some(outgoing) = outgoing {
            return (*from, out[..outgoing.length].to_vec(), changes);
        }
        *from += 1;
    }
    panic!("nothing sent by {limit}, after {changes:?}");
}

/// As [`next_message`], for at most `span` from now.
fn next_within(client: &mut Client, from: &mut u64, span: u64) -> (u64, Vec<u8>, Vec<Change>) {
    let limit = *from + span;
    next_message(client, from, limit)
}

/// A client taken to Bound with both, at `now`.
fn bound(wanted: Wanted, t1: u32, t2: u32, valid: u32) -> (Client, u64) {
    let mut client = Client::new(MAC, wanted, 0x42, 7, 0);
    let mut now = 0;
    let (_, solicit, _) = next_message(&mut client, &mut now, 2000);
    let (_, xid, _) = sent(&solicit);
    let parts = [ia_na(t1, t2, valid, valid), ia_pd(t1, t2, valid, valid)];
    let parts: Vec<Vec<u8>> = parts[..if wanted.prefix { 2 } else { 1 }].to_vec();
    client.input(&reply(ADVERTISE, xid, SERVER, &parts), now);
    let (_, request, _) = next_within(&mut client, &mut now, 10);
    let (_, xid, _) = sent(&request);
    let change = client.input(&reply(REPLY, xid, SERVER, &parts), now);
    assert!(matches!(change, Change::Bound(_)), "{change:?}");
    (client, now)
}

#[test]
fn a_solicit_goes_within_a_second_and_says_who_it_is_and_what_it_wants() {
    let mut client = Client::new(MAC, BOTH, 0x0012_3456, 0xdead_beef, 5000);
    let mut now = 5000;
    let (at, message, _) = next_message(&mut client, &mut now, 7000);
    assert!(at < 6000, "SOL_MAX_DELAY: {at}");
    let (kind, _, options) = sent(&message);
    assert_eq!(kind, SOLICIT);
    assert_eq!(
        find(&options, OPT_CLIENTID).unwrap(),
        &[0, 3, 0, 1, 0x52, 0x54, 0, 0x12, 0x34, 0x56]
    );
    assert_eq!(find(&options, OPT_ELAPSED_TIME).unwrap(), &[0, 0]);
    assert_eq!(find(&options, OPT_ORO).unwrap(), &[0, 23], "DNS servers asked for");
    assert_eq!(
        find(&options, OPT_IA_NA).unwrap(),
        &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        find(&options, OPT_IA_PD).unwrap(),
        &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    assert!(find(&options, OPT_SERVERID).is_none());
}

#[test]
fn solicits_back_off_by_about_double_each_time_and_count_elapsed_time() {
    let mut client = Client::new(MAC, ADDRESS_ONLY, 1, 3, 0);
    let mut now = 0;
    let mut times = Vec::new();
    for _ in 0..8 {
        let (at, message, _) = next_message(&mut client, &mut now, 1_000_000);
        times.push(at);
        let (_, _, options) = sent(&message);
        let elapsed = u16::from_be_bytes(find(&options, OPT_ELAPSED_TIME).unwrap()[..2].try_into().unwrap());
        assert_eq!(u64::from(elapsed), (at - times[0]) / 10);
        now += 1;
    }
    let gaps: Vec<u64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    assert!((900..=1100).contains(&gaps[0]), "SOL_TIMEOUT: {gaps:?}");
    for pair in gaps.windows(2) {
        let ratio = pair[1] as f64 / pair[0] as f64;
        assert!((1.7..=2.3).contains(&ratio), "{gaps:?}");
    }
}

#[test]
fn an_advertise_is_requested_and_a_reply_binds_with_its_lifetimes() {
    let mut client = Client::new(MAC, BOTH, 9, 1, 0);
    let mut now = 0;
    let (_, solicit, _) = next_message(&mut client, &mut now, 2000);
    let (_, xid, _) = sent(&solicit);
    let offer = [ia_na(100, 160, 200, 300), ia_pd(100, 160, 200, 300)];
    assert_eq!(
        client.input(&reply(ADVERTISE, xid, SERVER, &offer), now),
        Change::Nothing
    );
    assert_eq!(client.state(), State::Requesting);
    let (_, request, _) = next_within(&mut client, &mut now, 10);
    let (kind, request_xid, options) = sent(&request);
    assert_eq!(kind, REQUEST);
    assert_ne!(request_xid, xid, "a new transaction");
    assert_eq!(find(&options, OPT_SERVERID).unwrap(), SERVER);
    let ia = find(&options, OPT_IA_NA).unwrap();
    assert_eq!(&ia[16..32], &ADDRESS.octets(), "the address offered, asked for");
    let pd = find(&options, OPT_IA_PD).unwrap();
    assert_eq!(pd[24], 56);
    assert_eq!(&pd[25..41], &PREFIX.octets());
    let change = client.input(&reply(REPLY, request_xid, SERVER, &offer), now);
    let lease = Lease {
        address: Some((ADDRESS, now + 300_000)),
        prefix: Some((PREFIX, 56, now + 300_000)),
        dns: Some(DNS),
    };
    assert_eq!(change, Change::Bound(lease));
    assert_eq!(client.lease(), lease);
    assert_eq!(client.state(), State::Bound);
    assert_eq!(client.next_deadline(), now + 100_000, "T1");
}

#[test]
fn what_isnt_for_this_client_or_doesnt_give_what_it_asked_is_ignored() {
    let mut client = Client::new(MAC, BOTH, 9, 1, 0);
    let mut now = 0;
    let (_, solicit, _) = next_message(&mut client, &mut now, 2000);
    let (_, xid, _) = sent(&solicit);
    let offer = [ia_na(100, 160, 200, 300), ia_pd(100, 160, 200, 300)];
    // Another transaction.
    client.input(&reply(ADVERTISE, xid ^ 1, SERVER, &offer), now);
    // Another client.
    let mut other = reply(ADVERTISE, xid, SERVER, &offer);
    other[4 + 4 + 9] ^= 1;
    client.input(&other, now);
    // No server identifier.
    let mut anonymous = vec![ADVERTISE, (xid >> 16) as u8, (xid >> 8) as u8, xid as u8];
    anonymous.extend(client_id());
    anonymous.extend(offer.concat());
    client.input(&anonymous, now);
    // A status saying there's nothing.
    let mut refused = offer.to_vec();
    refused.push(option(OPT_STATUS_CODE, &[0, 2, b'n', b'o']));
    client.input(&reply(ADVERTISE, xid, SERVER, &refused), now);
    // A reply to a solicit, with no rapid commit asked for.
    client.input(&reply(REPLY, xid, SERVER, &offer), now);
    assert_eq!(client.state(), State::Soliciting);
    assert_eq!(client.lease(), Lease::default());
}

#[test]
fn some_of_what_was_asked_will_do_and_an_ia_refused_is_an_ia_not_given() {
    let mut client = Client::new(MAC, BOTH, 9, 1, 0);
    let mut now = 0;
    let (_, solicit, _) = next_message(&mut client, &mut now, 2000);
    let (_, xid, _) = sent(&solicit);
    // As dnsmasq answers an IA_PD: with NoPrefixAvail, 6, inside it.
    let mut no_prefix = IAID.to_be_bytes().to_vec();
    no_prefix.extend_from_slice(&[0; 8]);
    no_prefix.extend(option(OPT_STATUS_CODE, &[0, 6]));
    let offer = [ia_na(100, 160, 200, 300), option(OPT_IA_PD, &no_prefix)];
    client.input(&reply(ADVERTISE, xid, SERVER, &offer), now);
    let (_, request, _) = next_within(&mut client, &mut now, 10);
    let (_, xid, options) = sent(&request);
    assert_eq!(
        find(&options, OPT_IA_PD).unwrap().len(),
        12,
        "the prefix still asked for, with none in mind"
    );
    let change = client.input(&reply(REPLY, xid, SERVER, &offer), now);
    assert!(
        matches!(
            change,
            Change::Bound(Lease {
                address: Some(_),
                prefix: None,
                ..
            })
        ),
        "{change:?}"
    );
}

#[test]
fn requests_give_up_after_ten_and_it_solicits_again() {
    let mut client = Client::new(MAC, ADDRESS_ONLY, 9, 1, 0);
    let mut now = 0;
    let (_, solicit, _) = next_message(&mut client, &mut now, 2000);
    let (_, xid, _) = sent(&solicit);
    client.input(&reply(ADVERTISE, xid, SERVER, &[ia_na(0, 0, 200, 300)]), now);
    for _ in 0..REQ_MAX_RC {
        let (_, message, _) = next_within(&mut client, &mut now, 40_000);
        assert_eq!(message[0], REQUEST);
        now += 1;
    }
    let (_, message, _) = next_within(&mut client, &mut now, 40_000);
    assert_eq!(message[0], SOLICIT);
}

#[test]
fn it_renews_at_t1_with_its_server_and_rebinds_with_anyone_at_t2_then_loses_it_at_the_end() {
    let (mut client, start) = bound(ADDRESS_ONLY, 100, 160, 300);
    let mut now = start;
    let (at, renew, _) = next_message(&mut client, &mut now, start + 200_000);
    assert_eq!(at, start + 100_000, "T1");
    let (kind, xid, options) = sent(&renew);
    assert_eq!(kind, RENEW);
    assert_eq!(find(&options, OPT_SERVERID).unwrap(), SERVER);
    // Another server's reply to a renew isn't taken.
    let part = [ia_na(100, 160, 200, 300)];
    assert_eq!(
        client.input(&reply(REPLY, xid, OTHER_SERVER, &part), now),
        Change::Nothing
    );
    // Renews again in about 10 s, then rebinds at T2 with no server named.
    let (at, again, _) = next_message(&mut client, &mut now, start + 200_000);
    assert!((9_000..=11_000).contains(&(at - start - 100_000)), "REN_TIMEOUT");
    assert_eq!(again[0], RENEW);
    let mut kinds = Vec::new();
    let rebind = loop {
        now += 1;
        let (at, message, _) = next_message(&mut client, &mut now, start + 400_000);
        kinds.push(message[0]);
        if message[0] == REBIND {
            assert_eq!(at, start + 160_000, "T2");
            break message;
        }
    };
    let (_, xid, options) = sent(&rebind);
    assert!(find(&options, OPT_SERVERID).is_none());
    // Any server's reply to a rebind is taken.
    let change = client.input(&reply(REPLY, xid, OTHER_SERVER, &part), now);
    assert!(matches!(change, Change::Bound(lease) if lease.address == Some((ADDRESS, now + 300_000))));
    // And then nothing answers, and at the end of its valid lifetime it's gone.
    let end = now + 300_000;
    let mut lost = None;
    while now <= end + 1 {
        let (_, change) = client.poll(now, &mut [0; MESSAGE]);
        if let Change::Lost(lease) = change {
            lost = Some((now, lease));
            break;
        }
        now += 1;
    }
    let (at, lease) = lost.expect("lost at the end");
    assert_eq!(at, end);
    assert_eq!(lease.address, Some((ADDRESS, end)));
    assert_eq!(client.state(), State::Soliciting);
}

#[test]
fn no_binding_in_a_reply_to_a_renew_loses_it_at_once() {
    let (mut client, start) = bound(ADDRESS_ONLY, 100, 160, 300);
    let mut now = start;
    let (_, renew, _) = next_message(&mut client, &mut now, start + 200_000);
    let (_, xid, _) = sent(&renew);
    let gone = reply(REPLY, xid, SERVER, &[option(OPT_STATUS_CODE, &[0, 3])]);
    assert!(matches!(client.input(&gone, now), Change::Lost(_)));
    assert_eq!(client.state(), State::Soliciting);
}

#[test]
fn t1_and_t2_left_to_the_client_are_half_and_four_fifths_of_the_preferred_lifetime() {
    let (mut client, start) = bound(BOTH, 0, 0, 1000);
    assert_eq!(client.next_deadline(), start + 500_000);
    let mut out = [0; MESSAGE];
    assert_eq!(client.poll(start + 499_999, &mut out).0, None);
    let mut late = client;
    let sent_at_t1 = client.poll(start + 500_000, &mut out).0.unwrap();
    assert_eq!(out[0], RENEW, "{sent_at_t1:?}");
    // Asleep until after T2, it rebinds rather than renewing.
    let sent_at_t2 = late.poll(start + 800_000, &mut out).0.unwrap();
    assert_eq!(out[0], REBIND, "{sent_at_t2:?}");
}

#[test]
fn nothing_anyone_sends_panics_it() {
    let mut rng = Rng::new(8415);
    let (template, _) = bound(BOTH, 100, 160, 300);
    let good = reply(REPLY, 0, SERVER, &[ia_na(1, 2, 3, 4), ia_pd(1, 2, 3, 4)]);
    for _ in 0..20_000 {
        let mut client = template;
        let mut message = if rng.below(2) == 0 {
            good.clone()
        } else {
            (0..rng.pick(120)).map(|_| rng.next() as u8).collect()
        };
        for _ in 0..rng.pick(4) {
            if !message.is_empty() {
                let at = rng.pick(message.len());
                message[at] = rng.next() as u8;
            }
        }
        client.input(&message, 1);
        client.poll(rng.below(1_000_000), &mut [0; MESSAGE]);
    }
}
