//! ICMsg, Zephyr's inter-core messaging: one endpoint, two packet buffers, one each way, and a mailbox signal that
//! says one has something. What's decided is here, as Zephyr's `icmsg.c` decides it; the kernel's backend holds
//! the memory, the mailbox and the thread.
//!
//! Before anything's sent, the two ends have to find each other, by one of three ways a devicetree's `unbound`
//! chooses:
//!
//! - `disable`, ICMsg as it was first: each end starts its own buffer and writes a magic packet in it, and is
//!   bound once it's read the other's. An end that starts again can't be told from one that's carrying on.
//! - `enable`: each end has a session, a 16-bit number above 0 that's new each time it opens, and says it in
//!   the handshake word of the buffer it reads. Each acknowledges the other's in the handshake word of the
//!   buffer it writes, and is bound once its own is acknowledged. A packet that comes once the other's session
//!   has changed is not given to anyone, and the end is unbound.
//! - `detect`: `enable`, unless the other end has written the magic packet, in which case `disable`.

use super::pbuf::{Pbuf, PbufError};
use crate::regs::Regs;

/// The packet that says "I'm here" without sessions: "Em1l1K0rn3li4".
pub const MAGIC: [u8; 13] = [
    0x45, 0x6d, 0x31, 0x6c, 0x31, 0x4b, 0x30, 0x72, 0x6e, 0x33, 0x6c, 0x69, 0x34,
];
/// A session that says the end is gone.
pub const SID_DISCONNECTED: u32 = 0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unbound {
    Disable,
    Enable,
    Detect,
}

