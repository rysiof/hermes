//! PPP, after Zephyr's `subsys/net/l2/ppp`: a client's half of a link to a network that assigns it an
//! address, as a cellular modem's is. RFC 1661's LCP with its MRU, ACCM, magic number, protocol and address
//! field compression and echo; RFC 1334's PAP and RFC 1994's CHAP with MD5 to authenticate this end to the
//! other; RFC 1332's IPCP with RFC 1877's DNS address; and RFC 1662's framing, in [`hdlc`].
//!
//! Nothing here touches a device or a clock. [`Ppp`] takes frames that [`hdlc::Decoder`] found and the time,
//! and hands what's to be sent to a function as a protocol and a packet, for [`hdlc::encode`] to frame with
//! [`Ppp::tx_config`]. IPv4 packets come out of [`Ppp::input`] once IPCP is open.
//!
//! What isn't here: this end authenticating the other, which a client never does; IPV6CP; LCP's
//! Quality-Protocol, callback and multilink; Van Jacobson compression; Max-Failure, so a Nak that never
//! settles goes on until the restart counter runs out.

pub mod fsm;
pub mod hdlc;
pub mod md5;

use core::net::Ipv4Addr;
use fsm::{Action, Event, Fsm};
pub use hdlc::TxConfig;

pub const PROTOCOL_IPV4: u16 = 0x0021;
pub const PROTOCOL_IPCP: u16 = 0x8021;
pub const PROTOCOL_LCP: u16 = hdlc::PROTOCOL_LCP;
pub const PROTOCOL_PAP: u16 = 0xc023;
pub const PROTOCOL_CHAP: u16 = 0xc223;

const CONFIGURE_REQUEST: u8 = 1;
const CONFIGURE_ACK: u8 = 2;
const CONFIGURE_NAK: u8 = 3;
const CONFIGURE_REJECT: u8 = 4;
const TERMINATE_REQUEST: u8 = 5;
const TERMINATE_ACK: u8 = 6;
const CODE_REJECT: u8 = 7;
const PROTOCOL_REJECT: u8 = 8;
const ECHO_REQUEST: u8 = 9;
const ECHO_REPLY: u8 = 10;
const DISCARD_REQUEST: u8 = 11;

const LCP_MRU: u8 = 1;
const LCP_ACCM: u8 = 2;
const LCP_AUTH: u8 = 3;
const LCP_MAGIC: u8 = 5;
const LCP_PFC: u8 = 7;
const LCP_ACFC: u8 = 8;

const IPCP_ADDRESS: u8 = 3;
const IPCP_DNS: u8 = 129;

const CHAP_MD5: u8 = 5;
const AUTH_RESTART_MS: u64 = 3000;
const AUTH_TRIES: u8 = 10;

/// The default MRU, and the least that RFC 1661 lets either end refuse.
pub const DEFAULT_MRU: u16 = 1500;
const MIN_MRU: u16 = 128;
/// Longest packet this builds: a Code-Reject or Protocol-Reject carries as much of what it rejects as this allows.
const PACKET: usize = 256;

/// What this end is configured with.
#[derive(Clone, Copy, Debug)]
pub struct Config<'a> {
    /// The name and secret to give PAP or CHAP, if the other end asks for either.
    pub user: &'a [u8],
    pub password: &'a [u8],
    /// Where magic numbers start: from a random source, so that two ends seldom pick the same.
    pub magic_seed: u32,
    /// The largest packet to take. Asked for only if it isn't the default.
    pub mru: u16,
    /// How often an open link sends an Echo-Request, and how many may go unanswered before it's taken to be
    /// dead. An interval of 0 sends none.
    pub echo_interval_ms: u64,
    pub echo_failures: u8,
    pub allow_pap: bool,
    pub allow_chap: bool,
}

impl Default for Config<'_> {
    fn default() -> Self {
        Self {
            user: b"",
            password: b"",
            magic_seed: 0x5eed_1661,
            mru: DEFAULT_MRU,
            echo_interval_ms: 0,
            echo_failures: 3,
            allow_pap: true,
            allow_chap: true,
        }
    }
}

/// RFC 1661 §3.2's phases.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Dead,
    Establish,
    Authenticate,
    Network,
    Terminate,
}

/// What IPCP agreed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ipv4Link {
    pub local: Ipv4Addr,
    pub peer: Ipv4Addr,
    pub dns: Option<Ipv4Addr>,
}

