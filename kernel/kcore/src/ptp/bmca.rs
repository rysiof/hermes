//! The best master clock algorithm's comparison of two data sets, as IEEE 1588-2019 §9.3.4's figures 34
//! and 35 have it, and the state an ordinary clock's one port is recommended to take (§9.3.3).

use super::message::{Announce, ClockIdentity, ClockQuality, PortIdentity};
use core::cmp::Ordering;

/// What's compared of a grandmaster and the path to it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Dataset {
    pub priority1: u8,
    pub quality: ClockQuality,
    pub priority2: u8,
    pub grandmaster: ClockIdentity,
    pub steps_removed: u16,
    /// The port that sent the Announce, and the one that took it in.
    pub sender: PortIdentity,
    pub receiver: PortIdentity,
}

impl Dataset {
    /// The clock's own, as D0 is: itself as grandmaster, no steps away.
    pub fn own(priority1: u8, quality: ClockQuality, priority2: u8, port: PortIdentity) -> Self {
        Self {
            priority1,
            quality,
            priority2,
            grandmaster: port.clock,
            steps_removed: 0,
            sender: port,
            receiver: port,
        }
    }

    /// What an Announce says, as it came in on `receiver`.
    pub fn of_announce(announce: &Announce, sender: PortIdentity, receiver: PortIdentity) -> Self {
        Self {
            priority1: announce.priority1,
            quality: announce.quality,
            priority2: announce.priority2,
            grandmaster: announce.grandmaster,
            steps_removed: announce.steps_removed,
            sender,
            receiver,
        }
    }
}

/// Which of two is better, and whether by the grandmaster or only by the path to the same one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Comparison {
    ABetter,
    BBetter,
    ABetterByTopology,
    BBetterByTopology,
    /// The same Announce came back to the port that sent it.
    Error1,
    /// The same, twice.
    Error2,
}

impl Comparison {
    pub fn a_wins(self) -> bool {
        matches!(self, Self::ABetter | Self::ABetterByTopology)
    }
}

/// Figure 34, then 35 where both have the same grandmaster. Lower is better throughout.
pub fn compare(a: &Dataset, b: &Dataset) -> Comparison {
    if a.grandmaster != b.grandmaster {
        let a_key = (
            a.priority1,
            a.quality.class,
            a.quality.accuracy,
            a.quality.variance,
            a.priority2,
            a.grandmaster,
        );
        let b_key = (
            b.priority1,
            b.quality.class,
            b.quality.accuracy,
            b.quality.variance,
            b.priority2,
            b.grandmaster,
        );
        return if a_key < b_key {
            Comparison::ABetter
        } else {
            Comparison::BBetter
        };
    }
    let (a_steps, b_steps) = (u32::from(a.steps_removed), u32::from(b.steps_removed));
    if a_steps > b_steps + 1 {
        return Comparison::BBetter;
    }
    if a_steps + 1 < b_steps {
        return Comparison::ABetter;
    }
    match a_steps.cmp(&b_steps) {
        // A is one further away: it's B's unless A came round through this clock.
        Ordering::Greater => match a.receiver.cmp(&a.sender) {
            Ordering::Less => Comparison::BBetter,
            Ordering::Greater => Comparison::BBetterByTopology,
            Ordering::Equal => Comparison::Error1,
        },
        Ordering::Less => match b.receiver.cmp(&b.sender) {
            Ordering::Less => Comparison::ABetter,
            Ordering::Greater => Comparison::ABetterByTopology,
            Ordering::Equal => Comparison::Error1,
        },
        Ordering::Equal => match a.sender.cmp(&b.sender) {
            Ordering::Less => Comparison::ABetterByTopology,
            Ordering::Greater => Comparison::BBetterByTopology,
            Ordering::Equal => match a.receiver.port.cmp(&b.receiver.port) {
                Ordering::Less => Comparison::ABetterByTopology,
                Ordering::Greater => Comparison::BBetterByTopology,
                Ordering::Equal => Comparison::Error2,
            },
        },
    }
}

/// What §9.3.3 recommends for a port.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Recommended {
    /// Be the grandmaster, from M1 (a clock of class 1 to 127) or M2 (better than anything heard).
    Master,
    /// Follow the best foreign master: S1.
    Slave,
    /// Neither: P1 or P2, which a class 1 to 127 clock takes when something better is about.
    Passive,
}

/// Figure 33, for an ordinary clock with one port, so Ebest is Erbest. `None` for the best heard is that
/// nothing's been heard. A slave-only clock is never recommended to be master, as §9.2.2.1 says.
pub fn recommend(own: &Dataset, best: Option<&Dataset>, slave_only: bool) -> Option<Recommended> {
    let Some(best) = best else {
        return (!slave_only).then_some(Recommended::Master);
    };
    let own_wins = compare(own, best).a_wins();
    if slave_only {
        return (!own_wins).then_some(Recommended::Slave);
    }
    Some(match (own.quality.class <= 127, own_wins) {
        (true, true) => Recommended::Master,
        (true, false) => Recommended::Passive,
        (false, true) => Recommended::Master,
        (false, false) => Recommended::Slave,
    })
}
