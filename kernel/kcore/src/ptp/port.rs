//! An ordinary clock's one port: the states of IEEE 1588-2019 §9.2, the best master clock algorithm on what
//! Announces say, Sync and Follow_Up as master and as slave, the delay request-response mechanism (E2E) or
//! the peer delay mechanism (P2P), and, for 802.1AS-2020, gPTP's own rules on top of P2P.
//!
//! It has no clock and no device of its own. Everything is told the local time, in nanoseconds of a clock
//! nothing steps: `receive` with the time a message came in, and `transmitted` with the time an event
//! message went. PTP's time is the [`Clock`] it's handed, which it steers by a [`PiServo`]: a
//! [`super::clock::SoftClock`] over the system timer, or a hardware clock whose counter the local time is.

use super::bmca::{self, Dataset, Recommended};
use super::clock::Clock;
use super::message::{
    self, Announce, Body, ClockIdentity, ClockQuality, FLAG_PTP_TIMESCALE, FLAG_TWO_STEP, FLAG_UTC_OFFSET_VALID,
    FollowUpInfo, Header, MAX_PATH_TRACE, Message, PortIdentity, TIME_PROPERTY_FLAGS, Timestamp,
};
use super::servo::{PiServo, ServoConfig, ServoState};

/// A port's state, as §9.2.5 names them. There's no PRE_MASTER: a port that the algorithm makes master
/// is the grandmaster, as an ordinary clock's only port can't be anything else's master.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Listening,
    Master,
    Passive,
    Uncalibrated,
    Slave,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Listening => "LISTENING",
            Self::Master => "MASTER",
            Self::Passive => "PASSIVE",
            Self::Uncalibrated => "UNCALIBRATED",
            Self::Slave => "SLAVE",
        }
    }
}

/// How the delay to the master is measured.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DelayMechanism {
    /// Delay_Req and Delay_Resp, with the master (§11.3).
    E2E,
    /// Pdelay_Req, Pdelay_Resp and Pdelay_Resp_Follow_Up, with the neighbour (§11.4).
    P2P,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Config {
    pub domain: u8,
    pub priority1: u8,
    pub priority2: u8,
    pub quality: ClockQuality,
    /// §7.6.2.8: 0xa0 is an internal oscillator.
    pub time_source: u8,
    /// What it says of UTC when it's the grandmaster and has learned nothing better.
    pub utc_offset: i16,
    pub log_announce_interval: i8,
    pub log_sync_interval: i8,
    pub log_min_delay_req_interval: i8,
    pub log_pdelay_req_interval: i8,
    /// How many Announce intervals without one from the master before it's given up on.
    pub announce_receipt_timeout: u8,
    pub delay: DelayMechanism,
    /// 802.1AS: `majorSdoId` 1, P2P, a Follow_Up information TLV on every Follow_Up and a path trace on every
    /// Announce, and Sync and Announce only to a neighbour that's `asCapable`.
    pub gptp: bool,
    pub slave_only: bool,
    pub servo: ServoConfig,
    /// The most a neighbour's link delay can be for it to be `asCapable`, in nanoseconds.
    pub neighbor_prop_delay_thresh: i64,
}

impl Config {
    /// IEEE 1588's default profile (annex I.3): E2E, Announce every 2 s, Sync every second.
    pub const DEFAULT: Self = Self {
        domain: 0,
        priority1: 128,
        priority2: 128,
        quality: ClockQuality::DEFAULT,
        time_source: 0xa0,
        utc_offset: 37,
        log_announce_interval: 1,
        log_sync_interval: 0,
        log_min_delay_req_interval: 0,
        log_pdelay_req_interval: 0,
        announce_receipt_timeout: 3,
        delay: DelayMechanism::E2E,
        gptp: false,
        slave_only: false,
        servo: ServoConfig::DEFAULT,
        neighbor_prop_delay_thresh: 800,
    };

    /// 802.1AS-2020's, for a time-aware system on full-duplex Ethernet: priority1 248, Announce and Pdelay_Req
    /// every second, Sync every 125 ms.
    pub const GPTP: Self = Self {
        priority1: 248,
        priority2: 248,
        quality: ClockQuality {
            class: 248,
            accuracy: 0xfe,
            variance: 0x4e5d,
        },
        log_announce_interval: 0,
        log_sync_interval: -3,
        delay: DelayMechanism::P2P,
        gptp: true,
        ..Self::DEFAULT
    };
}

/// Something that happened, for whoever's watching to hear about once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    State {
        from: State,
        to: State,
    },
    /// Following another master.
    Parent(PortIdentity),
    /// The clock was stepped by this many nanoseconds.
    Stepped(i64),
    /// The neighbour became `asCapable`, or stopped being.
    AsCapable(bool),
}