/// Why the link went down by itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Failure {
    /// LCP gave up: its restart counter ran out, or the other end rejected what it can't do without.
    Negotiation,
    /// The other end said no to this end's name and secret.
    Authentication,
    /// It stopped answering echoes.
    Echo,
    /// It asked to end the link.
    Terminated,
}

/// What's counted.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Stats {
    pub malformed: u32,
    pub protocol_rejects_sent: u32,
    pub echo_replies: u32,
    pub ip_in: u32,
}

struct Packet<'a> {
    code: u8,
    id: u8,
    data: &'a [u8],
}

fn packet(bytes: &[u8]) -> Option<Packet<'_>> {
    if bytes.len() < 4 {
        return None;
    }
    let length = usize::from(u16::from_be_bytes([bytes[2], bytes[3]]));
    if length < 4 || length > bytes.len() {
        return None;
    }
    // Anything after the length is padding, which RFC 1661 says to ignore.
    Some(Packet {
        code: bytes[0],
        id: bytes[1],
        data: &bytes[4..length],
    })
}

/// Options, if every one of them is well formed.
fn options(data: &[u8]) -> Option<impl Iterator<Item = (u8, &[u8])>> {
    let mut rest = data;
    while !rest.is_empty() {
        let length = usize::from(*rest.get(1)?);
        if length < 2 || length > rest.len() {
            return None;
        }
        rest = &rest[length..];
    }
    let mut rest = data;
    Some(core::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let length = usize::from(rest[1]);
        let (option, after) = rest.split_at(length);
        rest = after;
        Some((option[0], &option[2..]))
    }))
}

/// A packet being written, header first.
struct Writer {
    buffer: [u8; PACKET],
    length: usize,
}

impl Writer {
    fn new(code: u8, id: u8) -> Self {
        let mut buffer = [0; PACKET];
        buffer[0] = code;
        buffer[1] = id;
        Self { buffer, length: 4 }
    }

    fn bytes(&mut self, data: &[u8]) {
        let room = PACKET - self.length;
        let take = data.len().min(room);
        self.buffer[self.length..self.length + take].copy_from_slice(&data[..take]);
        self.length += take;
    }

    fn option(&mut self, kind: u8, value: &[u8]) {
        if self.length + 2 + value.len() <= PACKET {
            self.bytes(&[kind, 2 + value.len() as u8]);
            self.bytes(value);
        }
    }

    fn finish(&mut self) -> &[u8] {
        self.buffer[2..4].copy_from_slice(&(self.length as u16).to_be_bytes());
        &self.buffer[..self.length]
    }
}

/// What a protocol's own options are, for [`Layer`] to negotiate.
trait Options {
    const PROTOCOL: u16;
    /// This end's Configure-Request's options.
    fn request(&self, w: &mut Writer);
    /// Looks at the other end's request, writing the options of a Nak or a Reject if it's not good. Says
    /// which, or Ack; what's acceptable is taken on, to be used when the layer's up.
    fn check(&mut self, options: &[u8], nak: &mut Writer, reject: &mut Writer) -> Verdict;
    /// What the other end would rather this end asked for, and what it won't have at all.
    fn naked(&mut self, kind: u8, value: &[u8]);
    fn rejected(&mut self, kind: u8);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Verdict {
    Ack,
    Nak,
    Reject,
}

/// One protocol's automaton and its packets, without what's particular to LCP.
struct Layer<O> {
    fsm: Fsm,
    options: O,
    next_id: u8,
    request_id: u8,
    /// The answer to the other end's last request, for the automaton's Sca or Scn.
    reply: Writer,
}

/// How a layer changed, for the phase above it.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Changes {
    up: bool,
    down: bool,
    finished: bool,
}

type Out<'o> = &'o mut dyn FnMut(u16, &[u8]);

impl<O: Options> Layer<O> {
    fn new(options: O) -> Self {
        Self {
            fsm: Fsm::new(),
            options,
            next_id: 1,
            request_id: 0,
            reply: Writer::new(0, 0),
        }
    }

    fn id(&mut self) -> u8 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    fn send_request(&mut self, out: Out<'_>) {
        self.request_id = self.id();
        let mut w = Writer::new(CONFIGURE_REQUEST, self.request_id);
        self.options.request(&mut w);
        out(O::PROTOCOL, w.finish());
    }

