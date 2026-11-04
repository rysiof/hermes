//! The client's half of LwM2M 1.1's interfaces, over CoAP: registration (Register, Update, De-register) and
//! device management and information reporting (Read, Write, Execute, Discover, Write-Attributes, Observe,
//! and notifications), as LwM2M 1.1 Transport §6 maps them to CoAP's methods.
//!
//! **Registration's lifetime.** The server forgets a client that hasn't updated within its lifetime, so an
//! Update goes before that: [`UPDATE_EARLY_MS`] before it, or halfway through a short one. An Update that's
//! told 4.04 means the server's forgotten it anyway, and it registers again.

use super::content;
use super::objects::Objects;
use super::{Error, FORMAT_LINK, FORMAT_SENML_JSON, FORMAT_TEXT, FORMAT_TLV, Path, SliceWriter, Text};
use crate::net::coap::{self, Builder, Code, Kind, Message};
use core::fmt::Write as _;

pub const OBSERVATIONS: usize = 4;
const ATTRIBUTES: usize = 6;
/// The largest message, in or out.
pub const BUFFER: usize = 1152;
/// How long before its lifetime ends an Update goes, at most.
pub const UPDATE_EARLY_MS: u64 = 10_000;

const OPTION_OBSERVE: u16 = 6;
const OPTION_LOCATION_PATH: u16 = 8;
const OPTION_ACCEPT: u16 = 17;

const CREATED: Code = Code(2, 1);
const CHANGED: Code = Code(2, 4);
const CONTENT: Code = Code(2, 5);
const NOT_FOUND: Code = Code(4, 4);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Idle,
    Registering,
    Registered,
    Updating,
    Deregistering,
    Deregistered,
    /// The server refused registration, or never answered.
    Failed,
}

/// What happened that the application may want to know.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Registered,
    Updated,
    Deregistered,
    RegistrationFailed,
    /// The server executed a resource that's the application's to act on, such as the Device's Reboot.
    Executed(Path),
    Written(Path),
    ObserveStarted(Path),
    ObserveCancelled(Path),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Request {
    Register,
    Update,
    Deregister,
}

struct Pending {
    request: Request,
    id: u16,
    token: [u8; 4],
    message: [u8; 512],
    length: usize,
    next_at: u64,
    timeout: u64,
    retransmissions: u32,
    /// An empty ACK came: the answer's to come separately, and nothing's sent again.
    acked: bool,
}

#[derive(Clone, Copy, Debug)]
struct Observation {
    path: Path,
    token: [u8; 8],
    token_length: usize,
    format: u16,
    sequence: u32,
    sent_at: u64,
    dirty: bool,
    last_id: u16,
}

#[derive(Clone, Copy, Debug)]
struct Attributes {
    path: Path,
    pmin: Option<u32>,
    pmax: Option<u32>,
}

type Out<'o> = &'o mut dyn FnMut(&[u8]);

/// One client of one server. See the module's description.
pub struct Client<'e> {
    endpoint: &'e str,
    pub objects: Objects,
    state: State,
    location: Text<48>,
    next_id: u16,
    next_token: u32,
    random: u32,
    pending: Option<Pending>,
    update_due: u64,
    /// An Update is wanted now: the lifetime changed, or the server asked.
    update_now: bool,
    send_lifetime: bool,
    observations: [Option<Observation>; OBSERVATIONS],
    attributes: [Option<Attributes>; ATTRIBUTES],
    reply_id: Option<u16>,
    reply: [u8; BUFFER],
    reply_length: usize,
}

fn options<'m>(message: &Message<'m>, number: u16) -> impl Iterator<Item = &'m [u8]> {
    message.options().filter(move |(n, _)| *n == number).map(|(_, v)| v)
}

fn uint(bytes: &[u8]) -> u32 {
    bytes.iter().take(4).fold(0, |acc, b| acc << 8 | u32::from(*b))
}

fn uint_bytes(value: u32, out: &mut [u8; 4]) -> &[u8] {
    *out = value.to_be_bytes();
    let skip = out.iter().take_while(|b| **b == 0).count();
    &out[skip..]
}

