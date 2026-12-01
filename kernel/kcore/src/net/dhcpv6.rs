//! A DHCPv6 client, after Zephyr's `NET_DHCPV6`: RFC 8415's exchanges for an address (IA_NA) and a delegated
//! prefix (IA_PD), as a machine that's given what arrives and the time, and says what to send. The stack
//! carries its messages from the link-local address to All_DHCP_Relay_Agents_and_Servers, ff02::1:2.
//!
//! Solicit, then the first Advertise that offers any of what was asked, then Request, then Reply; Renew to that
//! server at T1, Rebind to any at T2, and the lease gone at the end of its valid lifetime, or when a Reply
//! takes it away. Retransmission is RFC 8415 §15's: each wait about twice the last, to a maximum, with a
//! tenth either way at random, and Request given up after REQ_MAX_RC tries, back to Solicit.
//!
//! **Not here.** Rapid commit, reconfiguration, Confirm and Release, relays' options, information-request
//! (stateless DHCPv6), more than one IA of each kind, and choosing among Advertises by their preference: the
//! first good one is taken, as a client that waits the first RT for more is allowed not to (§18.2.1).

use core::net::Ipv6Addr;

pub const CLIENT_PORT: u16 = 546;
pub const SERVER_PORT: u16 = 547;
/// All_DHCP_Relay_Agents_and_Servers.
pub const SERVERS: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 1, 2);
/// The longest message this sends, with a server's identifier of up to [`MAX_DUID`] bytes.
pub const MESSAGE: usize = 256;
/// The longest server identifier kept: RFC 8415 §11.1 has 130.
pub const MAX_DUID: usize = 130;

const SOLICIT: u8 = 1;
const ADVERTISE: u8 = 2;
const REQUEST: u8 = 3;
const RENEW: u8 = 5;
const REBIND: u8 = 6;
const REPLY: u8 = 7;

const OPT_CLIENTID: u16 = 1;
const OPT_SERVERID: u16 = 2;
const OPT_IA_NA: u16 = 3;
const OPT_IAADDR: u16 = 5;
const OPT_ORO: u16 = 6;
const OPT_ELAPSED_TIME: u16 = 8;
const OPT_STATUS_CODE: u16 = 13;
const OPT_DNS_SERVERS: u16 = 23;
const OPT_IA_PD: u16 = 25;
const OPT_IAPREFIX: u16 = 26;

const STATUS_SUCCESS: u16 = 0;
const STATUS_NO_BINDING: u16 = 3;

/// The only IAID each kind of IA has.
const IAID: u32 = 1;

/// RFC 8415 §7.6, in milliseconds.
const SOL_MAX_DELAY: u64 = 1000;
const SOL_TIMEOUT: u64 = 1000;
const SOL_MAX_RT: u64 = 3_600_000;
const REQ_TIMEOUT: u64 = 1000;
const REQ_MAX_RT: u64 = 30_000;
const REQ_MAX_RC: u8 = 10;
const REN_TIMEOUT: u64 = 10_000;
const REN_MAX_RT: u64 = 600_000;
const REB_TIMEOUT: u64 = 10_000;
const REB_MAX_RT: u64 = 600_000;

/// What's asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Wanted {
    /// An address: `request_addr` in Zephyr's `net_dhcpv6_params`.
    pub address: bool,
    /// A prefix to delegate: `request_prefix`.
    pub prefix: bool,
}

/// What's been agreed, with each lifetime as the time it ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Lease {
    pub address: Option<(Ipv6Addr, u64)>,
    /// A delegated prefix, its length, and when it ends.
    pub prefix: Option<(Ipv6Addr, u8, u64)>,
    pub dns: Option<Ipv6Addr>,
}

/// Where a client is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// About to ask, after a random wait.
    Init,
    Soliciting,
    Requesting,
    Bound,
    Renewing,
    Rebinding,
}

/// What a message, or the time, did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    Nothing,
    /// There's a lease, or a lease extended, or changed.
    Bound(Lease),
    /// What there was has gone.
    Lost(Lease),
}