    /// Carries out what an event led to. `received` is the packet that caused it, for those that answer one.
    fn run(&mut self, event: Event, now: u64, received: Option<&Packet<'_>>, out: Out<'_>) -> Changes {
        let actions = self.fsm.event(event, now);
        self.carry_out(actions, received, out)
    }

    fn carry_out(&mut self, actions: fsm::Actions, received: Option<&Packet<'_>>, out: Out<'_>) -> Changes {
        let mut changes = Changes::default();
        for action in actions.iter() {
            match action {
                Action::Tlu => changes.up = true,
                Action::Tld => changes.down = true,
                Action::Tlf => changes.finished = true,
                Action::Tls => {}
                Action::Scr => self.send_request(out),
                Action::Sca | Action::Scn => out(O::PROTOCOL, self.reply.finish()),
                Action::Str => {
                    let id = self.id();
                    out(O::PROTOCOL, Writer::new(TERMINATE_REQUEST, id).finish());
                }
                Action::Sta => {
                    let id = received.map_or_else(|| self.id(), |p| p.id);
                    out(O::PROTOCOL, Writer::new(TERMINATE_ACK, id).finish());
                }
                Action::Scj => {
                    let id = self.id();
                    let mut w = Writer::new(CODE_REJECT, id);
                    if let Some(p) = received {
                        w.bytes(&[p.code, p.id]);
                        w.bytes(&((p.data.len() + 4) as u16).to_be_bytes());
                        w.bytes(p.data);
                    }
                    out(O::PROTOCOL, w.finish());
                }
                // Only LCP has echoes, and it answers them itself.
                Action::Ser => {}
            }
        }
        changes
    }

    fn poll(&mut self, now: u64, out: Out<'_>) -> Changes {
        let actions = self.fsm.poll(now);
        self.carry_out(actions, None, out)
    }

    /// The codes every protocol has. Returns `None` for one it doesn't know, which LCP then looks at.
    fn input(&mut self, p: &Packet<'_>, now: u64, out: Out<'_>) -> Option<Changes> {
        let event = match p.code {
            CONFIGURE_REQUEST => {
                let mut nak = Writer::new(CONFIGURE_NAK, p.id);
                let mut reject = Writer::new(CONFIGURE_REJECT, p.id);
                let Some(verdict) = options(p.data).map(|_| self.options.check(p.data, &mut nak, &mut reject)) else {
                    return Some(Changes::default());
                };
                self.reply = match verdict {
                    Verdict::Ack => {
                        let mut ack = Writer::new(CONFIGURE_ACK, p.id);
                        ack.bytes(p.data);
                        ack
                    }
                    Verdict::Nak => nak,
                    Verdict::Reject => reject,
                };
                if verdict == Verdict::Ack {
                    Event::RcrGood
                } else {
                    Event::RcrBad
                }
            }
            CONFIGURE_ACK => {
                let mut expected = Writer::new(CONFIGURE_ACK, p.id);
                self.options.request(&mut expected);
                // An Ack has to be for the request outstanding, and of exactly what it asked.
                if p.id != self.request_id || &expected.finish()[4..] != p.data {
                    return Some(Changes::default());
                }
                Event::Rca
            }
            CONFIGURE_NAK | CONFIGURE_REJECT => {
                if p.id != self.request_id {
                    return Some(Changes::default());
                }
                let Some(list) = options(p.data) else {
                    return Some(Changes::default());
                };
                for (kind, value) in list {
                    if p.code == CONFIGURE_NAK {
                        self.options.naked(kind, value);
                    } else {
                        self.options.rejected(kind);
                    }
                }
                Event::Rcn
            }
            TERMINATE_REQUEST => Event::Rtr,
            TERMINATE_ACK => Event::Rta,
            CODE_REJECT => {
                // Rejecting any code the automaton needs is fatal; anything else can be lived without.
                let rejected = p.data.first().copied().unwrap_or(0);
                if (CONFIGURE_REQUEST..=CODE_REJECT).contains(&rejected) {
                    Event::RxjBad
                } else {
                    Event::RxjGood
                }
            }
            _ => return None,
        };
        Some(self.run(event, now, Some(p), out))
    }
}