/// What's known now.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Status {
    pub state: State,
    pub identity: PortIdentity,
    pub parent: Option<PortIdentity>,
    pub grandmaster: ClockIdentity,
    /// The last offset from the master, in nanoseconds, before it was corrected.
    pub offset: Option<i64>,
    /// To the master by E2E, or to the neighbour by P2P, in nanoseconds.
    pub path_delay: Option<i64>,
    /// The clock's rate against the local clock, in parts per billion.
    pub frequency: f64,
    /// What the servo's integral makes of the rate the clock needs, without the proportional term's noise.
    pub frequency_estimate: f64,
    pub servo: ServoState,
    pub as_capable: bool,
    /// The neighbour's rate over this clock's, from Pdelay.
    pub neighbor_rate_ratio: f64,
    pub utc_offset: i16,
    pub syncs: u32,
    pub delay_responses: u32,
    pub announces: u32,
    pub pdelay_responses: u32,
}

/// A message `transmit` wrote.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tx {
    pub length: usize,
    pub kind: u8,
    /// An event message, whose time going `transmitted` has to be told.
    pub event: bool,
    /// For the neighbour only: the peer delay mechanism's, which go to an address of their own.
    pub peer: bool,
}

const FOREIGN_MASTERS: usize = 4;
/// §9.3.2.4.4: Announces needed within the window for a foreign master to count.
const FOREIGN_MASTER_THRESHOLD: u8 = 2;
const FOREIGN_MASTER_TIME_WINDOW: i64 = 4;
const FILTER: usize = 8;
/// How many delays have to have been measured before offsets count.
const DELAYS_BEFORE_SYNC: usize = 3;
const RATE_PAIRS: usize = 8;
/// gPTP's `allowedLostResponses`.
const ALLOWED_LOST_RESPONSES: u8 = 3;
const PENDING: usize = 4;
/// §13.3.2.14: what Delay_Req and Pdelay_Resp have for an interval.
const NO_INTERVAL: i8 = 0x7f;

/// 2^`log` seconds, in nanoseconds.
pub fn interval(log: i8) -> i64 {
    let log = log.clamp(-30, 30);
    if log >= 0 {
        1_000_000_000i64 << log
    } else {
        1_000_000_000i64 >> -log
    }
}

#[derive(Clone, Copy)]
struct Foreign {
    sender: PortIdentity,
    announce: Announce,
    flags: u16,
    log_interval: i8,
    /// When the last two came, the older first.
    received: [i64; 2],
    count: u8,
}

impl Foreign {
    fn qualified(&self, now: i64) -> bool {
        let window = FOREIGN_MASTER_TIME_WINDOW * interval(self.log_interval);
        self.count >= FOREIGN_MASTER_THRESHOLD && now - self.received[0] <= window
    }
}

/// The median of what's been put in, of the last `N`.
#[derive(Clone, Copy)]
struct Median<const N: usize> {
    values: [i64; N],
    count: usize,
    next: usize,
}

impl<const N: usize> Median<N> {
    const fn new() -> Self {
        Self {
            values: [0; N],
            count: 0,
            next: 0,
        }
    }

    fn push(&mut self, value: i64) -> i64 {
        self.values[self.next] = value;
        self.next = (self.next + 1) % N;
        self.count = (self.count + 1).min(N);
        let mut sorted = [0; N];
        sorted[..self.count].copy_from_slice(&self.values[..self.count]);
        let sorted = &mut sorted[..self.count];
        sorted.sort_unstable();
        if self.count % 2 == 1 {
            sorted[self.count / 2]
        } else {
            (sorted[self.count / 2 - 1] + sorted[self.count / 2]) / 2
        }
    }

    fn clear(&mut self) {
        self.count = 0;
        self.next = 0;
    }
}

/// A message waiting to go, made from one that came or one that went.
#[derive(Clone, Copy)]
enum Pending {
    FollowUp {
        sequence: u16,
        origin: i64,
    },
    DelayResp {
        requesting: PortIdentity,
        sequence: u16,
        correction: i64,
        receive: i64,
    },
    PdelayResp {
        requesting: PortIdentity,
        sequence: u16,
        receipt: i64,
    },
    PdelayRespFollowUp {
        requesting: PortIdentity,
        sequence: u16,
        origin: i64,
    },
}

/// What the event message `transmit` last wrote was, for `transmitted` to finish.
#[derive(Clone, Copy)]
enum Sent {
    Sync(u16),
    DelayReq(u16),
    PdelayReq(u16),
    PdelayResp { requesting: PortIdentity, sequence: u16 },
}

