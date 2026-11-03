//! A DroneCAN node, which was UAVCAN v0, on a CAN controller: it says how it is with `NodeStatus` once a
//! second, answers `GetNodeInfo`, asks it of others, and sends and takes ESC raw commands. The protocol is in
//! `kcore::can::dronecan`, and this is a controller and a queue. Zephyr has no DroneCAN: this does what
//! libcanard and a small loop around it do.
//!
//! ```ignore
//! static NODE: dronecan::Node = dronecan::Node::new();
//! let node = NODE.start(can, 10, &IDENTITY)?;
//! node.on_raw_command(|source, commands| { ... });
//! loop {
//!     node.spin(10)?;      // takes frames in and sends NodeStatus when it's time, for up to 10 ms
//! }
//! ```
//!
//! A filter's callback, perhaps in an interrupt, only queues frames, and everything else happens in whichever
//! thread calls [`Node::spin`], or waits in [`Node::request_node_info`]. Callbacks run there, with nothing
//! held, so they can use the node. A full queue loses frames, which the transfer they were part of shows.

use crate::can::{CanError, Filter, FilterId, Frame, Id};
use crate::sync::{Locked, MsgQueue};
use crate::time::{Timeout, uptime_millis};
use core::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, Ordering::Relaxed};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::can::CanRef;
pub use hermes_kcore::can::dronecan::{
    DataType, EncodeError, Header, Health, Kind, MAX_ESCS, Mode, NodeInfo, NodeStatus, RxError, SoftwareVersion,
};
use hermes_kcore::can::dronecan::{
    ESC_RAW_COMMAND, GET_NODE_INFO, MAX_NODE_ID, NODE_STATUS, Receiver, TRANSFER_TIMEOUT_MS, decode_raw_command,
    encode_raw_command, frames,
};

/// What can go wrong.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Can(CanError),
    Encode(EncodeError),
    /// Nobody answered in time.
    TimedOut,
    /// [`Node::start`] hasn't been called, or [`Node::start`] has, twice.
    NotStarted,
    AlreadyStarted,
    /// A node ID of 0 or over 127.
    InvalidNodeId,
}

impl From<CanError> for Error {
    fn from(error: CanError) -> Self {
        Self::Can(error)
    }
}

impl From<EncodeError> for Error {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}

/// What a node says of itself when asked.
pub struct Identity {
    /// Reverse domain order, by convention, such as `org.hermes.flight`.
    pub name: &'static str,
    pub software: SoftwareVersion,
    /// Major and minor.
    pub hardware: (u8, u8),
    pub unique_id: [u8; 16],
}

/// What's come in and how much of it was turned away.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    /// Whole transfers taken, of the types this node knows.
    pub transfers: u32,
    /// Frames turned away, each perhaps the end of a transfer.
    pub errors: u32,
    pub last_error: Option<RxError>,
    /// Frames lost for the queue being full.
    pub dropped: u32,
}

/// The priorities this node sends with: lower goes first. Commands to motors go before anything else.
const PRIORITY_STATUS: u8 = 24;
const PRIORITY_SERVICE: u8 = 24;
const PRIORITY_RAW_COMMAND: u8 = 8;
/// The specification's most a node can go without saying `NodeStatus`.
const STATUS_PERIOD_MS: u64 = 1000;
/// Others' statuses it remembers.
const KNOWN_NODES: usize = 8;
/// A GetNodeInfo answer with a name of 80 bytes is 122.
const BUFFER: usize = 128;

#[derive(Clone, Copy)]
struct RawFrame {
    id: u32,
    length: u8,
    data: [u8; 8],
}

struct State {
    can: CanRef,
    id: u8,
    filter: FilterId,
    identity: &'static Identity,
    receiver: Receiver<4, BUFFER>,
    started_ms: u64,
    next_status_ms: u64,
    status_transfer: u8,
    raw_transfer: u8,
    request_transfer: u8,
    /// A request it's waiting for an answer to, and the answer once it's come.
    waiting: Option<(u8, u8)>,
    answer: Option<NodeInfo>,
    known: [Option<(u8, NodeStatus)>; KNOWN_NODES],
    on_status: Option<fn(u8, &NodeStatus)>,
    on_raw_command: Option<fn(u8, &[i16])>,
    stats: Stats,
}

