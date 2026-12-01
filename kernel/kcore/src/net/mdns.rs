//! Multicast DNS (RFC 6762) and DNS-based service discovery (RFC 6763), after Zephyr's `MDNS_RESPONDER` and
//! `DNS_SD`: a responder's answers for this host's name and its services, and the queries a resolver sends.
//!
//! [`respond`] takes a query as it came, from anyone, and writes the answer if there's one: the host's A and
//! AAAA records for `<host>.local`, and with services, DNS-SD's PTR records for `_services._dns-sd._udp.local`
//! and each service type, and each instance's SRV and TXT, with what the asker will want next in the
//! additional section, as §12 of RFC 6763 says. [`announce`] writes everything at once, which a responder
//! sends when it starts (RFC 6762 §8.3). Names in answers are written out whole: compression is optional, and
//! nothing here needs to fit more than one service's worth in a datagram.
//!
//! Answers go to everyone on the group, with the cache-flush bit on the records only this host has (§10.2),
//! unless the question asked for a unicast answer (its QU bit), or came from a port that isn't 5353: a
//! "legacy" resolver's, which is answered to its port with its ID, its question repeated, no cache-flush bits,
//! and a TTL of at most 10 s (§6.7).
//!
//! **Not here.** Probing for a name before using it, and so finding conflicts (§8.1), known-answer suppression
//! (§7.1), NSEC records for names that have no record of the type asked for (§6.1), goodbyes, and answers
//! spread over several packets. Queries are answered at once, not after the 20 to 120 ms §6 suggests.

use super::dns::{self, DnsError};
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub const PORT: u16 = 5353;
/// mDNS's groups.
pub const GROUP_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const GROUP_V6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb);
/// What answers on the link go with: RFC 6762 §11 wants 255, and a receiver may check it.
pub const MULTICAST_TTL: u8 = 255;
/// The largest message this writes or takes.
pub const MAX_MESSAGE: usize = 1024;

const HEADER: usize = 12;
const TYPE_A: u16 = dns::TYPE_A;
const TYPE_AAAA: u16 = dns::TYPE_AAAA;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
/// A record's class with this is one only its owner has, and replaces what a cache had: §10.2.
const CACHE_FLUSH: u16 = 0x8000;
/// A question's class with this asks for a unicast answer: §5.4.
const UNICAST_RESPONSE: u16 = 0x8000;
const FLAG_RESPONSE: u16 = 0x8000;
const FLAG_AUTHORITATIVE: u16 = 0x0400;
/// §10: 120 s for records with a host name in them, 75 minutes for the rest.
const HOST_TTL: u32 = 120;
const OTHER_TTL: u32 = 4500;
const LEGACY_TTL: u32 = 10;
/// How many questions a query can have that get looked at.
const MAX_QUESTIONS: usize = 8;
const META_QUERY: &str = "_services._dns-sd._udp";

/// A service this host offers, as DNS-SD has it: Zephyr's `DNS_SD_REGISTER_SERVICE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Service<'a> {
    /// What people see: one label, which can have spaces and dots in it, such as `Hermes on the bench`.
    pub instance: &'a str,
    /// The service and its protocol, such as `_http._tcp`.
    pub kind: &'a str,
    pub port: u16,
    /// `key=value` strings for its TXT record.
    pub txt: &'a [&'a str],
}

/// What this host is known by on the link.
#[derive(Clone, Copy, Debug)]
pub struct Host<'a> {
    /// Its name, without `.local`: one label.
    pub name: &'a str,
    pub ipv4: Option<Ipv4Addr>,
    pub ipv6: &'a [Ipv6Addr],
    pub services: &'a [Service<'a>],
}

/// An answer [`respond`] has written, and where it's to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    pub length: usize,
    /// To the asker alone, at its address and port, rather than to the group.
    pub unicast: bool,
}

/// What a record is, and which of its owner's it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Record {
    A,
    Aaaa(usize),
    /// The meta-query's PTR to a service type, by the first service of that type.
    Types(usize),
    /// A service type's PTR to an instance.
    Ptr(usize),
    Srv(usize),
    Txt(usize),
}