/// A Pdelay exchange this port started.
#[derive(Clone, Copy, Default)]
struct PdelayExchange {
    sequence: u16,
    t1: Option<i64>,
    t2: Option<i64>,
    t4: Option<i64>,
    correction: i64,
    answered: bool,
}

pub struct Port {
    config: Config,
    identity: PortIdentity,
    state: State,
    foreign: [Option<Foreign>; FOREIGN_MASTERS],
    parent: Option<PortIdentity>,
    parent_dataset: Option<Dataset>,
    /// The grandmaster's UTC offset and time property flags, as last heard, or its own.
    utc_offset: i16,
    time_flags: u16,
    /// When the master's Announces are given up on.
    announce_deadline: i64,
    next_announce: i64,
    next_sync: i64,
    next_delay_req: i64,
    next_pdelay: i64,
    sequence_announce: u16,
    sequence_sync: u16,
    sequence_delay_req: u16,
    sequence_pdelay: u16,
    /// The Sync awaiting its Follow_Up: sequence, local arrival, correction.
    sync_waiting: Option<(u16, i64, i64)>,
    /// The latest complete one: local arrival t2, and the master's t1 with corrections, in PTP's time.
    last_sync: Option<(i64, i64)>,
    delay_req: Option<(u16, Option<i64>)>,
    mean_path_delay: Option<i64>,
    delays: Median<FILTER>,
    pdelay: PdelayExchange,
    lost_responses: u8,
    link_delays: Median<FILTER>,
    link_delay: Option<i64>,
    rate_pairs: [(i64, i64); RATE_PAIRS],
    rate_count: usize,
    neighbor_rate_ratio: f64,
    as_capable: bool,
    servo: PiServo,
    servo_state: ServoState,
    offset: Option<i64>,
    pending: [Option<Pending>; PENDING],
    sent: Option<Sent>,
    events: [Option<Event>; 8],
    syncs: u32,
    delay_responses: u32,
    announces: u32,
    pdelay_responses: u32,
}

impl Port {
    /// A port numbered 1 on the clock `identity`, starting at local time `now`, listening.
    pub fn new(config: Config, identity: ClockIdentity, clock: &dyn Clock, now: i64) -> Self {
        let mut servo = PiServo::new(config.servo, -clock.rate_ppb());
        servo.set_interval(interval(config.log_sync_interval) as f64 / 1e9);
        let mut port = Self {
            config,
            identity: PortIdentity {
                clock: identity,
                port: 1,
            },
            state: State::Listening,
            foreign: [None; FOREIGN_MASTERS],
            parent: None,
            parent_dataset: None,
            utc_offset: config.utc_offset,
            time_flags: FLAG_PTP_TIMESCALE,
            announce_deadline: 0,
            next_announce: now,
            next_sync: now,
            next_delay_req: now,
            next_pdelay: now,
            sequence_announce: 0,
            sequence_sync: 0,
            sequence_delay_req: 0,
            sequence_pdelay: 0,
            sync_waiting: None,
            last_sync: None,
            delay_req: None,
            mean_path_delay: None,
            delays: Median::new(),
            pdelay: PdelayExchange::default(),
            lost_responses: 0,
            link_delays: Median::new(),
            link_delay: None,
            rate_pairs: [(0, 0); RATE_PAIRS],
            rate_count: 0,
            neighbor_rate_ratio: 1.0,
            as_capable: false,
            servo,
            servo_state: ServoState::Unlocked,
            offset: None,
            pending: [None; PENDING],
            sent: None,
            events: [None; 8],
            syncs: 0,
            delay_responses: 0,
            announces: 0,
            pdelay_responses: 0,
        };
        port.restart_announce_timer(now);
        port
    }

