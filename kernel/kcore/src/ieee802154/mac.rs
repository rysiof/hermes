//! The MAC's rules for a device that isn't beaconing: unslotted CSMA-CA, retransmission until an
//! acknowledgement comes, which frames a device takes and which it acknowledges, and the duplicates it
//! drops. IEEE 802.15.4-2006 §7.5.1.4, §7.5.6.3 and §7.5.6.2, with the 2.4 GHz O-QPSK PHY's timing.
//!
//! [`transmit`] runs a frame's whole life on a [`Phy`], which is the radio and a clock: a host test's is
//! a script, and the kernel's is the driver.

use super::frame::{Address, BROADCAST, Frame, FrameType};

/// One symbol of the 2.4 GHz O-QPSK PHY, in microseconds: 62.5 ksymbol/s.
pub const SYMBOL_US: u32 = 16;
/// aUnitBackoffPeriod, 20 symbols.
pub const UNIT_BACKOFF_US: u32 = 20 * SYMBOL_US;
/// macAckWaitDuration for this PHY: aUnitBackoffPeriod, aTurnaroundTime, phySHRDuration and an ACK's 6
/// octets at 2 symbols each, 54 symbols.
pub const ACK_WAIT_US: u32 = 54 * SYMBOL_US;
/// aTurnaroundTime, 12 symbols, which an acknowledgement is sent after.
pub const TURNAROUND_US: u32 = 12 * SYMBOL_US;

/// What CSMA-CA and retransmission are allowed, as the PIB's attributes are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Params {
    /// macMinBE.
    pub min_be: u8,
    /// macMaxBE.
    pub max_be: u8,
    /// macMaxCSMABackoffs.
    pub max_backoffs: u8,
    /// macMaxFrameRetries.
    pub max_retries: u8,
}

impl Params {
    /// The standard's defaults.
    pub const DEFAULT: Params = Params {
        min_be: 3,
        max_be: 5,
        max_backoffs: 4,
        max_retries: 3,
    };
}

/// Unslotted CSMA-CA's state for one try at the channel: NB and BE.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Csma {
    nb: u8,
    be: u8,
    params: Params,
}

impl Csma {
    pub fn new(params: Params) -> Self {
        Csma {
            nb: 0,
            be: params.min_be.min(params.max_be),
            params,
        }
    }

    /// How long to back off before the next CCA, given a random number: a whole number of unit backoff
    /// periods, from 0 to 2^BE - 1.
    pub fn backoff_us(&self, random: u32) -> u32 {
        let periods = random & ((1u32 << self.be) - 1);
        periods * UNIT_BACKOFF_US
    }

    /// The channel was busy: NB and BE go up. False when that was the last try allowed, which is a
    /// channel access failure.
    pub fn busy(&mut self) -> bool {
        self.nb += 1;
        self.be = (self.be + 1).min(self.params.max_be);
        self.nb <= self.params.max_backoffs
    }

    pub fn backoffs(&self) -> u8 {
        self.nb
    }
}

/// A radio and a clock, as [`transmit`] needs them.
pub trait Phy {
    fn random(&mut self) -> u32;
    /// Waits this long.
    fn delay_us(&mut self, us: u32);
    /// A clear channel assessment: true if the channel's free.
    fn channel_clear(&mut self) -> bool;
    /// Sends a PSDU at once. With `ack`, then waits up to [`ACK_WAIT_US`] for an acknowledgement of that
    /// sequence number, and says if one came.
    fn send(&mut self, psdu: &[u8], ack: Option<u8>) -> bool;
}

/// How a frame's transmission ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// Sent, and acknowledged if it asked to be, after this many transmissions.
    Sent { transmissions: u8 },
    /// CSMA-CA never found the channel free.
    ChannelAccessFailure { transmissions: u8 },
    /// It asked for an acknowledgement and none came, after this many.
    NoAck { transmissions: u8 },
}

/// Sends a PSDU by CSMA-CA, and again while it asks for an acknowledgement and none comes, up to
/// macMaxFrameRetries more times, each with CSMA-CA of its own. `ack` is the sequence number to see
/// acknowledged, or none for a frame that doesn't ask.
pub fn transmit(phy: &mut impl Phy, params: Params, psdu: &[u8], ack: Option<u8>) -> Outcome {
    let mut transmissions = 0;
    loop {
        let mut csma = Csma::new(params);
        loop {
            let wait = csma.backoff_us(phy.random());
            phy.delay_us(wait);
            if phy.channel_clear() {
                break;
            }
            if !csma.busy() {
                return Outcome::ChannelAccessFailure { transmissions };
            }
        }
        transmissions += 1;
        let acked = phy.send(psdu, ack);
        if ack.is_none() || acked {
            return Outcome::Sent { transmissions };
        }
        if transmissions > params.max_retries {
            return Outcome::NoAck { transmissions };
        }
    }
}