/// A node. It needs a static of its own, as a filter gets a plain function and a word.
pub struct Node {
    frames: MsgQueue<RawFrame, 48>,
    state: Locked<Option<State>>,
    health: AtomicU8,
    mode: AtomicU8,
    vendor_status: AtomicU16,
    dropped: AtomicU32,
}

/// What a frame calls for once the lock's let go: a callback.
enum After {
    Nothing,
    Status(fn(u8, &NodeStatus), u8, NodeStatus),
    RawCommand(fn(u8, &[i16]), u8, [i16; MAX_ESCS], usize),
}

fn on_frame(frame: &Frame, node: usize) {
    // SAFETY: `start` put a `&'static Node` there.
    let node = unsafe { &*(node as *const Node) };
    let Id::Extended(id) = frame.id() else {
        return;
    };
    if frame.is_remote() {
        return;
    }
    let mut data = [0; 8];
    data[..frame.len()].copy_from_slice(frame.bytes());
    if node
        .frames
        .put(
            RawFrame {
                id,
                length: frame.len() as u8,
                data,
            },
            Timeout::NoWait,
        )
        .is_err()
    {
        node.dropped.fetch_add(1, Relaxed);
    }
}

/// What this node knows of, and how each is checked.
fn signature_of(header: &Header) -> Option<DataType> {
    match (header.kind, header.data_type) {
        (Kind::Message, id) if id == NODE_STATUS.id => Some(NODE_STATUS),
        (Kind::Message, id) if id == ESC_RAW_COMMAND.id => Some(ESC_RAW_COMMAND),
        (Kind::Request { .. } | Kind::Response { .. }, id) if id == GET_NODE_INFO.id => Some(GET_NODE_INFO),
        _ => None,
    }
}

impl Node {
    pub const fn new() -> Self {
        Self {
            frames: MsgQueue::new(),
            state: Locked::new(None),
            health: AtomicU8::new(Health::Ok as u8),
            mode: AtomicU8::new(0),
            vendor_status: AtomicU16::new(0),
            dropped: AtomicU32::new(0),
        }
    }

    fn lock(&'static self) -> Result<crate::sync::LockedGuard<Option<State>>, Error> {
        self.state.lock(Timeout::Forever).map_err(|_| Error::NotStarted)
    }

