//! A DHCPv4 client, after Zephyr's `net/lib/dhcpv4`: RFC 2131's states, as a machine that's given what
//! arrives and the time, and says what to send. The stack carries its messages, since they have to go
//! out before there's an address to send them from.

use core::net::Ipv4Addr;

pub const CLIENT_PORT: u16 = 68;
pub const SERVER_PORT: u16 = 67;
/// How long a message can be, with the options it sends. RFC 2131 has 576 as what anyone must take.
pub const MESSAGE: usize = 300;
const HEADER: usize = 236;
const COOKIE: [u8; 4] = [99, 130, 83, 99];

const OP_REQUEST: u8 = 1;
const OP_REPLY: u8 = 2;

const OPT_PAD: u8 = 0;
const OPT_SUBNET: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_REQUESTED_IP: u8 = 50;
const OPT_LEASE: u8 = 51;
const OPT_TYPE: u8 = 53;
const OPT_SERVER: u8 = 54;
const OPT_PARAMETERS: u8 = 55;
const OPT_T1: u8 = 58;
const OPT_T2: u8 = 59;
const OPT_END: u8 = 255;

const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;

/// RFC 2131 §4.1: start at about 4 s and double, up to 64. Not randomised by ±1 s as it suggests, since
/// each client's starting time and XID are already its own.
const FIRST_RETRY_MS: u64 = 4000;
const LAST_RETRY_MS: u64 = 64_000;
const REQUEST_TRIES: u8 = 4;
/// How long to wait before starting again after being turned down.
const AFTER_NAK_MS: u64 = 1000;
/// §4.4.5: no sooner than this before asking again, while renewing.
const MIN_RENEW_RETRY_MS: u64 = 60_000;

/// What's been agreed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lease {
    pub address: Ipv4Addr,
    pub prefix: u8,
    pub router: Option<Ipv4Addr>,
    pub dns: Option<Ipv4Addr>,
    pub server: Ipv4Addr,
    pub seconds: u32,
}

/// Where a client is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// With nothing, and about to ask.
    Init,
    /// Asked who's there.
    Selecting,
    /// Asked for what was offered.
    Requesting,
    /// Has an address, until the first time to renew it.
    Bound,
    /// Asking the server that gave it to extend it.
    Renewing,
    /// Asking anyone to.
    Rebinding,
}

/// What a message did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    /// Nothing that anyone else needs to know.
    Nothing,
    /// There's an address, or a new lease on one.
    Bound(Lease),
    /// The address has gone.
    Lost,
}

/// A message to send, in the buffer given, with where it's to go.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Outgoing {
    pub length: usize,
    /// To this server's address, rather than to everyone.
    pub unicast: Option<Ipv4Addr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fields {
    kind: u8,
    address: Ipv4Addr,
    prefix: Option<u8>,
    router: Option<Ipv4Addr>,
    dns: Option<Ipv4Addr>,
    server: Option<Ipv4Addr>,
    seconds: Option<u32>,
    t1: Option<u32>,
    t2: Option<u32>,
}

/// The client for one interface.
#[derive(Clone, Copy, Debug)]
pub struct Client {
    mac: [u8; 6],
    state: State,
    xid: u32,
    /// When to next send something, or (when bound) to start renewing.
    next: u64,
    backoff: u64,
    tries: u8,
    offered: Ipv4Addr,
    server: Ipv4Addr,
    lease: Option<Lease>,
    t1_at: u64,
    t2_at: u64,
    expires: u64,
}

fn prefix_of(mask: [u8; 4]) -> Option<u8> {
    let bits = u32::from_be_bytes(mask);
    let prefix = bits.leading_ones();
    (bits.checked_shl(prefix).unwrap_or(0) == 0).then_some(prefix as u8)
}

fn usable(address: Ipv4Addr) -> bool {
    !(address.is_unspecified() || address.is_broadcast() || address.is_multicast() || address.is_loopback())
}