    pub fn identity(&self) -> PortIdentity {
        self.identity
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn status(&self, clock: &dyn Clock) -> Status {
        Status {
            state: self.state,
            identity: self.identity,
            parent: self.parent,
            grandmaster: self.parent_dataset.map_or(self.identity.clock, |d| d.grandmaster),
            offset: self.offset,
            path_delay: match self.config.delay {
                DelayMechanism::E2E => self.mean_path_delay,
                DelayMechanism::P2P => self.link_delay,
            },
            frequency: clock.rate_ppb(),
            frequency_estimate: -self.servo.drift(),
            servo: self.servo_state,
            as_capable: self.as_capable,
            neighbor_rate_ratio: self.neighbor_rate_ratio,
            utc_offset: self.utc_offset,
            syncs: self.syncs,
            delay_responses: self.delay_responses,
            announces: self.announces,
            pdelay_responses: self.pdelay_responses,
        }
    }

    /// The oldest thing that's happened that hasn't been asked for.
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

    fn set_state(&mut self, to: State) {
        if self.state != to {
            self.note(Event::State { from: self.state, to });
            self.state = to;
        }
    }

    fn restart_announce_timer(&mut self, now: i64) {
        let log = self
            .parent
            .and_then(|parent| self.foreign.iter().flatten().find(|f| f.sender == parent))
            .map_or(self.config.log_announce_interval, |f| f.log_interval);
        self.announce_deadline = now + i64::from(self.config.announce_receipt_timeout) * interval(log);
    }

    /// When something next needs doing, in local time, if nothing comes in first.
    pub fn next_deadline(&self) -> i64 {
        let mut next = self.announce_deadline;
        if self.state == State::Master {
            next = next.min(self.next_announce).min(self.next_sync);
        }
        if matches!(self.state, State::Slave | State::Uncalibrated) && self.config.delay == DelayMechanism::E2E {
            next = next.min(self.next_delay_req);
        }
        if self.config.delay == DelayMechanism::P2P {
            next = next.min(self.next_pdelay);
        }
        if self.pending.iter().any(Option::is_some) {
            next = i64::MIN;
        }
        next
    }

    // The best master clock algorithm.

    fn own_dataset(&self) -> Dataset {
        Dataset::own(
            self.config.priority1,
            self.config.quality,
            self.config.priority2,
            self.identity,
        )
    }

    fn best_foreign(&self, now: i64) -> Option<(Foreign, Dataset)> {
        let mut best: Option<(Foreign, Dataset)> = None;
        for foreign in self.foreign.iter().flatten().filter(|f| f.qualified(now)) {
            let dataset = Dataset::of_announce(&foreign.announce, foreign.sender, self.identity);
            if best.is_none_or(|(_, b)| bmca::compare(&dataset, &b).a_wins()) {
                best = Some((*foreign, dataset));
            }
        }
        best
    }

    /// §9.2.6.8's state decision event: the algorithm, and the state it recommends.
    /// A port that's listening stays so until a master qualifies or its time to hear one runs out, as figure
    /// 26 has it: `timed_out` says it has.
    fn decide(&mut self, clock: &mut dyn Clock, now: i64, timed_out: bool) {
        let best = self.best_foreign(now);
        if best.is_none() && self.state == State::Listening && !timed_out {
            return;
        }
        match bmca::recommend(
            &self.own_dataset(),
            best.as_ref().map(|(_, d)| d),
            self.config.slave_only,
        ) {
            Some(Recommended::Master) => self.become_master(clock, now),
            Some(Recommended::Slave) => {
                let Some((foreign, dataset)) = best else { return };
                self.parent_dataset = Some(dataset);
                self.utc_offset = foreign.announce.utc_offset;
                self.time_flags = foreign.flags & TIME_PROPERTY_FLAGS;
                if self.parent != Some(foreign.sender) {
                    self.parent = Some(foreign.sender);
                    self.note(Event::Parent(foreign.sender));
                    self.forget_master(clock);
                    self.set_state(State::Uncalibrated);
                }
                if !matches!(self.state, State::Slave | State::Uncalibrated) {
                    self.set_state(State::Uncalibrated);
                }
                self.restart_announce_timer(now);
            }
            Some(Recommended::Passive) => {
                self.parent = None;
                self.parent_dataset = None;
                self.set_state(State::Passive);
                self.restart_announce_timer(now);
            }
            None => {
                self.parent = None;
                self.parent_dataset = None;
                self.set_state(State::Listening);
                self.restart_announce_timer(now);
            }
        }
    }

    fn become_master(&mut self, clock: &mut dyn Clock, now: i64) {
        // A clock that's lost its master holds to the servo's estimate of the frequency, not to its last
        // output, which has the last sample's noise in it, times the proportional term.
        if matches!(self.state, State::Slave | State::Uncalibrated) && self.servo_state == ServoState::Locked {
            clock.set_rate_ppb(now, -self.servo.drift());
        }
        self.parent = None;
        self.parent_dataset = None;
        if self.state != State::Master {
            self.set_state(State::Master);
            self.next_announce = now;
            self.next_sync = now;
        }
        // What it learned of UTC and the timescale from the last grandmaster, it goes on saying, as a clock in
        // holdover would: a slave of both would otherwise see them 37 s apart.
    }

    /// Starts afresh with a new master: nothing measured against the last one carries over.
    fn forget_master(&mut self, clock: &dyn Clock) {
        self.sync_waiting = None;
        self.last_sync = None;
        self.delay_req = None;
        self.mean_path_delay = None;
        self.delays.clear();
        self.offset = None;
        self.servo = PiServo::new(self.config.servo, -clock.rate_ppb());
        self.servo
            .set_interval(interval(self.config.log_sync_interval) as f64 / 1e9);
        self.servo_state = ServoState::Unlocked;
    }

    /// Timers: the master's Announces given up on, foreign masters forgotten.
    pub fn poll(&mut self, clock: &mut dyn Clock, now: i64) {
        let mut changed = false;
        for slot in &mut self.foreign {
            if let Some(foreign) = slot {
                let timeout = i64::from(self.config.announce_receipt_timeout) * interval(foreign.log_interval);
                if now - foreign.received[1] > timeout {
                    *slot = None;
                    changed = true;
                }
            }
        }
        if self.state != State::Master && now >= self.announce_deadline {
            // §9.2.6.11: ANNOUNCE_RECEIPT_TIMEOUT_EXPIRES. Its master's record goes with it.
            if let Some(parent) = self.parent {
                for slot in &mut self.foreign {
                    if slot.is_some_and(|f| f.sender == parent) {
                        *slot = None;
                    }
                }
            }
            self.restart_announce_timer(now);
            self.decide(clock, now, true);
            return;
        }
        if changed {
            self.decide(clock, now, false);
        }
    }

    // Coming in.

    /// Takes a message that came in at local time `rx`.
    pub fn receive(&mut self, clock: &mut dyn Clock, data: &[u8], rx: i64) {
        let Some(Message { header, body }) = message::parse(data) else {
            return;
        };
        let sdo = u8::from(self.config.gptp);
        if header.domain != self.config.domain || header.sdo != sdo || header.source.clock == self.identity.clock {
            return;
        }
        match body {
            Body::Announce(announce) => self.on_announce(clock, &header, &announce, rx),
            Body::Sync { origin } => self.on_sync(clock, &header, origin, rx),
            Body::FollowUp { precise_origin, .. } => self.on_follow_up(clock, &header, precise_origin, rx),
            Body::DelayReq { .. } => self.on_delay_req(clock, &header, rx),
            Body::DelayResp { receive, requesting } => self.on_delay_resp(clock, &header, receive, requesting),
            Body::PdelayReq { .. } => self.on_pdelay_req(clock, &header, rx),
            Body::PdelayResp {
                request_receipt,
                requesting,
            } => self.on_pdelay_resp(&header, request_receipt, requesting, rx),
            Body::PdelayRespFollowUp {
                response_origin,
                requesting,
            } => self.on_pdelay_resp_follow_up(&header, response_origin, requesting),
            Body::Other => {}
        }
    }

    fn on_announce(&mut self, clock: &mut dyn Clock, header: &Header, announce: &Announce, rx: i64) {
        // §9.5.3: an Announce that's come round through this clock, or from too far, isn't a master.
        if announce.steps_removed >= 255 {
            return;
        }
        if self.config.gptp && announce.path[..announce.path_len.min(MAX_PATH_TRACE)].contains(&self.identity.clock) {
            return;
        }
        if self.config.gptp && !self.as_capable {
            return;
        }
        self.announces = self.announces.wrapping_add(1);
        let index = self
            .foreign
            .iter()
            .position(|f| f.is_some_and(|f| f.sender == header.source))
            .or_else(|| self.foreign.iter().position(Option::is_none));
        let Some(index) = index else { return };
        let previous = self.foreign[index];
        let (received, count) = match previous {
            Some(f) => ([f.received[1], rx], f.count.saturating_add(1)),
            None => ([rx, rx], 1),
        };
        self.foreign[index] = Some(Foreign {
            sender: header.source,
            announce: *announce,
            flags: header.flags,
            log_interval: header.log_interval,
            received,
            count,
        });
        if self.parent == Some(header.source) {
            self.restart_announce_timer(rx);
        }
        self.decide(clock, rx, false);
    }

    fn is_from_parent(&self, header: &Header) -> bool {
        matches!(self.state, State::Slave | State::Uncalibrated) && self.parent == Some(header.source)
    }

    fn on_sync(&mut self, clock: &mut dyn Clock, header: &Header, origin: Timestamp, rx: i64) {
        if !self.is_from_parent(header) {
            return;
        }
        self.syncs = self.syncs.wrapping_add(1);
        if header.flags & FLAG_TWO_STEP != 0 {
            self.sync_waiting = Some((header.sequence, rx, header.correction_nanos()));
        } else {
            self.sync_waiting = None;
            self.synchronize(clock, rx, origin.to_nanos() + header.correction_nanos(), rx);
        }
    }

    fn on_follow_up(&mut self, clock: &mut dyn Clock, header: &Header, precise_origin: Timestamp, now: i64) {
        if !self.is_from_parent(header) {
            return;
        }
        let Some((sequence, t2, correction)) = self.sync_waiting else {
            return;
        };
        if sequence != header.sequence {
            return;
        }
        self.sync_waiting = None;
        let t1 = precise_origin.to_nanos() + correction + header.correction_nanos();
        self.synchronize(clock, t2, t1, now);
    }

    /// A Sync whose times are known: `t2` the local time it came, `t1` the master's when it went, corrected.
    fn synchronize(&mut self, clock: &mut dyn Clock, t2_local: i64, t1: i64, now: i64) {
        let t2 = clock.at(t2_local);
        self.last_sync = Some((t2_local, t1));
        let delay = match self.config.delay {
            DelayMechanism::E2E => self.mean_path_delay,
            DelayMechanism::P2P => self.link_delay,
        };
        let measured = match self.config.delay {
            DelayMechanism::E2E => self.delays.count,
            DelayMechanism::P2P => self.link_delays.count,
        };
        // One measurement of the delay isn't enough to step a clock by.
        let (Some(delay), DELAYS_BEFORE_SYNC..) = (delay, measured) else {
            return;
        };
        let offset = t2 - t1 - delay;
        self.offset = Some(offset);
        let (ppb, state) = self.servo.sample(offset, t2_local);
        self.servo_state = state;
        match state {
            ServoState::Unlocked => {}
            ServoState::Jump => {
                let by = -self.servo.jump_offset();
                clock.set_rate_ppb(now, -ppb);
                clock.step(now, by);
                self.note(Event::Stepped(by));
            }
            ServoState::Locked => {
                clock.set_rate_ppb(now, -ppb);
                if self.state == State::Uncalibrated {
                    self.set_state(State::Slave);
                }
            }
        }
    }

    fn delay_req_log(&self) -> i8 {
        self.config.log_min_delay_req_interval
    }

    fn on_delay_req(&mut self, clock: &dyn Clock, header: &Header, rx: i64) {
        if self.state != State::Master || self.config.delay != DelayMechanism::E2E {
            return;
        }
        self.queue(Pending::DelayResp {
            requesting: header.source,
            sequence: header.sequence,
            correction: header.correction,
            receive: clock.at(rx),
        });
    }

    fn on_delay_resp(&mut self, clock: &dyn Clock, header: &Header, receive: Timestamp, requesting: PortIdentity) {
        if !self.is_from_parent(header) || requesting != self.identity {
            return;
        }
        let Some((sequence, Some(t3_local))) = self.delay_req else {
            return;
        };
        if sequence != header.sequence {
            return;
        }
        self.delay_req = None;
        let Some((t2_local, t1)) = self.last_sync else { return };
        self.delay_responses = self.delay_responses.wrapping_add(1);
        if header.log_interval != NO_INTERVAL {
            self.config.log_min_delay_req_interval = header.log_interval;
        }
        let t4 = receive.to_nanos() - header.correction_nanos();
        let (t2, t3) = (clock.at(t2_local), clock.at(t3_local));
        let delay = ((t2 - t1) + (t4 - t3)) / 2;
        self.mean_path_delay = Some(self.delays.push(delay));
    }

    fn on_pdelay_req(&mut self, clock: &dyn Clock, header: &Header, rx: i64) {
        if self.config.delay != DelayMechanism::P2P {
            return;
        }
        self.queue(Pending::PdelayResp {
            requesting: header.source,
            sequence: header.sequence,
            receipt: clock.at(rx),
        });
    }

    fn on_pdelay_resp(&mut self, header: &Header, receipt: Timestamp, requesting: PortIdentity, rx: i64) {
        if requesting != self.identity || header.sequence != self.pdelay.sequence || self.pdelay.t1.is_none() {
            return;
        }
        self.pdelay.t2 = Some(receipt.to_nanos());
        self.pdelay.t4 = Some(rx);
        self.pdelay.correction = header.correction_nanos();
        if header.flags & FLAG_TWO_STEP == 0 {
            // One step: t3 is t2, and the residence time is in the correction.
            self.finish_pdelay(receipt.to_nanos(), 0);
        }
    }

    fn on_pdelay_resp_follow_up(&mut self, header: &Header, origin: Timestamp, requesting: PortIdentity) {
        if requesting != self.identity || header.sequence != self.pdelay.sequence || self.pdelay.t4.is_none() {
            return;
        }
        self.finish_pdelay(origin.to_nanos(), header.correction_nanos());
    }

    /// §11.4.2 and 802.1AS-2020 §11.2.19.3: the link delay, from the neighbour's times and this one's.
    fn finish_pdelay(&mut self, t3: i64, correction: i64) {
        let (Some(t1), Some(t2), Some(t4)) = (self.pdelay.t1, self.pdelay.t2, self.pdelay.t4) else {
            return;
        };
        if self.pdelay.answered {
            return;
        }
        self.pdelay.answered = true;
        self.pdelay_responses = self.pdelay_responses.wrapping_add(1);
        self.lost_responses = 0;
        // The neighbour's rate over this clock's, from the oldest pair of times kept to the newest.
        self.rate_pairs.rotate_right(1);
        self.rate_pairs[0] = (t3, t4);
        self.rate_count = (self.rate_count + 1).min(RATE_PAIRS);
        if self.rate_count > 1 {
            let (old_t3, old_t4) = self.rate_pairs[self.rate_count - 1];
            if t4 > old_t4 {
                self.neighbor_rate_ratio = (t3 - old_t3) as f64 / (t4 - old_t4) as f64;
            }
        }
        let turnaround = (t4 - t1) as f64 * self.neighbor_rate_ratio;
        let delay = ((turnaround - (t3 - t2) as f64) as i64 - self.pdelay.correction - correction) / 2;
        let delay = self.link_delays.push(delay);
        self.link_delay = Some(delay);
        let capable = (!self.config.gptp || delay <= self.config.neighbor_prop_delay_thresh) && self.rate_count > 1;
        self.set_as_capable(capable);
    }

    fn set_as_capable(&mut self, capable: bool) {
        if self.as_capable != capable {
            self.as_capable = capable;
            self.note(Event::AsCapable(capable));
        }
    }

    // Going out.

    fn queue(&mut self, pending: Pending) {
        if let Some(slot) = self.pending.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(pending);
        }
    }

