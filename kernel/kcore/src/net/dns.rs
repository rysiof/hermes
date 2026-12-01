//! DNS messages, after Zephyr's `net/lib/dns`: building a query and finding the answer in what comes back,
//! following CNAMEs. Everything in a response comes from someone who may be lying, or who may be someone
//! else altogether, so a name can't take this anywhere it shouldn't: compression pointers can only go
//! backwards, which is what makes them end, and a name's total length is limited as RFC 1035 has it.

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub const PORT: u16 = 53;
/// RFC 1035's limit for UDP, with no EDNS being offered.
pub const MAX_MESSAGE: usize = 512;
const HEADER: usize = 12;
const MAX_NAME: usize = 255;
const MAX_LABEL: usize = 63;
/// A chain of aliases longer than this is someone's mistake, or an attempt to make this go in circles.
const MAX_CNAMES: usize = 8;

const CLASS_IN: u16 = 1;
const TYPE_CNAME: u16 = 5;
pub const TYPE_A: u16 = 1;
pub const TYPE_AAAA: u16 = 28;

const FLAG_RESPONSE: u16 = 0x8000;
const FLAG_TRUNCATED: u16 = 0x0200;
const FLAG_RECURSION: u16 = 0x0100;

/// What's wrong with a name, or a response.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DnsError {
    /// It isn't a name DNS can carry.
    BadName,
    /// It doesn't fit in what it was given.
    TooLong,
    /// It's not an answer to this question, or it doesn't make sense.
    Malformed,
    /// There's no such name.
    NotFound,
    /// The name exists, without an address of that kind.
    NoAddress,
    /// The server had too much to fit, and this can't ask it another way.
    Truncated,
    /// The server said so, for reasons of its own: its RCODE.
    Server(u8),
}

/// Writes a query for `name`, of `kind`, and says how long it is.
pub fn encode_query(out: &mut [u8], id: u16, name: &str, kind: u16) -> Result<usize, DnsError> {
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() || name.len() + 2 > MAX_NAME {
        return Err(DnsError::BadName);
    }
    if out.len() < HEADER + name.len() + 2 + 4 {
        return Err(DnsError::TooLong);
    }
    out[..HEADER].fill(0);
    out[0..2].copy_from_slice(&id.to_be_bytes());
    out[2..4].copy_from_slice(&FLAG_RECURSION.to_be_bytes());
    out[5] = 1;
    let mut at = HEADER;
    for label in name.split('.') {
        if label.is_empty() || label.len() > MAX_LABEL {
            return Err(DnsError::BadName);
        }
        out[at] = label.len() as u8;
        out[at + 1..at + 1 + label.len()].copy_from_slice(label.as_bytes());
        at += 1 + label.len();
    }
    out[at] = 0;
    at += 1;
    out[at..at + 2].copy_from_slice(&kind.to_be_bytes());
    out[at + 2..at + 4].copy_from_slice(&CLASS_IN.to_be_bytes());
    Ok(at + 4)
}

/// Reads a name wherever it is, with its labels written out as they'd be in a query. Says where what's after
/// it starts, which is after the first pointer if there's one, and how long it is written out.
pub(crate) fn read_name(message: &[u8], start: usize, out: &mut [u8; MAX_NAME]) -> Option<(usize, usize)> {
    let mut at = start;
    let mut end = None;
    let mut written = 0;
    // A pointer has to go before where the last one was, so the number of them is bounded by the length.
    let mut limit = start;
    loop {
        let length = *message.get(at)?;
        match length & 0xc0 {
            0 => {
                let length = usize::from(length);
                if length == 0 {
                    return Some((end.unwrap_or(at + 1), written));
                }
                let label = message.get(at + 1..at + 1 + length)?;
                if written + 1 + length > MAX_NAME - 1 {
                    return None;
                }
                out[written] = length as u8;
                out[written + 1..written + 1 + length].copy_from_slice(label);
                written += 1 + length;
                at += 1 + length;
            }
            0xc0 => {
                let target = usize::from(length & 0x3f) << 8 | usize::from(*message.get(at + 1)?);
                if end.is_none() {
                    end = Some(at + 2);
                }
                if target >= limit {
                    return None;
                }
                limit = target;
                at = target;
            }
            _ => return None,
        }
    }
}