impl<'e> Client<'e> {
    pub fn new(endpoint: &'e str, objects: Objects, seed: u32) -> Self {
        Self {
            endpoint,
            objects,
            state: State::Idle,
            location: Text::new(),
            next_id: (seed >> 16) as u16,
            next_token: seed.rotate_left(7),
            random: seed | 1,
            pending: None,
            update_due: 0,
            update_now: false,
            send_lifetime: false,
            observations: [None; OBSERVATIONS],
            attributes: [None; ATTRIBUTES],
            reply_id: None,
            reply: [0; BUFFER],
            reply_length: 0,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// Where the server put this registration: `rd/...`.
    pub fn location(&self) -> &[u8] {
        self.location.as_bytes()
    }

    /// When the next Update is due, while registered.
    pub fn update_due(&self) -> Option<u64> {
        matches!(self.state, State::Registered).then_some(self.update_due)
    }

    pub fn observing(&self) -> usize {
        self.observations.iter().flatten().count()
    }

    fn id(&mut self) -> u16 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    fn rand(&mut self) -> u32 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        self.random
    }

    /// Registers with the server.
    pub fn start(&mut self, now: u64, out: Out<'_>) {
        self.objects.uptime = (now / 1000) as i64;
        self.state = State::Registering;
        self.send_request(Request::Register, now, out);
    }

    /// De-registers, if registered.
    pub fn deregister(&mut self, now: u64, out: Out<'_>) {
        if matches!(self.state, State::Registered | State::Updating) {
            self.state = State::Deregistering;
            self.send_request(Request::Deregister, now, out);
        }
    }

    /// Says that a value has changed, for observations of it to be notified.
    pub fn changed(&mut self, path: &Path) {
        for observation in self.observations.iter_mut().flatten() {
            if observation.path.contains(path) || path.contains(&observation.path) {
                observation.dirty = true;
            }
        }
    }

    fn update_period(&self) -> u64 {
        let lifetime = u64::from(self.objects.lifetime) * 1000;
        lifetime - UPDATE_EARLY_MS.min(lifetime / 2)
    }

    fn send_request(&mut self, request: Request, now: u64, out: Out<'_>) {
        let id = self.id();
        self.next_token = self.next_token.wrapping_add(1);
        let token = self.next_token.to_be_bytes();
        let mut message = [0; 512];
        let length = self.build_request(request, id, &token, &mut message).unwrap_or(0);
        if length == 0 {
            return;
        }
        out(&message[..length]);
        // RFC 7252 §4.2: ACK_TIMEOUT times something between 1 and ACK_RANDOM_FACTOR.
        let timeout = coap::ACK_TIMEOUT_MS + u64::from(self.rand() % 1000);
        self.pending = Some(Pending {
            request,
            id,
            token,
            message,
            length,
            next_at: now + timeout,
            timeout,
            retransmissions: 0,
            acked: false,
        });
    }

    fn build_request(
        &mut self,
        request: Request,
        id: u16,
        token: &[u8],
        out: &mut [u8],
    ) -> Result<usize, coap::CoapError> {
        let code = match request {
            Request::Deregister => coap::DELETE,
            _ => coap::POST,
        };
        let mut b = Builder::new(out, Kind::Confirmable, code, id, token)?;
        match request {
            Request::Register => b.option(coap::OPTION_URI_PATH, b"rd")?,
            _ => {
                for segment in self.location.as_bytes().split(|c| *c == b'/').filter(|s| !s.is_empty()) {
                    b.option(coap::OPTION_URI_PATH, segment)?;
                }
            }
        }
        let mut query = [0u8; 80];
        let mut put_query = |b: &mut Builder<'_>, args: core::fmt::Arguments<'_>| -> Result<(), coap::CoapError> {
            let mut w = SliceWriter { out: &mut query, at: 0 };
            w.write_fmt(args).map_err(|_| coap::CoapError::TooLong)?;
            let length = w.at;
            b.option(coap::OPTION_URI_QUERY, &query[..length])
        };
        match request {
            Request::Register => {
                let mut format = [0; 4];
                b.option(
                    coap::OPTION_CONTENT_FORMAT,
                    uint_bytes(u32::from(FORMAT_LINK), &mut format),
                )?;
                put_query(&mut b, format_args!("ep={}", self.endpoint))?;
                put_query(&mut b, format_args!("lt={}", self.objects.lifetime))?;
                put_query(&mut b, format_args!("lwm2m=1.1"))?;
                put_query(&mut b, format_args!("b=U"))?;
                let mut links = [0u8; 160];
                let mut w = SliceWriter { out: &mut links, at: 0 };
                // Everything but Security, which isn't the server's to see.
                w.write_str("</>;rt=\"oma.lwm2m\";ct=110")
                    .map_err(|_| coap::CoapError::TooLong)?;
                for def in self.objects.defs().filter(|d| d.id != 0) {
                    if let Some(version) = def.version {
                        write!(w, ",</{}>;ver={version}", def.id).map_err(|_| coap::CoapError::TooLong)?;
                    }
                    write!(w, ",</{}/0>", def.id).map_err(|_| coap::CoapError::TooLong)?;
                }
                let length = w.at;
                b.finish(&links[..length])
            }
            Request::Update => {
                if self.send_lifetime {
                    put_query(&mut b, format_args!("lt={}", self.objects.lifetime))?;
                }
                b.finish(&[])
            }
            Request::Deregister => b.finish(&[]),
        }
    }

    /// When [`Self::poll`] next has something to do.
    pub fn next_deadline(&self) -> Option<u64> {
        let pending = self.pending.as_ref().filter(|p| !p.acked).map(|p| p.next_at);
        let update = self.update_due();
        let notify = self
            .observations
            .iter()
            .flatten()
            .filter_map(|o| self.notify_at(o))
            .min();
        [pending, update, notify].into_iter().flatten().min()
    }

    fn period(&self, path: &Path) -> (u32, u32) {
        let mut pmin = self.objects.default_pmin;
        let mut pmax = self.objects.default_pmax;
        // The most particular attributes win: an object's, then its instance's, then its resource's.
        let mut found = [None; ATTRIBUTES];
        for (slot, a) in found.iter_mut().zip(self.attributes.iter()) {
            *slot = a.filter(|a| a.path.contains(path));
        }
        found.sort_unstable_by_key(|a| a.map_or(0, |a| a.path.depth()));
        for a in found.iter().flatten() {
            pmin = a.pmin.unwrap_or(pmin);
            pmax = a.pmax.unwrap_or(pmax);
        }
        (pmin, pmax)
    }

    fn notify_at(&self, o: &Observation) -> Option<u64> {
        let (pmin, pmax) = self.period(&o.path);
        let earliest = o.sent_at + u64::from(pmin) * 1000;
        let latest = (pmax > 0 && pmax >= pmin).then(|| o.sent_at + u64::from(pmax) * 1000);
        match (o.dirty, latest) {
            (true, _) => Some(earliest),
            (false, latest) => latest,
        }
    }

    /// Retransmissions, Updates and notifications that are due.
    pub fn poll(&mut self, now: u64, out: Out<'_>) -> Option<Event> {
        self.objects.uptime = (now / 1000) as i64;
        if let Some(p) = self.pending.as_mut()
            && !p.acked
            && now >= p.next_at
        {
            if p.retransmissions >= coap::MAX_RETRANSMIT {
                let request = p.request;
                self.pending = None;
                return self.request_failed(request, now, out);
            }
            p.retransmissions += 1;
            p.timeout *= 2;
            p.next_at = now + p.timeout;
            out(&p.message[..p.length]);
        }
        if self.pending.is_none() && self.state == State::Registered && (self.update_now || now >= self.update_due) {
            self.update_now = false;
            self.state = State::Updating;
            self.send_request(Request::Update, now, out);
        }
        for index in 0..OBSERVATIONS {
            let Some(o) = self.observations[index] else { continue };
            if self.notify_at(&o).is_some_and(|at| now >= at) {
                self.notify(index, now, out);
            }
        }
        None
    }

    fn request_failed(&mut self, request: Request, now: u64, out: Out<'_>) -> Option<Event> {
        match request {
            Request::Register => {
                self.state = State::Failed;
                Some(Event::RegistrationFailed)
            }
            // The server may have forgotten this client, or be gone for now: register again.
            Request::Update => {
                self.state = State::Registering;
                self.send_request(Request::Register, now, out);
                None
            }
            Request::Deregister => {
                self.state = State::Deregistered;
                Some(Event::Deregistered)
            }
        }
    }

    fn notify(&mut self, index: usize, now: u64, out: Out<'_>) {
        let Some(mut o) = self.observations[index] else { return };
        let id = self.id();
        o.sequence = (o.sequence + 1) & 0xff_ffff;
        o.sent_at = now;
        o.dirty = false;
        o.last_id = id;
        self.observations[index] = Some(o);
        let mut message = [0; BUFFER];
        let mut payload = [0; BUFFER - 64];
        let Ok(length) = content::encode(&self.objects, &o.path, o.format, &mut payload) else {
            return;
        };
        let built = (|| {
            let mut b = Builder::new(
                &mut message,
                Kind::NonConfirmable,
                CONTENT,
                id,
                &o.token[..o.token_length],
            )?;
            let mut scratch = [0; 4];
            b.option(OPTION_OBSERVE, uint_bytes(o.sequence, &mut scratch))?;
            b.option(
                coap::OPTION_CONTENT_FORMAT,
                uint_bytes(u32::from(o.format), &mut scratch),
            )?;
            b.finish(&payload[..length])
        })();
        if let Ok(length) = built {
            out(&message[..length]);
        }
    }

    /// A datagram from the server.
    pub fn input(&mut self, datagram: &[u8], now: u64, out: Out<'_>) -> Option<Event> {
        self.objects.uptime = (now / 1000) as i64;
        let message = Message::parse(datagram).ok()?;
        let is_request = message.code.0 == 0 && message.code != coap::EMPTY;
        match message.kind {
            Kind::Acknowledgement | Kind::Reset if !is_request => {
                if let Some(p) = &self.pending
                    && p.id == message.id
                {
                    if message.kind == Kind::Reset {
                        let request = p.request;
                        self.pending = None;
                        return self.request_failed(request, now, out);
                    }
                    if message.code == coap::EMPTY {
                        self.pending.as_mut()?.acked = true;
                        return None;
                    }
                    return self.response(&message, now, out);
                }
                if message.kind == Kind::Reset {
                    // A notification the server no longer wants.
                    for slot in &mut self.observations {
                        if slot.is_some_and(|o| o.last_id == message.id) {
                            let path = slot.take()?.path;
                            return Some(Event::ObserveCancelled(path));
                        }
                    }
                }
                None
            }
            Kind::Confirmable | Kind::NonConfirmable if !is_request => {
                // A response that came separately, or a ping.
                if message.kind == Kind::Confirmable {
                    let kind = if message.code == coap::EMPTY {
                        Kind::Reset
                    } else {
                        Kind::Acknowledgement
                    };
                    let mut ack = [0; 4];
                    if let Ok(length) =
                        Builder::new(&mut ack, kind, coap::EMPTY, message.id, &[]).and_then(|b| b.finish(&[]))
                    {
                        out(&ack[..length]);
                    }
                }
                let matches = self.pending.as_ref().is_some_and(|p| p.token[..] == *message.token);
                if matches && message.code != coap::EMPTY {
                    return self.response(&message, now, out);
                }
                None
            }
            Kind::Confirmable | Kind::NonConfirmable => {
                if message.kind == Kind::Confirmable && self.reply_id == Some(message.id) {
                    // Sent again, as the answer went missing: the same answer, not the same thing done twice.
                    out(&self.reply[..self.reply_length]);
                    return None;
                }
                self.request(&message, now, out)
            }
            _ => None,
        }
    }

    fn response(&mut self, message: &Message<'_>, now: u64, out: Out<'_>) -> Option<Event> {
        let p = self.pending.take()?;
        let success = message.code.0 == 2;
        match (p.request, message.code) {
            (Request::Register, CREATED) => {
                let mut location = Text::<48>::new();
                let mut length = 0;
                let mut buffer = [0u8; 48];
                for segment in options(message, OPTION_LOCATION_PATH) {
                    if length + segment.len() + 1 > buffer.len() {
                        break;
                    }
                    if length > 0 {
                        buffer[length] = b'/';
                        length += 1;
                    }
                    buffer[length..length + segment.len()].copy_from_slice(segment);
                    length += segment.len();
                }
                location.set(&buffer[..length]);
                self.location = location;
                self.registered(now);
                Some(Event::Registered)
            }
            (Request::Update, NOT_FOUND) => {
                self.state = State::Registering;
                self.send_request(Request::Register, now, out);
                None
            }
            (Request::Update, _) if success => {
                self.registered(now);
                Some(Event::Updated)
            }
            (Request::Deregister, _) => {
                self.state = State::Deregistered;
                self.observations = [None; OBSERVATIONS];
                Some(Event::Deregistered)
            }
            (request, _) => self.request_failed(request, now, out),
        }
    }

    fn registered(&mut self, now: u64) {
        self.state = State::Registered;
        self.send_lifetime = false;
        self.update_due = now + self.update_period();
    }

    fn request(&mut self, message: &Message<'_>, now: u64, out: Out<'_>) -> Option<Event> {
        let mut payload = [0; BUFFER - 64];
        let mut observe_reply = None;
        let mut event = None;
        let mut format = None;
        let result: Result<(Code, usize), Error> = (|| {
            let path = Path::parse(options(message, coap::OPTION_URI_PATH)).ok_or(Error::NotFound)?;
            let accept = options(message, OPTION_ACCEPT).next().map(|v| uint(v) as u16);
            let content_format = options(message, coap::OPTION_CONTENT_FORMAT)
                .next()
                .map(|v| uint(v) as u16);
            let observe = options(message, OPTION_OBSERVE).next().map(uint);
            match message.code {
                coap::GET if accept == Some(FORMAT_LINK) => {
                    format = Some(FORMAT_LINK);
                    let attributes = |p: &Path| {
                        self.attributes
                            .iter()
                            .flatten()
                            .find(|a| a.path == *p)
                            .map_or((None, None), |a| (a.pmin, a.pmax))
                    };
                    Ok((
                        CONTENT,
                        content::discover(&self.objects, &path, &attributes, &mut payload)?,
                    ))
                }
                coap::GET => {
                    let chosen = accept.unwrap_or(
                        if path.depth() >= 3 && !self.objects.resource(&path).is_ok_and(|r| r.multiple) {
                            FORMAT_TEXT
                        } else {
                            FORMAT_TLV
                        },
                    );
                    if ![FORMAT_TEXT, FORMAT_TLV, FORMAT_SENML_JSON, super::FORMAT_OPAQUE].contains(&chosen) {
                        return Err(Error::NotAcceptable);
                    }
                    let length = content::encode(&self.objects, &path, chosen, &mut payload)?;
                    format = Some(chosen);
                    match observe {
                        Some(0) => {
                            let slot = self
                                .observations
                                .iter()
                                .position(|o| o.is_some_and(|o| o.token[..o.token_length] == *message.token))
                                .or_else(|| self.observations.iter().position(Option::is_none))
                                .ok_or(Error::TooBig)?;
                            let mut token = [0; 8];
                            token[..message.token.len()].copy_from_slice(message.token);
                            self.observations[slot] = Some(Observation {
                                path,
                                token,
                                token_length: message.token.len(),
                                format: chosen,
                                sequence: 1,
                                sent_at: now,
                                dirty: false,
                                last_id: message.id,
                            });
                            observe_reply = Some(1);
                            event = Some(Event::ObserveStarted(path));
                        }
                        Some(1) => {
                            for slot in &mut self.observations {
                                if slot.is_some_and(|o| o.token[..o.token_length] == *message.token) {
                                    *slot = None;
                                    event = Some(Event::ObserveCancelled(path));
                                }
                            }
                        }
                        _ => {}
                    }
                    Ok((CONTENT, length))
                }
                coap::PUT if message.payload.is_empty() => {
                    // Write-Attributes: pmin and pmax, from the query.
                    self.objects.def(path.object).ok_or(Error::NotFound)?;
                    let mut found = Attributes {
                        path,
                        pmin: None,
                        pmax: None,
                    };
                    for query in options(message, coap::OPTION_URI_QUERY) {
                        let text = core::str::from_utf8(query).map_err(|_| Error::BadRequest)?;
                        let (name, value) = text.split_once('=').unwrap_or((text, ""));
                        let value = if value.is_empty() {
                            None
                        } else {
                            Some(value.parse().map_err(|_| Error::BadRequest)?)
                        };
                        match name {
                            "pmin" => found.pmin = value,
                            "pmax" => found.pmax = value,
                            _ => return Err(Error::BadRequest),
                        }
                    }
                    let slot = self
                        .attributes
                        .iter()
                        .position(|a| a.is_some_and(|a| a.path == path))
                        .or_else(|| self.attributes.iter().position(Option::is_none))
                        .ok_or(Error::TooBig)?;
                    self.attributes[slot] = Some(found);
                    Ok((CHANGED, 0))
                }
                coap::PUT | coap::POST if path.depth() == 2 || (message.code == coap::PUT && path.depth() == 3) => {
                    let content_format = content_format.ok_or(Error::BadRequest)?;
                    // All of it or none of it: written to a copy, which then replaces the objects.
                    let mut trial = self.objects;
                    content::decode(&self.objects, &path, content_format, message.payload, &mut |p, v| {
                        trial.write(&p, v)
                    })?;
                    if trial.lifetime != self.objects.lifetime {
                        self.update_now = true;
                        self.send_lifetime = true;
                    }
                    self.objects = trial;
                    self.changed(&path);
                    event = Some(Event::Written(path));
                    Ok((CHANGED, 0))
                }
                coap::POST if path.depth() == 3 => {
                    self.objects.executable(&path)?;
                    match (path.object, path.resource) {
                        // Registration Update Trigger.
                        (1, Some(8)) => self.update_now = true,
                        // Reset Min and Max Measured Values.
                        (3303, Some(5605)) => {
                            if let Some(t) = self.objects.temperature.as_mut() {
                                t.min_measured = t.value;
                                t.max_measured = t.value;
                            }
                            self.changed(&Path::instance(3303, 0));
                        }
                        _ => event = Some(Event::Executed(path)),
                    }
                    Ok((CHANGED, 0))
                }
                _ => Err(Error::NotAllowed),
            }
        })();
        let (code, length) = match result {
            Ok(done) => done,
            Err(error) => {
                format = None;
                event = None;
                (error.code(), 0)
            }
        };
        let (kind, id) = match message.kind {
            Kind::Confirmable => (Kind::Acknowledgement, message.id),
            _ => (Kind::NonConfirmable, self.id()),
        };
        let mut reply = [0; BUFFER];
        let built = (|| {
            let mut b = Builder::new(&mut reply, kind, code, id, message.token)?;
            let mut scratch = [0; 4];
            if let Some(sequence) = observe_reply {
                b.option(OPTION_OBSERVE, uint_bytes(sequence, &mut scratch))?;
            }
            if let Some(format) = format.filter(|_| length > 0) {
                b.option(coap::OPTION_CONTENT_FORMAT, uint_bytes(u32::from(format), &mut scratch))?;
            }
            b.finish(&payload[..length])
        })();
        let length = built.ok()?;
        out(&reply[..length]);
        if message.kind == Kind::Confirmable {
            self.reply_id = Some(message.id);
            self.reply[..length].copy_from_slice(&reply[..length]);
            self.reply_length = length;
        }
        event
    }
}