/// What this end asks for, and what the other end has asked for and been given.
struct Lcp {
    magic: u32,
    ask_magic: bool,
    accm: u32,
    ask_accm: bool,
    mru: u16,
    ask_mru: bool,
    rng: u32,
    peer_accm: u32,
    peer_mru: u16,
    peer_magic: u32,
    peer_pfc: bool,
    peer_acfc: bool,
    auth: Auth,
    allow_pap: bool,
    allow_chap: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Auth {
    None,
    Pap,
    ChapMd5,
}

impl Lcp {
    fn next_magic(&mut self) -> u32 {
        // xorshift32: a magic number only has to be unlikely to match the other end's.
        loop {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 17;
            self.rng ^= self.rng << 5;
            if self.rng != 0 {
                return self.rng;
            }
            self.rng = 0x1661;
        }
    }

    fn preferred_auth(&self, w: &mut Writer) {
        if self.allow_chap {
            w.option(LCP_AUTH, &[0xc2, 0x23, CHAP_MD5]);
        } else if self.allow_pap {
            w.option(LCP_AUTH, &[0xc0, 0x23]);
        }
    }
}

impl Options for Lcp {
    const PROTOCOL: u16 = PROTOCOL_LCP;

    fn request(&self, w: &mut Writer) {
        if self.ask_mru {
            w.option(LCP_MRU, &self.mru.to_be_bytes());
        }
        if self.ask_accm {
            w.option(LCP_ACCM, &self.accm.to_be_bytes());
        }
        if self.ask_magic {
            w.option(LCP_MAGIC, &self.magic.to_be_bytes());
        }
    }

    fn check(&mut self, data: &[u8], nak: &mut Writer, reject: &mut Writer) -> Verdict {
        let (mut naks, mut rejects) = (false, false);
        let mut accepted = (DEFAULT_MRU, hdlc::DEFAULT_ACCM, 0, false, false, Auth::None);
        let Some(list) = options(data) else {
            return Verdict::Reject;
        };
        for (kind, value) in list {
            match (kind, value.len()) {
                (LCP_MRU, 2) => {
                    let mru = u16::from_be_bytes([value[0], value[1]]);
                    if mru < MIN_MRU {
                        naks = true;
                        nak.option(LCP_MRU, &MIN_MRU.to_be_bytes());
                    }
                    accepted.0 = mru;
                }
                (LCP_ACCM, 4) => accepted.1 = u32::from_be_bytes([value[0], value[1], value[2], value[3]]),
                (LCP_MAGIC, 4) => {
                    let magic = u32::from_be_bytes([value[0], value[1], value[2], value[3]]);
                    if magic == self.magic && self.ask_magic {
                        // Looped back, or the same number by chance: both ends try another.
                        naks = true;
                        self.magic = self.next_magic();
                        let suggestion = self.next_magic();
                        nak.option(LCP_MAGIC, &suggestion.to_be_bytes());
                    }
                    accepted.2 = magic;
                }
                (LCP_PFC, 0) => accepted.3 = true,
                (LCP_ACFC, 0) => accepted.4 = true,
                (LCP_AUTH, _) => match value {
                    [0xc0, 0x23] if self.allow_pap => accepted.5 = Auth::Pap,
                    [0xc2, 0x23, CHAP_MD5] if self.allow_chap => accepted.5 = Auth::ChapMd5,
                    _ if self.allow_pap || self.allow_chap => {
                        naks = true;
                        self.preferred_auth(nak);
                    }
                    _ => {
                        rejects = true;
                        reject.option(kind, value);
                    }
                },
                _ => {
                    rejects = true;
                    reject.option(kind, value);
                }
            }
        }
        if rejects {
            Verdict::Reject
        } else if naks {
            Verdict::Nak
        } else {
            (
                self.peer_mru,
                self.peer_accm,
                self.peer_magic,
                self.peer_pfc,
                self.peer_acfc,
                self.auth,
            ) = accepted;
            Verdict::Ack
        }
    }

    fn naked(&mut self, kind: u8, value: &[u8]) {
        match (kind, value.len()) {
            (LCP_MRU, 2) => {
                let mru = u16::from_be_bytes([value[0], value[1]]);
                // A smaller MRU than asked for is fine, if it's not below the least; more than the default isn't.
                self.mru = mru.clamp(MIN_MRU, DEFAULT_MRU);
                self.ask_mru = self.mru != DEFAULT_MRU;
            }
            // The other end wants more escaped: escape what both want.
            (LCP_ACCM, 4) => self.accm |= u32::from_be_bytes([value[0], value[1], value[2], value[3]]),
            (LCP_MAGIC, 4) => self.magic = self.next_magic(),
            _ => {}
        }
    }

