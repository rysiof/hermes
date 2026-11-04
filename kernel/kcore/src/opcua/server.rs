//! A server's side of one connection: UA TCP's Hello and Acknowledge, a secure channel with SecurityPolicy
//! None, one anonymous session, and the services of Part 4 that a Micro Embedded Device's server has, with
//! subscriptions to data changes.
//!
//! Every message is one chunk: a client is told so in the Acknowledge, by a MaxChunkCount of 1 and buffers of
//! [`BUFFER`] bytes. `receive` takes one whole message and writes what goes back; Publish requests wait, and
//! `poll` answers them when a subscription has something to say or it's time for a keep-alive.

use super::binary::{DateTime, Identifier, NodeId, Reader, Value, Writer};
use super::ids::{self, *};
use super::space::{AddressSpace, Computed, Content, Handle, NodeClass};
use super::status::{self, StatusCode};

/// The most a message can be, either way.
pub const BUFFER: usize = 8192;
/// Hundreds of nanoseconds in a millisecond, as DateTime counts.
const TICKS_PER_MS: i64 = 10_000;
const SUBSCRIPTIONS: usize = 2;
const ITEMS: usize = 8;
const PUBLISH_QUEUE: usize = 4;
const UNACKED: usize = 8;
const ACKS: usize = 8;
const MAX_REFERENCES: usize = 32;
const MAX_OPERATIONS: usize = 64;
const NONCE: usize = 32;
const ANONYMOUS: &str = "anonymous";

/// What the server says of itself.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Where clients reach it, as `opc.tcp://host:port`.
    pub endpoint_url: &'static str,
    pub application_name: &'static str,
    pub product_uri: &'static str,
    pub manufacturer: &'static str,
    pub software_version: &'static str,
}

/// Something a client did, for the application to hear of once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    SessionActivated,
    /// By the client, by the connection going, or by its timing out.
    SessionClosed,
    /// Monitored items were added to a subscription, which now has this many.
    Subscribed {
        subscription: u32,
        items: usize,
    },
    Unsubscribed {
        subscription: u32,
    },
    /// A client wrote a variable's value.
    Written(Handle),
}

const EVENTS: usize = 16;

/// What `receive` decided.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// Send this many bytes of `out`.
    Reply(usize),
    /// Send this many, which may be none, and close the connection.
    Close(usize),
    /// Nothing to send now.
    Nothing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Channel {
    /// Nothing yet: Hello comes first.
    New,
    Hello,
    Open {
        id: u32,
        token: u32,
        previous: u32,
    },
}

#[derive(Clone, Copy)]
struct Continuation {
    id: u32,
    node: usize,
    offset: usize,
    filter: Filter,
    max: usize,
}

#[derive(Clone, Copy)]
struct Session {
    token: [u8; 16],
    activated: bool,
    timeout_ms: f64,
    last_used: DateTime,
    continuation: Option<Continuation>,
}

#[derive(Clone, Copy)]
struct Item {
    id: u32,
    handle: u32,
    node: usize,
    reporting: bool,
    /// What it last told the client, for whether it's changed.
    last: Option<Sample>,
    pending: bool,
}

/// A value sampled, as compared and as sent.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Sample {
    Stored(super::space::Stored),
    Time(DateTime),
    Int32(i32),
    Byte(u8),
}

#[derive(Clone, Copy)]
struct Subscription {
    id: u32,
    interval_ms: f64,
    lifetime: u32,
    keepalive: u32,
    max_notifications: u32,
    enabled: bool,
    next_due: DateTime,
    since_publish: u32,
    since_request: u32,
    sequence: u32,
    unacked: [u32; UNACKED],
    timestamps: u32,
    items: [Option<Item>; ITEMS],
}

#[derive(Clone, Copy)]
struct PendingPublish {
    request_id: u32,
    handle: u32,
    acks: [StatusCode; ACKS],
    ack_count: usize,
}

/// One connection's server, over an address space of `N` nodes.
pub struct Server<const N: usize> {
    pub space: AddressSpace<N>,
    config: Config,
    channel: Channel,
    send_sequence: u32,
    session: Option<Session>,
    subscriptions: [Option<Subscription>; SUBSCRIPTIONS],
    publishes: [Option<PendingPublish>; PUBLISH_QUEUE],
    random: u64,
    start_time: DateTime,
    next_id: u32,
    events: [Option<Event>; EVENTS],
}

/// Which references a browse wants.
#[derive(Clone, Copy)]
struct Filter {
    /// 0 forward, 1 inverse, 2 both.
    direction: u32,
    kind: Option<u32>,
    subtypes: bool,
    class_mask: u32,
}

/// One reference from a node.
#[derive(Clone, Copy)]
enum Reference {
    Child(usize),
    Parent(usize),
    TypeDefinition(u32),
}

