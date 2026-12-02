//! A simulated air for the host's tests: link layers, each as a radio driver would run it, sharing channels in
//! virtual time. A receiver hears a packet that starts while it's ready on that channel and access address, and
//! whose address comes before its deadline; the packet then ends after its airtime at 1M, as on a chip. What's
//! heard can be lost or corrupted on the way, by the test's say, and what's sent is kept, for tests to look at.

use super::Instant;
use super::ll::{ADDRESS_US, Action, Air as AirParams, LinkLayer, Step, airtime};
use std::boxed::Box;
use std::vec::Vec;

/// A node: a link layer, and whatever runs above it, which is given a turn after everything the link layer's told.
pub trait Station {
    fn ll(&mut self) -> &mut LinkLayer;

    /// After each callback, at `now`: whatever's above the link layer gets to run.
    fn after(&mut self, _now: Instant) {}

    /// The station itself, for a test to get at what's above the link layer.
    fn any(&mut self) -> &mut dyn core::any::Any;
}

impl Station for LinkLayer {
    fn ll(&mut self) -> &mut LinkLayer {
        self
    }

    fn any(&mut self) -> &mut dyn core::any::Any {
        self
    }
}

/// What becomes of a packet on its way from one node to another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fate {
    Deliver,
    Lose,
    /// Heard, with a bad CRC.
    Corrupt,
}

#[derive(Clone, Debug)]
enum Radio {
    Idle,
    /// Asked for, not yet started.
    Scheduled(Action),
    Sending {
        end: Instant,
    },
    Listening {
        air: AirParams,
        deadline: Option<Instant>,
    },
    Hearing {
        pdu: Vec<u8>,
        crc_ok: bool,
        address: Instant,
        end: Instant,
    },
}

/// One packet on air.
#[derive(Clone, Debug)]
pub struct Sent {
    pub from: usize,
    pub at: Instant,
    pub channel: u8,
    pub access_address: u32,
    pub pdu: Vec<u8>,
}

pub struct Node {
    pub station: Box<dyn Station>,
    radio: Radio,
    wake: Option<Instant>,
    /// Off the air: nothing's sent or heard, as if out of range.
    pub deaf: bool,
}

pub struct Sim {
    pub nodes: Vec<Node>,
    pub now: Instant,
    pub sent: Vec<Sent>,
    pub fate: Decide,
    /// What a forger on the air does to a packet that's delivered, by the sender and the receiver: it's heard with a
    /// good CRC, whatever it's been made.
    pub tamper: Option<Tamper>,
}

pub type Tamper = Box<dyn FnMut(usize, usize, &mut Vec<u8>)>;

/// Decides each delivery, by the sender, the receiver and the PDU.
pub type Decide = Box<dyn FnMut(usize, usize, &[u8]) -> Fate>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    // In this order at the same instant: a receiver ready at a packet's start hears it.
    StartListening,
    StartSending,
    Finish,
    Wake,
}

impl Sim {
    pub fn new(stations: Vec<Box<dyn Station>>) -> Self {
        let nodes = stations
            .into_iter()
            .map(|station| Node {
                station,
                radio: Radio::Idle,
                wake: None,
                deaf: false,
            })
            .collect();
        Self {
            nodes,
            now: Instant(1_000),
            sent: Vec::new(),
            fate: Box::new(|_, _, _| Fate::Deliver),
            tamper: None,
        }
    }

    pub fn ll(&mut self, node: usize) -> &mut LinkLayer {
        self.nodes[node].station.ll()
    }

    /// Lets each node's link layer act on what it's been asked to do, as a driver does after a command.
    pub fn kick(&mut self) {
        let now = self.now;
        for i in 0..self.nodes.len() {
            let n = &mut self.nodes[i];
            if !n.station.ll().take_reschedule() {
                continue;
            }
            // A driver aborts what's unbounded for it, and leaves an exchange to finish.
            let interruptible = matches!(
                n.radio,
                Radio::Idle | Radio::Scheduled(Action::Idle) | Radio::Listening { deadline: None, .. }
            ) || matches!(n.radio, Radio::Scheduled(Action::Receive { deadline: None, .. }));
            if interruptible {
                let step = n.station.ll().wake(now);
                self.apply(i, step);
            }
        }
    }

    fn apply(&mut self, i: usize, step: Step) {
        let n = &mut self.nodes[i];
        n.radio = match step.action {
            Action::Idle => Radio::Idle,
            action => Radio::Scheduled(action),
        };
        n.wake = step.wake;
        let now = self.now;
        n.station.after(now);
    }