/// A name, as the labels it's made of: a whole one first, then each dotted part split into labels.
#[derive(Clone, Copy)]
struct Name<'a> {
    first: Option<&'a str>,
    rest: [&'a str; 2],
}

impl<'a> Name<'a> {
    fn host(host: &'a str) -> Self {
        Self {
            first: Some(host),
            rest: ["", "local"],
        }
    }

    fn kind(kind: &'a str) -> Self {
        Self {
            first: None,
            rest: [kind, "local"],
        }
    }

    fn instance(service: &Service<'a>) -> Self {
        Self {
            first: Some(service.instance),
            rest: [service.kind, "local"],
        }
    }

    fn labels(&self) -> impl Iterator<Item = &'a [u8]> + '_ {
        self.first.into_iter().map(str::as_bytes).chain(
            self.rest
                .iter()
                .filter(|part| !part.is_empty())
                .flat_map(|part| part.split('.').map(str::as_bytes)),
        )
    }

    /// Whether a name as `dns::read_name` writes it out is this one, with no regard to case.
    fn is(&self, encoded: &[u8]) -> bool {
        let mut at = 0;
        for label in self.labels() {
            let Some(&length) = encoded.get(at) else {
                return false;
            };
            let length = usize::from(length);
            match encoded.get(at + 1..at + 1 + length) {
                Some(piece) if piece.eq_ignore_ascii_case(label) => at += 1 + length,
                _ => return false,
            }
        }
        at == encoded.len()
    }

    fn write(&self, out: &mut Writer<'_>) -> Option<()> {
        for label in self.labels() {
            if label.is_empty() || label.len() > 63 {
                return None;
            }
            out.byte(label.len() as u8)?;
            out.bytes(label)?;
        }
        out.byte(0)
    }
}

/// Writes into a buffer, saying so if it runs out.
struct Writer<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl Writer<'_> {
    fn bytes(&mut self, data: &[u8]) -> Option<()> {
        self.out.get_mut(self.at..self.at + data.len())?.copy_from_slice(data);
        self.at += data.len();
        Some(())
    }

    fn byte(&mut self, value: u8) -> Option<()> {
        self.bytes(&[value])
    }

    fn word(&mut self, value: u16) -> Option<()> {
        self.bytes(&value.to_be_bytes())
    }

    fn set_word(&mut self, at: usize, value: u16) {
        self.out[at..at + 2].copy_from_slice(&value.to_be_bytes());
    }
}

/// The meta-query's name, as a [`Name`].
fn meta_query() -> Name<'static> {
    Name::kind(META_QUERY)
}

/// The records a question asks for, of `host`'s, in `found`, and how many.
fn matching(host: &Host<'_>, name: &[u8], kind: u16, found: &mut [Record; 32]) -> usize {
    let mut count = 0;
    let mut add = |record: Record| {
        if count < found.len() && !found[..count].contains(&record) {
            found[count] = record;
            count += 1;
        }
    };
    let wants = |of: u16| kind == of || kind == TYPE_ANY;
    if Name::host(host.name).is(name) {
        if wants(TYPE_A) && host.ipv4.is_some() {
            add(Record::A);
        }
        if wants(TYPE_AAAA) {
            for index in 0..host.ipv6.len() {
                add(Record::Aaaa(index));
            }
        }
    }
    for (index, service) in host.services.iter().enumerate() {
        let first_of_kind = host.services[..index]
            .iter()
            .all(|s| !s.kind.eq_ignore_ascii_case(service.kind));
        if wants(TYPE_PTR) && first_of_kind && meta_query().is(name) {
            add(Record::Types(index));
        }
        if wants(TYPE_PTR) && Name::kind(service.kind).is(name) {
            add(Record::Ptr(index));
        }
        if Name::instance(service).is(name) {
            if wants(TYPE_SRV) {
                add(Record::Srv(index));
            }
            if wants(TYPE_TXT) {
                add(Record::Txt(index));
            }
        }
    }
    count
}