    fn rejected(&mut self, kind: u8) {
        match kind {
            LCP_MRU => self.ask_mru = false,
            LCP_ACCM => {
                self.ask_accm = false;
                self.accm = hdlc::DEFAULT_ACCM;
            }
            LCP_MAGIC => {
                self.ask_magic = false;
                self.magic = 0;
            }
            _ => {}
        }
    }
}

struct Ipcp {
    local: [u8; 4],
    dns: [u8; 4],
    ask_dns: bool,
    peer: [u8; 4],
}

impl Options for Ipcp {
    const PROTOCOL: u16 = PROTOCOL_IPCP;

    fn request(&self, w: &mut Writer) {
        w.option(IPCP_ADDRESS, &self.local);
        if self.ask_dns {
            w.option(IPCP_DNS, &self.dns);
        }
    }

    fn check(&mut self, data: &[u8], _nak: &mut Writer, reject: &mut Writer) -> Verdict {
        let mut peer = None;
        let mut rejects = false;
        let Some(list) = options(data) else {
            return Verdict::Reject;
        };
        for (kind, value) in list {
            match (kind, value.len()) {
                // Its own address, which a network's end always knows. One of nothing can't be assigned from here.
                (IPCP_ADDRESS, 4) if value != [0; 4] => peer = Some([value[0], value[1], value[2], value[3]]),
                // IP-Compression-Protocol among them: Van Jacobson's isn't here.
                _ => {
                    rejects = true;
                    reject.option(kind, value);
                }
            }
        }
        if rejects {
            return Verdict::Reject;
        }
        if let Some(peer) = peer {
            self.peer = peer;
        }
        Verdict::Ack
    }

    fn naked(&mut self, kind: u8, value: &[u8]) {
        match (kind, value) {
            (IPCP_ADDRESS, [a, b, c, d]) => self.local = [*a, *b, *c, *d],
            (IPCP_DNS, [a, b, c, d]) => self.dns = [*a, *b, *c, *d],
            _ => {}
        }
    }