/// What [`Client::poll`] has written, for the stack to send to [`SERVERS`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Outgoing {
    pub length: usize,
}

/// What a message from a server said, as far as this client cares.
#[derive(Clone, Copy, Debug)]
struct Message {
    kind: u8,
    xid: u32,
    server: [u8; MAX_DUID],
    server_length: usize,
    /// The address, its preferred and valid lifetimes in seconds, with the IA's T1 and T2.
    address: Option<(Ipv6Addr, u32, u32, u32, u32)>,
    prefix: Option<(Ipv6Addr, u8, u32, u32, u32, u32)>,
    dns: Option<Ipv6Addr>,
    /// A status for the whole message that isn't success.
    refused: bool,
    /// NoBinding, for either IA.
    no_binding: bool,
}

/// The client for one interface.
#[derive(Clone, Copy, Debug)]
pub struct Client {
    mac: [u8; 6],
    wanted: Wanted,
    state: State,
    xid: u32,
    /// When the exchange began, for Elapsed Time.
    started: u64,
    /// When to next send something, or when bound, to start renewing.
    next: u64,
    timeout: u64,
    tries: u8,
    server: [u8; MAX_DUID],
    server_length: usize,
    /// What was advertised, to be asked for.
    offered: Lease,
    lease: Lease,
    t1_at: u64,
    t2_at: u64,
    /// When everything had has ended.
    expires: u64,
    random: u64,
}

fn word(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]))
}

