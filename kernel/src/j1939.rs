//! SAE J1939 on a CAN controller: a node that claims an address, sends and takes parameter groups of any size
//! up to 1785 bytes, and keeps to those it's asked for. The machines are in `kcore::can::j1939`; this is the
//! controller and the clock.
//!
//! A node belongs to one thread, which drives it with `poll`, as nothing happens to it in between: each
//! frame for it waits in its `Inbox`, which a controller's filter fills from an interrupt.
//!
//! ```ignore
//! static INBOX: Inbox = Inbox::new();
//! let mut node = Node::open(&INBOX, can, Name::new(true, 0, 0, 0, 0x81, 0, 0, 0x123, 1), 0x30)?;
//! node.start();
//! node.accept(Pgn(0xfeca))?;
//! node.poll(300, &mut |message| { /* a whole message */ })?;
//! node.send(6, Pgn(61444), GLOBAL, &[0; 8])?;
//! ```

use crate::can::{CanError, Filter, FilterId, Frame, Id};
use crate::sync::MsgQueue;
use crate::time::{Timeout, uptime_millis};
use hermes_drivers::can::CanRef;
pub use hermes_kcore::can::j1939::{
    AbortReason, AddressClaimer, ClaimState, DEFAULT_PRIORITY, GLOBAL, Header, MAX_TP_MESSAGE, NULL_ADDRESS, Name, Out,
    PGN_ADDRESS_CLAIMED, PGN_REQUEST, PGN_TP_CM, PGN_TP_DT, Pgn, Received, SendStep, TpReceiver, TpSender,
    request_frame,
};

/// What can go wrong.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Can(CanError),
    /// There's no address claimed yet, or none to be had.
    NoAddress,
    /// A message of more than a frame is already on its way.
    Busy,
    /// Longer than 1785 bytes.
    TooLong,
    /// The other end gave up, or this one did.
    Aborted(AbortReason),
    /// A PGN filter list that's full.
    NoRoom,
    TimedOut,
}

impl From<CanError> for Error {
    fn from(error: CanError) -> Self {
        Self::Can(error)
    }
}

#[derive(Clone, Copy)]
struct Raw {
    id: u32,
    len: u8,
    data: [u8; 8],
}

/// Where a node's frames wait for it. It has to be a static, as a controller's filter gets a plain function and a word.
pub struct Inbox {
    frames: MsgQueue<Raw, 64>,
}

impl Inbox {
    pub const fn new() -> Self {
        Self {
            frames: MsgQueue::new(),
        }
    }
}

impl Default for Inbox {
    fn default() -> Self {
        Self::new()
    }
}

fn on_frame(frame: &Frame, inbox: usize) {
    // SAFETY: `open` put a `&'static Inbox` there.
    let inbox = unsafe { &*(inbox as *const Inbox) };
    let Id::Extended(id) = frame.id() else {
        return;
    };
    // J1939 is classic frames: what's longer isn't for it.
    if frame.is_fd() || frame.is_remote() || frame.len() > 8 {
        return;
    }
    let mut data = [0; 8];
    data[..frame.len()].copy_from_slice(frame.bytes());
    // Full, it's lost, and a transfer it was part of times out, as on a bus.
    let _ = inbox.frames.put(
        Raw {
            id,
            len: frame.len() as u8,
            data,
        },
        Timeout::NoWait,
    );
}

/// A whole message, of one frame or of many.
#[derive(Clone, Copy, Debug)]
pub struct Message<'a> {
    pub pgn: Pgn,
    pub priority: u8,
    pub source: u8,
    /// `GLOBAL` for a broadcast.
    pub destination: u8,
    pub data: &'a [u8],
}

/// How many messages by the transport protocol a node takes at once, from different nodes.
const RECEIVERS: usize = 2;
/// How many packets it asks for at a time.
const PER_CTS: u8 = 8;
/// How many groups a node can be asked to keep to.
const MAX_ACCEPTED: usize = 8;

/// A J1939 node on a controller, taking and sending messages of up to `N` bytes. It keeps three buffers of
/// that, so the default of 1785 makes it about 5.5 KiB, on the stack of whatever thread has it.
pub struct Node<const N: usize = MAX_TP_MESSAGE> {
    inbox: &'static Inbox,
    can: CanRef,
    filter: FilterId,
    claimer: AddressClaimer,
    receivers: [TpReceiver<N>; RECEIVERS],
    sender: Option<TpSender>,
    outgoing: [u8; N],
    outgoing_length: usize,
    /// How the last message sent by the transport protocol ended, once it has.
    sent: Option<Result<(), AbortReason>>,
    accepted: [Option<Pgn>; MAX_ACCEPTED],
}