    fn header(&self, kind: u8, sequence: u16, log_interval: i8) -> Header {
        Header {
            sdo: u8::from(self.config.gptp),
            kind,
            version: message::VERSION,
            length: 0,
            domain: self.config.domain,
            flags: 0,
            correction: 0,
            source: self.identity,
            sequence,
            log_interval,
        }
    }

    /// Writes the next message that should go now into `out`, which has room for [`message::MAX_MESSAGE`].
    /// If it's an event message, `transmitted` has to be told when it went, before this is asked again.
    pub fn transmit(&mut self, clock: &dyn Clock, now: i64, out: &mut [u8]) -> Option<Tx> {
        if let Some(pending) = self.pending[0].take() {
            self.pending.rotate_left(1);
            return Some(self.write_pending(pending, out));
        }
        let gptp_ready = !self.config.gptp || self.as_capable;
        if self.state == State::Master && gptp_ready && now >= self.next_announce {
            self.next_announce = now + interval(self.config.log_announce_interval);
            return Some(self.write_announce(clock, now, out));
        }
        if self.state == State::Master && gptp_ready && now >= self.next_sync {
            self.next_sync = now + interval(self.config.log_sync_interval);
            self.sequence_sync = self.sequence_sync.wrapping_add(1);
            let mut header = self.header(message::SYNC, self.sequence_sync, self.config.log_sync_interval);
            header.flags = FLAG_TWO_STEP | self.time_flags;
            let body = Body::Sync {
                origin: Timestamp::from_nanos(clock.at(now)),
            };
            self.sent = Some(Sent::Sync(self.sequence_sync));
            return Some(self.tx(&header, &body, out));
        }
        if matches!(self.state, State::Slave | State::Uncalibrated)
            && self.config.delay == DelayMechanism::E2E
            && self.last_sync.is_some()
            && now >= self.next_delay_req
        {
            self.next_delay_req = now + interval(self.delay_req_log());
            self.sequence_delay_req = self.sequence_delay_req.wrapping_add(1);
            self.delay_req = Some((self.sequence_delay_req, None));
            let header = self.header(message::DELAY_REQ, self.sequence_delay_req, NO_INTERVAL);
            let body = Body::DelayReq {
                origin: Timestamp::from_nanos(clock.at(now)),
            };
            self.sent = Some(Sent::DelayReq(self.sequence_delay_req));
            return Some(self.tx(&header, &body, out));
        }
        if self.config.delay == DelayMechanism::P2P && now >= self.next_pdelay {
            self.next_pdelay = now + interval(self.config.log_pdelay_req_interval);
            if self.pdelay.t1.is_some() && !self.pdelay.answered {
                self.lost_responses = self.lost_responses.saturating_add(1);
                if self.lost_responses > ALLOWED_LOST_RESPONSES {
                    self.set_as_capable(false);
                    self.rate_count = 0;
                }
            }
            self.sequence_pdelay = self.sequence_pdelay.wrapping_add(1);
            self.pdelay = PdelayExchange {
                sequence: self.sequence_pdelay,
                ..PdelayExchange::default()
            };
            let header = self.header(
                message::PDELAY_REQ,
                self.sequence_pdelay,
                self.config.log_pdelay_req_interval,
            );
            let body = Body::PdelayReq {
                origin: Timestamp::from_nanos(clock.at(now)),
            };
            self.sent = Some(Sent::PdelayReq(self.sequence_pdelay));
            return Some(self.tx(&header, &body, out));
        }
        None
    }