/// Who this device is, for deciding which frames are for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Identity {
    pub pan: u16,
    /// Its short address, or [`super::frame::NO_SHORT`] or [`BROADCAST`] for none.
    pub short: u16,
    pub extended: u64,
    /// A PAN coordinator also takes frames with no destination address.
    pub coordinator: bool,
}

/// Why a frame wasn't taken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dropped {
    /// Its FCS was wrong, or it didn't parse.
    Bad,
    /// For another PAN or another device.
    NotForUs,
    /// An acknowledgement, which is the transmitter's, not the receiver's.
    Ack,
    /// A frame that's been taken already: a retransmission whose acknowledgement was lost.
    Duplicate,
}

/// What to do with a frame that's come in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Verdict {
    /// Whether to send an acknowledgement, which is so even of a duplicate.
    pub ack: bool,
    /// Whether to pass it up.
    pub take: Result<(), Dropped>,
}

impl Identity {
    fn is_us(&self, dst: Address) -> bool {
        match dst {
            Address::Short(short) => short == BROADCAST || (short == self.short && short != super::frame::NO_SHORT),
            Address::Extended(ext) => ext == self.extended,
            Address::None => false,
        }
    }

    /// The third level of filtering, §7.5.6.2: the frame type, then the PAN and the address.
    pub fn accepts(&self, frame: &Frame<'_>) -> Result<(), Dropped> {
        let header = &frame.header;
        if header.frame_type == FrameType::Ack {
            return Err(Dropped::Ack);
        }
        if let Some(pan) = header.dst_pan
            && pan != BROADCAST
            && pan != self.pan
        {
            return Err(Dropped::NotForUs);
        }
        match header.dst {
            Address::None => {
                // Only a PAN coordinator takes a frame with no destination, from its own PAN.
                let ours = header.src_pan == Some(self.pan);
                if header.frame_type == FrameType::Beacon || (self.coordinator && ours) {
                    Ok(())
                } else {
                    Err(Dropped::NotForUs)
                }
            }
            dst if self.is_us(dst) => Ok(()),
            _ => Err(Dropped::NotForUs),
        }
    }
}

/// The last sequence number from each of the most recent sources, for dropping retransmissions.
pub struct Duplicates<const N: usize> {
    seen: [Option<(Address, u8)>; N],
    next: usize,
}

impl<const N: usize> Default for Duplicates<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Duplicates<N> {
    pub const fn new() -> Self {
        Duplicates {
            seen: [None; N],
            next: 0,
        }
    }

    /// Notes a frame's source and sequence number, and says whether it's the same as the last from there.
    pub fn check(&mut self, src: Address, seq: u8) -> bool {
        if src == Address::None {
            return false;
        }
        if let Some(entry) = self.seen.iter_mut().flatten().find(|(address, _)| *address == src) {
            let duplicate = entry.1 == seq;
            entry.1 = seq;
            return duplicate;
        }
        self.seen[self.next] = Some((src, seq));
        self.next = (self.next + 1) % N;
        false
    }
}

/// Decides what to do with a PSDU that's come in: whether it's acknowledged, and whether it's taken.
/// A frame that asks for an acknowledgement gets one if it's for this device alone, even if it's a
/// duplicate, as its sender didn't hear the last.
pub fn receive<const N: usize>(identity: &Identity, duplicates: &mut Duplicates<N>, psdu: &[u8]) -> Verdict {
    let Ok(frame) = Frame::parse(psdu) else {
        return Verdict {
            ack: false,
            take: Err(Dropped::Bad),
        };
    };
    if let Err(why) = identity.accepts(&frame) {
        return Verdict {
            ack: false,
            take: Err(why),
        };
    }
    let header = &frame.header;
    let unicast = !header.dst.is_broadcast() && header.dst != Address::None && header.dst_pan != Some(BROADCAST);
    let ack = header.ack_request && unicast;
    let take = if duplicates.check(header.src, header.seq) {
        Err(Dropped::Duplicate)
    } else {
        Ok(())
    };
    Verdict { ack, take }
}