impl<const N: usize> Node<N> {
    /// A node on a controller that's going or about to be, with its NAME and the address it would like.
    pub fn open(inbox: &'static Inbox, can: CanRef, name: Name, preferred: u8) -> Result<Self, Error> {
        while inbox.frames.get(Timeout::NoWait).is_ok() {}
        let filter = can.add_rx_filter(Filter::all_extended(), on_frame, core::ptr::from_ref(inbox) as usize)?;
        Ok(Self {
            inbox,
            can,
            filter,
            claimer: AddressClaimer::new(name, preferred),
            receivers: [TpReceiver::new(NULL_ADDRESS, PER_CTS); RECEIVERS],
            sender: None,
            outgoing: [0; N],
            outgoing_length: 0,
            sent: None,
            accepted: [None; MAX_ACCEPTED],
        })
    }

    fn transmit(&self, out: &Out) -> Result<(), Error> {
        let frame = Frame::data(Id::Extended(out.header.id()), out.bytes())?;
        Ok(self.can.send(&frame)?)
    }

    /// Claims its address. It's had once 250 ms go by with nobody minding, which `poll` sees to.
    pub fn start(&mut self) -> Result<(), Error> {
        let claim = self.claimer.start(uptime_millis());
        self.transmit(&claim)
    }

    pub fn address(&self) -> Option<u8> {
        self.claimer.address()
    }

    pub fn state(&self) -> ClaimState {
        self.claimer.state()
    }

    pub fn name(&self) -> Name {
        self.claimer.name()
    }

    /// Keeps to this group, and any others asked for so: a message of any other isn't handed on. With none
    /// asked for, all are.
    pub fn accept(&mut self, pgn: Pgn) -> Result<(), Error> {
        if self.accepted.contains(&Some(pgn)) {
            return Ok(());
        }
        let slot = self
            .accepted
            .iter_mut()
            .find(|slot| slot.is_none())
            .ok_or(Error::NoRoom)?;
        *slot = Some(pgn);
        Ok(())
    }

    /// How many packets of a transfer to this node it asks for at once, 8 unless told: fewer on a controller
    /// whose FIFO holds few frames, as the sender sends them all at once.
    pub fn set_packets_per_cts(&mut self, packets: u8) {
        self.receivers
            .iter_mut()
            .for_each(|receiver| receiver.set_per_cts(packets));
    }

    fn is_accepted(&self, pgn: Pgn) -> bool {
        self.accepted.iter().all(Option::is_none) || self.accepted.contains(&Some(pgn))
    }

    /// Asks a node, or all of them, for a group.
    pub fn request(&mut self, pgn: Pgn, destination: u8) -> Result<(), Error> {
        let source = self.claimer.source();
        self.transmit(&request_frame(pgn, source, destination))
    }

    /// Sends a message: in a frame if it fits, and otherwise by the transport protocol, a broadcast to
    /// `GLOBAL` and flow-controlled to one node. That goes on in `poll`, and `sent` says how it ended.
    pub fn send(&mut self, priority: u8, pgn: Pgn, destination: u8, data: &[u8]) -> Result<(), Error> {
        let source = self.address().ok_or(Error::NoAddress)?;
        if data.len() <= 8 {
            let header = Header {
                priority,
                pgn,
                destination: if pgn.is_pdu1() { destination } else { GLOBAL },
                source,
            };
            let frame = Frame::data(Id::Extended(header.id()), data)?;
            return Ok(self.can.send(&frame)?);
        }
        if self.sender.is_some() {
            return Err(Error::Busy);
        }
        if data.len() > N {
            return Err(Error::TooLong);
        }
        let sender = TpSender::new(pgn, data.len(), source, destination).map_err(|_| Error::TooLong)?;
        self.outgoing[..data.len()].copy_from_slice(data);
        self.outgoing_length = data.len();
        self.sender = Some(sender);
        self.sent = None;
        self.progress(uptime_millis())
    }

    /// Whether a message of many frames is still going.
    pub fn sending(&self) -> bool {
        self.sender.is_some()
    }

    /// How the last message of many frames ended, once it has.
    pub fn sent(&self) -> Option<Result<(), AbortReason>> {
        self.sent
    }

    /// Sends what the transport protocol has to send now.
    fn progress(&mut self, now: u64) -> Result<(), Error> {
        while let Some(sender) = &mut self.sender {
            match sender.next(now, &self.outgoing[..self.outgoing_length]) {
                SendStep::Send(out) => self.transmit(&out)?,
                SendStep::WaitUntil(_) => return Ok(()),
                SendStep::Finished => {
                    self.sender = None;
                    self.sent = Some(Ok(()));
                }
                SendStep::Failed(reason) => {
                    self.sender = None;
                    self.sent = Some(Err(reason));
                }
            }
        }
        Ok(())
    }