    fn tx(&self, header: &Header, body: &Body, out: &mut [u8]) -> Tx {
        let length = message::write(header, body, out);
        let kind = out[0] & 0x0f;
        Tx {
            length,
            kind,
            event: message::is_event(kind),
            peer: matches!(
                kind,
                message::PDELAY_REQ | message::PDELAY_RESP | message::PDELAY_RESP_FOLLOW_UP
            ),
        }
    }

    fn write_announce(&mut self, clock: &dyn Clock, now: i64, out: &mut [u8]) -> Tx {
        self.sequence_announce = self.sequence_announce.wrapping_add(1);
        let mut header = self.header(
            message::ANNOUNCE,
            self.sequence_announce,
            self.config.log_announce_interval,
        );
        header.flags = self.time_flags;
        let mut path = [[0; 8]; MAX_PATH_TRACE];
        path[0] = self.identity.clock;
        let announce = Announce {
            origin: Timestamp::from_nanos(clock.at(now)),
            utc_offset: self.utc_offset,
            priority1: self.config.priority1,
            quality: self.config.quality,
            priority2: self.config.priority2,
            grandmaster: self.identity.clock,
            steps_removed: 0,
            time_source: self.config.time_source,
            path,
            path_len: usize::from(self.config.gptp),
        };
        self.tx(&header, &Body::Announce(announce), out)
    }