    fn rejected(&mut self, kind: u8) {
        if kind == IPCP_DNS {
            self.ask_dns = false;
            self.dns = [0; 4];
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AuthState {
    Idle,
    /// A PAP request has gone, and the next goes at this time.
    PapSent {
        id: u8,
        at: u64,
        tries: u8,
    },
    /// Waiting for CHAP's challenge, or its verdict.
    Chap,
    Done,
}

/// A link's client end. See the module's description.
pub struct Ppp<'a> {
    config: Config<'a>,
    phase: Phase,
    lcp: Layer<Lcp>,
    ipcp: Layer<Ipcp>,
    auth: AuthState,
    auth_id: u8,
    failure: Option<Failure>,
    /// What this end asked to receive with and was acked, once LCP's open.
    rx_accm: u32,
    echo_at: Option<u64>,
    echo_unanswered: u8,
    echo_id: u8,
    pub stats: Stats,
}

impl<'a> Ppp<'a> {
    pub fn new(config: Config<'a>) -> Self {
        let mut lcp = Lcp {
            magic: 0,
            ask_magic: true,
            accm: 0,
            ask_accm: true,
            mru: config.mru.clamp(MIN_MRU, DEFAULT_MRU),
            ask_mru: config.mru < DEFAULT_MRU,
            rng: config.magic_seed | 1,
            peer_accm: hdlc::DEFAULT_ACCM,
            peer_mru: DEFAULT_MRU,
            peer_magic: 0,
            peer_pfc: false,
            peer_acfc: false,
            auth: Auth::None,
            allow_pap: config.allow_pap,
            allow_chap: config.allow_chap,
        };
        lcp.magic = lcp.next_magic();
        Self {
            config,
            phase: Phase::Dead,
            lcp: Layer::new(lcp),
            ipcp: Layer::new(Ipcp {
                local: [0; 4],
                dns: [0; 4],
                ask_dns: true,
                peer: [0; 4],
            }),
            auth: AuthState::Idle,
            auth_id: 0,
            failure: None,
            rx_accm: hdlc::DEFAULT_ACCM,
            echo_at: None,
            echo_unanswered: 0,
            echo_id: 0,
            stats: Stats::default(),
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn lcp_state(&self) -> fsm::State {
        self.lcp.fsm.state()
    }

    pub fn ipcp_state(&self) -> fsm::State {
        self.ipcp.fsm.state()
    }

    /// Why it went down, if it did by itself.
    pub fn failure(&self) -> Option<Failure> {
        self.failure
    }

    /// The magic number this end is using, and the other end's.
    pub fn magic(&self) -> (u32, u32) {
        (self.lcp.options.magic, self.lcp.options.peer_magic)
    }

    /// How to frame what's sent: as LCP agreed once it's open, and otherwise RFC 1662's defaults.
    pub fn tx_config(&self) -> TxConfig {
        if !self.lcp.fsm.is_opened() {
            return TxConfig::DEFAULT;
        }
        let lcp = &self.lcp.options;
        TxConfig {
            accm: lcp.peer_accm,
            acfc: lcp.peer_acfc,
            pfc: lcp.peer_pfc,
        }
    }

    /// The control characters that are to be dropped as they arrive: those this end asked to be escaped.
    pub fn rx_accm(&self) -> u32 {
        self.rx_accm
    }

    /// The largest packet the other end takes.
    pub fn peer_mru(&self) -> u16 {
        self.lcp.options.peer_mru
    }

    /// What IPCP agreed, while it's open.
    pub fn ipv4(&self) -> Option<Ipv4Link> {
        if !self.ipcp.fsm.is_opened() {
            return None;
        }
        let ipcp = &self.ipcp.options;
        Some(Ipv4Link {
            local: Ipv4Addr::from(ipcp.local),
            peer: Ipv4Addr::from(ipcp.peer),
            dns: (ipcp.ask_dns && ipcp.dns != [0; 4]).then(|| Ipv4Addr::from(ipcp.dns)),
        })
    }

    /// Starts the link, as the lower layer being up and LCP being told to open.
    pub fn open(&mut self, now: u64, out: Out<'_>) {
        self.failure = None;
        self.phase = Phase::Establish;
        let changes = self.lcp.run(Event::Open, now, None, out);
        self.lcp_changed(changes, now, out);
        let changes = self.lcp.run(Event::Up, now, None, out);
        self.lcp_changed(changes, now, out);
    }

    /// Ends the link politely.
    pub fn close(&mut self, now: u64, out: Out<'_>) {
        let changes = self.lcp.run(Event::Close, now, None, out);
        self.lcp_changed(changes, now, out);
    }

    /// The line's gone, as when a modem hangs up: nothing more can be sent.
    pub fn lower_down(&mut self, now: u64, out: Out<'_>) {
        let changes = self.lcp.run(Event::Down, now, None, out);
        self.lcp_changed(changes, now, out);
    }

    /// When [`Self::poll`] next has something to do.
    pub fn next_deadline(&self) -> Option<u64> {
        let auth = match self.auth {
            AuthState::PapSent { at, .. } => Some(at),
            _ => None,
        };
        [self.lcp.fsm.deadline(), self.ipcp.fsm.deadline(), auth, self.echo_at]
            .into_iter()
            .flatten()
            .min()
    }

    /// Restart timers, PAP's retries and echoes.
    pub fn poll(&mut self, now: u64, out: Out<'_>) {
        let changes = self.lcp.poll(now, out);
        self.lcp_changed(changes, now, out);
        let changes = self.ipcp.poll(now, out);
        self.ipcp_changed(changes);
        if let AuthState::PapSent { at, tries, .. } = self.auth
            && now >= at
        {
            if tries >= AUTH_TRIES {
                self.fail(Failure::Authentication, now, out);
            } else {
                self.send_pap(now, tries + 1, out);
            }
        }
        if let Some(at) = self.echo_at
            && now >= at
        {
            if self.echo_unanswered >= self.config.echo_failures {
                self.fail(Failure::Echo, now, out);
                return;
            }
            self.echo_unanswered += 1;
            self.echo_id = self.echo_id.wrapping_add(1);
            let mut w = Writer::new(ECHO_REQUEST, self.echo_id);
            w.bytes(&self.lcp.options.magic.to_be_bytes());
            out(PROTOCOL_LCP, w.finish());
            self.echo_at = Some(now + self.config.echo_interval_ms);
        }
    }

    fn fail(&mut self, why: Failure, now: u64, out: Out<'_>) {
        self.close(now, out);
        self.failure = Some(why);
    }

    /// A frame that [`hdlc::Decoder`] found. Returns the IPv4 packet in it, if that's what it is and IPCP's open.
    pub fn input<'f>(&mut self, frame: &'f [u8], now: u64, out: Out<'_>) -> Option<&'f [u8]> {
        let Some((protocol, information)) = hdlc::parse(frame) else {
            self.stats.malformed += 1;
            return None;
        };
        match protocol {
            PROTOCOL_LCP => self.input_lcp(information, now, out),
            // Nothing but LCP before LCP's open, RFC 1661 §3.2 says.
            _ if !self.lcp.fsm.is_opened() => {}
            PROTOCOL_PAP => self.input_pap(information, now, out),
            PROTOCOL_CHAP => self.input_chap(information, now, out),
            PROTOCOL_IPCP if self.phase == Phase::Network => {
                let Some(p) = packet(information) else {
                    self.stats.malformed += 1;
                    return None;
                };
                match self.ipcp.input(&p, now, out) {
                    Some(changes) => self.ipcp_changed(changes),
                    None => {
                        let changes = self.ipcp.run(Event::Ruc, now, Some(&p), out);
                        self.ipcp_changed(changes);
                    }
                }
            }
            PROTOCOL_IPV4 if self.ipcp.fsm.is_opened() => {
                self.stats.ip_in += 1;
                return Some(information);
            }
            // A protocol for a phase that hasn't come yet is dropped quietly; one this end has none of at all,
            // or IPv4 before IPCP's open, is a Protocol-Reject.
            PROTOCOL_IPCP | PROTOCOL_IPV4 => {}
            _ => {
                self.stats.protocol_rejects_sent += 1;
                let id = self.lcp.id();
                let mut w = Writer::new(PROTOCOL_REJECT, id);
                w.bytes(&protocol.to_be_bytes());
                let room = usize::from(self.peer_mru()).saturating_sub(6);
                w.bytes(&information[..information.len().min(room)]);
                out(PROTOCOL_LCP, w.finish());
            }
        }
        None
    }

    fn input_lcp(&mut self, information: &[u8], now: u64, out: Out<'_>) {
        let Some(p) = packet(information) else {
            self.stats.malformed += 1;
            return;
        };
        if let Some(changes) = self.lcp.input(&p, now, out) {
            self.lcp_changed(changes, now, out);
            return;
        }
        let opened = self.lcp.fsm.is_opened();
        match p.code {
            ECHO_REQUEST if opened => {
                let mut w = Writer::new(ECHO_REPLY, p.id);
                w.bytes(&self.lcp.options.magic.to_be_bytes());
                w.bytes(p.data.get(4..).unwrap_or(&[]));
                out(PROTOCOL_LCP, w.finish());
            }
            ECHO_REPLY if opened => {
                // Its magic number has to be the other end's, or this is talking to itself.
                let magic = p.data.get(..4).map(|m| u32::from_be_bytes([m[0], m[1], m[2], m[3]]));
                if p.id == self.echo_id && magic != Some(self.lcp.options.magic) {
                    self.stats.echo_replies += 1;
                    self.echo_unanswered = 0;
                }
            }
            ECHO_REQUEST | ECHO_REPLY | DISCARD_REQUEST => {}
            PROTOCOL_REJECT => {
                let rejected = p.data.get(..2).map(|b| u16::from_be_bytes([b[0], b[1]]));
                if rejected == Some(PROTOCOL_IPCP) {
                    let changes = self.ipcp.run(Event::RxjBad, now, None, out);
                    self.ipcp_changed(changes);
                } else if rejected == Some(PROTOCOL_LCP) {
                    let changes = self.lcp.run(Event::RxjBad, now, None, out);
                    self.lcp_changed(changes, now, out);
                }
            }
            _ => {
                let changes = self.lcp.run(Event::Ruc, now, Some(&p), out);
                self.lcp_changed(changes, now, out);
            }
        }
    }

    fn lcp_changed(&mut self, changes: Changes, now: u64, out: Out<'_>) {
        if changes.down {
            let ipcp = self.ipcp.run(Event::Down, now, None, out);
            self.ipcp_changed(ipcp);
            self.rx_accm = hdlc::DEFAULT_ACCM;
            self.echo_at = None;
            self.auth = AuthState::Idle;
            self.phase = if self.lcp.fsm.state() == fsm::State::Closing || self.lcp.fsm.state() == fsm::State::Stopping
            {
                Phase::Terminate
            } else {
                Phase::Establish
            };
        }
        if changes.finished {
            if self.failure.is_none() && self.phase != Phase::Terminate {
                self.failure = Some(Failure::Negotiation);
            }
            self.phase = Phase::Dead;
        }
        if changes.up {
            let lcp = &self.lcp.options;
            self.rx_accm = if lcp.ask_accm { lcp.accm } else { hdlc::DEFAULT_ACCM };
            self.echo_unanswered = 0;
            self.echo_at = (self.config.echo_interval_ms > 0).then(|| now + self.config.echo_interval_ms);
            match self.lcp.options.auth {
                Auth::None => self.network(now, out),
                Auth::Pap => {
                    self.phase = Phase::Authenticate;
                    self.send_pap(now, 1, out);
                }
                Auth::ChapMd5 => {
                    self.phase = Phase::Authenticate;
                    self.auth = AuthState::Chap;
                }
            }
        }
        // A Terminate-Request from the other end leaves LCP Stopping, then Stopped: that's its ending of it.
        if changes.down && self.failure.is_none() && self.lcp.fsm.state() == fsm::State::Stopping {
            self.failure = Some(Failure::Terminated);
        }
    }

    fn ipcp_changed(&mut self, changes: Changes) {
        // IPCP's up and down are what `ipv4` says; there's nothing else above it to tell.
        let _ = changes;
    }

    fn network(&mut self, now: u64, out: Out<'_>) {
        self.phase = Phase::Network;
        self.auth = AuthState::Done;
        let changes = self.ipcp.run(Event::Open, now, None, out);
        self.ipcp_changed(changes);
        let changes = self.ipcp.run(Event::Up, now, None, out);
        self.ipcp_changed(changes);
    }

    fn send_pap(&mut self, now: u64, tries: u8, out: Out<'_>) {
        self.auth_id = self.auth_id.wrapping_add(1);
        let mut w = Writer::new(1, self.auth_id);
        let user = &self.config.user[..self.config.user.len().min(255)];
        let password = &self.config.password[..self.config.password.len().min(255)];
        w.bytes(&[user.len() as u8]);
        w.bytes(user);
        w.bytes(&[password.len() as u8]);
        w.bytes(password);
        out(PROTOCOL_PAP, w.finish());
        self.auth = AuthState::PapSent {
            id: self.auth_id,
            at: now + AUTH_RESTART_MS,
            tries,
        };
    }

    fn input_pap(&mut self, information: &[u8], now: u64, out: Out<'_>) {
        let Some(p) = packet(information) else {
            self.stats.malformed += 1;
            return;
        };
        let AuthState::PapSent { id, .. } = self.auth else {
            return;
        };
        if p.id != id {
            return;
        }
        match p.code {
            2 => self.network(now, out),
            3 => self.fail(Failure::Authentication, now, out),
            _ => {}
        }
    }

    fn input_chap(&mut self, information: &[u8], now: u64, out: Out<'_>) {
        let Some(p) = packet(information) else {
            self.stats.malformed += 1;
            return;
        };
        if !matches!(self.auth, AuthState::Chap | AuthState::Done) || self.lcp.options.auth != Auth::ChapMd5 {
            return;
        }
        match p.code {
            // A challenge, at the start or again later: the response is MD5 of the identifier, secret and challenge.
            1 => {
                let Some((&size, rest)) = p.data.split_first() else {
                    return;
                };
                let Some(challenge) = rest.get(..usize::from(size)) else {
                    self.stats.malformed += 1;
                    return;
                };
                let digest = md5::md5(&[&[p.id], self.config.password, challenge]);
                let mut w = Writer::new(2, p.id);
                w.bytes(&[16]);
                w.bytes(&digest);
                w.bytes(self.config.user);
                out(PROTOCOL_CHAP, w.finish());
                self.auth_id = p.id;
            }
            3 if p.id == self.auth_id && self.auth == AuthState::Chap => self.network(now, out),
            4 if p.id == self.auth_id => self.fail(Failure::Authentication, now, out),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