/// Whether a name as written out by `read_name` is `text`, with no regard to case as DNS has none.
fn name_is(encoded: &[u8], text: &[u8]) -> bool {
    let mut at = 0;
    let mut labels = text.split(|&byte| byte == b'.');
    loop {
        let label = labels.next();
        match (at < encoded.len(), label) {
            (false, None) => return true,
            (true, Some(label)) => {
                let length = usize::from(encoded[at]);
                let Some(piece) = encoded.get(at + 1..at + 1 + length) else {
                    return false;
                };
                if !piece.eq_ignore_ascii_case(label) {
                    return false;
                }
                at += 1 + length;
            }
            _ => return false,
        }
    }
}

/// Finds the address `name` has, of the kind asked for, in a response to query `id`.
pub fn find_address(message: &[u8], id: u16, name: &str, kind: u16) -> Result<IpAddr, DnsError> {
    find_address_in(message, id, name, kind, false)
}

/// As [`find_address`], and with `mdns`, taking records with mDNS's cache-flush bit in their class.
pub(crate) fn find_address_in(message: &[u8], id: u16, name: &str, kind: u16, mdns: bool) -> Result<IpAddr, DnsError> {
    let word = |at: usize| -> Result<u16, DnsError> {
        let bytes = message.get(at..at + 2).ok_or(DnsError::Malformed)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    };
    let name = name.strip_suffix('.').unwrap_or(name);
    if word(0)? != id {
        return Err(DnsError::Malformed);
    }
    let flags = word(2)?;
    if flags & FLAG_RESPONSE == 0 {
        return Err(DnsError::Malformed);
    }
    if flags & FLAG_TRUNCATED != 0 {
        return Err(DnsError::Truncated);
    }
    match flags & 0xf {
        0 => {}
        3 => return Err(DnsError::NotFound),
        other => return Err(DnsError::Server(other as u8)),
    }
    let questions = word(4)?;
    let answers = word(6)?;
    if questions != 1 {
        return Err(DnsError::Malformed);
    }
    let mut buffer = [0; MAX_NAME];
    let mut at = HEADER;
    let (after, written) = read_name(message, at, &mut buffer).ok_or(DnsError::Malformed)?;
    if !name_is(&buffer[..written], name.as_bytes()) || word(after)? != kind || word(after + 2)? != CLASS_IN {
        return Err(DnsError::Malformed);
    }
    at = after + 4;
    // Who we're looking for, which aliases can change, written out as `read_name` does.
    let mut wanted = [0; MAX_NAME];
    wanted[..written].copy_from_slice(&buffer[..written]);
    let mut wanted_length = written;
    let mut aliases = 0;
    for _ in 0..answers {
        let (after, length) = read_name(message, at, &mut buffer).ok_or(DnsError::Malformed)?;
        let rtype = word(after)?;
        let class = word(after + 2)? & if mdns { 0x7fff } else { 0xffff };
        let data_length = usize::from(word(after + 8)?);
        let data = message
            .get(after + 10..after + 10 + data_length)
            .ok_or(DnsError::Malformed)?;
        let is_wanted = buffer[..length].eq_ignore_ascii_case(&wanted[..wanted_length]);
        if is_wanted && class == CLASS_IN {
            match (rtype, kind) {
                (TYPE_A, TYPE_A) => {
                    let octets: [u8; 4] = data.try_into().map_err(|_| DnsError::Malformed)?;
                    return Ok(IpAddr::V4(Ipv4Addr::from(octets)));
                }
                (TYPE_AAAA, TYPE_AAAA) => {
                    let octets: [u8; 16] = data.try_into().map_err(|_| DnsError::Malformed)?;
                    return Ok(IpAddr::V6(Ipv6Addr::from(octets)));
                }
                (TYPE_CNAME, _) => {
                    aliases += 1;
                    if aliases > MAX_CNAMES {
                        return Err(DnsError::Malformed);
                    }
                    let (_, target) = read_name(message, after + 10, &mut buffer).ok_or(DnsError::Malformed)?;
                    wanted[..target].copy_from_slice(&buffer[..target]);
                    wanted_length = target;
                }
                _ => {}
            }
        }
        at = after + 10 + data_length;
    }
    Err(DnsError::NoAddress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    fn query(name: &str, kind: u16) -> Vec<u8> {
        let mut out = vec![0; MAX_MESSAGE];
        let length = encode_query(&mut out, 7, name, kind).unwrap();
        out.truncate(length);
        out
    }

    /// A response as a server would make it, from the question and answers written out by hand.
    fn response(question: &[u8], flags: u16, answers: &[Vec<u8>]) -> Vec<u8> {
        let mut out = question.to_vec();
        out[2..4].copy_from_slice(&flags.to_be_bytes());
        out[6..8].copy_from_slice(&(answers.len() as u16).to_be_bytes());
        for answer in answers {
            out.extend_from_slice(answer);
        }
        out
    }

    fn record(owner: &[u8], rtype: u16, data: &[u8]) -> Vec<u8> {
        let mut out = owner.to_vec();
        out.extend_from_slice(&rtype.to_be_bytes());
        out.extend_from_slice(&CLASS_IN.to_be_bytes());
        out.extend_from_slice(&300u32.to_be_bytes());
        out.extend_from_slice(&(data.len() as u16).to_be_bytes());
        out.extend_from_slice(data);
        out
    }

    const POINTER_TO_QUESTION: [u8; 2] = [0xc0, 12];

    #[test]
    fn a_query_is_as_rfc_1035_has_it() {
        let out = query("www.example.com", TYPE_A);
        assert_eq!(out[..6], [0, 7, 1, 0, 0, 1]);
        assert_eq!(out[12..], *b"\x03www\x07example\x03com\x00\x00\x01\x00\x01");
        assert_eq!(
            query("a.b.", TYPE_AAAA),
            query("a.b", TYPE_AAAA),
            "a trailing dot's no different"
        );
    }

    #[test]
    fn names_dns_cant_carry_are_refused() {
        let mut out = [0; 2048];
        let long_label = "a".repeat(64);
        let long_name = "a.".repeat(130);
        for name in ["", ".", "a..b", ".a", &long_label, &long_name] {
            assert_eq!(
                encode_query(&mut out, 1, name, TYPE_A),
                Err(DnsError::BadName),
                "{name}"
            );
        }
        assert_eq!(
            encode_query(&mut [0; 10], 1, "example.com", TYPE_A),
            Err(DnsError::TooLong)
        );
    }

    #[test]
    fn an_address_is_found() {
        let question = query("host.test", TYPE_A);
        let answer = record(&POINTER_TO_QUESTION, TYPE_A, &[192, 0, 2, 1]);
        let message = response(&question, 0x8180, &[answer]);
        assert_eq!(
            find_address(&message, 7, "host.test", TYPE_A),
            Ok(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))
        );
        assert!(
            find_address(&message, 7, "HOST.Test", TYPE_A).is_ok(),
            "names have no case"
        );
    }

    #[test]
    fn an_ipv6_address_is_found() {
        let question = query("host.test", TYPE_AAAA);
        let address = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
        let message = response(
            &question,
            0x8180,
            &[record(&POINTER_TO_QUESTION, TYPE_AAAA, &address.octets())],
        );
        assert_eq!(
            find_address(&message, 7, "host.test", TYPE_AAAA),
            Ok(IpAddr::V6(address))
        );
    }

    #[test]
    fn an_alias_is_followed() {
        let question = query("alias.test", TYPE_A);
        // www.test's address is given under a pointer into the alias's own answer.
        let target = b"\x03www\x04test\x00";
        let first = record(&POINTER_TO_QUESTION, TYPE_CNAME, target);
        let owner_at = question.len() + first.len() - target.len();
        let pointer = [0xc0, owner_at as u8];
        let second = record(&pointer, TYPE_A, &[192, 0, 2, 2]);
        let message = response(&question, 0x8180, &[first, second]);
        assert_eq!(
            find_address(&message, 7, "alias.test", TYPE_A),
            Ok(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2)))
        );
    }

    #[test]
    fn an_answer_for_a_name_nobody_asked_about_is_ignored() {
        let question = query("host.test", TYPE_A);
        let other = record(b"\x05other\x04test\x00", TYPE_A, &[6, 6, 6, 6]);
        let message = response(&question, 0x8180, &[other]);
        assert_eq!(find_address(&message, 7, "host.test", TYPE_A), Err(DnsError::NoAddress));
    }

    #[test]
    fn what_the_server_says_comes_through() {
        let question = query("host.test", TYPE_A);
        let check = |flags| find_address(&response(&question, flags, &[]), 7, "host.test", TYPE_A);
        assert_eq!(check(0x8183), Err(DnsError::NotFound));
        assert_eq!(check(0x8182), Err(DnsError::Server(2)));
        assert_eq!(check(0x8380), Err(DnsError::Truncated));
        assert_eq!(check(0x8180), Err(DnsError::NoAddress));
    }

    #[test]
    fn answers_to_something_else_are_refused() {
        let question = query("host.test", TYPE_A);
        let answer = record(&POINTER_TO_QUESTION, TYPE_A, &[192, 0, 2, 1]);
        let message = response(&question, 0x8180, core::slice::from_ref(&answer));
        assert_eq!(
            find_address(&message, 8, "host.test", TYPE_A),
            Err(DnsError::Malformed),
            "another ID"
        );
        assert_eq!(
            find_address(&message, 7, "not.test", TYPE_A),
            Err(DnsError::Malformed),
            "another name"
        );
        assert_eq!(
            find_address(&message, 7, "host.test", TYPE_AAAA),
            Err(DnsError::Malformed),
            "another type"
        );
        let not_a_response = response(&question, 0x0100, &[answer]);
        assert_eq!(
            find_address(&not_a_response, 7, "host.test", TYPE_A),
            Err(DnsError::Malformed)
        );
    }

    #[test]
    fn an_address_of_the_wrong_size_is_refused() {
        let question = query("host.test", TYPE_A);
        let answer = record(&POINTER_TO_QUESTION, TYPE_A, &[192, 0, 2]);
        let message = response(&question, 0x8180, &[answer]);
        assert_eq!(find_address(&message, 7, "host.test", TYPE_A), Err(DnsError::Malformed));
    }

    #[test]
    fn pointers_cant_go_in_circles_or_forwards() {
        let mut buffer = [0; MAX_NAME];
        // To itself, to each other, and to somewhere ahead.
        assert_eq!(read_name(&[0xc0, 0], 0, &mut buffer), None);
        assert_eq!(read_name(&[0xc0, 2, 0xc0, 0], 2, &mut buffer), None);
        assert_eq!(read_name(&[0xc0, 4, 0, 0, 1, b'a', 0], 0, &mut buffer), None);
        // Backwards is what they're for.
        assert_eq!(read_name(b"\x01a\x00\xc0\x00", 3, &mut buffer), Some((5, 2)));
    }

    #[test]
    fn a_name_can_only_be_so_long_however_its_pointers_go() {
        let mut message = Vec::new();
        let mut pointer = None;
        for _ in 0..100 {
            let at = message.len();
            message.extend_from_slice(b"\x05aaaaa");
            match pointer {
                Some(previous) => message.extend_from_slice(&[0xc0 | (previous >> 8) as u8, previous as u8]),
                None => message.push(0),
            }
            pointer = Some(at);
        }
        let mut buffer = [0; MAX_NAME];
        assert_eq!(read_name(&message, pointer.unwrap(), &mut buffer), None);
    }

    #[test]
    fn a_chain_of_aliases_ends() {
        let question = query("host.test", TYPE_A);
        let hop = record(&POINTER_TO_QUESTION, TYPE_CNAME, &POINTER_TO_QUESTION);
        let chain: Vec<Vec<u8>> = (0..20).map(|_| hop.clone()).collect();
        let message = response(&question, 0x8180, &chain);
        assert_eq!(find_address(&message, 7, "host.test", TYPE_A), Err(DnsError::Malformed));
    }

    #[test]
    fn nothing_anyone_sends_panics_it() {
        let mut rng = Rng::new(8);
        let question = query("host.test", TYPE_A);
        let seed = response(
            &question,
            0x8180,
            &[
                record(&POINTER_TO_QUESTION, TYPE_CNAME, b"\x03www\x04test\x00"),
                record(&POINTER_TO_QUESTION, TYPE_A, &[1, 2, 3, 4]),
            ],
        );
        for _ in 0..200_000 {
            let mut message = seed.clone();
            for _ in 0..1 + rng.below(6) {
                let at = rng.below(message.len() as u64) as usize;
                message[at] = rng.next() as u8;
            }
            message.truncate(rng.below(message.len() as u64 + 1) as usize);
            let _ = find_address(&message, 7, "host.test", TYPE_A);
        }
        for _ in 0..100_000 {
            let message: Vec<u8> = (0..rng.below(100)).map(|_| rng.next() as u8).collect();
            let _ = find_address(&message, u16::from_be_bytes([0, 7]), "host.test", TYPE_A);
        }
    }
}