/// What an attribute reads as.
enum Out<'a> {
    Scalar(Value<'a>),
    NodeId(NodeId<'a>),
    QualifiedName(u16, &'a str),
    LocalizedText(Option<&'a str>),
    StringArray(&'a [&'a str]),
    UInt32Array(&'a [u32]),
    ServerStatus,
}

impl<const N: usize> Server<N> {
    pub fn new(space: AddressSpace<N>, config: Config, now: DateTime, seed: u64) -> Self {
        let mut server = Self::idle(config);
        server.space = space;
        server.start(now, seed);
        server
    }

    /// A server with nothing in its address space, for a static to start as: [`AddressSpace::reset`] its space,
    /// then [`Server::start`] it.
    pub const fn idle(config: Config) -> Self {
        Self {
            space: AddressSpace::empty(),
            config,
            channel: Channel::New,
            send_sequence: 0,
            session: None,
            subscriptions: [None; SUBSCRIPTIONS],
            publishes: [None; PUBLISH_QUEUE],
            random: 1,
            start_time: 0,
            next_id: 1,
            events: [None; EVENTS],
        }
    }

    /// Starts afresh at `now`, with what's in the address space and nothing else.
    pub fn start(&mut self, now: DateTime, seed: u64) {
        self.channel = Channel::New;
        self.send_sequence = 0;
        self.session = None;
        self.subscriptions = [None; SUBSCRIPTIONS];
        self.publishes = [None; PUBLISH_QUEUE];
        self.random = seed | 1;
        self.start_time = now;
        self.next_id = 1;
        self.events = [None; EVENTS];
    }

    pub fn set_config(&mut self, config: Config) {
        self.config = config;
    }

    /// The oldest thing a client's done that hasn't been asked for. If nobody asks, the newest are lost.
    pub fn take_event(&mut self) -> Option<Event> {
        let event = self.events[0].take();
        self.events.rotate_left(1);
        event
    }

    fn note(&mut self, event: Event) {
        if let Some(slot) = self.events.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(event);
        }
    }

    fn end_session(&mut self) {
        if self.session.take().is_some_and(|s| s.activated) {
            self.note(Event::SessionClosed);
        }
        let ids = self.subscriptions.map(|s| s.map(|s| s.id));
        for subscription in ids.into_iter().flatten() {
            self.note(Event::Unsubscribed { subscription });
        }
        self.subscriptions = [None; SUBSCRIPTIONS];
        self.publishes = [None; PUBLISH_QUEUE];
    }

    /// Not cryptographic, which with SecurityPolicy None nothing here needs to be: xorshift64*.
    fn random_u64(&mut self) -> u64 {
        self.random ^= self.random >> 12;
        self.random ^= self.random << 25;
        self.random ^= self.random >> 27;
        self.random.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn random_bytes(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            let word = self.random_u64().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }

    fn fresh_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    /// The connection's gone. Its session and subscriptions go with it, as the channel they're on is.
    pub fn disconnected(&mut self) {
        self.channel = Channel::New;
        self.end_session();
    }

    pub fn has_session(&self) -> bool {
        self.session.is_some_and(|s| s.activated)
    }

    /// How many subscriptions there are, and monitored items in them.
    pub fn subscription_count(&self) -> (usize, usize) {
        let subscriptions = self.subscriptions.iter().flatten();
        let items = subscriptions.clone().map(|s| s.items.iter().flatten().count()).sum();
        (subscriptions.count(), items)
    }

    // Messages.

    /// Takes one whole message, from its header on, and writes the answer, if there is one, to `out`, which has
    /// room for [`BUFFER`] bytes.
    pub fn receive(&mut self, now: DateTime, message: &[u8], out: &mut [u8]) -> Outcome {
        let declared = message
            .get(4..8)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
        if declared != Some(message.len()) || message.len() > BUFFER {
            return Outcome::Close(self.error(out, status::BAD_TCP_MESSAGE_TOO_LARGE, "bad length"));
        }
        match message[3] {
            b'F' => {}
            // An abandoned message is ignored; one of several chunks isn't possible, as Acknowledge said.
            b'A' => return Outcome::Nothing,
            _ => return Outcome::Close(self.error(out, status::BAD_TCP_MESSAGE_TOO_LARGE, "one chunk only")),
        }
        let result = match (&message[..3], self.channel) {
            (b"HEL", Channel::New) => self.hello(&message[8..], out),
            (b"OPN", Channel::Hello | Channel::Open { .. }) => self.open(now, message, out),
            (b"MSG", Channel::Open { .. }) => self.message(now, message, out),
            (b"CLO", Channel::Open { .. }) => {
                self.disconnected();
                return Outcome::Close(0);
            }
            _ => Err(status::BAD_TCP_MESSAGE_TYPE_INVALID),
        };
        match result {
            Ok(Some(length)) => Outcome::Reply(length),
            Ok(None) => Outcome::Nothing,
            Err(code) => Outcome::Close(self.error(out, code, "")),
        }
    }

    fn error(&self, out: &mut [u8], code: StatusCode, reason: &str) -> usize {
        let mut w = Writer::new(out);
        w.bytes(b"ERRF");
        w.u32(0);
        w.u32(code);
        w.string(reason);
        let length = w.position();
        w.patch_u32(4, length as u32);
        length
    }

    fn hello(&mut self, body: &[u8], out: &mut [u8]) -> Result<Option<usize>, StatusCode> {
        let mut r = Reader::new(body);
        let _version = r.u32()?;
        let client_receive = r.u32()?;
        let client_send = r.u32()?;
        let _max_message = r.u32()?;
        let _max_chunks = r.u32()?;
        let url = r.string()?;
        if url.is_some_and(|u| u.len() > 4096) || client_receive < 8192 || client_send < 8192 {
            return Err(status::BAD_TCP_MESSAGE_TOO_LARGE);
        }
        let mut w = Writer::new(out);
        w.bytes(b"ACKF");
        w.u32(28);
        w.u32(0);
        w.u32(BUFFER as u32);
        w.u32((BUFFER as u32).min(client_receive));
        w.u32(BUFFER as u32);
        w.u32(1);
        self.channel = Channel::Hello;
        Ok(Some(w.position()))
    }

    fn open(&mut self, now: DateTime, message: &[u8], out: &mut [u8]) -> Result<Option<usize>, StatusCode> {
        let mut r = Reader::new(&message[8..]);
        let channel_id = r.u32()?;
        let policy = r.string()?;
        let _certificate = r.byte_string()?;
        let _thumbprint = r.byte_string()?;
        let _sequence = r.u32()?;
        let request_id = r.u32()?;
        if r.node_id()?.ns0() != Some(OPEN_SECURE_CHANNEL_REQUEST) {
            return Err(status::BAD_DECODING_ERROR);
        }
        let handle = self.request_header(&mut r)?.0;
        let _client_version = r.u32()?;
        let renew = match r.u32()? {
            0 => false,
            1 => true,
            _ => return Err(status::BAD_DECODING_ERROR),
        };
        let mode = r.u32()?;
        let _nonce = r.byte_string()?;
        let lifetime = r.u32()?;
        if policy != Some(SECURITY_POLICY_NONE) {
            return Err(status::BAD_SECURITY_POLICY_REJECTED);
        }
        if mode != 1 {
            return Err(status::BAD_SECURITY_MODE_REJECTED);
        }
        let (id, token) = match (self.channel, renew) {
            (Channel::Hello, false) => (self.random_u64() as u32 | 1, 1),
            (Channel::Open { id, token, .. }, true) if channel_id == id => (id, token.wrapping_add(1)),
            _ => return Err(status::BAD_SECURE_CHANNEL_ID_INVALID),
        };
        let previous = match self.channel {
            Channel::Open { token, .. } => token,
            _ => token,
        };
        self.channel = Channel::Open { id, token, previous };
        let mut w = Writer::new(out);
        w.bytes(b"OPNF");
        w.u32(0);
        w.u32(id);
        w.string(SECURITY_POLICY_NONE);
        w.byte_string(None);
        w.byte_string(None);
        self.send_sequence = self.send_sequence.wrapping_add(1);
        w.u32(self.send_sequence);
        w.u32(request_id);
        w.node_id(&NodeId::numeric(0, OPEN_SECURE_CHANNEL_RESPONSE));
        self.response_header(&mut w, now, handle, status::GOOD);
        w.u32(0);
        w.u32(id);
        w.u32(token);
        w.i64(now);
        // Ten minutes at most, an hour if asked, as the client renews well before it's out.
        w.u32(lifetime.clamp(10_000, 3_600_000));
        w.byte_string(Some(&[]));
        Ok(Some(finish(&mut w)))
    }

    fn request_header<'a>(&self, r: &mut Reader<'a>) -> Result<(u32, NodeId<'a>), StatusCode> {
        let token = r.node_id()?;
        let _timestamp = r.i64()?;
        let handle = r.u32()?;
        let _diagnostics = r.u32()?;
        let _audit = r.string()?;
        let _timeout = r.u32()?;
        let _additional = r.extension_object()?;
        Ok((handle, token))
    }

    fn response_header(&self, w: &mut Writer<'_>, now: DateTime, handle: u32, result: StatusCode) {
        w.i64(now);
        w.u32(handle);
        w.u32(result);
        w.u8(0);
        w.i32(0);
        w.null_extension_object();
    }

    /// The start of a MSG with a response of type `response` in it, to the request `request_id`.
    fn begin(&mut self, w: &mut Writer<'_>, request_id: u32, response: u32) {
        let Channel::Open { id, token, .. } = self.channel else {
            return;
        };
        w.bytes(b"MSGF");
        w.u32(0);
        w.u32(id);
        w.u32(token);
        self.send_sequence = self.send_sequence.wrapping_add(1);
        w.u32(self.send_sequence);
        w.u32(request_id);
        w.node_id(&NodeId::numeric(0, response));
    }

    fn fault(&mut self, out: &mut [u8], now: DateTime, request_id: u32, handle: u32, code: StatusCode) -> usize {
        let mut w = Writer::new(out);
        self.begin(&mut w, request_id, SERVICE_FAULT);
        self.response_header(&mut w, now, handle, code);
        finish(&mut w)
    }

    fn message(&mut self, now: DateTime, message: &[u8], out: &mut [u8]) -> Result<Option<usize>, StatusCode> {
        let Channel::Open { id, token, previous } = self.channel else {
            return Err(status::BAD_SECURE_CHANNEL_ID_INVALID);
        };
        let mut r = Reader::new(&message[8..]);
        if r.u32()? != id {
            return Err(status::BAD_SECURE_CHANNEL_ID_INVALID);
        }
        let used = r.u32()?;
        if used != token && used != previous {
            return Err(status::BAD_SECURE_CHANNEL_ID_INVALID);
        }
        let _sequence = r.u32()?;
        let request_id = r.u32()?;
        let Some(kind) = r.node_id()?.ns0() else {
            return Err(status::BAD_DECODING_ERROR);
        };
        let (handle, auth) = match self.request_header(&mut r) {
            Ok(header) => header,
            Err(code) => return Ok(Some(self.fault(out, now, request_id, 0, code))),
        };
        // Everything but these needs a session that's been activated, and its token.
        let open = matches!(
            kind,
            GET_ENDPOINTS_REQUEST | FIND_SERVERS_REQUEST | CREATE_SESSION_REQUEST
        );
        if !open {
            let session = self
                .session
                .filter(|s| matches!(auth.id, Identifier::Opaque(t) if t == s.token));
            match session {
                None => {
                    return Ok(Some(self.fault(
                        out,
                        now,
                        request_id,
                        handle,
                        status::BAD_SESSION_ID_INVALID,
                    )));
                }
                Some(s) if !s.activated && kind != ACTIVATE_SESSION_REQUEST => {
                    return Ok(Some(self.fault(
                        out,
                        now,
                        request_id,
                        handle,
                        status::BAD_SESSION_NOT_ACTIVATED,
                    )));
                }
                Some(_) => {}
            }
            if let Some(session) = &mut self.session {
                session.last_used = now;
            }
        }
        let mut w = Writer::new(out);
        let result = self.service(now, kind, request_id, handle, &mut r, &mut w);
        match result {
            Ok(true) if !w.full() => Ok(Some(finish(&mut w))),
            Ok(true) => Ok(Some(self.fault(
                out,
                now,
                request_id,
                handle,
                status::BAD_RESPONSE_TOO_LARGE,
            ))),
            Ok(false) => Ok(None),
            Err(code) => Ok(Some(self.fault(out, now, request_id, handle, code))),
        }
    }

    /// Answers one request into `w`. `Ok(false)` is a Publish that waits.
    fn service(
        &mut self,
        now: DateTime,
        kind: u32,
        request_id: u32,
        handle: u32,
        r: &mut Reader<'_>,
        w: &mut Writer<'_>,
    ) -> Result<bool, StatusCode> {
        macro_rules! respond {
            ($response:expr) => {{
                self.begin(w, request_id, $response);
                self.response_header(w, now, handle, status::GOOD);
            }};
        }
        match kind {
            GET_ENDPOINTS_REQUEST => {
                let _url = r.string()?;
                respond!(GET_ENDPOINTS_RESPONSE);
                w.i32(1);
                self.write_endpoint(w);
            }
            FIND_SERVERS_REQUEST => {
                respond!(FIND_SERVERS_RESPONSE);
                w.i32(1);
                self.write_application(w);
            }
            CREATE_SESSION_REQUEST => {
                skip_application(r)?;
                let _server_uri = r.string()?;
                let _endpoint = r.string()?;
                let _name = r.string()?;
                let _nonce = r.byte_string()?;
                let _certificate = r.byte_string()?;
                let timeout = r.f64()?;
                let _max_response = r.u32()?;
                if self.session.is_some_and(|s| s.activated) {
                    return Err(status::BAD_TOO_MANY_SESSIONS);
                }
                let mut token = [0; 16];
                self.random_bytes(&mut token);
                let id = self.fresh_id();
                let timeout_ms = if timeout.is_nan() {
                    60_000.0
                } else {
                    timeout.clamp(10_000.0, 3_600_000.0)
                };
                self.session = Some(Session {
                    token,
                    activated: false,
                    timeout_ms,
                    last_used: now,
                    continuation: None,
                });
                let mut nonce = [0; NONCE];
                self.random_bytes(&mut nonce);
                respond!(CREATE_SESSION_RESPONSE);
                w.node_id(&NodeId::numeric(1, id));
                w.node_id(&NodeId {
                    ns: 0,
                    id: Identifier::Opaque(&token),
                });
                w.f64(timeout_ms);
                w.byte_string(Some(&nonce));
                w.byte_string(None);
                w.i32(1);
                self.write_endpoint(w);
                w.i32(0);
                w.null_string();
                w.byte_string(None);
                w.u32(BUFFER as u32);
            }
            ACTIVATE_SESSION_REQUEST => {
                let _algorithm = r.string()?;
                let _signature = r.byte_string()?;
                let certificates = r.array_len()?;
                for _ in 0..certificates {
                    r.byte_string()?;
                    r.byte_string()?;
                }
                for _ in 0..r.array_len()? {
                    r.string()?;
                }
                let (token_type, body) = r.extension_object()?;
                let token = match (token_type.ns0(), body) {
                    // No token at all is anonymous, as Part 4 §5.6.3.2 allows.
                    (Some(0), None) => Ok(()),
                    (Some(ANONYMOUS_IDENTITY_TOKEN), Some(body)) => match Reader::new(body).string()? {
                        Some(ANONYMOUS) => Ok(()),
                        _ => Err(status::BAD_IDENTITY_TOKEN_INVALID),
                    },
                    _ => Err(status::BAD_IDENTITY_TOKEN_REJECTED),
                };
                token?;
                if let Some(session) = &mut self.session
                    && !session.activated
                {
                    session.activated = true;
                    self.note(Event::SessionActivated);
                }
                let mut nonce = [0; NONCE];
                self.random_bytes(&mut nonce);
                respond!(ACTIVATE_SESSION_RESPONSE);
                w.byte_string(Some(&nonce));
                w.i32(certificates as i32);
                for _ in 0..certificates {
                    w.u32(status::GOOD);
                }
                w.i32(0);
            }
            CLOSE_SESSION_REQUEST => {
                let _delete = r.bool()?;
                self.end_session();
                respond!(CLOSE_SESSION_RESPONSE);
            }
            BROWSE_REQUEST => {
                let _view = r.node_id()?;
                let _view_time = r.i64()?;
                let _view_version = r.u32()?;
                let max = r.u32()? as usize;
                let count = operations(r)?;
                respond!(BROWSE_RESPONSE);
                w.i32(count as i32);
                for _ in 0..count {
                    let node = r.node_id()?;
                    let direction = r.u32()?;
                    let kind = r.node_id()?;
                    let subtypes = r.bool()?;
                    let class_mask = r.u32()?;
                    let _result_mask = r.u32()?;
                    let filter = Filter {
                        direction,
                        kind: (!kind.is_null()).then(|| kind.ns0().unwrap_or(u32::MAX)),
                        subtypes,
                        class_mask,
                    };
                    self.browse_one(w, &node, filter, max);
                }
                w.i32(0);
            }
            BROWSE_NEXT_REQUEST => {
                let release = r.bool()?;
                let count = operations(r)?;
                respond!(BROWSE_NEXT_RESPONSE);
                w.i32(count as i32);
                for _ in 0..count {
                    let point = r.byte_string()?.unwrap_or(&[]);
                    let wanted =
                        (point.len() == 4).then(|| u32::from_le_bytes([point[0], point[1], point[2], point[3]]));
                    let continuation = self
                        .session
                        .and_then(|s| s.continuation)
                        .filter(|c| Some(c.id) == wanted);
                    match continuation {
                        None => {
                            w.u32(status::BAD_CONTINUATION_POINT_INVALID);
                            w.byte_string(None);
                            w.i32(0);
                        }
                        Some(c) => {
                            if let Some(session) = &mut self.session {
                                session.continuation = None;
                            }
                            if release {
                                w.u32(status::GOOD);
                                w.byte_string(None);
                                w.i32(0);
                            } else {
                                self.write_references(w, c.node, c.filter, c.offset, c.max);
                            }
                        }
                    }
                }
                w.i32(0);
            }
            TRANSLATE_BROWSE_PATHS_REQUEST => {
                let count = operations(r)?;
                respond!(TRANSLATE_BROWSE_PATHS_RESPONSE);
                w.i32(count as i32);
                for _ in 0..count {
                    let start = r.node_id()?;
                    let elements = r.array_len()?;
                    let mut at = self.space.find(&start);
                    let mut code = if at.is_some() {
                        status::GOOD
                    } else {
                        status::BAD_NODE_ID_UNKNOWN
                    };
                    if elements == 0 && code == status::GOOD {
                        code = status::BAD_NOTHING_TO_DO;
                    }
                    for _ in 0..elements {
                        let kind = r.node_id()?;
                        let inverse = r.bool()?;
                        let subtypes = r.bool()?;
                        let (ns, name) = r.qualified_name()?;
                        if code != status::GOOD {
                            continue;
                        }
                        let filter = Filter {
                            direction: u32::from(inverse),
                            kind: (!kind.is_null()).then(|| kind.ns0().unwrap_or(u32::MAX)),
                            subtypes,
                            class_mask: 0,
                        };
                        let from = at.unwrap_or(0);
                        let next = self.references(from, filter).find_map(|reference| match reference {
                            Reference::Child(i) | Reference::Parent(i) => {
                                let node = self.space.node(i)?;
                                (node.name_ns == ns && node.name == name).then_some(i)
                            }
                            Reference::TypeDefinition(_) => None,
                        });
                        match next {
                            Some(i) => at = Some(i),
                            None => code = status::BAD_NO_MATCH,
                        }
                    }
                    w.u32(code);
                    match (code, at.and_then(|i| self.space.node(i))) {
                        (status::GOOD, Some(node)) => {
                            w.i32(1);
                            w.expanded_node_id(&node.node_id());
                            w.u32(u32::MAX);
                        }
                        _ => w.i32(0),
                    }
                }
                w.i32(0);
            }
            READ_REQUEST => {
                let _max_age = r.f64()?;
                let timestamps = r.u32()?;
                if timestamps > 3 {
                    return Err(status::BAD_TIMESTAMPS_TO_RETURN_INVALID);
                }
                let count = operations(r)?;
                respond!(READ_RESPONSE);
                w.i32(count as i32);
                for _ in 0..count {
                    let node = r.node_id()?;
                    let attribute = r.u32()?;
                    let range = r.string()?;
                    let _encoding = r.qualified_name()?;
                    let index = self.space.find(&node);
                    if range.is_some_and(|range| !range.is_empty()) {
                        write_status_value(w, status::BAD_INDEX_RANGE_INVALID);
                        continue;
                    }
                    match index {
                        None => write_status_value(w, status::BAD_NODE_ID_UNKNOWN),
                        Some(index) => self.write_attribute(w, now, index, attribute, timestamps),
                    }
                }
                w.i32(0);
            }
            WRITE_REQUEST => {
                let count = operations(r)?;
                respond!(WRITE_RESPONSE);
                w.i32(count as i32);
                for _ in 0..count {
                    let node = r.node_id()?;
                    let attribute = r.u32()?;
                    let range = r.string()?;
                    let value = r.data_value()?;
                    let code = match (self.space.find(&node), attribute, value) {
                        (None, _, _) => status::BAD_NODE_ID_UNKNOWN,
                        (Some(_), _, _) if range.is_some_and(|range| !range.is_empty()) => {
                            status::BAD_INDEX_RANGE_INVALID
                        }
                        (Some(_), ATTRIBUTE_VALUE, None) => status::BAD_TYPE_MISMATCH,
                        (Some(index), ATTRIBUTE_VALUE, Some(value)) => {
                            let code = self.space.write(index, &value, now);
                            if code == status::GOOD {
                                self.note(Event::Written(Handle(index)));
                            }
                            code
                        }
                        (Some(_), 1..=27, _) => status::BAD_NOT_WRITABLE,
                        (Some(_), _, _) => status::BAD_ATTRIBUTE_ID_INVALID,
                    };
                    w.u32(code);
                }
                w.i32(0);
            }
            CREATE_SUBSCRIPTION_REQUEST => {
                let interval = r.f64()?;
                let lifetime = r.u32()?;
                let keepalive = r.u32()?;
                let max_notifications = r.u32()?;
                let enabled = r.bool()?;
                let _priority = r.u8()?;
                let Some(slot) = self.subscriptions.iter().position(Option::is_none) else {
                    return Err(status::BAD_TOO_MANY_SUBSCRIPTIONS);
                };
                let id = self.fresh_id();
                let mut subscription = Subscription {
                    id,
                    interval_ms: 0.0,
                    lifetime: 0,
                    keepalive: 0,
                    max_notifications: 0,
                    enabled,
                    next_due: 0,
                    since_publish: 0,
                    since_request: 0,
                    sequence: 1,
                    unacked: [0; UNACKED],
                    timestamps: 2,
                    items: [None; ITEMS],
                };
                revise(&mut subscription, interval, lifetime, keepalive, max_notifications);
                subscription.next_due = now + (subscription.interval_ms as i64) * TICKS_PER_MS;
                self.subscriptions[slot] = Some(subscription);
                respond!(CREATE_SUBSCRIPTION_RESPONSE);
                w.u32(id);
                w.f64(subscription.interval_ms);
                w.u32(subscription.lifetime);
                w.u32(subscription.keepalive);
            }
            MODIFY_SUBSCRIPTION_REQUEST => {
                let id = r.u32()?;
                let interval = r.f64()?;
                let lifetime = r.u32()?;
                let keepalive = r.u32()?;
                let max_notifications = r.u32()?;
                let _priority = r.u8()?;
                let subscription = self.subscription(id).ok_or(status::BAD_SUBSCRIPTION_ID_INVALID)?;
                revise(subscription, interval, lifetime, keepalive, max_notifications);
                let revised = *subscription;
                respond!(MODIFY_SUBSCRIPTION_RESPONSE);
                w.f64(revised.interval_ms);
                w.u32(revised.lifetime);
                w.u32(revised.keepalive);
            }
            SET_PUBLISHING_MODE_REQUEST => {
                let enabled = r.bool()?;
                let count = operations(r)?;
                respond!(SET_PUBLISHING_MODE_RESPONSE);
                w.i32(count as i32);
                for _ in 0..count {
                    let id = r.u32()?;
                    match self.subscription(id) {
                        Some(subscription) => {
                            subscription.enabled = enabled;
                            w.u32(status::GOOD);
                        }
                        None => w.u32(status::BAD_SUBSCRIPTION_ID_INVALID),
                    }
                }
                w.i32(0);
            }
            DELETE_SUBSCRIPTIONS_REQUEST => {
                let count = operations(r)?;
                respond!(DELETE_SUBSCRIPTIONS_RESPONSE);
                w.i32(count as i32);
                for _ in 0..count {
                    let id = r.u32()?;
                    let slot = self.subscriptions.iter_mut().find(|s| s.is_some_and(|s| s.id == id));
                    match slot {
                        Some(slot) => {
                            *slot = None;
                            w.u32(status::GOOD);
                            self.note(Event::Unsubscribed { subscription: id });
                        }
                        None => w.u32(status::BAD_SUBSCRIPTION_ID_INVALID),
                    }
                }
                w.i32(0);
                if self.subscriptions.iter().all(Option::is_none) {
                    // Publish requests waiting for a subscription that's gone are answered when one comes, or
                    // never: forget them, as a client will send more.
                    self.publishes = [None; PUBLISH_QUEUE];
                }
            }
            CREATE_MONITORED_ITEMS_REQUEST => {
                let id = r.u32()?;
                let timestamps = r.u32()?;
                if timestamps > 3 {
                    return Err(status::BAD_TIMESTAMPS_TO_RETURN_INVALID);
                }
                let count = operations(r)?;
                let Some(at) = self.subscriptions.iter().position(|s| s.is_some_and(|s| s.id == id)) else {
                    return Err(status::BAD_SUBSCRIPTION_ID_INVALID);
                };
                respond!(CREATE_MONITORED_ITEMS_RESPONSE);
                w.i32(count as i32);
                for _ in 0..count {
                    let node = r.node_id()?;
                    let attribute = r.u32()?;
                    let _range = r.string()?;
                    let _encoding = r.qualified_name()?;
                    let mode = r.u32()?;
                    let client_handle = r.u32()?;
                    let _sampling = r.f64()?;
                    let (filter, filter_body) = r.extension_object()?;
                    let _queue = r.u32()?;
                    let _discard = r.bool()?;
                    let index = self.space.find(&node);
                    let interval = self.subscriptions[at].map_or(0.0, |s| s.interval_ms);
                    let code = match index.and_then(|i| self.space.node(i)) {
                        None => status::BAD_NODE_ID_UNKNOWN,
                        Some(_) if attribute != ATTRIBUTE_VALUE => status::BAD_ATTRIBUTE_ID_INVALID,
                        Some(n) if n.class != NodeClass::Variable => status::BAD_ATTRIBUTE_ID_INVALID,
                        Some(_) if mode > 2 => status::BAD_MONITORING_MODE_INVALID,
                        Some(_) if !filter_supported(filter.ns0(), filter_body) => FILTER_UNSUPPORTED,
                        Some(_) => status::GOOD,
                    };
                    let mut item_id = 0;
                    let mut code = code;
                    if code == status::GOOD {
                        item_id = self.fresh_id();
                        let subscription = self.subscriptions[at].as_mut().ok_or(status::BAD_INTERNAL_ERROR)?;
                        subscription.timestamps = timestamps;
                        match subscription.items.iter_mut().find(|i| i.is_none()) {
                            Some(slot) => {
                                *slot = Some(Item {
                                    id: item_id,
                                    handle: client_handle,
                                    node: index.unwrap_or(0),
                                    reporting: mode == 2,
                                    last: None,
                                    pending: false,
                                })
                            }
                            None => code = status::BAD_TOO_MANY_MONITORED_ITEMS,
                        }
                    }
                    w.u32(code);
                    w.u32(if code == status::GOOD { item_id } else { 0 });
                    w.f64(interval);
                    w.u32(1);
                    w.null_extension_object();
                }
                w.i32(0);
                let items = self.subscriptions[at].map_or(0, |s| s.items.iter().flatten().count());
                self.note(Event::Subscribed {
                    subscription: id,
                    items,
                });
            }
            DELETE_MONITORED_ITEMS_REQUEST => {
                let id = r.u32()?;
                let count = operations(r)?;
                let subscription = self.subscription(id).ok_or(status::BAD_SUBSCRIPTION_ID_INVALID)?;
                let mut results = [status::GOOD; MAX_OPERATIONS];
                for result in results.iter_mut().take(count) {
                    let item = r.u32()?;
                    match subscription.items.iter_mut().find(|i| i.is_some_and(|i| i.id == item)) {
                        Some(slot) => *slot = None,
                        None => *result = status::BAD_MONITORED_ITEM_ID_INVALID,
                    }
                }
                respond!(DELETE_MONITORED_ITEMS_RESPONSE);
                w.i32(count as i32);
                for result in &results[..count] {
                    w.u32(*result);
                }
                w.i32(0);
            }
            PUBLISH_REQUEST => {
                if self.subscriptions.iter().all(Option::is_none) {
                    return Err(status::BAD_NO_SUBSCRIPTION);
                }
                let mut pending = PendingPublish {
                    request_id,
                    handle,
                    acks: [status::GOOD; ACKS],
                    ack_count: 0,
                };
                let count = r.array_len()?;
                for _ in 0..count {
                    let id = r.u32()?;
                    let sequence = r.u32()?;
                    let code = match self.subscription(id) {
                        None => status::BAD_SUBSCRIPTION_ID_INVALID,
                        Some(s) => match s.unacked.iter_mut().find(|n| **n == sequence && sequence != 0) {
                            Some(n) => {
                                *n = 0;
                                status::GOOD
                            }
                            None => status::BAD_SEQUENCE_NUMBER_UNKNOWN,
                        },
                    };
                    if pending.ack_count < ACKS {
                        pending.acks[pending.ack_count] = code;
                        pending.ack_count += 1;
                    }
                }
                let Some(slot) = self.publishes.iter_mut().find(|p| p.is_none()) else {
                    return Err(status::BAD_TOO_MANY_PUBLISH_REQUESTS);
                };
                *slot = Some(pending);
                for subscription in self.subscriptions.iter_mut().flatten() {
                    subscription.since_request = 0;
                }
                return Ok(false);
            }
            REPUBLISH_REQUEST => return Err(status::BAD_MESSAGE_NOT_AVAILABLE),
            _ => return Err(status::BAD_SERVICE_UNSUPPORTED),
        }
        Ok(true)
    }

    fn subscription(&mut self, id: u32) -> Option<&mut Subscription> {
        self.subscriptions.iter_mut().flatten().find(|s| s.id == id)
    }

    fn write_application(&self, w: &mut Writer<'_>) {
        w.string(self.space.application_uri);
        w.string(self.config.product_uri);
        w.localized_text(Some(self.config.application_name));
        w.u32(0);
        w.null_string();
        w.null_string();
        w.i32(1);
        w.string(self.config.endpoint_url);
    }

    fn write_endpoint(&self, w: &mut Writer<'_>) {
        w.string(self.config.endpoint_url);
        self.write_application(w);
        w.byte_string(None);
        w.u32(1);
        w.string(SECURITY_POLICY_NONE);
        w.i32(1);
        w.string(ANONYMOUS);
        w.u32(0);
        w.null_string();
        w.null_string();
        w.null_string();
        w.string(TRANSPORT_PROFILE);
        w.u8(0);
    }

    // Browsing.

    fn references(&self, node: usize, filter: Filter) -> impl Iterator<Item = Reference> + '_ {
        let forward = filter.direction != 1;
        let inverse = filter.direction != 0;
        let this = self.space.node(node);
        let children = self.space.children(node).filter(move |_| forward).map(Reference::Child);
        let parent = this.and_then(|n| n.parent).filter(|_| inverse).map(Reference::Parent);
        let type_definition = this
            .map(|n| n.type_definition)
            .filter(|t| *t != 0 && forward)
            .map(Reference::TypeDefinition);
        children
            .chain(parent)
            .chain(type_definition)
            .filter(move |r| self.wanted(node, *r, filter))
    }

    fn reference_type(&self, node: usize, reference: Reference) -> u32 {
        match reference {
            Reference::Child(i) => self.space.node(i).map_or(0, |n| n.reference),
            Reference::Parent(_) => self.space.node(node).map_or(0, |n| n.reference),
            Reference::TypeDefinition(_) => HAS_TYPE_DEFINITION,
        }
    }

    fn target_class(&self, node: usize, reference: Reference) -> u32 {
        match reference {
            Reference::Child(i) | Reference::Parent(i) => self.space.node(i).map_or(0, |n| n.class as u32),
            Reference::TypeDefinition(_) => match self.space.node(node).map(|n| n.class) {
                Some(NodeClass::Variable) => 16,
                _ => 8,
            },
        }
    }

    fn wanted(&self, node: usize, reference: Reference, filter: Filter) -> bool {
        let kind = self.reference_type(node, reference);
        let by_kind = filter
            .kind
            .is_none_or(|of| ids::is_reference(kind, of, filter.subtypes));
        let by_class = filter.class_mask == 0 || filter.class_mask & self.target_class(node, reference) != 0;
        by_kind && by_class
    }

    fn browse_one(&mut self, w: &mut Writer<'_>, node: &NodeId<'_>, filter: Filter, max: usize) {
        let code = match self.space.find(node) {
            None => status::BAD_NODE_ID_UNKNOWN,
            Some(_) if filter.direction > 2 => status::BAD_BROWSE_DIRECTION_INVALID,
            Some(_) if filter.kind.is_some_and(|k| !ids::is_known_reference(k)) => {
                status::BAD_REFERENCE_TYPE_ID_INVALID
            }
            Some(index) => {
                self.write_references(w, index, filter, 0, max);
                return;
            }
        };
        w.u32(code);
        w.byte_string(None);
        w.i32(0);
    }

    /// A BrowseResult: references from `offset` on, at most `max` of them if that's not zero, with a
    /// continuation point for the rest.
    fn write_references(&mut self, w: &mut Writer<'_>, node: usize, filter: Filter, offset: usize, max: usize) {
        // Counted, then written as they're found again, rather than kept: LLVM's Xtensa backend can't build a frame
        // with room for them all.
        let total = self.references(node, filter).skip(offset).count();
        let limit = if max == 0 {
            MAX_REFERENCES
        } else {
            max.min(MAX_REFERENCES)
        };
        let shown = total.min(limit);
        w.u32(status::GOOD);
        if total > shown {
            let id = self.random_u64() as u32;
            if let Some(session) = &mut self.session {
                session.continuation = Some(Continuation {
                    id,
                    node,
                    offset: offset + shown,
                    filter,
                    max,
                });
            }
            w.byte_string(Some(&id.to_le_bytes()));
        } else {
            w.byte_string(None);
        }
        w.i32(shown as i32);
        for reference in self.references(node, filter).skip(offset).take(shown) {
            let kind = self.reference_type(node, reference);
            w.node_id(&NodeId::numeric(0, kind));
            w.bool(!matches!(reference, Reference::Parent(_)));
            match reference {
                Reference::Child(i) | Reference::Parent(i) => {
                    let Some(target) = self.space.node(i) else { continue };
                    w.expanded_node_id(&target.node_id());
                    w.qualified_name(target.name_ns, target.name);
                    w.localized_text(Some(target.name));
                    w.u32(target.class as u32);
                    w.expanded_node_id(&NodeId::numeric(0, target.type_definition));
                }
                Reference::TypeDefinition(id) => {
                    w.expanded_node_id(&NodeId::numeric(0, id));
                    w.qualified_name(0, ids::type_name(id));
                    w.localized_text(Some(ids::type_name(id)));
                    w.u32(self.target_class(node, reference));
                    w.expanded_node_id(&NodeId::NULL);
                }
            }
        }
    }

    // Reading.

    fn sample(&self, now: DateTime, index: usize) -> Option<Sample> {
        Some(match self.space.node(index)?.content {
            Content::None => return None,
            Content::Stored(stored) => Sample::Stored(stored),
            Content::Computed(Computed::CurrentTime) => Sample::Time(now),
            Content::Computed(Computed::StartTime) => Sample::Time(self.start_time),
            // Running.
            Content::Computed(Computed::State) => Sample::Int32(0),
            Content::Computed(Computed::ServiceLevel) => Sample::Byte(255),
            Content::Computed(Computed::NamespaceArray | Computed::ServerArray | Computed::ServerStatus) => {
                return None;
            }
        })
    }

    fn write_attribute(&self, w: &mut Writer<'_>, now: DateTime, index: usize, attribute: u32, timestamps: u32) {
        let Some(node) = self.space.node(index) else {
            write_status_value(w, status::BAD_NODE_ID_UNKNOWN);
            return;
        };
        let variable = node.class == NodeClass::Variable;
        let namespaces = ["http://opcfoundation.org/UA/", self.space.namespace_uri];
        let servers = [self.space.application_uri];
        let no_dimensions: [u32; 0] = [];
        let one_dimension = [0u32];
        let sampled = self.sample(now, index);
        let stored_text;
        let out = match attribute {
            ATTRIBUTE_NODE_ID => Out::NodeId(node.node_id()),
            ATTRIBUTE_NODE_CLASS => Out::Scalar(Value::Int32(node.class as i32)),
            ATTRIBUTE_BROWSE_NAME => Out::QualifiedName(node.name_ns, node.name),
            ATTRIBUTE_DISPLAY_NAME => Out::LocalizedText(Some(node.name)),
            ATTRIBUTE_DESCRIPTION => Out::LocalizedText(None),
            ATTRIBUTE_WRITE_MASK | ATTRIBUTE_USER_WRITE_MASK => Out::Scalar(Value::UInt32(0)),
            ATTRIBUTE_EVENT_NOTIFIER if !variable => Out::Scalar(Value::Byte(0)),
            ATTRIBUTE_VALUE if variable => match (node.content, sampled) {
                (Content::Computed(Computed::NamespaceArray), _) => Out::StringArray(&namespaces),
                (Content::Computed(Computed::ServerArray), _) => Out::StringArray(&servers),
                (Content::Computed(Computed::ServerStatus), _) => Out::ServerStatus,
                (_, Some(Sample::Stored(stored))) => {
                    stored_text = stored;
                    Out::Scalar(stored_text.value())
                }
                (_, Some(Sample::Time(t))) => Out::Scalar(Value::DateTime(t)),
                (_, Some(Sample::Int32(v))) => Out::Scalar(Value::Int32(v)),
                (_, Some(Sample::Byte(v))) => Out::Scalar(Value::Byte(v)),
                (_, None) => Out::Scalar(Value::StatusCode(status::BAD_INTERNAL_ERROR)),
            },
            ATTRIBUTE_DATA_TYPE if variable => Out::NodeId(NodeId::numeric(0, node.data_type)),
            ATTRIBUTE_VALUE_RANK if variable => Out::Scalar(Value::Int32(node.value_rank)),
            ATTRIBUTE_ARRAY_DIMENSIONS if variable => Out::UInt32Array(if node.value_rank == 1 {
                &one_dimension
            } else {
                &no_dimensions
            }),
            ATTRIBUTE_ACCESS_LEVEL | ATTRIBUTE_USER_ACCESS_LEVEL if variable => {
                Out::Scalar(Value::Byte(1 | u8::from(node.writable) << 1))
            }
            ATTRIBUTE_MINIMUM_SAMPLING_INTERVAL if variable => Out::Scalar(Value::Double(0.0)),
            ATTRIBUTE_HISTORIZING if variable => Out::Scalar(Value::Boolean(false)),
            _ => {
                write_status_value(w, status::BAD_ATTRIBUTE_ID_INVALID);
                return;
            }
        };
        let value_attribute = attribute == ATTRIBUTE_VALUE;
        let source = value_attribute && (timestamps == 0 || timestamps == 2);
        let server = value_attribute && (timestamps == 1 || timestamps == 2);
        let mut mask = 0x01;
        if source {
            mask |= 0x04;
        }
        if server {
            mask |= 0x08;
        }
        w.u8(mask);
        self.write_out(w, now, &out);
        if source {
            w.i64(if node.changed_at != 0 {
                node.changed_at
            } else {
                self.start_time
            });
        }
        if server {
            w.i64(now);
        }
    }

    fn write_out(&self, w: &mut Writer<'_>, now: DateTime, out: &Out<'_>) {
        match out {
            Out::Scalar(value) => w.variant(value),
            Out::NodeId(node) => {
                w.u8(17);
                w.node_id(node);
            }
            Out::QualifiedName(ns, name) => {
                w.u8(20);
                w.qualified_name(*ns, name);
            }
            Out::LocalizedText(text) => {
                w.u8(21);
                w.localized_text(*text);
            }
            Out::StringArray(values) => w.string_array_variant(values),
            Out::UInt32Array(values) => {
                w.u8(0x80 | 7);
                w.i32(values.len() as i32);
                for value in values.iter() {
                    w.u32(*value);
                }
            }
            Out::ServerStatus => {
                w.u8(22);
                let at = w.begin_extension_object(SERVER_STATUS_DATA_TYPE_ENCODING);
                w.i64(self.start_time);
                w.i64(now);
                w.i32(0);
                // BuildInfo: product URI, manufacturer, product name, software version, build number, date.
                w.string(self.config.product_uri);
                w.string(self.config.manufacturer);
                w.string(self.config.application_name);
                w.string(self.config.software_version);
                w.string(self.config.software_version);
                w.i64(self.start_time);
                w.u32(0);
                w.localized_text(None);
                w.end_extension_object(at);
            }
        }
    }

    // Publishing.

    /// When `poll` next has something to do, if anything.
    pub fn next_due(&self) -> Option<DateTime> {
        let subscriptions = self.subscriptions.iter().flatten().map(|s| s.next_due);
        let session = self.session.map(|s| s.last_used + (s.timeout_ms as i64) * TICKS_PER_MS);
        subscriptions.chain(session).min()
    }

    /// Samples what's due and answers a waiting Publish, if there's anything to tell or a keep-alive is due.
    /// Call it until it returns `None`. Also ends a session that's timed out.
    pub fn poll(&mut self, now: DateTime, out: &mut [u8]) -> Option<usize> {
        if let Some(session) = self.session
            && now > session.last_used + (session.timeout_ms as i64) * TICKS_PER_MS
        {
            self.end_session();
            return None;
        }
        for slot in 0..SUBSCRIPTIONS {
            let Some(mut subscription) = self.subscriptions[slot] else {
                continue;
            };
            if now < subscription.next_due {
                continue;
            }
            let interval = (subscription.interval_ms as i64) * TICKS_PER_MS;
            subscription.next_due = (subscription.next_due + interval).max(now + 1);
            for item in subscription.items.iter_mut().flatten() {
                let sample = self.sample(now, item.node);
                if item.reporting && sample != item.last {
                    item.last = sample;
                    item.pending = true;
                }
            }
            let notifications = subscription.items.iter().flatten().filter(|i| i.pending).count();
            let request = self.publishes.iter().position(Option::is_some);
            let mut written = None;
            if subscription.enabled && notifications > 0 {
                if let Some(request) = request {
                    written = Some(self.publish(now, &mut subscription, request, true, out));
                } else {
                    subscription.since_request += 1;
                }
            } else {
                subscription.since_publish += 1;
                if subscription.since_publish >= subscription.keepalive
                    && let Some(request) = request
                {
                    written = Some(self.publish(now, &mut subscription, request, false, out));
                }
                if request.is_none() {
                    subscription.since_request += 1;
                }
            }
            if subscription.since_request >= subscription.lifetime {
                // Nobody's asked for anything in its lifetime: Part 4 §5.13.1.1 has it go.
                self.subscriptions[slot] = None;
                self.note(Event::Unsubscribed {
                    subscription: subscription.id,
                });
                continue;
            }
            self.subscriptions[slot] = Some(subscription);
            if written.is_some() {
                return written;
            }
        }
        None
    }

    /// Answers the waiting Publish `request` for `subscription`: with its notifications, or a keep-alive.
    fn publish(
        &mut self,
        now: DateTime,
        subscription: &mut Subscription,
        request: usize,
        notify: bool,
        out: &mut [u8],
    ) -> usize {
        let Some(pending) = self.publishes[request].take() else {
            return 0;
        };
        self.publishes[request..].rotate_left(1);
        subscription.since_publish = 0;
        subscription.since_request = 0;
        let sequence = subscription.sequence;
        if notify {
            subscription.sequence = subscription.sequence.wrapping_add(1).max(1);
            subscription.unacked.rotate_left(1);
            subscription.unacked[UNACKED - 1] = sequence;
        }
        let mut w = Writer::new(out);
        self.begin(&mut w, pending.request_id, PUBLISH_RESPONSE);
        self.response_header(&mut w, now, pending.handle, status::GOOD);
        w.u32(subscription.id);
        let available = subscription.unacked.iter().filter(|n| **n != 0);
        w.i32(available.clone().count() as i32);
        for number in available {
            w.u32(*number);
        }
        w.bool(false);
        w.u32(sequence);
        w.i64(now);
        if notify {
            w.i32(1);
            let at = w.begin_extension_object(DATA_CHANGE_NOTIFICATION);
            let limit = if subscription.max_notifications == 0 {
                ITEMS
            } else {
                subscription.max_notifications as usize
            };
            let count = subscription
                .items
                .iter()
                .flatten()
                .filter(|i| i.pending)
                .count()
                .min(limit);
            w.i32(count as i32);
            let timestamps = subscription.timestamps;
            let mut sent = 0;
            for item in subscription.items.iter_mut().flatten() {
                if !item.pending || sent == count {
                    continue;
                }
                item.pending = false;
                sent += 1;
                w.u32(item.handle);
                self.write_attribute(&mut w, now, item.node, ATTRIBUTE_VALUE, timestamps);
            }
            w.i32(0);
            w.end_extension_object(at);
        } else {
            w.i32(0);
        }
        w.i32(pending.ack_count as i32);
        for code in &pending.acks[..pending.ack_count] {
            w.u32(*code);
        }
        w.i32(0);
        finish(&mut w)
    }
}

/// BadMonitoredItemFilterUnsupported.
const FILTER_UNSUPPORTED: StatusCode = 0x8044_0000;
const DATA_CHANGE_FILTER: u32 = 724;

/// No filter, or a DataChangeFilter with no deadband, which is what a data change is anyway.
fn filter_supported(kind: Option<u32>, body: Option<&[u8]>) -> bool {
    match (kind, body) {
        (Some(0), _) => true,
        (Some(DATA_CHANGE_FILTER), Some(body)) => {
            let mut r = Reader::new(body);
            matches!((r.u32(), r.u32()), (Ok(0..=2), Ok(0)))
        }
        _ => false,
    }
}

fn revise(subscription: &mut Subscription, interval: f64, lifetime: u32, keepalive: u32, max_notifications: u32) {
    subscription.interval_ms = if interval.is_nan() {
        100.0
    } else {
        interval.clamp(50.0, 60_000.0)
    };
    subscription.keepalive = if keepalive == 0 { 10 } else { keepalive.min(1000) };
    subscription.lifetime = lifetime.clamp(3 * subscription.keepalive, 100_000);
    subscription.max_notifications = max_notifications;
}

/// An array of operations' length, which has to be some, and not too many.
fn operations(r: &mut Reader<'_>) -> Result<usize, StatusCode> {
    match r.array_len()? {
        0 => Err(status::BAD_NOTHING_TO_DO),
        n if n > MAX_OPERATIONS => Err(status::BAD_TOO_MANY_OPERATIONS),
        n => Ok(n),
    }
}

fn skip_application(r: &mut Reader<'_>) -> Result<(), StatusCode> {
    r.string()?;
    r.string()?;
    r.localized_text()?;
    r.u32()?;
    r.string()?;
    r.string()?;
    for _ in 0..r.array_len()? {
        r.string()?;
    }
    Ok(())
}

fn write_status_value(w: &mut Writer<'_>, code: StatusCode) {
    w.u8(0x02);
    w.u32(code);
}

/// Puts the length in the header, and returns it.
fn finish(w: &mut Writer<'_>) -> usize {
    let length = w.position();
    w.patch_u32(4, length as u32);
    length
}