impl Unbound {
    /// From the devicetree's `unbound`.
    pub const fn from_name(name: &str) -> Self {
        match name.as_bytes() {
            b"enable" => Self::Enable,
            b"detect" => Self::Detect,
            _ => Self::Disable,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Off,
    InitializingSidDisabled,
    InitializingSidEnabled,
    InitializingSidDetect,
    ConnectedSidDisabled,
    ConnectedSidEnabled,
    Disconnected,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IcmsgError {
    AlreadyOpen,
    /// Not bound yet.
    Busy,
    /// An empty message, which ICMsg can't send.
    NoData,
    Pbuf(PbufError),
}

impl IcmsgError {
    pub const fn errno(self) -> i32 {
        match self {
            Self::AlreadyOpen => -120, // EALREADY
            Self::Busy => -16,
            Self::NoData => -61,
            Self::Pbuf(error) => error.errno(),
        }
    }
}

/// What a look at the buffers came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Outcome {
    /// It's bound: the endpoint's `bound` is to be called.
    pub bound: bool,
    /// It was bound and isn't now.
    pub unbound: bool,
    /// A message of this length, in the buffer that was given.
    pub received: Option<usize>,
    /// The other end is to be signalled.
    pub notify: bool,
    /// There's more to look at straight away.
    pub rerun: bool,
}

fn rx_handshake(local_req: u32, remote_ack: u32) -> u32 {
    local_req | remote_ack << 16
}

pub struct Icmsg {
    pub tx: Pbuf,
    pub rx: Pbuf,
    mode: Unbound,
    state: State,
    local_sid: u32,
    remote_sid: u32,
}

impl Icmsg {
    /// `tx` and `rx` with handshake words unless `mode` is `Disable`.
    pub const fn new(tx: Pbuf, rx: Pbuf, mode: Unbound) -> Self {
        Self {
            tx,
            rx,
            mode,
            state: State::Off,
            local_sid: 0,
            remote_sid: SID_DISCONNECTED,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn is_bound(&self) -> bool {
        matches!(self.state, State::ConnectedSidDisabled | State::ConnectedSidEnabled)
    }

    fn start_tx_with_magic(&mut self, mem: &mut impl Regs) -> Result<(), IcmsgError> {
        self.tx.tx_init(mem);
        self.tx.write(mem, &MAGIC).map_err(IcmsgError::Pbuf)?;
        Ok(())
    }

    /// Opens it: after this, the other end is to be signalled. Opening again after it's been unbound starts a
    /// new session.
    pub fn open(&mut self, mem: &mut impl Regs) -> Result<(), IcmsgError> {
        match self.mode {
            Unbound::Disable => {
                if self.state != State::Off {
                    return Err(IcmsgError::AlreadyOpen);
                }
                self.state = State::InitializingSidDisabled;
            }
            Unbound::Enable => self.state = State::InitializingSidEnabled,
            Unbound::Detect => self.state = State::InitializingSidDetect,
        }
        self.rx.rx_init();
        if self.mode == Unbound::Disable {
            if let Err(error) = self.start_tx_with_magic(mem) {
                self.state = State::Off;
                return Err(error);
            }
            return Ok(());
        }
        // A new session, not the one the other end last acknowledged, nor the one this end last had.
        let tx_handshake = self.tx.handshake_read(mem);
        let acknowledged = tx_handshake >> 16;
        self.local_sid = self.rx.handshake_read(mem) & 0xffff;
        self.remote_sid = SID_DISCONNECTED;
        loop {
            self.local_sid = (self.local_sid + 1) & 0xffff;
            if self.local_sid != acknowledged && self.local_sid != SID_DISCONNECTED {
                break;
            }
        }
        self.rx
            .handshake_write(mem, rx_handshake(self.local_sid, SID_DISCONNECTED));
        Ok(())
    }

    /// Closes it, telling the other end if there are sessions: it's to be signalled after.
    pub fn close(&mut self, mem: &mut impl Regs) {
        if self.mode != Unbound::Disable {
            self.rx
                .handshake_write(mem, rx_handshake(SID_DISCONNECTED, SID_DISCONNECTED));
        }
        self.state = State::Off;
    }

    /// Sends a message: then the other end is to be signalled. While the other end's session is over, what's
    /// sent goes nowhere, as Zephyr's does, so that a sender that hasn't heard yet isn't stopped.
    pub fn send(&mut self, mem: &mut impl Regs, message: &[u8]) -> Result<usize, IcmsgError> {
        if self.state == State::Disconnected {
            return Ok(message.len());
        }
        if !self.is_bound() {
            return Err(IcmsgError::Busy);
        }
        if message.is_empty() {
            return Err(IcmsgError::NoData);
        }
        self.tx.write(mem, message).map_err(IcmsgError::Pbuf)
    }

    /// Looks at the buffers after a signal, or after `rerun`: a message read goes into `buffer`.
    pub fn process(&mut self, mem: &mut impl Regs, buffer: &mut [u8]) -> Outcome {
        let mut outcome = Outcome::default();
        let state = self.state;
        match state {
            State::InitializingSidDetect => {
                let mut magic = [0u8; MAGIC.len()];
                if self.rx.initial(mem, &mut magic) == Ok(MAGIC.len()) && magic == MAGIC {
                    // The other end has no sessions: do as it does.
                    if self.start_tx_with_magic(mem).is_err() {
                        self.state = State::Off;
                        return outcome;
                    }
                    self.state = State::InitializingSidDisabled;
                    outcome.notify = true;
                    outcome.rerun = true;
                    return outcome;
                }
                self.handshake(mem, &mut outcome);
            }
            State::InitializingSidEnabled => self.handshake(mem, &mut outcome),
            State::InitializingSidDisabled | State::ConnectedSidDisabled | State::ConnectedSidEnabled => {
                let available = self.rx.next_len(mem).unwrap_or(0);
                let mut len = 0;
                if available > 0 && available <= buffer.len() {
                    len = self.rx.read(mem, buffer).unwrap_or(0);
                }
                if state == State::ConnectedSidEnabled {
                    // A message is the other end's only if its session is the one this end acknowledged.
                    let remote_req = self.tx.handshake_read(mem) & 0xffff;
                    if remote_req != self.remote_sid {
                        self.state = State::Disconnected;
                        outcome.unbound = true;
                        return outcome;
                    }
                }
                if available == 0 || len == 0 {
                    return outcome;
                }
                if state == State::InitializingSidDisabled {
                    // Longer is allowed, for a later version of the protocol.
                    if len < MAGIC.len() || buffer[..MAGIC.len()] != MAGIC {
                        return outcome;
                    }
                    self.state = State::ConnectedSidDisabled;
                    outcome.bound = true;
                    outcome.notify = true;
                } else {
                    outcome.received = Some(len);
                }
                outcome.rerun = self.rx.next_len(mem).unwrap_or(0) > 0;
            }
            State::Off | State::Disconnected => {}
        }
        outcome
    }

    /// The sessions' handshake: the other end's acknowledged once it's asked for a new one, and this end's bound
    /// once its own is acknowledged.
    fn handshake(&mut self, mem: &mut impl Regs, outcome: &mut Outcome) {
        let tx_handshake = self.tx.handshake_read(mem);
        let remote_req = tx_handshake & 0xffff;
        let local_ack = tx_handshake >> 16;
        if remote_req != self.remote_sid && remote_req != SID_DISCONNECTED {
            // The other end reads its indexes before it looks at the sessions, and asks for nothing more once it's
            // asked for a new one, so the buffer can be started again.
            self.tx.tx_init(mem);
            self.remote_sid = remote_req;
            self.rx
                .handshake_write(mem, rx_handshake(self.local_sid, self.remote_sid));
            outcome.notify = true;
        }
        if local_ack == self.local_sid && self.remote_sid != SID_DISCONNECTED {
            self.state = State::ConnectedSidEnabled;
            outcome.bound = true;
            outcome.rerun = true;
            outcome.notify = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::pbuf::tests::Shared;
    use super::super::pbuf::{Config, Pbuf};
    use super::*;
    use std::vec;
    use std::vec::Vec;

    const SIZE: usize = 256;

    /// Two ends on one memory, each one's transmit buffer the other's receive.
    fn ends(a_mode: Unbound, b_mode: Unbound) -> (Shared, Icmsg, Icmsg) {
        let shake = |mode| mode != Unbound::Disable;
        let a_to_b = Config::new(0, SIZE, 0, shake(a_mode)).unwrap();
        let b_to_a = Config::new(SIZE, SIZE, 0, shake(b_mode)).unwrap();
        let a = Icmsg::new(Pbuf::new(a_to_b), Pbuf::new(b_to_a), a_mode);
        let b = Icmsg::new(Pbuf::new(b_to_a), Pbuf::new(a_to_b), b_mode);
        (Shared(vec![0; 2 * SIZE / 4]), a, b)
    }

    /// Signals going both ways until neither has anything to say: what each was told.
    fn settle(mem: &mut Shared, a: &mut Icmsg, b: &mut Icmsg) -> (Vec<Outcome>, Vec<Outcome>) {
        let mut buffer = [0u8; 128];
        let (mut seen_a, mut seen_b) = (Vec::new(), Vec::new());
        let (mut to_a, mut to_b) = (true, true);
        for _ in 0..20 {
            if !to_a && !to_b {
                break;
            }
            if to_b {
                to_b = false;
                loop {
                    let outcome = b.process(mem, &mut buffer);
                    to_a |= outcome.notify;
                    seen_b.push(outcome);
                    if !outcome.rerun {
                        break;
                    }
                }
            }
            if to_a {
                to_a = false;
                loop {
                    let outcome = a.process(mem, &mut buffer);
                    to_b |= outcome.notify;
                    seen_a.push(outcome);
                    if !outcome.rerun {
                        break;
                    }
                }
            }
        }
        (seen_a, seen_b)
    }

    fn bound(seen: &[Outcome]) -> usize {
        seen.iter().filter(|o| o.bound).count()
    }

    fn exchange(mem: &mut Shared, a: &mut Icmsg, b: &mut Icmsg) {
        let mut buffer = [0u8; 128];
        assert_eq!(a.send(mem, b"ping"), Ok(4));
        assert_eq!(b.process(mem, &mut buffer).received, Some(4));
        assert_eq!(&buffer[..4], b"ping");
        assert_eq!(b.send(mem, b"pong!"), Ok(5));
        assert_eq!(a.process(mem, &mut buffer).received, Some(5));
        assert_eq!(&buffer[..5], b"pong!");
    }

    #[test]
    fn without_sessions_each_end_is_bound_by_the_others_magic() {
        let (mut mem, mut a, mut b) = ends(Unbound::Disable, Unbound::Disable);
        a.open(&mut mem).unwrap();
        assert_eq!(a.send(&mut mem, b"early"), Err(IcmsgError::Busy));
        b.open(&mut mem).unwrap();
        let (seen_a, seen_b) = settle(&mut mem, &mut a, &mut b);
        assert_eq!((bound(&seen_a), bound(&seen_b)), (1, 1));
        exchange(&mut mem, &mut a, &mut b);
        assert_eq!(a.open(&mut mem), Err(IcmsgError::AlreadyOpen));
    }

    #[test]
    fn with_sessions_each_end_is_bound_once_its_session_is_acknowledged() {
        let (mut mem, mut a, mut b) = ends(Unbound::Enable, Unbound::Enable);
        a.open(&mut mem).unwrap();
        // Before the other end's there, nothing's bound however often it's looked at.
        let mut buffer = [0u8; 16];
        assert_eq!(a.process(&mut mem, &mut buffer), Outcome::default());
        b.open(&mut mem).unwrap();
        let (seen_a, seen_b) = settle(&mut mem, &mut a, &mut b);
        assert_eq!((bound(&seen_a), bound(&seen_b)), (1, 1));
        assert!(a.is_bound() && b.is_bound());
        exchange(&mut mem, &mut a, &mut b);
    }

    #[test]
    fn a_message_after_the_other_end_starts_again_unbinds_it_and_a_new_session_binds_again() {
        let (mut mem, mut a, mut b) = ends(Unbound::Enable, Unbound::Enable);
        a.open(&mut mem).unwrap();
        b.open(&mut mem).unwrap();
        settle(&mut mem, &mut a, &mut b);
        let first = b.local_sid;
        // b starts again, as a machine reset would have it: a new session, never the old one.
        b.close(&mut mem);
        b.open(&mut mem).unwrap();
        assert_ne!(b.local_sid, first);
        assert_ne!(b.local_sid, SID_DISCONNECTED);
        let mut buffer = [0u8; 16];
        let outcome = a.process(&mut mem, &mut buffer);
        assert!(outcome.unbound, "{outcome:?}");
        assert_eq!(a.state(), State::Disconnected);
        assert_eq!(
            a.send(&mut mem, b"lost"),
            Ok(4),
            "what's sent while disconnected goes nowhere"
        );
        // a opens again, and both bind on the new sessions.
        a.open(&mut mem).unwrap();
        let (seen_a, seen_b) = settle(&mut mem, &mut a, &mut b);
        assert_eq!((bound(&seen_a), bound(&seen_b)), (1, 1));
        exchange(&mut mem, &mut a, &mut b);
    }

    #[test]
    fn detect_binds_with_either_kind_of_other_end() {
        let (mut mem, mut a, mut b) = ends(Unbound::Detect, Unbound::Enable);
        a.open(&mut mem).unwrap();
        b.open(&mut mem).unwrap();
        let (seen_a, seen_b) = settle(&mut mem, &mut a, &mut b);
        assert_eq!((bound(&seen_a), bound(&seen_b)), (1, 1));
        assert_eq!(a.state(), State::ConnectedSidEnabled);
        exchange(&mut mem, &mut a, &mut b);

        // Against an end without sessions, whose buffers have no handshake word where detect's have, as Zephyr's:
        // with cache lines of 8 bytes or more, the indexes and data are where they are either way.
        let with = |at| Config::new(at, SIZE, 8, true).unwrap();
        let without = |at| Config::new(at, SIZE, 8, false).unwrap();
        assert_eq!(with(0).data, without(0).data);
        let mut a = Icmsg::new(Pbuf::new(with(0)), Pbuf::new(with(SIZE)), Unbound::Detect);
        let mut b = Icmsg::new(Pbuf::new(without(SIZE)), Pbuf::new(without(0)), Unbound::Disable);
        let mut mem = Shared(vec![0; 2 * SIZE / 4]);
        b.open(&mut mem).unwrap();
        a.open(&mut mem).unwrap();
        settle(&mut mem, &mut a, &mut b);
        assert_eq!(a.state(), State::ConnectedSidDisabled);
        assert!(b.is_bound());
    }

    #[test]
    fn a_wrong_magic_doesnt_bind() {
        let (mut mem, mut a, mut b) = ends(Unbound::Disable, Unbound::Disable);
        a.open(&mut mem).unwrap();
        b.tx.tx_init(&mut mem);
        b.tx.write(&mut mem, b"Em1l1K0rn3li5").unwrap();
        let mut buffer = [0u8; 32];
        let outcome = a.process(&mut mem, &mut buffer);
        assert!(!outcome.bound);
        assert!(!a.is_bound());
    }

    #[test]
    fn an_empty_message_isnt_sent() {
        let (mut mem, mut a, mut b) = ends(Unbound::Disable, Unbound::Disable);
        a.open(&mut mem).unwrap();
        b.open(&mut mem).unwrap();
        settle(&mut mem, &mut a, &mut b);
        assert_eq!(a.send(&mut mem, b""), Err(IcmsgError::NoData));
    }
}