/// What a record's asker will want next: RFC 6763 §12's additional records.
fn additional(host: &Host<'_>, record: Record, found: &mut [Record; 32], count: &mut usize) {
    let mut add = |record: Record| {
        if *count < found.len() && !found[..*count].contains(&record) {
            found[*count] = record;
            *count += 1;
        }
    };
    let addresses = |add: &mut dyn FnMut(Record)| {
        if host.ipv4.is_some() {
            add(Record::A);
        }
        for index in 0..host.ipv6.len() {
            add(Record::Aaaa(index));
        }
    };
    match record {
        Record::Ptr(index) => {
            add(Record::Srv(index));
            add(Record::Txt(index));
            addresses(&mut add);
        }
        Record::Srv(_) => addresses(&mut add),
        _ => {}
    }
}

fn write_record(out: &mut Writer<'_>, host: &Host<'_>, record: Record, legacy: bool) -> Option<()> {
    let flush = if legacy { 0 } else { CACHE_FLUSH };
    let ttl = |ttl: u32| if legacy { ttl.min(LEGACY_TTL) } else { ttl };
    let (owner, kind, class, time) = match record {
        Record::A => (Name::host(host.name), TYPE_A, CLASS_IN | flush, ttl(HOST_TTL)),
        Record::Aaaa(_) => (Name::host(host.name), TYPE_AAAA, CLASS_IN | flush, ttl(HOST_TTL)),
        Record::Types(_) => (meta_query(), TYPE_PTR, CLASS_IN, ttl(OTHER_TTL)),
        Record::Ptr(index) => (
            Name::kind(host.services[index].kind),
            TYPE_PTR,
            CLASS_IN,
            ttl(OTHER_TTL),
        ),
        Record::Srv(index) => (
            Name::instance(&host.services[index]),
            TYPE_SRV,
            CLASS_IN | flush,
            ttl(HOST_TTL),
        ),
        Record::Txt(index) => (
            Name::instance(&host.services[index]),
            TYPE_TXT,
            CLASS_IN | flush,
            ttl(OTHER_TTL),
        ),
    };
    owner.write(out)?;
    out.word(kind)?;
    out.word(class)?;
    out.bytes(&time.to_be_bytes())?;
    let length_at = out.at;
    out.word(0)?;
    let start = out.at;
    match record {
        Record::A => out.bytes(&host.ipv4?.octets())?,
        Record::Aaaa(index) => out.bytes(&host.ipv6.get(index)?.octets())?,
        Record::Types(index) => Name::kind(host.services[index].kind).write(out)?,
        Record::Ptr(index) => Name::instance(&host.services[index]).write(out)?,
        Record::Srv(index) => {
            out.word(0)?;
            out.word(0)?;
            out.word(host.services[index].port)?;
            Name::host(host.name).write(out)?;
        }
        Record::Txt(index) => {
            let txt = host.services[index].txt;
            if txt.is_empty() {
                // RFC 6763 §6.1: a TXT record with nothing in it is a single empty string.
                out.byte(0)?;
            }
            for entry in txt {
                out.byte(u8::try_from(entry.len()).ok()?)?;
                out.bytes(entry.as_bytes())?;
            }
        }
    }
    let length = out.at - start;
    out.set_word(length_at, length as u16);
    Some(())
}

fn word(message: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*message.get(at)?, *message.get(at + 1)?]))
}