    fn next_deadline(&mut self, now: u64) -> Option<u64> {
        let mut soonest = self.claimer.next_deadline();
        for receiver in &self.receivers {
            soonest = match (soonest, receiver.next_deadline()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        if let Some(sender) = &mut self.sender {
            // A copy, to ask when without doing anything.
            let mut look = *sender;
            if let SendStep::WaitUntil(at) = look.next(now, &self.outgoing[..self.outgoing_length]) {
                soonest = Some(soonest.map_or(at, |soonest| soonest.min(at)));
            } else {
                soonest = Some(now);
            }
        }
        soonest
    }

    /// Waits up to `wait_ms` for a frame, and does what it says, and what time passing does. Each whole message
    /// for this node that it keeps to goes to `on_message`.
    pub fn poll(&mut self, wait_ms: u64, on_message: &mut dyn FnMut(&Message)) -> Result<(), Error> {
        let now = uptime_millis();
        let wait_ms = match self.next_deadline(now) {
            Some(deadline) => wait_ms.min(deadline.saturating_sub(now).max(1)),
            None => wait_ms,
        };
        let wait = if wait_ms == 0 {
            Timeout::NoWait
        } else {
            Timeout::from_millis(wait_ms)
        };
        if let Ok(raw) = self.inbox.frames.get(wait) {
            self.on_raw(&raw, on_message)?;
            // And anything else that's come meanwhile.
            while let Ok(raw) = self.inbox.frames.get(Timeout::NoWait) {
                self.on_raw(&raw, on_message)?;
            }
        }
        let now = uptime_millis();
        let address = self.address();
        if let Some(out) = self.claimer.poll(now) {
            self.transmit(&out)?;
        }
        if self.address() != address {
            let own = self.claimer.source();
            self.receivers.iter_mut().for_each(|receiver| receiver.set_address(own));
        }
        for index in 0..RECEIVERS {
            if let Received::Aborted(_, Some(out)) = self.receivers[index].poll(now) {
                self.transmit(&out)?;
            }
        }
        self.progress(now)
    }

    fn on_raw(&mut self, raw: &Raw, on_message: &mut dyn FnMut(&Message)) -> Result<(), Error> {
        let now = uptime_millis();
        let header = Header::from_id(raw.id);
        let data = &raw.data[..usize::from(raw.len)];
        let before = self.claimer.source();
        if let Some(out) = self.claimer.on_frame(now, header, data) {
            self.transmit(&out)?;
        }
        if self.claimer.source() != before {
            let own = self.claimer.source();
            self.receivers.iter_mut().for_each(|receiver| receiver.set_address(own));
        }
        let Some(own) = self.address() else {
            return Ok(());
        };
        // What it sent itself, heard back on a loopback.
        if header.source == own {
            return Ok(());
        }
        let for_us = header.destination == own || header.destination == GLOBAL;
        match header.pgn.0 {
            PGN_ADDRESS_CLAIMED => Ok(()),
            PGN_TP_CM | PGN_TP_DT => {
                if let Some(sender) = &mut self.sender {
                    let _ = sender.on_frame(now, header, data);
                }
                self.on_transport(now, header, data, on_message)?;
                self.progress(now)
            }
            _ if for_us && self.is_accepted(header.pgn) => {
                on_message(&Message {
                    pgn: header.pgn,
                    priority: header.priority,
                    source: header.source,
                    destination: header.destination,
                    data,
                });
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// A transfer's frame goes to the receiver that's taking that source's, or a free one.
    fn on_transport(
        &mut self,
        now: u64,
        header: Header,
        data: &[u8],
        on_message: &mut dyn FnMut(&Message),
    ) -> Result<(), Error> {
        let index = self
            .receivers
            .iter()
            .position(|receiver| receiver.is_busy() && receiver.source() == header.source)
            .or_else(|| self.receivers.iter().position(|receiver| !receiver.is_busy()))
            .unwrap_or(0);
        match self.receivers[index].on_frame(now, header, data) {
            Received::Nothing | Received::Aborted(_, None) => Ok(()),
            Received::Send(out) | Received::Aborted(_, Some(out)) => self.transmit(&out),
            Received::Message {
                pgn,
                source,
                destination,
                size,
                reply,
            } => {
                if let Some(reply) = reply {
                    self.transmit(&reply)?;
                }
                if self.is_accepted(pgn) {
                    on_message(&Message {
                        pgn,
                        priority: DEFAULT_PRIORITY,
                        source,
                        destination,
                        data: &self.receivers[index].message()[..size],
                    });
                }
                Ok(())
            }
        }
    }

    /// Sends a message and drives the node until it's gone, or `timeout_ms` is up, with what comes meanwhile to
    /// `on_message`.
    pub fn send_and_wait(
        &mut self,
        priority: u8,
        pgn: Pgn,
        destination: u8,
        data: &[u8],
        timeout_ms: u64,
        on_message: &mut dyn FnMut(&Message),
    ) -> Result<(), Error> {
        self.send(priority, pgn, destination, data)?;
        let until = uptime_millis().saturating_add(timeout_ms);
        while self.sending() {
            if uptime_millis() >= until {
                return Err(Error::TimedOut);
            }
            self.poll(10, on_message)?;
        }
        match self.sent {
            None | Some(Ok(())) => Ok(()),
            Some(Err(reason)) => Err(Error::Aborted(reason)),
        }
    }
}

impl<const N: usize> Drop for Node<N> {
    fn drop(&mut self) {
        let _ = self.can.remove_rx_filter(self.filter);
    }
}