fn long(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// Each option in `data`, as its code and contents, up to the first that doesn't fit.
fn options(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    core::iter::from_fn(move || {
        let code = word(data, 0)?;
        let length = usize::from(word(data, 2)?);
        let body = data.get(4..4 + length)?;
        data = &data[4 + length..];
        Some((code, body))
    })
}

fn status_of(body: &[u8]) -> u16 {
    options(body)
        .find(|(code, _)| *code == OPT_STATUS_CODE)
        .and_then(|(_, status)| word(status, 0))
        .unwrap_or(STATUS_SUCCESS)
}

fn ipv6(data: &[u8], at: usize) -> Option<Ipv6Addr> {
    Some(Ipv6Addr::from(<[u8; 16]>::try_from(data.get(at..at + 16)?).ok()?))
}

fn parse(message: &[u8]) -> Option<Message> {
    let kind = *message.first()?;
    let xid = u32::from_be_bytes([0, *message.get(1)?, *message.get(2)?, *message.get(3)?]);
    let mut parsed = Message {
        kind,
        xid,
        server: [0; MAX_DUID],
        server_length: 0,
        address: None,
        prefix: None,
        dns: None,
        refused: false,
        no_binding: false,
    };
    // An IA's status that isn't success is that IA not given, as dnsmasq says of prefixes it has none of.
    let ia_status = |code: u16, parsed: &mut Message| {
        parsed.no_binding |= code == STATUS_NO_BINDING;
        code == STATUS_SUCCESS
    };
    for (code, body) in options(message.get(4..)?) {
        match code {
            OPT_SERVERID if (1..=MAX_DUID).contains(&body.len()) => {
                parsed.server[..body.len()].copy_from_slice(body);
                parsed.server_length = body.len();
            }
            OPT_STATUS_CODE => parsed.refused |= word(body, 0)? != STATUS_SUCCESS,
            OPT_DNS_SERVERS => parsed.dns = ipv6(body, 0),
            OPT_IA_NA if long(body, 0)? == IAID => {
                let (t1, t2) = (long(body, 4)?, long(body, 8)?);
                if !ia_status(status_of(body.get(12..)?), &mut parsed) {
                    continue;
                }
                for (code, address) in options(body.get(12..)?) {
                    if code == OPT_IAADDR {
                        let (preferred, valid) = (long(address, 16)?, long(address, 20)?);
                        if preferred <= valid && valid > 0 && status_of(address.get(24..)?) == STATUS_SUCCESS {
                            parsed.address = Some((ipv6(address, 0)?, preferred, valid, t1, t2));
                        }
                    }
                }
            }
            OPT_IA_PD if long(body, 0)? == IAID => {
                let (t1, t2) = (long(body, 4)?, long(body, 8)?);
                if !ia_status(status_of(body.get(12..)?), &mut parsed) {
                    continue;
                }
                for (code, prefix) in options(body.get(12..)?) {
                    if code == OPT_IAPREFIX {
                        let (preferred, valid, length) = (long(prefix, 0)?, long(prefix, 4)?, *prefix.get(8)?);
                        if preferred <= valid
                            && valid > 0
                            && length <= 128
                            && status_of(prefix.get(25..)?) == STATUS_SUCCESS
                        {
                            parsed.prefix = Some((ipv6(prefix, 9)?, length, preferred, valid, t1, t2));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Some(parsed)
}

/// The end of a lifetime of `seconds` from `now`, where all ones is for ever.
fn until(now: u64, seconds: u32) -> u64 {
    if seconds == u32::MAX {
        u64::MAX
    } else {
        now + u64::from(seconds) * 1000
    }
}

impl Client {
    /// Ready to start, with `xid` to tell its replies apart from others', and `random` for its delays.
    pub const fn new(mac: [u8; 6], wanted: Wanted, xid: u32, random: u64, now: u64) -> Self {
        Self {
            mac,
            wanted,
            state: State::Init,
            xid: xid & 0x00ff_ffff,
            started: now,
            next: now + random % SOL_MAX_DELAY,
            timeout: 0,
            tries: 0,
            server: [0; MAX_DUID],
            server_length: 0,
            offered: Lease {
                address: None,
                prefix: None,
                dns: None,
            },
            lease: Lease {
                address: None,
                prefix: None,
                dns: None,
            },
            t1_at: 0,
            t2_at: 0,
            expires: 0,
            random,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn lease(&self) -> Lease {
        self.lease
    }

    /// When [`Client::poll`] next has something to do.
    pub fn next_deadline(&self) -> u64 {
        match self.state {
            State::Bound => self.t1_at.min(self.expires),
            State::Renewing | State::Rebinding => self.next.min(self.expires),
            _ => self.next,
        }
    }

    /// Something not quite the same each time: a tenth of `base` either way, RFC 8415 §15's RAND.
    fn jitter(&mut self, base: u64) -> u64 {
        self.random = self
            .random
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let spread = base / 5;
        if spread == 0 {
            return base;
        }
        base - base / 10 + (self.random >> 33) % spread
    }

    /// The next wait, from `initial`, doubling to `max`.
    fn backoff(&mut self, initial: u64, max: u64) -> u64 {
        let next = if self.timeout == 0 {
            initial
        } else {
            (self.timeout * 2).min(max)
        };
        self.timeout = self.jitter(next);
        self.timeout
    }

    fn begin(&mut self, state: State, now: u64) {
        self.state = state;
        self.xid = (self.xid.wrapping_mul(1_103_515_245).wrapping_add(12345)) & 0x00ff_ffff;
        self.started = now;
        self.timeout = 0;
        self.tries = 0;
        self.next = now;
    }

    fn lose(&mut self, now: u64) -> Change {
        let lost = self.lease;
        self.lease = Lease::default();
        self.server_length = 0;
        self.begin(State::Soliciting, now);
        if lost.address.is_some() || lost.prefix.is_some() {
            Change::Lost(lost)
        } else {
            Change::Nothing
        }
    }

    /// Does what the time says, and writes what's to be sent into `out`, which takes [`MESSAGE`] bytes.
    pub fn poll(&mut self, now: u64, out: &mut [u8]) -> (Option<Outgoing>, Change) {
        let mut change = Change::Nothing;
        match self.state {
            State::Init if now >= self.next => self.begin(State::Soliciting, now),
            State::Bound | State::Renewing | State::Rebinding if now >= self.expires => change = self.lose(now),
            State::Bound if now >= self.t2_at => self.begin(State::Rebinding, now),
            State::Bound if now >= self.t1_at => self.begin(State::Renewing, now),
            State::Renewing if now >= self.t2_at => self.begin(State::Rebinding, now),
            _ => {}
        }
        if matches!(self.state, State::Init | State::Bound) || now < self.next {
            return (None, change);
        }
        let kind = match self.state {
            State::Soliciting => {
                let wait = self.backoff(SOL_TIMEOUT, SOL_MAX_RT);
                self.next = now + wait;
                SOLICIT
            }
            State::Requesting => {
                if self.tries >= REQ_MAX_RC {
                    self.begin(State::Soliciting, now);
                    return self.poll(now, out);
                }
                self.tries += 1;
                let wait = self.backoff(REQ_TIMEOUT, REQ_MAX_RT);
                self.next = now + wait;
                REQUEST
            }
            State::Renewing => {
                let wait = self.backoff(REN_TIMEOUT, REN_MAX_RT);
                self.next = (now + wait).min(self.t2_at);
                RENEW
            }
            State::Rebinding => {
                let wait = self.backoff(REB_TIMEOUT, REB_MAX_RT);
                self.next = (now + wait).min(self.expires);
                REBIND
            }
            State::Init | State::Bound => return (None, change),
        };
        let length = self.write(kind, now, out);
        (length.map(|length| Outgoing { length }), change)
    }

    fn write(&self, kind: u8, now: u64, out: &mut [u8]) -> Option<usize> {
        let mut at = 4;
        let mut put = |code: u16, body: &[&[u8]], out: &mut [u8]| -> Option<()> {
            let length: usize = body.iter().map(|part| part.len()).sum();
            let option = out.get_mut(at..at + 4 + length)?;
            option[..2].copy_from_slice(&code.to_be_bytes());
            option[2..4].copy_from_slice(&(length as u16).to_be_bytes());
            let mut offset = 4;
            for part in body {
                option[offset..offset + part.len()].copy_from_slice(part);
                offset += part.len();
            }
            at += 4 + length;
            Some(())
        };
        out.get_mut(..4)?
            .copy_from_slice(&[kind, (self.xid >> 16) as u8, (self.xid >> 8) as u8, self.xid as u8]);
        // DUID-LL: type 3, Ethernet, the address: RFC 8415 §11.4.
        put(OPT_CLIENTID, &[&[0, 3, 0, 1], &self.mac], out)?;
        if matches!(kind, REQUEST | RENEW) {
            put(OPT_SERVERID, &[&self.server[..self.server_length]], out)?;
        }
        // Hundredths of a second since the exchange began, up to what fits.
        let elapsed = (now.saturating_sub(self.started) / 10).min(0xffff) as u16;
        put(OPT_ELAPSED_TIME, &[&elapsed.to_be_bytes()], out)?;
        put(OPT_ORO, &[&OPT_DNS_SERVERS.to_be_bytes()], out)?;
        let asking = if kind == SOLICIT {
            Lease::default()
        } else if kind == REQUEST {
            self.offered
        } else {
            self.lease
        };
        let iaid = IAID.to_be_bytes();
        if self.wanted.address {
            match asking.address {
                Some((address, _)) => {
                    let iaaddr = [
                        &OPT_IAADDR.to_be_bytes()[..],
                        &24u16.to_be_bytes(),
                        &address.octets(),
                        &[0; 8],
                    ];
                    put(
                        OPT_IA_NA,
                        &[&iaid, &[0; 8], iaaddr[0], iaaddr[1], iaaddr[2], iaaddr[3]],
                        out,
                    )?;
                }
                None => put(OPT_IA_NA, &[&iaid, &[0; 8]], out)?,
            }
        }
        if self.wanted.prefix {
            match asking.prefix {
                Some((prefix, length, _)) => {
                    let head = [
                        &OPT_IAPREFIX.to_be_bytes()[..],
                        &25u16.to_be_bytes(),
                        &[0; 8],
                        &[length],
                    ];
                    put(
                        OPT_IA_PD,
                        &[&iaid, &[0; 8], head[0], head[1], head[2], head[3], &prefix.octets()],
                        out,
                    )?;
                }
                None => put(OPT_IA_PD, &[&iaid, &[0; 8]], out)?,
            }
        }
        Some(at)
    }

    /// Takes a message from a server, at `now`. Anything not for this client, or that doesn't make sense, is
    /// nothing.
    pub fn input(&mut self, message: &[u8], now: u64) -> Change {
        let Some(parsed) = parse(message) else {
            return Change::Nothing;
        };
        if parsed.xid != self.xid || parsed.server_length == 0 || !self.is_mine(message) {
            return Change::Nothing;
        }
        // Some of what was asked will do, as §18.2.9 allows: a server may have addresses and no prefixes.
        let gives = |parsed: &Message| {
            (self.wanted.address && parsed.address.is_some()) || (self.wanted.prefix && parsed.prefix.is_some())
        };
        match (self.state, parsed.kind) {
            (State::Soliciting, ADVERTISE) if gives(&parsed) && !parsed.refused => {
                self.server = parsed.server;
                self.server_length = parsed.server_length;
                self.offered = Lease {
                    address: parsed.address.map(|(address, ..)| (address, 0)),
                    prefix: parsed.prefix.map(|(prefix, length, ..)| (prefix, length, 0)),
                    dns: parsed.dns,
                };
                self.begin(State::Requesting, now);
                Change::Nothing
            }
            (State::Requesting | State::Renewing | State::Rebinding, REPLY) => {
                // A Renew's to the server that has it; a Rebind can get a Reply from any.
                let ours = self.server[..self.server_length] == parsed.server[..parsed.server_length];
                if self.state != State::Rebinding && !ours {
                    return Change::Nothing;
                }
                if parsed.no_binding || !gives(&parsed) {
                    // §18.2.10.1: the server has nothing for this client any more.
                    return self.lose(now);
                }
                if parsed.refused {
                    return Change::Nothing;
                }
                self.bind(&parsed, now)
            }
            _ => Change::Nothing,
        }
    }

    /// Whether a message names this client, by the identifier it sent.
    fn is_mine(&self, message: &[u8]) -> bool {
        let Some(body) = message.get(4..) else {
            return false;
        };
        options(body)
            .any(|(code, id)| code == OPT_CLIENTID && id.len() == 10 && id[..4] == [0, 3, 0, 1] && id[4..] == self.mac)
    }

    fn bind(&mut self, parsed: &Message, now: u64) -> Change {
        self.server = parsed.server;
        self.server_length = parsed.server_length;
        let mut t1 = u32::MAX;
        let mut t2 = u32::MAX;
        let mut valid = 0u32;
        let mut shortest_preferred = u32::MAX;
        let mut lease = Lease {
            address: None,
            prefix: None,
            dns: parsed.dns,
        };
        if let Some((address, preferred, lifetime, a, b)) = parsed.address {
            lease.address = Some((address, until(now, lifetime)));
            (t1, t2) = (t1.min(a), t2.min(b));
            valid = valid.max(lifetime);
            shortest_preferred = shortest_preferred.min(preferred);
        }
        if let Some((prefix, length, preferred, lifetime, a, b)) = parsed.prefix {
            lease.prefix = Some((prefix, length, until(now, lifetime)));
            (t1, t2) = (t1.min(a), t2.min(b));
            valid = valid.max(lifetime);
            shortest_preferred = shortest_preferred.min(preferred);
        }
        // §14.2: with T1 or T2 left to the client, 0.5 and 0.8 of the shortest preferred lifetime.
        if t1 == 0 || t1 == u32::MAX {
            t1 = shortest_preferred / 2;
        }
        if t2 == 0 || t2 == u32::MAX || t2 < t1 {
            t2 = (shortest_preferred / 5 * 4).max(t1);
        }
        self.lease = lease;
        self.state = State::Bound;
        self.t1_at = until(now, t1);
        self.t2_at = until(now, t2);
        self.expires = until(now, valid);
        self.timeout = 0;
        Change::Bound(lease)
    }
}

#[cfg(test)]
mod tests;