/// Answers a query from port `from_port`, if it asks anything this host has. Anything that isn't a query, or
/// is one this host has nothing for, gets nothing.
pub fn respond(query: &[u8], from_port: u16, host: &Host<'_>, out: &mut [u8]) -> Option<Reply> {
    let flags = word(query, 2)?;
    // A response, a query of another opcode, or one with an error: none of them are questions to answer.
    if flags & FLAG_RESPONSE != 0 || flags & 0x7800 != 0 || flags & 0x000f != 0 {
        return None;
    }
    let questions = usize::from(word(query, 4)?);
    let legacy = from_port != PORT;
    let mut answers = [Record::A; 32];
    let mut count = 0;
    let mut unicast = legacy;
    let mut at = HEADER;
    let mut name = [0; 255];
    // Where the questions end, for a legacy answer to repeat them.
    let mut questions_end = HEADER;
    for _ in 0..questions.min(MAX_QUESTIONS) {
        let (after, length) = dns::read_name(query, at, &mut name)?;
        let kind = word(query, after)?;
        let class = word(query, after + 2)?;
        at = after + 4;
        questions_end = at;
        if class & !UNICAST_RESPONSE != CLASS_IN && class & !UNICAST_RESPONSE != TYPE_ANY {
            continue;
        }
        let mut found = [Record::A; 32];
        let matched = matching(host, &name[..length], kind, &mut found);
        if matched > 0 && class & UNICAST_RESPONSE != 0 {
            unicast = true;
        }
        for &record in &found[..matched] {
            if count < answers.len() && !answers[..count].contains(&record) {
                answers[count] = record;
                count += 1;
            }
        }
    }
    if count == 0 {
        return None;
    }
    let mut extra = [Record::A; 32];
    let mut extras = 0;
    for &record in &answers[..count] {
        additional(host, record, &mut extra, &mut extras);
    }
    let mut writer = Writer { out, at: 0 };
    let id = if legacy { word(query, 0)? } else { 0 };
    writer.word(id)?;
    writer.word(FLAG_RESPONSE | FLAG_AUTHORITATIVE)?;
    let repeated = if legacy { questions.min(MAX_QUESTIONS) as u16 } else { 0 };
    writer.word(repeated)?;
    writer.word(count as u16)?;
    writer.word(0)?;
    let additional_at = writer.at;
    writer.word(0)?;
    if legacy {
        writer.bytes(query.get(HEADER..questions_end)?)?;
    }
    for &record in &answers[..count] {
        write_record(&mut writer, host, record, legacy)?;
    }
    let mut written = 0;
    for &record in &extra[..extras] {
        if answers[..count].contains(&record) {
            continue;
        }
        // Additional records are a help, and leaving out what doesn't fit is allowed.
        let before = writer.at;
        if write_record(&mut writer, host, record, legacy).is_none() {
            writer.at = before;
            break;
        }
        written += 1;
    }
    writer.set_word(additional_at, written);
    Some(Reply {
        length: writer.at,
        unicast,
    })
}

/// Writes everything this host has, as the unsolicited response it sends on starting: RFC 6762 §8.3.
pub fn announce(host: &Host<'_>, out: &mut [u8]) -> Option<usize> {
    let mut records = [Record::A; 32];
    let mut count = 0;
    let mut add = |record: Record| {
        if count < records.len() {
            records[count] = record;
            count += 1;
        }
    };
    if host.ipv4.is_some() {
        add(Record::A);
    }
    for index in 0..host.ipv6.len() {
        add(Record::Aaaa(index));
    }
    for (index, service) in host.services.iter().enumerate() {
        if host.services[..index]
            .iter()
            .all(|s| !s.kind.eq_ignore_ascii_case(service.kind))
        {
            add(Record::Types(index));
        }
        add(Record::Ptr(index));
        add(Record::Srv(index));
        add(Record::Txt(index));
    }
    let mut writer = Writer { out, at: 0 };
    writer.bytes(&[0, 0])?;
    writer.word(FLAG_RESPONSE | FLAG_AUTHORITATIVE)?;
    writer.bytes(&[0, 0])?;
    writer.word(count as u16)?;
    writer.bytes(&[0, 0, 0, 0])?;
    for &record in &records[..count] {
        write_record(&mut writer, host, record, false)?;
    }
    Some(writer.at)
}

/// Writes a query for `name`'s address, of `kind`: no recursion asked for, as §18.4 says, and an ID, which a
/// legacy query, from a port that isn't 5353, has its answer come back with.
pub fn encode_query(out: &mut [u8], id: u16, name: &str, kind: u16) -> Result<usize, DnsError> {
    let length = dns::encode_query(out, id, name, kind)?;
    out[2..4].fill(0);
    Ok(length)
}

/// Whether a name is one mDNS resolves: anything in `.local`.
pub fn is_local(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    name.len() > 6 && name[name.len() - 6..].eq_ignore_ascii_case(".local")
}

/// The address `name` has in an answer to a legacy query, `id`, of `kind`: as `dns::find_address`, with the
/// cache-flush bit a responder may have set anyway.
pub fn find_address(message: &[u8], id: u16, name: &str, kind: u16) -> Result<IpAddr, DnsError> {
    dns::find_address_in(message, id, name, kind, true)
}

#[cfg(test)]
mod tests;