    fn next(&self) -> Option<(Instant, Kind, usize)> {
        let mut best: Option<(Instant, Kind, usize)> = None;
        let mut consider = |t: Instant, k: Kind, i: usize| {
            let t = if t.is_before(self.now) { self.now } else { t };
            let better = match best {
                None => true,
                Some((bt, bk, _)) => t.is_before(bt) || (t == bt && k < bk),
            };
            if better {
                best = Some((t, k, i));
            }
        };
        for (i, n) in self.nodes.iter().enumerate() {
            match &n.radio {
                Radio::Scheduled(Action::Transmit { at, .. }) => consider(*at, Kind::StartSending, i),
                Radio::Scheduled(Action::Receive { at, .. }) => consider(*at, Kind::StartListening, i),
                Radio::Sending { end } | Radio::Hearing { end, .. } => consider(*end, Kind::Finish, i),
                Radio::Listening { deadline: Some(d), .. } => consider(*d, Kind::Finish, i),
                _ => {}
            }
            let wakeable = matches!(
                n.radio,
                Radio::Idle
                    | Radio::Listening { deadline: None, .. }
                    | Radio::Scheduled(Action::Receive { deadline: None, .. })
            );
            if let (Some(w), true) = (n.wake, wakeable) {
                consider(w, Kind::Wake, i);
            }
        }
        best
    }

    /// Runs until `us` microseconds from now.
    pub fn run_for(&mut self, us: u32) {
        let until = self.now.add(us);
        self.run_until(until, |_| false);
    }

    /// Runs until `until`, or until `done` says so after a step, returning whether it did.
    pub fn run_until(&mut self, until: Instant, mut done: impl FnMut(&mut Sim) -> bool) -> bool {
        self.kick();
        while let Some((t, kind, i)) = self.next() {
            if until.is_before(t) {
                break;
            }
            self.now = t;
            self.event(kind, i);
            self.kick();
            if done(self) {
                return true;
            }
        }
        self.now = until;
        false
    }

    fn event(&mut self, kind: Kind, i: usize) {
        let now = self.now;
        match (kind, self.nodes[i].radio.clone()) {
            (Kind::StartListening, Radio::Scheduled(Action::Receive { air, deadline, .. })) => {
                self.nodes[i].radio = Radio::Listening { air, deadline };
            }
            (Kind::StartSending, Radio::Scheduled(Action::Transmit { air, .. })) => {
                let pdu = self.nodes[i].station.ll().tx_pdu().to_vec();
                let end = now.add(airtime(pdu.len() - 2));
                self.nodes[i].radio = Radio::Sending { end };
                if self.nodes[i].deaf {
                    return;
                }
                self.sent.push(Sent {
                    from: i,
                    at: now,
                    channel: air.channel,
                    access_address: air.access_address,
                    pdu: pdu.clone(),
                });
                let address = now.add(ADDRESS_US);
                for j in 0..self.nodes.len() {
                    if j == i || self.nodes[j].deaf {
                        continue;
                    }
                    let Radio::Listening {
                        air: listening,
                        deadline,
                    } = self.nodes[j].radio
                    else {
                        continue;
                    };
                    if listening != air || deadline.is_some_and(|d| d.is_before(address)) {
                        continue;
                    }
                    let mut heard = pdu.clone();
                    let crc_ok = match (self.fate)(i, j, &pdu) {
                        Fate::Lose => continue,
                        Fate::Deliver => {
                            if let Some(t) = &mut self.tamper {
                                t(i, j, &mut heard);
                            }
                            true
                        }
                        Fate::Corrupt => {
                            // A bit gone wrong in the payload, or the header if there's none, as noise does.
                            let at = if heard.len() > 2 { heard.len() - 1 } else { 0 };
                            heard[at] ^= 0x10;
                            false
                        }
                    };
                    self.nodes[j].radio = Radio::Hearing {
                        pdu: heard,
                        crc_ok,
                        address,
                        end,
                    };
                }
            }
            (Kind::Finish, Radio::Sending { end }) => {
                let step = self.nodes[i].station.ll().transmitted(end, now);
                self.apply(i, step);
            }
            (
                Kind::Finish,
                Radio::Hearing {
                    pdu,
                    crc_ok,
                    address,
                    end,
                },
            ) => {
                let step = self.nodes[i]
                    .station
                    .ll()
                    .received(&pdu, crc_ok, -40, address, end, now);
                self.apply(i, step);
            }
            (Kind::Finish, Radio::Listening { .. }) => {
                let step = self.nodes[i].station.ll().timed_out(now);
                self.apply(i, step);
            }
            (Kind::Wake, _) => {
                let step = self.nodes[i].station.ll().wake(now);
                self.apply(i, step);
            }
            _ => {}
        }
    }
}