impl Client {
    /// Ready to start, with `xid` to tell its replies apart from others'.
    pub const fn new(mac: [u8; 6], xid: u32, now: u64) -> Self {
        Self {
            mac,
            state: State::Init,
            xid,
            next: now,
            backoff: FIRST_RETRY_MS,
            tries: 0,
            offered: Ipv4Addr::UNSPECIFIED,
            server: Ipv4Addr::UNSPECIFIED,
            lease: None,
            t1_at: 0,
            t2_at: 0,
            expires: 0,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn lease(&self) -> Option<Lease> {
        self.lease
    }

    /// When something next needs doing.
    pub fn next_deadline(&self) -> u64 {
        self.next
    }

    /// Whether a message arriving now could be of interest, before any address has been agreed, when
    /// nothing else would know to take it.
    pub fn is_waiting(&self) -> bool {
        self.state != State::Init
    }

    fn write(
        &self,
        out: &mut [u8],
        kind: u8,
        ciaddr: Ipv4Addr,
        requested: Option<Ipv4Addr>,
        server: Option<Ipv4Addr>,
    ) -> usize {
        out[..MESSAGE].fill(0);
        out[0] = OP_REQUEST;
        out[1] = 1;
        out[2] = 6;
        out[4..8].copy_from_slice(&self.xid.to_be_bytes());
        // Asking for broadcast replies, as an interface with no address yet has no way to take others.
        if ciaddr.is_unspecified() {
            out[10] = 0x80;
        }
        out[12..16].copy_from_slice(&ciaddr.octets());
        out[28..34].copy_from_slice(&self.mac);
        out[HEADER..HEADER + 4].copy_from_slice(&COOKIE);
        let mut at = HEADER + 4;
        let mut option = |code: u8, value: &[u8]| {
            out[at] = code;
            out[at + 1] = value.len() as u8;
            out[at + 2..at + 2 + value.len()].copy_from_slice(value);
            at += 2 + value.len();
        };
        option(OPT_TYPE, &[kind]);
        if let Some(address) = requested {
            option(OPT_REQUESTED_IP, &address.octets());
        }
        if let Some(address) = server {
            option(OPT_SERVER, &address.octets());
        }
        option(
            OPT_PARAMETERS,
            &[OPT_SUBNET, OPT_ROUTER, OPT_DNS, OPT_LEASE, OPT_T1, OPT_T2],
        );
        out[at] = OPT_END;
        MESSAGE
    }

    /// Says what to send, if it's time to send anything. `out` must take [`MESSAGE`] bytes. `change`
    /// gets anything else that came of time passing.
    pub fn poll(&mut self, now: u64, out: &mut [u8]) -> (Option<Outgoing>, Change) {
        let mut change = Change::Nothing;
        if self.lease.is_some() && now >= self.expires {
            self.lease = None;
            self.state = State::Init;
            self.next = now;
            self.backoff = FIRST_RETRY_MS;
            change = Change::Lost;
        }
        if now < self.next {
            return (None, change);
        }
        let outgoing = match self.state {
            State::Init => {
                self.state = State::Selecting;
                self.xid = self.xid.wrapping_add(1);
                self.backoff = FIRST_RETRY_MS;
                self.next = now + self.backoff;
                Outgoing {
                    length: self.write(out, DISCOVER, Ipv4Addr::UNSPECIFIED, None, None),
                    unicast: None,
                }
            }
            State::Selecting => {
                self.backoff = (self.backoff * 2).min(LAST_RETRY_MS);
                self.next = now + self.backoff;
                Outgoing {
                    length: self.write(out, DISCOVER, Ipv4Addr::UNSPECIFIED, None, None),
                    unicast: None,
                }
            }
            State::Requesting => {
                if self.tries >= REQUEST_TRIES {
                    self.state = State::Init;
                    self.next = now;
                    return (None, change);
                }
                self.tries += 1;
                self.next = now + self.backoff;
                self.backoff = (self.backoff * 2).min(LAST_RETRY_MS);
                Outgoing {
                    length: self.write(
                        out,
                        REQUEST,
                        Ipv4Addr::UNSPECIFIED,
                        Some(self.offered),
                        Some(self.server),
                    ),
                    unicast: None,
                }
            }
            State::Bound => {
                self.state = State::Renewing;
                self.xid = self.xid.wrapping_add(1);
                self.renew_message(now, out)
            }
            State::Renewing => {
                if now >= self.t2_at {
                    self.state = State::Rebinding;
                }
                self.renew_message(now, out)
            }
            State::Rebinding => self.renew_message(now, out),
        };
        (Some(outgoing), change)
    }

    fn renew_message(&mut self, now: u64, out: &mut [u8]) -> Outgoing {
        // Half of what's left until the next thing that would change anything.
        let until = if self.state == State::Renewing {
            self.t2_at
        } else {
            self.expires
        };
        self.next = now + (until.saturating_sub(now) / 2).max(MIN_RENEW_RETRY_MS);
        if self.state == State::Renewing {
            self.next = self.next.min(until.max(now + 1));
        }
        let address = self.lease.map_or(Ipv4Addr::UNSPECIFIED, |lease| lease.address);
        Outgoing {
            length: self.write(out, REQUEST, address, None, None),
            unicast: (self.state == State::Renewing).then_some(self.server),
        }
    }

    fn parse(&self, message: &[u8]) -> Option<Fields> {
        if *message.first()? != OP_REPLY
            || *message.get(1)? != 1
            || *message.get(2)? != 6
            || message.get(4..8)? != self.xid.to_be_bytes()
            || message.get(28..34)? != self.mac
            || message.get(HEADER..HEADER + 4)? != COOKIE
        {
            return None;
        }
        let address: [u8; 4] = message.get(16..20)?.try_into().ok()?;
        let mut fields = Fields {
            kind: 0,
            address: Ipv4Addr::from(address),
            prefix: None,
            router: None,
            dns: None,
            server: None,
            seconds: None,
            t1: None,
            t2: None,
        };
        let mut options = message.get(HEADER + 4..)?;
        while let Some(&code) = options.first() {
            match code {
                OPT_PAD => {
                    options = &options[1..];
                    continue;
                }
                OPT_END => break,
                _ => {}
            }
            let length = usize::from(*options.get(1)?);
            let value = options.get(2..2 + length)?;
            let address = value.first_chunk::<4>().map(|bytes| Ipv4Addr::from(*bytes));
            let number = value.first_chunk::<4>().map(|bytes| u32::from_be_bytes(*bytes));
            match code {
                OPT_TYPE => fields.kind = *value.first()?,
                OPT_SUBNET => fields.prefix = prefix_of(*value.first_chunk::<4>()?),
                OPT_ROUTER => fields.router = address,
                OPT_DNS => fields.dns = address,
                OPT_SERVER => fields.server = address,
                OPT_LEASE => fields.seconds = number,
                OPT_T1 => fields.t1 = number,
                OPT_T2 => fields.t2 = number,
                _ => {}
            }
            options = &options[2 + length..];
        }
        Some(fields)
    }

    /// Takes in what arrived at the client's port. Anything not for this client, or that makes no sense,
    /// does nothing at all.
    pub fn input(&mut self, message: &[u8], now: u64) -> Change {
        let Some(fields) = self.parse(message) else {
            return Change::Nothing;
        };
        match (self.state, fields.kind) {
            (State::Selecting, OFFER) => {
                let (true, Some(server)) = (usable(fields.address), fields.server) else {
                    return Change::Nothing;
                };
                self.offered = fields.address;
                self.server = server;
                self.state = State::Requesting;
                self.tries = 0;
                self.backoff = FIRST_RETRY_MS;
                self.next = now;
                Change::Nothing
            }
            (State::Requesting | State::Renewing | State::Rebinding, ACK) => self.acknowledged(&fields, now),
            (State::Requesting | State::Renewing | State::Rebinding, NAK) => {
                // Only from whoever it's dealing with, as anyone else's "no" means nothing here.
                if self.state != State::Rebinding && fields.server != Some(self.server) {
                    return Change::Nothing;
                }
                let had = self.lease.take().is_some();
                self.state = State::Init;
                self.next = now + AFTER_NAK_MS;
                if had { Change::Lost } else { Change::Nothing }
            }
            _ => Change::Nothing,
        }
    }

    fn acknowledged(&mut self, fields: &Fields, now: u64) -> Change {
        let (true, Some(seconds)) = (usable(fields.address), fields.seconds) else {
            return Change::Nothing;
        };
        if seconds == 0 {
            return Change::Nothing;
        }
        // A subnet mask that isn't one is refused by leaving prefix empty, and with none given an
        // address's class is what RFC 2132 would have it be, which is no way to run a network now: /24.
        let prefix = fields.prefix.unwrap_or(24);
        let server = fields.server.unwrap_or(self.server);
        let lease = Lease {
            address: fields.address,
            prefix,
            router: fields.router,
            dns: fields.dns,
            server,
            seconds,
        };
        let total = u64::from(seconds) * 1000;
        self.t1_at = now + fields.t1.map_or(total / 2, |t1| u64::from(t1) * 1000).min(total);
        self.t2_at = now + fields.t2.map_or(total / 8 * 7, |t2| u64::from(t2) * 1000).min(total);
        self.t2_at = self.t2_at.max(self.t1_at);
        self.expires = now + total;
        self.next = self.t1_at;
        self.server = server;
        self.lease = Some(lease);
        self.state = State::Bound;
        Change::Bound(lease)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    const MAC: [u8; 6] = [0x52, 0x54, 0, 0x12, 0x34, 0x56];
    const SERVER: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
    const ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);

    /// As a server would answer, reading what it needs from what the client sent.
    fn reply(asked: &[u8], kind: u8, address: Ipv4Addr, seconds: u32, extra: &[(u8, Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![0; HEADER];
        out[0] = OP_REPLY;
        out[1] = 1;
        out[2] = 6;
        out[4..8].copy_from_slice(&asked[4..8]);
        out[16..20].copy_from_slice(&address.octets());
        out[28..34].copy_from_slice(&MAC);
        out.extend_from_slice(&COOKIE);
        let mut option = |code: u8, value: &[u8]| {
            out.push(code);
            out.push(value.len() as u8);
            out.extend_from_slice(value);
        };
        option(OPT_TYPE, &[kind]);
        option(OPT_SERVER, &SERVER.octets());
        option(OPT_LEASE, &seconds.to_be_bytes());
        option(OPT_SUBNET, &[255, 255, 255, 0]);
        option(OPT_ROUTER, &SERVER.octets());
        option(OPT_DNS, &[10, 0, 2, 3]);
        for (code, value) in extra {
            option(*code, value);
        }
        out.push(OPT_END);
        out
    }

    fn message_type(message: &[u8]) -> u8 {
        assert_eq!(message[236..240], COOKIE);
        let mut at = 240;
        while message[at] != OPT_END {
            if message[at] == OPT_TYPE {
                return message[at + 2];
            }
            at += 2 + usize::from(message[at + 1]);
        }
        panic!("no type");
    }

    fn option_of(message: &[u8], code: u8) -> Option<Vec<u8>> {
        let mut at = 240;
        while message[at] != OPT_END {
            if message[at] == code {
                return Some(message[at + 2..at + 2 + usize::from(message[at + 1])].to_vec());
            }
            at += 2 + usize::from(message[at + 1]);
        }
        None
    }

    fn poll(client: &mut Client, now: u64) -> Option<(Vec<u8>, Option<Ipv4Addr>)> {
        let mut out = vec![0; MESSAGE];
        let (outgoing, _) = client.poll(now, &mut out);
        outgoing.map(|o| (out[..o.length].to_vec(), o.unicast))
    }

    fn bound(now: u64) -> (Client, Lease) {
        let mut client = Client::new(MAC, 1, now);
        let (discover, _) = poll(&mut client, now).unwrap();
        assert_eq!(
            client.input(&reply(&discover, OFFER, ADDRESS, 1000, &[]), now),
            Change::Nothing
        );
        let (request, _) = poll(&mut client, now).unwrap();
        let Change::Bound(lease) = client.input(&reply(&request, ACK, ADDRESS, 1000, &[]), now) else {
            panic!()
        };
        (client, lease)
    }

    #[test]
    fn it_goes_from_nothing_to_an_address() {
        let mut client = Client::new(MAC, 1, 0);
        let (discover, unicast) = poll(&mut client, 0).unwrap();
        assert_eq!(unicast, None);
        assert_eq!(message_type(&discover), DISCOVER);
        assert_eq!(discover[10], 0x80, "broadcast replies, please");
        assert_eq!(discover[28..34], MAC);
        assert_eq!(client.state(), State::Selecting);
        assert_eq!(
            client.input(&reply(&discover, OFFER, ADDRESS, 1000, &[]), 10),
            Change::Nothing
        );
        assert_eq!(client.state(), State::Requesting);
        let (request, unicast) = poll(&mut client, 10).unwrap();
        assert_eq!(unicast, None);
        assert_eq!(message_type(&request), REQUEST);
        assert_eq!(option_of(&request, OPT_REQUESTED_IP).unwrap(), ADDRESS.octets());
        assert_eq!(option_of(&request, OPT_SERVER).unwrap(), SERVER.octets());
        assert_eq!(request[4..8], discover[4..8], "the same transaction");
        let change = client.input(&reply(&request, ACK, ADDRESS, 1000, &[]), 20);
        assert_eq!(
            change,
            Change::Bound(Lease {
                address: ADDRESS,
                prefix: 24,
                router: Some(SERVER),
                dns: Some(Ipv4Addr::new(10, 0, 2, 3)),
                server: SERVER,
                seconds: 1000,
            })
        );
        assert_eq!(client.state(), State::Bound);
    }

    #[test]
    fn asking_is_repeated_and_backs_off() {
        let mut client = Client::new(MAC, 1, 0);
        assert!(poll(&mut client, 0).is_some());
        assert!(poll(&mut client, 3999).is_none());
        assert!(poll(&mut client, 4000).is_some());
        assert!(poll(&mut client, 11_999).is_none());
        assert!(poll(&mut client, 12_000).is_some());
        let mut at = 12_000;
        for _ in 0..10 {
            at = client.next_deadline();
            assert!(poll(&mut client, at).is_some());
        }
        assert_eq!(client.next_deadline() - at, 64_000, "it stops backing off");
    }

    #[test]
    fn a_request_with_no_answer_starts_again() {
        let mut client = Client::new(MAC, 1, 0);
        let (discover, _) = poll(&mut client, 0).unwrap();
        client.input(&reply(&discover, OFFER, ADDRESS, 1000, &[]), 0);
        let mut now = 0;
        for _ in 0..REQUEST_TRIES {
            assert_eq!(message_type(&poll(&mut client, now).unwrap().0), REQUEST);
            now = client.next_deadline();
        }
        assert!(poll(&mut client, now).is_none());
        assert_eq!(client.state(), State::Init);
        assert_eq!(message_type(&poll(&mut client, now).unwrap().0), DISCOVER);
    }

    #[test]
    fn a_nak_starts_again() {
        let mut client = Client::new(MAC, 1, 0);
        let (discover, _) = poll(&mut client, 0).unwrap();
        client.input(&reply(&discover, OFFER, ADDRESS, 1000, &[]), 0);
        let (request, _) = poll(&mut client, 0).unwrap();
        assert_eq!(
            client.input(&reply(&request, NAK, Ipv4Addr::UNSPECIFIED, 0, &[]), 1),
            Change::Nothing
        );
        assert_eq!(client.state(), State::Init);
        assert!(poll(&mut client, 1).is_none());
        assert_eq!(message_type(&poll(&mut client, 1 + AFTER_NAK_MS).unwrap().0), DISCOVER);
    }

    #[test]
    fn replies_to_someone_else_do_nothing() {
        let mut client = Client::new(MAC, 1, 0);
        let (discover, _) = poll(&mut client, 0).unwrap();
        let good = reply(&discover, OFFER, ADDRESS, 1000, &[]);
        for (at, bit) in [(0, 0x40), (4, 1), (7, 1), (28, 1), (33, 1), (236, 1)] {
            let mut bad = good.clone();
            bad[at] ^= bit;
            assert_eq!(client.input(&bad, 1), Change::Nothing);
            assert_eq!(client.state(), State::Selecting, "byte {at}");
        }
    }

    #[test]
    fn offers_of_no_use_are_ignored() {
        for address in [
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(224, 0, 0, 1),
            Ipv4Addr::new(127, 0, 0, 1),
        ] {
            let mut client = Client::new(MAC, 1, 0);
            let (discover, _) = poll(&mut client, 0).unwrap();
            client.input(&reply(&discover, OFFER, address, 1000, &[]), 1);
            assert_eq!(client.state(), State::Selecting, "{address}");
        }
    }

    #[test]
    fn a_lease_of_nothing_is_no_lease() {
        let mut client = Client::new(MAC, 1, 0);
        let (discover, _) = poll(&mut client, 0).unwrap();
        client.input(&reply(&discover, OFFER, ADDRESS, 1000, &[]), 0);
        let (request, _) = poll(&mut client, 0).unwrap();
        assert_eq!(client.input(&reply(&request, ACK, ADDRESS, 0, &[]), 1), Change::Nothing);
        assert_eq!(client.state(), State::Requesting);
    }

    #[test]
    fn subnet_masks_become_prefixes_or_not() {
        assert_eq!(prefix_of([255, 255, 255, 0]), Some(24));
        assert_eq!(prefix_of([255, 255, 255, 255]), Some(32));
        assert_eq!(prefix_of([0, 0, 0, 0]), Some(0));
        assert_eq!(prefix_of([255, 0, 255, 0]), None);
    }

    #[test]
    fn a_lease_is_renewed_then_rebound_and_then_lost() {
        let (mut client, _) = bound(0);
        // T1 is half, unicast to the server.
        assert!(poll(&mut client, 499_999).is_none());
        let (renew, unicast) = poll(&mut client, 500_000).unwrap();
        assert_eq!(unicast, Some(SERVER));
        assert_eq!(client.state(), State::Renewing);
        assert_eq!(message_type(&renew), REQUEST);
        assert_eq!(renew[12..16], ADDRESS.octets());
        assert_eq!(option_of(&renew, OPT_REQUESTED_IP), None);
        assert_eq!(option_of(&renew, OPT_SERVER), None);
        // T2 is seven eighths, to everyone.
        let mut now = client.next_deadline();
        while now < 875_000 {
            assert_eq!(poll(&mut client, now).unwrap().1, Some(SERVER));
            now = client.next_deadline();
        }
        assert_eq!(poll(&mut client, 875_000).unwrap().1, None);
        assert_eq!(client.state(), State::Rebinding);
        let mut out = vec![0; MESSAGE];
        assert_eq!(client.poll(1_000_000, &mut out).1, Change::Lost);
        assert_eq!(client.lease(), None);
        assert_eq!(client.state(), State::Selecting);
    }

    #[test]
    fn renewing_extends_it() {
        let (mut client, _) = bound(0);
        let (renew, _) = poll(&mut client, 500_000).unwrap();
        let change = client.input(&reply(&renew, ACK, ADDRESS, 2000, &[]), 500_001);
        assert!(matches!(change, Change::Bound(lease) if lease.seconds == 2000));
        assert_eq!(client.state(), State::Bound);
        assert!(poll(&mut client, 1_500_000).is_none());
        assert!(poll(&mut client, 1_500_001).is_some());
    }

    #[test]
    fn times_given_with_a_lease_are_used() {
        let mut client = Client::new(MAC, 1, 0);
        let (discover, _) = poll(&mut client, 0).unwrap();
        client.input(&reply(&discover, OFFER, ADDRESS, 1000, &[]), 0);
        let (request, _) = poll(&mut client, 0).unwrap();
        let extra = [
            (OPT_T1, 100u32.to_be_bytes().to_vec()),
            (OPT_T2, 200u32.to_be_bytes().to_vec()),
        ];
        client.input(&reply(&request, ACK, ADDRESS, 1000, &extra), 0);
        assert!(poll(&mut client, 99_999).is_none());
        assert_eq!(poll(&mut client, 100_000).unwrap().1, Some(SERVER));
    }

    #[test]
    fn being_told_no_while_renewing_loses_the_address() {
        let (mut client, _) = bound(0);
        let (renew, _) = poll(&mut client, 500_000).unwrap();
        assert_eq!(
            client.input(&reply(&renew, NAK, ADDRESS, 0, &[]), 500_001),
            Change::Lost
        );
        assert_eq!(client.lease(), None);
    }

    #[test]
    fn nothing_anyone_sends_panics_it() {
        let mut rng = Rng::new(6);
        for _ in 0..500 {
            let mut client = Client::new(MAC, 1, 0);
            let mut now = 0;
            let mut last = poll(&mut client, 0).unwrap().0;
            for _ in 0..300 {
                now += rng.below(10_000);
                let kind = [OFFER, ACK, NAK, 0, 200][rng.below(5) as usize];
                let address = Ipv4Addr::from(rng.next() as u32);
                let mut message = reply(&last, kind, address, rng.next() as u32 >> rng.below(32), &[]);
                match rng.below(4) {
                    0 => message.truncate(rng.below(message.len() as u64) as usize),
                    1 => {
                        for _ in 0..5 {
                            let at = 236 + rng.below((message.len() - 236) as u64) as usize;
                            message[at] = rng.next() as u8;
                        }
                    }
                    _ => {}
                }
                let _ = client.input(&message, now);
                if let Some((sent, _)) = poll(&mut client, now) {
                    last = sent;
                }
            }
        }
    }
}