    fn write_pending(&mut self, pending: Pending, out: &mut [u8]) -> Tx {
        match pending {
            Pending::FollowUp { sequence, origin } => {
                let mut header = self.header(message::FOLLOW_UP, sequence, self.config.log_sync_interval);
                header.flags = self.time_flags;
                let body = Body::FollowUp {
                    precise_origin: Timestamp::from_nanos(origin),
                    info: self.config.gptp.then(FollowUpInfo::default),
                };
                self.tx(&header, &body, out)
            }
            Pending::DelayResp {
                requesting,
                sequence,
                correction,
                receive,
            } => {
                let mut header = self.header(message::DELAY_RESP, sequence, self.config.log_min_delay_req_interval);
                header.correction = correction;
                let body = Body::DelayResp {
                    receive: Timestamp::from_nanos(receive),
                    requesting,
                };
                self.tx(&header, &body, out)
            }
            Pending::PdelayResp {
                requesting,
                sequence,
                receipt,
            } => {
                let mut header = self.header(message::PDELAY_RESP, sequence, NO_INTERVAL);
                header.flags = FLAG_TWO_STEP;
                let body = Body::PdelayResp {
                    request_receipt: Timestamp::from_nanos(receipt),
                    requesting,
                };
                self.sent = Some(Sent::PdelayResp { requesting, sequence });
                self.tx(&header, &body, out)
            }
            Pending::PdelayRespFollowUp {
                requesting,
                sequence,
                origin,
            } => {
                let header = self.header(message::PDELAY_RESP_FOLLOW_UP, sequence, NO_INTERVAL);
                let body = Body::PdelayRespFollowUp {
                    response_origin: Timestamp::from_nanos(origin),
                    requesting,
                };
                self.tx(&header, &body, out)
            }
        }
    }

    /// Says when the event message `transmit` last wrote went, in local time.
    pub fn transmitted(&mut self, clock: &dyn Clock, tx: i64) {
        match self.sent.take() {
            Some(Sent::Sync(sequence)) => self.queue(Pending::FollowUp {
                sequence,
                origin: clock.at(tx),
            }),
            Some(Sent::DelayReq(sequence)) => {
                if let Some((waiting, at)) = &mut self.delay_req
                    && *waiting == sequence
                {
                    *at = Some(tx);
                }
            }
            Some(Sent::PdelayReq(sequence)) => {
                if self.pdelay.sequence == sequence {
                    self.pdelay.t1 = Some(tx);
                }
            }
            Some(Sent::PdelayResp { requesting, sequence }) => self.queue(Pending::PdelayRespFollowUp {
                requesting,
                sequence,
                origin: clock.at(tx),
            }),
            None => {}
        }
    }

    /// Whether the UTC offset it's saying is one a grandmaster said was right.
    pub fn utc_offset_valid(&self) -> bool {
        self.time_flags & FLAG_UTC_OFFSET_VALID != 0
    }
}