    /// Starts listening as node `id` on a controller that's going or about to be. The first `NodeStatus`
    /// goes at the first [`Node::spin`].
    pub fn start(&'static self, can: CanRef, id: u8, identity: &'static Identity) -> Result<&'static Self, Error> {
        if !(1..=MAX_NODE_ID).contains(&id) {
            return Err(Error::InvalidNodeId);
        }
        let mut state = self.lock()?;
        if state.is_some() {
            return Err(Error::AlreadyStarted);
        }
        let filter = can.add_rx_filter(Filter::all_extended(), on_frame, core::ptr::from_ref(self) as usize)?;
        let now = uptime_millis();
        *state = Some(State {
            can,
            id,
            filter,
            identity,
            receiver: Receiver::new(id, TRANSFER_TIMEOUT_MS),
            started_ms: now,
            next_status_ms: now,
            status_transfer: 0,
            raw_transfer: 0,
            request_transfer: 0,
            waiting: None,
            answer: None,
            known: [None; KNOWN_NODES],
            on_status: None,
            on_raw_command: None,
            stats: Stats::default(),
        });
        Ok(self)
    }

    /// Stops listening. What's queued is thrown away.
    pub fn stop(&'static self) -> Result<(), Error> {
        let mut state = self.lock()?;
        let taken = state.take().ok_or(Error::NotStarted)?;
        taken.can.remove_rx_filter(taken.filter)?;
        self.frames.purge();
        Ok(())
    }

    pub fn set_health(&self, health: Health) {
        self.health.store(health as u8, Relaxed);
    }

    pub fn set_mode(&self, mode: Mode) {
        self.mode.store(mode.bits(), Relaxed);
    }

    pub fn set_vendor_status(&self, code: u16) {
        self.vendor_status.store(code, Relaxed);
    }

    /// Called with each `NodeStatus` another node sends.
    pub fn on_node_status(&'static self, callback: fn(u8, &NodeStatus)) -> Result<(), Error> {
        self.with_state(|state| state.on_status = Some(callback))
    }

    /// Called with each ESC raw command another node sends: one for each ESC, in order.
    pub fn on_raw_command(&'static self, callback: fn(u8, &[i16])) -> Result<(), Error> {
        self.with_state(|state| state.on_raw_command = Some(callback))
    }

    fn with_state<T>(&'static self, run: impl FnOnce(&mut State) -> T) -> Result<T, Error> {
        let mut state = self.lock()?;
        Ok(run(state.as_mut().ok_or(Error::NotStarted)?))
    }

    /// The last `NodeStatus` from `node`, if it's sent any.
    pub fn status_of(&'static self, node: u8) -> Result<Option<NodeStatus>, Error> {
        self.with_state(|state| {
            state
                .known
                .iter()
                .flatten()
                .find(|(id, _)| *id == node)
                .map(|(_, status)| *status)
        })
    }

    pub fn stats(&'static self) -> Result<Stats, Error> {
        let dropped = self.dropped.load(Relaxed);
        self.with_state(|state| Stats { dropped, ..state.stats })
    }

    fn status(&self, state: &State, now: u64) -> NodeStatus {
        NodeStatus {
            uptime_sec: ((now - state.started_ms) / 1000) as u32,
            health: Health::from_bits(self.health.load(Relaxed)),
            mode: Mode::from_bits(self.mode.load(Relaxed)),
            sub_mode: 0,
            vendor_specific_status_code: self.vendor_status.load(Relaxed),
        }
    }

    fn send(state: &State, header: Header, data_type: &DataType, transfer_id: u8, payload: &[u8]) -> Result<(), Error> {
        let id = Id::Extended(header.id()?);
        for frame in frames(data_type, transfer_id, payload) {
            state.can.send(&Frame::data(id, frame.bytes())?)?;
        }
        Ok(())
    }

    /// Sends a command to each ESC, in order, from -8192 to 8191.
    pub fn publish_raw_command(&'static self, commands: &[i16]) -> Result<(), Error> {
        let mut payload = [0; 35];
        let length = encode_raw_command(commands, &mut payload)?;
        let mut state = self.lock()?;
        let state = state.as_mut().ok_or(Error::NotStarted)?;
        let transfer = state.raw_transfer;
        state.raw_transfer = (transfer + 1) & 0x1f;
        let header = Header::message(PRIORITY_RAW_COMMAND, ESC_RAW_COMMAND.id, state.id);
        Self::send(state, header, &ESC_RAW_COMMAND, transfer, &payload[..length])
    }

    /// Asks `node` what it is, and waits up to `timeout_ms` for its answer, taking frames in meanwhile.
    pub fn request_node_info(&'static self, node: u8, timeout_ms: u64) -> Result<NodeInfo, Error> {
        if !(1..=MAX_NODE_ID).contains(&node) {
            return Err(Error::InvalidNodeId);
        }
        {
            let mut state = self.lock()?;
            let state = state.as_mut().ok_or(Error::NotStarted)?;
            let transfer = state.request_transfer;
            state.request_transfer = (transfer + 1) & 0x1f;
            state.waiting = Some((node, transfer));
            state.answer = None;
            let header = Header {
                priority: PRIORITY_SERVICE,
                data_type: GET_NODE_INFO.id,
                kind: Kind::Request { destination: node },
                source: state.id,
            };
            Self::send(state, header, &GET_NODE_INFO, transfer, &[])?;
        }
        let deadline = uptime_millis() + timeout_ms;
        loop {
            let answer = self.with_state(|state| {
                let answer = state.answer.take();
                if answer.is_some() {
                    state.waiting = None;
                }
                answer
            })?;
            if let Some(answer) = answer {
                return Ok(answer);
            }
            let now = uptime_millis();
            if now >= deadline {
                self.with_state(|state| state.waiting = None)?;
                return Err(Error::TimedOut);
            }
            // Somebody else may be spinning and take the answer in, so look again now and then.
            self.spin((deadline - now).min(10))?;
        }
    }

    /// Takes frames in for up to `timeout_ms`, and sends `NodeStatus` when it's due.
    pub fn spin(&'static self, timeout_ms: u64) -> Result<(), Error> {
        let deadline = uptime_millis() + timeout_ms;
        loop {
            let now = uptime_millis();
            let next_status = self.publish_status_if_due(now)?;
            if now >= deadline {
                return Ok(());
            }
            let wait = deadline.min(next_status) - now;
            if let Ok(frame) = self.frames.get(Timeout::from_millis(wait.max(1))) {
                let after = self.handle(&frame)?;
                Self::call(after);
                // Whatever else has come is taken without waiting.
                while let Ok(frame) = self.frames.get(Timeout::NoWait) {
                    let after = self.handle(&frame)?;
                    Self::call(after);
                }
            }
        }
    }

    fn call(after: After) {
        match after {
            After::Nothing => {}
            After::Status(callback, source, status) => callback(source, &status),
            After::RawCommand(callback, source, commands, count) => callback(source, &commands[..count]),
        }
    }

    /// Returns when the next one's due.
    fn publish_status_if_due(&'static self, now: u64) -> Result<u64, Error> {
        let mut state = self.lock()?;
        let state = state.as_mut().ok_or(Error::NotStarted)?;
        if now >= state.next_status_ms {
            let payload = self.status(state, now).encode()?;
            let transfer = state.status_transfer;
            state.status_transfer = (transfer + 1) & 0x1f;
            state.next_status_ms = now + STATUS_PERIOD_MS;
            let header = Header::message(PRIORITY_STATUS, NODE_STATUS.id, state.id);
            Self::send(state, header, &NODE_STATUS, transfer, &payload)?;
        }
        Ok(state.next_status_ms)
    }

    fn handle(&'static self, frame: &RawFrame) -> Result<After, Error> {
        let now = uptime_millis();
        let mut guard = self.lock()?;
        let state = guard.as_mut().ok_or(Error::NotStarted)?;
        // A controller that hands back what it sends, as the loopback one does, shows this node its own.
        if Header::from_id(frame.id).source == state.id {
            return Ok(After::Nothing);
        }
        let transfer =
            match state
                .receiver
                .accept(frame.id, &frame.data[..usize::from(frame.length)], now, signature_of)
            {
                Ok(Some(transfer)) => transfer,
                Ok(None) => return Ok(After::Nothing),
                Err(error) => {
                    state.stats.errors += 1;
                    state.stats.last_error = Some(error);
                    return Ok(After::Nothing);
                }
            };
        let (header, transfer_id) = (transfer.header, transfer.transfer_id);
        let mut payload = [0; BUFFER];
        let length = transfer.payload.len();
        payload[..length].copy_from_slice(transfer.payload);
        let payload = &payload[..length];
        state.stats.transfers += 1;
        match header.kind {
            Kind::Message if header.data_type == NODE_STATUS.id => {
                let Some(status) = NodeStatus::decode(payload) else {
                    return Ok(After::Nothing);
                };
                let slot = state
                    .known
                    .iter()
                    .position(|known| known.is_some_and(|(id, _)| id == header.source))
                    .or_else(|| state.known.iter().position(Option::is_none));
                if let Some(slot) = slot {
                    state.known[slot] = Some((header.source, status));
                }
                Ok(state.on_status.map_or(After::Nothing, |callback| {
                    After::Status(callback, header.source, status)
                }))
            }
            Kind::Message => {
                let Some((commands, count)) = decode_raw_command(payload) else {
                    return Ok(After::Nothing);
                };
                Ok(state.on_raw_command.map_or(After::Nothing, |callback| {
                    After::RawCommand(callback, header.source, commands, count)
                }))
            }
            Kind::Request { .. } => {
                let identity = state.identity;
                let info = NodeInfo::new(
                    self.status(state, now),
                    identity.software,
                    identity.hardware,
                    identity.unique_id,
                    identity.name,
                )?;
                let mut out = [0; BUFFER];
                let length = info.encode(&mut out)?;
                let header = Header {
                    priority: header.priority,
                    data_type: GET_NODE_INFO.id,
                    kind: Kind::Response {
                        destination: header.source,
                    },
                    source: state.id,
                };
                Self::send(state, header, &GET_NODE_INFO, transfer_id, &out[..length])?;
                Ok(After::Nothing)
            }
            Kind::Response { .. } => {
                if state.waiting == Some((header.source, transfer_id)) {
                    state.answer = NodeInfo::decode(payload);
                }
                Ok(After::Nothing)
            }
            Kind::Anonymous { .. } => Ok(After::Nothing),
        }
    }
}

impl Default for Node {
    fn default() -> Self {
        Self::new()
    }
}
