//! CANopen, CiA 301: a node with an object dictionary read from its EDS, which a master starts and stops
//! by NMT and reads and writes by SDO, and which sends and takes process data by PDO, on SYNC or on an
//! event. A machine with time passed in, in milliseconds: `hermes::canopen` has the controller and the clock.
//!
//! What the node does is what its dictionary says, as in CiA 301: 0x1017 is how often it sends its
//! heartbeat, 0x1016 whose it watches, 0x1005 what a SYNC is, 0x1014 where its emergencies go, 0x1400 to
//! 0x1BFF its PDOs, and 0x1010 and 0x1011 storing and restoring the lot, which the kernel does through
//! the settings subsystem. A master changes any of it by SDO, under the rules CiA 301 has for doing so.

pub mod od;
pub mod sdo;

use od::{Abort, Dictionary};
use sdo::{Objects, SdoServer, Written};

/// The function codes of CiA 301's predefined connection set, added to a node's ID.
pub const NMT_ID: u16 = 0x000;
pub const SYNC_ID: u16 = 0x080;
pub const EMCY_BASE: u16 = 0x080;
pub const SDO_TX_BASE: u16 = 0x580;
pub const SDO_RX_BASE: u16 = 0x600;
pub const HEARTBEAT_BASE: u16 = 0x700;

/// "save" and "load", as 0x1010 and 0x1011 want them written.
pub const SAVE: u32 = 0x6576_6173;
pub const LOAD: u32 = 0x6461_6f6c;

/// The most PDOs of each direction a node has here.
pub const MAX_PDO: usize = 4;
/// The most nodes whose heartbeat it watches.
pub const MAX_CONSUMERS: usize = 8;

/// The error codes of CiA 301 that the node sends of itself.
pub const EMCY_HEARTBEAT: u16 = 0x8130;
pub const EMCY_PDO_LENGTH: u16 = 0x8210;
pub const EMCY_RPDO_TIMEOUT: u16 = 0x8250;
/// The error register's bits.
pub const REGISTER_GENERIC: u8 = 0x01;
pub const REGISTER_COMMUNICATION: u8 = 0x10;

/// A classic CAN frame with an 11-bit identifier, as CANopen's are.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Msg {
    pub id: u16,
    pub len: u8,
    /// A remote frame, asking for one.
    pub rtr: bool,
    pub data: [u8; 8],
}

impl Msg {
    pub fn new(id: u16, bytes: &[u8]) -> Self {
        let mut data = [0; 8];
        data[..bytes.len()].copy_from_slice(bytes);
        Self {
            id,
            len: bytes.len() as u8,
            rtr: false,
            data,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data[..usize::from(self.len.min(8))]
    }
}

/// A fixed ring of what's waiting: frames to send, or things for the application to hear.
pub struct Queue<T: Copy, const N: usize> {
    items: [Option<T>; N],
    head: usize,
    count: usize,
}

impl<T: Copy, const N: usize> Queue<T, N> {
    pub const fn new() -> Self {
        Self {
            items: [None; N],
            head: 0,
            count: 0,
        }
    }

    /// Adds one, or says it's full and drops it.
    pub fn push(&mut self, item: T) -> bool {
        if self.count == N {
            return false;
        }
        self.items[(self.head + self.count) % N] = Some(item);
        self.count += 1;
        true
    }

    pub fn pop(&mut self) -> Option<T> {
        if self.count == 0 {
            return None;
        }
        let item = self.items[self.head].take();
        self.head = (self.head + 1) % N;
        self.count -= 1;
        item
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

impl<T: Copy, const N: usize> Default for Queue<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

/// The NMT states, with the codes a heartbeat carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NmtState {
    Initialising,
    PreOperational,
    Operational,
    Stopped,
}

impl NmtState {
    pub const fn code(self) -> u8 {
        match self {
            Self::Initialising => 0x00,
            Self::Stopped => 0x04,
            Self::Operational => 0x05,
            Self::PreOperational => 0x7f,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code & 0x7f {
            0x00 => Some(Self::Initialising),
            0x04 => Some(Self::Stopped),
            0x05 => Some(Self::Operational),
            0x7f => Some(Self::PreOperational),
            _ => None,
        }
    }
}

/// Which reset: of everything, or of the communication parameters only.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reset {
    Node,
    Communication,
}

impl Reset {
    /// The indices whose values go back to their defaults.
    pub const fn indices(self) -> core::ops::RangeInclusive<u16> {
        match self {
            Self::Node => 0x1000..=0xffff,
            Self::Communication => 0x1000..=0x1fff,
        }
    }
}

/// The indices a subindex of 0x1010 or 0x1011 stores or restores: all, communication, application or
/// manufacturer's.
pub const fn area(sub: u8) -> core::ops::RangeInclusive<u16> {
    match sub {
        2 => 0x1000..=0x1fff,
        3 => 0x6000..=0x9fff,
        4 => 0x2000..=0x5fff,
        _ => 0x1000..=0xffff,
    }
}

/// What the application hears of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// The NMT state it's in now.
    State(NmtState),
    /// The dictionary's back to defaults over `Reset::indices`: put back what's stored, then `Node::boot`.
    Reset(Reset),
    /// A master wrote this, by SDO.
    Written {
        index: u16,
        sub: u8,
    },
    /// An RPDO's values are in the dictionary, by its number from 0.
    Rpdo(u8),
    /// An RPDO didn't come within its event timer.
    RpdoTimeout(u8),
    Sync(Option<u8>),
    /// A node it watches has stopped sending its heartbeat, or sent one again.
    HeartbeatLost(u8),
    HeartbeatBack(u8),
    /// A node it watches has booted.
    RemoteBoot(u8),
    /// Store the values of `area(sub)` and call `Node::stored`.
    Store(u8),
    /// Forget them, so that defaults come back at the next reset, and call `Node::stored`.
    Restore(u8),
}

#[derive(Clone, Copy, Debug)]
struct Pdo {
    /// Whether the EDS has it.
    present: bool,
    valid: bool,
    id: u16,
    kind: u8,
    inhibit_ms: u64,
    event_ms: u64,
    sync_start: u8,
    /// Each mapped value's place in the dictionary and its bytes.
    map: [(u16, u8); 8],
    mapped: u8,
    bytes: u8,
    sync_count: u8,
    /// Waiting for a SYNC, or for its inhibit time to pass.
    pending: bool,
    started: bool,
    last_sent: Option<u64>,
    next_event: Option<u64>,
    /// An RPDO that's come, for the next SYNC.
    held: Option<[u8; 8]>,
    timed_out: bool,
}

impl Pdo {
    const NONE: Self = Self {
        present: false,
        valid: false,
        id: 0,
        kind: 0,
        inhibit_ms: 0,
        event_ms: 0,
        sync_start: 0,
        map: [(0, 0); 8],
        mapped: 0,
        bytes: 0,
        sync_count: 0,
        pending: false,
        started: false,
        last_sent: None,
        next_event: None,
        held: None,
        timed_out: false,
    };
}

#[derive(Clone, Copy, Debug)]
struct Consumer {
    node: u8,
    time_ms: u64,
    last: u64,
    active: bool,
    lost: bool,
}

impl Consumer {
    const NONE: Self = Self {
        node: 0,
        time_ms: 0,
        last: 0,
        active: false,
        lost: false,
    };
}

/// How a node is set up, beyond its dictionary.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Whether 0x1010 and 0x1011 do anything: with no storage, they're refused.
    pub storage: bool,
    /// The SDO block size the node asks a client for.
    pub block_size: u8,
}

impl Options {
    pub const DEFAULT: Self = Self {
        storage: false,
        block_size: sdo::MAX_BLOCK,
    };
}

/// A CANopen node: its dictionary, its NMT state, its SDO server and its PDOs, with `E` values in `B`
/// bytes, and SDO transfers of up to `S`.
pub struct Node<const E: usize = 160, const B: usize = 2048, const S: usize = 1024> {
    pub od: Dictionary<E, B>,
    id: u8,
    state: NmtState,
    options: Options,
    sdo: SdoServer<S>,
    tpdo: [Pdo; MAX_PDO],
    rpdo: [Pdo; MAX_PDO],
    heartbeat_ms: u64,
    next_heartbeat: Option<u64>,
    consumers: [Consumer; MAX_CONSUMERS],
    sync_id: u16,
    sync_period_ms: u64,
    next_sync: Option<u64>,
    sync_counter: u8,
    emcy_id: Option<u16>,
    emcy_inhibit_ms: u64,
    emcy_last: Option<u64>,
    emcy_waiting: Queue<Msg, 4>,
    errors: [(u16, u8); 8],
    guard_toggle: bool,
    out: Queue<Msg, 32>,
    events: Queue<Event, 16>,
}

/// The rules a master's SDO writes are held to, beyond the dictionary's own of access, length and limits.
struct Rules<'a, const E: usize, const B: usize> {
    od: &'a mut Dictionary<E, B>,
    events: &'a mut Queue<Event, 16>,
    options: Options,
    /// Communication parameters changed, so that the node has to look at them again.
    changed: bool,
}

fn is_tpdo_comm(index: u16) -> bool {
    (0x1800..0x1800 + MAX_PDO as u16).contains(&index)
}
fn is_rpdo_comm(index: u16) -> bool {
    (0x1400..0x1400 + MAX_PDO as u16).contains(&index)
}
fn is_tpdo_map(index: u16) -> bool {
    (0x1a00..0x1a00 + MAX_PDO as u16).contains(&index)
}
fn is_rpdo_map(index: u16) -> bool {
    (0x1600..0x1600 + MAX_PDO as u16).contains(&index)
}

const INVALID: u32 = 0x8000_0000;
const EXTENDED: u32 = 0x2000_0000;

impl<const E: usize, const B: usize> Rules<'_, E, B> {
    fn u32_of(data: &[u8]) -> u32 {
        let mut word = [0; 4];
        word[..data.len().min(4)].copy_from_slice(&data[..data.len().min(4)]);
        u32::from_le_bytes(word)
    }

    /// Whether a value can go in a PDO in this direction, and how many bytes it takes.
    fn mappable(&self, mapping: u32, transmit: bool) -> Result<u8, Abort> {
        let (index, sub, bits) = ((mapping >> 16) as u16, (mapping >> 8) as u8, mapping as u8);
        let at = self.od.find(index, sub).map_err(|_| Abort::NotMappable)?;
        let entry = self.od.entry(at);
        let direction = if transmit {
            entry.access.readable()
        } else {
            entry.access.writable()
        };
        if !entry.mappable || !direction || entry.bits() != Some(bits) {
            return Err(Abort::NotMappable);
        }
        Ok(bits / 8)
    }

    fn check(&self, index: u16, sub: u8, data: &[u8]) -> Result<(), Abort> {
        let value = Self::u32_of(data);
        let old = self.od.get_u32(index, sub).unwrap_or(0);
        match index {
            0x1003 if sub == 0 && value != 0 => return Err(Abort::Value),
            0x1005 if value & EXTENDED != 0 => return Err(Abort::Value),
            // The SYNC's identifier can't change while this node's producing it.
            0x1005 if old & 0x4000_0000 != 0 && value & 0x4000_0000 != 0 && (old ^ value) & 0x7ff != 0 => {
                return Err(Abort::Value);
            }
            0x1010 | 0x1011 if sub >= 1 => {
                let signature = if index == 0x1010 { SAVE } else { LOAD };
                if value != signature || !self.options.storage {
                    return Err(Abort::Store);
                }
            }
            0x1014 if value & EXTENDED != 0 => return Err(Abort::Value),
            0x1014 if old & INVALID == 0 && value & INVALID == 0 && (old ^ value) & 0x7ff != 0 => {
                return Err(Abort::Value);
            }
            // One time per node: a second for the same node is refused.
            0x1016 if sub >= 1 => {
                let node = (value >> 16) as u8;
                let count = self.od.get_u32(0x1016, 0).unwrap_or(0) as u8;
                if node != 0 && value & 0xffff != 0 {
                    for other in (1..=count).filter(|other| *other != sub) {
                        let theirs = self.od.get_u32(0x1016, other).unwrap_or(0);
                        if (theirs >> 16) as u8 == node && theirs & 0xffff != 0 {
                            return Err(Abort::Incompatible);
                        }
                    }
                }
            }
            index if is_tpdo_comm(index) || is_rpdo_comm(index) => {
                let id = self.od.get_u32(index, 1).unwrap_or(INVALID);
                let valid = id & INVALID == 0;
                match sub {
                    1 if value & EXTENDED != 0 => return Err(Abort::Value),
                    // A PDO that's in use keeps its identifier: it has to be made invalid first.
                    1 if valid && value & INVALID == 0 && (value ^ id) & 0x7ff != 0 => return Err(Abort::Value),
                    2 if is_tpdo_comm(index) && (241..=253).contains(&value) => return Err(Abort::Value),
                    2 if is_rpdo_comm(index) && (241..=253).contains(&value) => return Err(Abort::Value),
                    3 | 6 if valid && value != old => return Err(Abort::Value),
                    _ => {}
                }
            }
            index if is_tpdo_map(index) || is_rpdo_map(index) => {
                let transmit = is_tpdo_map(index);
                let comm = index - 0x200;
                if self.od.get_u32(comm, 1).unwrap_or(INVALID) & INVALID == 0 {
                    return Err(Abort::State);
                }
                if sub == 0 {
                    if value > 8 {
                        return Err(Abort::Value);
                    }
                    let mut bytes = 0;
                    for entry in 1..=value as u8 {
                        bytes += self.mappable(self.od.get_u32(index, entry).unwrap_or(0), transmit)?;
                    }
                    if bytes > 8 {
                        return Err(Abort::PdoTooLong);
                    }
                } else {
                    // Each entry is changed with none in use, sub-index 0 saying so.
                    if self.od.get_u32(index, 0).unwrap_or(0) != 0 {
                        return Err(Abort::State);
                    }
                    if value != 0 {
                        self.mappable(value, transmit)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl<const E: usize, const B: usize> Objects for Rules<'_, E, B> {
    fn read(&mut self, index: u16, sub: u8, out: &mut [u8]) -> Result<usize, Abort> {
        let (_, bytes) = self.od.read(index, sub)?;
        out.get_mut(..bytes.len()).ok_or(Abort::TooLong)?.copy_from_slice(bytes);
        Ok(bytes.len())
    }

    fn may_write(&mut self, index: u16, sub: u8) -> Result<(), Abort> {
        let at = self.od.find(index, sub)?;
        if self.od.entry(at).access.writable() {
            Ok(())
        } else {
            Err(Abort::ReadOnly)
        }
    }

    fn write(&mut self, index: u16, sub: u8, data: &[u8]) -> Result<Written, Abort> {
        let at = self.od.check_write(index, sub, data)?;
        self.check(index, sub, data)?;
        if matches!(index, 0x1010 | 0x1011) {
            self.events.push(if index == 0x1010 {
                Event::Store(sub)
            } else {
                Event::Restore(sub)
            });
            return Ok(Written::Later);
        }
        self.od.set(at, data);
        if index == 0x1003 {
            // Writing 0 empties the history.
            for sub in 1..=u8::MAX {
                if self.od.put_u32(0x1003, sub, 0).is_err() {
                    break;
                }
            }
        }
        self.changed |= (0x1000..=0x1fff).contains(&index);
        self.events.push(Event::Written { index, sub });
        Ok(Written::Done)
    }
}

/// Why a node couldn't be made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NodeError {
    Eds(od::EdsError),
    /// IDs are 1 to 127.
    BadId,
}

impl<const E: usize, const B: usize, const S: usize> Default for Node<E, B, S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const E: usize, const B: usize, const S: usize> Node<E, B, S> {
    /// A node with nothing in it yet, for `load` to fill where it is: it's big to be moving about.
    pub const fn new() -> Self {
        Self {
            od: Dictionary::new(),
            id: 0,
            state: NmtState::Initialising,
            options: Options::DEFAULT,
            sdo: SdoServer::new(sdo::MAX_BLOCK),
            tpdo: [Pdo::NONE; MAX_PDO],
            rpdo: [Pdo::NONE; MAX_PDO],
            heartbeat_ms: 0,
            next_heartbeat: None,
            consumers: [Consumer::NONE; MAX_CONSUMERS],
            sync_id: SYNC_ID,
            sync_period_ms: 0,
            next_sync: None,
            sync_counter: 0,
            emcy_id: None,
            emcy_inhibit_ms: 0,
            emcy_last: None,
            emcy_waiting: Queue::new(),
            errors: [(0, 0); 8],
            guard_toggle: false,
            out: Queue::new(),
            events: Queue::new(),
        }
    }

    /// A node with this ID and the dictionary its EDS describes, initialising until `boot`.
    pub fn with_eds(eds: &'static str, id: u8, options: Options) -> Result<Self, NodeError> {
        let mut node = Self::new();
        node.load(eds, id, options)?;
        Ok(node)
    }

    /// Takes on this ID and the dictionary its EDS describes, initialising until `boot`.
    pub fn load(&mut self, eds: &'static str, id: u8, options: Options) -> Result<(), NodeError> {
        if !(1..=127).contains(&id) {
            return Err(NodeError::BadId);
        }
        self.od.load(eds, id).map_err(NodeError::Eds)?;
        self.id = id;
        self.options = options;
        self.reset(Reset::Node);
        // Nobody needs telling of a reset before there's been a boot.
        self.events = Queue::new();
        self.say_whether_it_stores();
        Ok(())
    }

    /// 0x1010 and 0x1011 say whether they do anything: bit 0, "on command".
    fn say_whether_it_stores(&mut self) {
        let can = u32::from(self.options.storage);
        for index in [0x1010, 0x1011] {
            for sub in 1..=4 {
                let _ = self.od.put_u32(index, sub, can);
            }
        }
    }

    pub fn id(&self) -> u8 {
        self.id
    }

    pub fn state(&self) -> NmtState {
        self.state
    }

    /// The next frame to send.
    pub fn take_frame(&mut self) -> Option<Msg> {
        if let Some(frame) = self.out.pop() {
            return Some(frame);
        }
        self.sdo
            .take()
            .map(|data| Msg::new(SDO_TX_BASE + u16::from(self.id), &data))
    }

    /// The next thing for the application to hear of.
    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop()
    }

    fn send(&mut self, msg: Msg) {
        // A full queue loses the frame, as a full controller would.
        let _ = self.out.push(msg);
    }

    fn set_state(&mut self, state: NmtState, now: u64) {
        if state == self.state {
            return;
        }
        let was = self.state;
        self.state = state;
        if state == NmtState::Operational {
            self.start_pdos(now);
        }
        if was == NmtState::Operational {
            self.tpdo
                .iter_mut()
                .chain(self.rpdo.iter_mut())
                .for_each(|pdo| pdo.started = false);
        }
        self.events.push(Event::State(state));
    }

    /// Ends initialising: its boot-up message, and then pre-operational.
    pub fn boot(&mut self, now: u64) {
        self.say_whether_it_stores();
        self.state = NmtState::Initialising;
        self.configure(now, true);
        self.send(Msg::new(HEARTBEAT_BASE + u16::from(self.id), &[0]));
        self.set_state(NmtState::PreOperational, now);
    }

    /// Reads the communication parameters out of the dictionary again, as after a master's changed them.
    fn configure(&mut self, now: u64, fresh: bool) {
        let heartbeat = u64::from(self.od.get_u32(0x1017, 0).unwrap_or(0));
        if fresh || heartbeat != self.heartbeat_ms {
            self.heartbeat_ms = heartbeat;
            self.next_heartbeat = (heartbeat != 0).then_some(now + heartbeat);
        }
        let sync = self.od.get_u32(0x1005, 0).unwrap_or(u32::from(SYNC_ID));
        self.sync_id = (sync & 0x7ff) as u16;
        let period = u64::from(self.od.get_u32(0x1006, 0).unwrap_or(0)).div_ceil(1000);
        let producing = sync & 0x4000_0000 != 0 && period != 0;
        if !producing {
            self.next_sync = None;
        } else if fresh || period != self.sync_period_ms || self.next_sync.is_none() {
            self.next_sync = Some(now + period);
        }
        self.sync_period_ms = period;
        let emcy = self.od.get_u32(0x1014, 0);
        self.emcy_id = emcy.filter(|id| id & INVALID == 0).map(|id| (id & 0x7ff) as u16);
        self.emcy_inhibit_ms = u64::from(self.od.get_u32(0x1015, 0).unwrap_or(0)).div_ceil(10);

        let count = (self.od.get_u32(0x1016, 0).unwrap_or(0) as usize).min(MAX_CONSUMERS);
        for at in 0..MAX_CONSUMERS {
            let value = if at < count {
                self.od.get_u32(0x1016, at as u8 + 1).unwrap_or(0)
            } else {
                0
            };
            let (node, time_ms) = ((value >> 16) as u8, u64::from(value & 0xffff));
            let consumer = &mut self.consumers[at];
            if consumer.node != node || consumer.time_ms != time_ms || fresh {
                *consumer = Consumer {
                    node: if time_ms == 0 { 0 } else { node },
                    time_ms,
                    ..Consumer::NONE
                };
            }
        }

        for number in 0..MAX_PDO {
            self.tpdo[number] = self.read_pdo(0x1800 + number as u16, &self.tpdo[number], fresh);
            self.rpdo[number] = self.read_pdo(0x1400 + number as u16, &self.rpdo[number], fresh);
        }
        if self.state == NmtState::Operational {
            self.start_pdos(now);
        }
    }

    fn read_pdo(&self, comm: u16, was: &Pdo, fresh: bool) -> Pdo {
        let Some(id) = self.od.get_u32(comm, 1) else {
            return Pdo::NONE;
        };
        let get = |sub| self.od.get_u32(comm, sub).unwrap_or(0);
        let mut pdo = Pdo {
            present: true,
            valid: id & INVALID == 0,
            id: (id & 0x7ff) as u16,
            kind: get(2) as u8,
            inhibit_ms: u64::from(get(3)).div_ceil(10),
            event_ms: u64::from(get(5)),
            sync_start: get(6) as u8,
            ..Pdo::NONE
        };
        let map = comm + 0x200;
        let count = (self.od.get_u32(map, 0).unwrap_or(0) as u8).min(8);
        for entry in 1..=count {
            let mapping = self.od.get_u32(map, entry).unwrap_or(0);
            let Ok(at) = self.od.find((mapping >> 16) as u16, (mapping >> 8) as u8) else {
                pdo.valid = false;
                continue;
            };
            let bytes = (mapping as u8) / 8;
            pdo.map[usize::from(pdo.mapped)] = (at as u16, bytes);
            pdo.mapped += 1;
            pdo.bytes += bytes;
        }
        let same = !fresh && was.present && was.valid == pdo.valid && was.id == pdo.id && was.kind == pdo.kind;
        if same {
            // Keep where it had got to.
            pdo.started = was.started;
            pdo.sync_count = was.sync_count;
            pdo.last_sent = was.last_sent;
            pdo.next_event = if pdo.event_ms == was.event_ms {
                was.next_event
            } else {
                None
            };
            pdo.pending = was.pending;
        }
        pdo
    }

    fn start_pdos(&mut self, now: u64) {
        for pdo in self.tpdo.iter_mut().chain(self.rpdo.iter_mut()) {
            if pdo.started {
                continue;
            }
            pdo.started = true;
            pdo.sync_count = 0;
            pdo.held = None;
            pdo.timed_out = false;
            pdo.pending = false;
            pdo.next_event = None;
        }
        for number in 0..MAX_PDO {
            let pdo = &mut self.tpdo[number];
            if pdo.valid && pdo.kind >= 254 && pdo.event_ms != 0 && pdo.next_event.is_none() {
                pdo.next_event = Some(now + pdo.event_ms);
            }
        }
    }

    /// When it next has something to do, if nothing comes before.
    pub fn deadline(&self) -> Option<u64> {
        let mut soonest: Option<u64> = None;
        let mut consider = |at: Option<u64>| {
            if let Some(at) = at {
                soonest = Some(soonest.map_or(at, |soonest| soonest.min(at)));
            }
        };
        consider(self.next_heartbeat);
        consider(self.next_sync);
        consider(self.sdo.deadline());
        for consumer in &self.consumers {
            consider((consumer.node != 0 && consumer.active).then_some(consumer.last + consumer.time_ms));
        }
        if self.state == NmtState::Operational {
            for pdo in &self.tpdo {
                consider(pdo.next_event);
                if pdo.pending && pdo.kind >= 254 {
                    consider(pdo.last_sent.map(|last| last + pdo.inhibit_ms));
                }
            }
            for pdo in &self.rpdo {
                consider(pdo.next_event);
            }
        }
        if !self.emcy_waiting.is_empty() {
            consider(self.emcy_last.map(|last| last + self.emcy_inhibit_ms));
        }
        soonest
    }

    /// What's due by now: heartbeats, SYNC, event timers, inhibit times and timeouts.
    pub fn poll(&mut self, now: u64) {
        if self.state == NmtState::Initialising {
            return;
        }
        self.sdo.poll(now);
        if let Some(due) = self.next_heartbeat
            && now >= due
        {
            self.send(Msg::new(HEARTBEAT_BASE + u16::from(self.id), &[self.state.code()]));
            // From when it was due, so that a late poll doesn't push every one after it later too.
            self.next_heartbeat = Some(if now - due >= self.heartbeat_ms {
                now + self.heartbeat_ms
            } else {
                due + self.heartbeat_ms
            });
        }
        for at in 0..MAX_CONSUMERS {
            let consumer = &mut self.consumers[at];
            if consumer.node != 0 && consumer.active && now >= consumer.last + consumer.time_ms {
                consumer.active = false;
                consumer.lost = true;
                let node = consumer.node;
                self.events.push(Event::HeartbeatLost(node));
                self.raise(EMCY_HEARTBEAT, REGISTER_COMMUNICATION, [node, 0, 0, 0, 0], now);
            }
        }
        if let Some(due) = self.next_sync
            && now >= due
            && self.state != NmtState::Stopped
        {
            let overflow = self.od.get_u32(0x1019, 0).unwrap_or(0) as u8;
            let frame = if overflow > 1 {
                self.sync_counter = if self.sync_counter >= overflow {
                    1
                } else {
                    self.sync_counter + 1
                };
                Msg::new(self.sync_id, &[self.sync_counter])
            } else {
                Msg::new(self.sync_id, &[])
            };
            self.send(frame);
            self.next_sync = Some(due + self.sync_period_ms);
            // A producer's own PDOs answer its SYNC too.
            self.on_sync(frame.bytes().first().copied(), now);
        }
        self.emcy_flush(now);
        if self.state != NmtState::Operational {
            return;
        }
        for number in 0..MAX_PDO {
            let pdo = self.tpdo[number];
            if !pdo.valid || pdo.kind < 254 {
                continue;
            }
            if pdo.next_event.is_some_and(|at| now >= at) {
                self.tpdo[number].next_event = None;
                self.tpdo[number].pending = true;
            }
            if self.tpdo[number].pending {
                self.transmit_pdo(number, now);
            }
        }
        for number in 0..MAX_PDO {
            let pdo = &mut self.rpdo[number];
            if pdo.next_event.is_some_and(|at| now >= at) {
                pdo.next_event = None;
                pdo.timed_out = true;
                self.events.push(Event::RpdoTimeout(number as u8));
                self.raise(
                    EMCY_RPDO_TIMEOUT,
                    REGISTER_COMMUNICATION,
                    [number as u8, 0, 0, 0, 0],
                    now,
                );
            }
        }
    }

    /// Sends a TPDO now, unless its inhibit time hasn't passed, when it waits for it.
    fn transmit_pdo(&mut self, number: usize, now: u64) {
        let pdo = self.tpdo[number];
        if pdo.kind >= 254
            && let Some(last) = pdo.last_sent
            && now < last + pdo.inhibit_ms
        {
            self.tpdo[number].pending = true;
            return;
        }
        let mut data = [0u8; 8];
        let mut length = 0;
        for &(at, bytes) in &pdo.map[..usize::from(pdo.mapped)] {
            let value = self.od.bytes(usize::from(at));
            let bytes = usize::from(bytes);
            data[length..length + bytes].copy_from_slice(&value[..bytes]);
            length += bytes;
        }
        self.send(Msg::new(pdo.id, &data[..length]));
        let pdo = &mut self.tpdo[number];
        pdo.pending = false;
        pdo.last_sent = Some(now);
        if pdo.kind >= 254 && pdo.event_ms != 0 {
            pdo.next_event = Some(now + pdo.event_ms);
        }
    }

    /// The application's: a TPDO by its number from 0, sent now if it's event driven, or at the next SYNC
    /// if it's acyclic and synchronous.
    pub fn trigger(&mut self, number: usize, now: u64) {
        if self.state != NmtState::Operational || !self.tpdo.get(number).is_some_and(|pdo| pdo.valid) {
            return;
        }
        if self.tpdo[number].kind >= 254 {
            self.transmit_pdo(number, now);
        } else if self.tpdo[number].kind == 0 {
            self.tpdo[number].pending = true;
        }
    }

    /// The application's own write, which only has to fit, and sends any event-driven TPDO it's mapped
    /// into if it's changed.
    pub fn write(&mut self, index: u16, sub: u8, data: &[u8], now: u64) -> Result<(), Abort> {
        let at = self.od.find(index, sub)?;
        let changed = self.od.bytes(at) != data;
        self.od.put(index, sub, data)?;
        if changed {
            for number in 0..MAX_PDO {
                let pdo = self.tpdo[number];
                if pdo.map[..usize::from(pdo.mapped)]
                    .iter()
                    .any(|&(mapped, _)| usize::from(mapped) == at)
                {
                    self.trigger(number, now);
                }
            }
        }
        Ok(())
    }

    pub fn read(&self, index: u16, sub: u8) -> Option<&[u8]> {
        self.od.get(index, sub)
    }

    fn on_sync(&mut self, counter: Option<u8>, now: u64) {
        self.events.push(Event::Sync(counter));
        if self.state != NmtState::Operational {
            return;
        }
        for number in 0..MAX_PDO {
            if let Some(data) = self.rpdo[number].held.take() {
                self.apply_rpdo(number, &data);
            }
        }
        for number in 0..MAX_PDO {
            let pdo = self.tpdo[number];
            if !pdo.valid || pdo.kind > 240 {
                continue;
            }
            if pdo.kind == 0 {
                if pdo.pending {
                    self.transmit_pdo(number, now);
                }
                continue;
            }
            // `sync_count` is the SYNCs left before it goes, and 0 before the first. With a counter on
            // the SYNC, the first waits for the start value; then every n-th SYNC sends it.
            let mut left = pdo.sync_count;
            if left == 0 {
                if pdo.sync_start != 0 && counter.is_some_and(|counter| counter != pdo.sync_start) {
                    continue;
                }
                left = pdo.kind;
            }
            left -= 1;
            if left == 0 {
                left = pdo.kind;
                self.transmit_pdo(number, now);
            }
            self.tpdo[number].sync_count = left;
        }
    }

    fn apply_rpdo(&mut self, number: usize, data: &[u8]) {
        let pdo = self.rpdo[number];
        let mut at = 0;
        for &(entry, bytes) in &pdo.map[..usize::from(pdo.mapped)] {
            let bytes = usize::from(bytes);
            self.od.set(usize::from(entry), &data[at..at + bytes]);
            at += bytes;
        }
        self.events.push(Event::Rpdo(number as u8));
    }

    fn on_rpdo(&mut self, number: usize, msg: &Msg, now: u64) {
        let pdo = self.rpdo[number];
        if msg.len < pdo.bytes {
            self.raise(
                EMCY_PDO_LENGTH,
                REGISTER_COMMUNICATION,
                [number as u8, msg.len, pdo.bytes, 0, 0],
                now,
            );
            return;
        }
        // One that's whole again ends the error.
        self.clear(EMCY_PDO_LENGTH, now);
        if pdo.event_ms != 0 {
            self.rpdo[number].next_event = Some(now + pdo.event_ms);
        }
        if pdo.timed_out {
            self.rpdo[number].timed_out = false;
            self.clear(EMCY_RPDO_TIMEOUT, now);
        }
        if pdo.kind <= 240 {
            self.rpdo[number].held = Some(msg.data);
        } else {
            self.apply_rpdo(number, &msg.data);
        }
    }

    /// A frame from the bus.
    pub fn on_frame(&mut self, msg: &Msg, now: u64) {
        if self.state == NmtState::Initialising {
            return;
        }
        let own = |base: u16| base + u16::from(self.id);
        if msg.id == NMT_ID && !msg.rtr {
            return self.on_nmt(msg, now);
        }
        if msg.id == own(HEARTBEAT_BASE) && msg.rtr {
            // Node guarding: its state, with a bit that toggles each time it's asked.
            let answer = self.state.code() | if self.guard_toggle { 0x80 } else { 0 };
            self.guard_toggle = !self.guard_toggle;
            return self.send(Msg::new(own(HEARTBEAT_BASE), &[answer]));
        }
        if msg.rtr {
            return;
        }
        if (HEARTBEAT_BASE + 1..=HEARTBEAT_BASE + 127).contains(&msg.id) && msg.len >= 1 {
            return self.on_heartbeat((msg.id - HEARTBEAT_BASE) as u8, msg.data[0], now);
        }
        if self.state == NmtState::Stopped {
            return;
        }
        if msg.id == self.sync_id && msg.len <= 1 && self.next_sync.is_none() {
            return self.on_sync(msg.bytes().first().copied(), now);
        }
        if msg.id == own(SDO_RX_BASE) {
            let mut rules = Rules {
                od: &mut self.od,
                events: &mut self.events,
                options: self.options,
                changed: false,
            };
            self.sdo.on_request(msg.bytes(), now, &mut rules);
            if rules.changed {
                self.configure(now, false);
            }
            return;
        }
        if self.state == NmtState::Operational
            && let Some(number) = (0..MAX_PDO).find(|&number| self.rpdo[number].valid && self.rpdo[number].id == msg.id)
        {
            self.on_rpdo(number, msg, now);
        }
    }

    fn on_nmt(&mut self, msg: &Msg, now: u64) {
        if msg.len < 2 || (msg.data[1] != 0 && msg.data[1] != self.id) {
            return;
        }
        match msg.data[0] {
            0x01 => self.set_state(NmtState::Operational, now),
            0x02 => self.set_state(NmtState::Stopped, now),
            0x80 => self.set_state(NmtState::PreOperational, now),
            0x81 => self.reset(Reset::Node),
            0x82 => self.reset(Reset::Communication),
            _ => {}
        }
    }

    /// Back to initialising, with the dictionary's defaults over the reset's indices. The application puts
    /// back what's stored, hearing `Event::Reset`, and calls `boot`.
    pub fn reset(&mut self, reset: Reset) {
        self.state = NmtState::Initialising;
        self.od.reset(reset.indices());
        self.errors = [(0, 0); 8];
        self.emcy_waiting = Queue::new();
        self.sdo = SdoServer::new(self.options.block_size);
        self.next_heartbeat = None;
        self.next_sync = None;
        self.guard_toggle = false;
        self.tpdo = [Pdo::NONE; MAX_PDO];
        self.rpdo = [Pdo::NONE; MAX_PDO];
        self.events.push(Event::Reset(reset));
    }

    fn on_heartbeat(&mut self, node: u8, code: u8, now: u64) {
        if code == NmtState::Initialising.code() && self.consumers.iter().any(|consumer| consumer.node == node) {
            self.events.push(Event::RemoteBoot(node));
        }
        let mut back = false;
        for consumer in self
            .consumers
            .iter_mut()
            .filter(|consumer| consumer.node == node && consumer.node != 0)
        {
            consumer.last = now;
            consumer.active = true;
            if consumer.lost {
                consumer.lost = false;
                back = true;
            }
        }
        if back {
            self.events.push(Event::HeartbeatBack(node));
            if !self.consumers.iter().any(|consumer| consumer.lost) {
                self.clear(EMCY_HEARTBEAT, now);
            }
        }
    }

    fn register(&self) -> u8 {
        let bits = self
            .errors
            .iter()
            .filter(|(code, _)| *code != 0)
            .fold(0, |bits, (_, register)| bits | register);
        if bits != 0 { bits | REGISTER_GENERIC } else { 0 }
    }

    fn emcy(&mut self, code: u16, info: [u8; 5], now: u64) {
        let Some(id) = self.emcy_id else {
            return;
        };
        if self.state == NmtState::Stopped || self.state == NmtState::Initialising {
            return;
        }
        let code = code.to_le_bytes();
        let frame = Msg::new(
            id,
            &[
                code[0],
                code[1],
                self.register(),
                info[0],
                info[1],
                info[2],
                info[3],
                info[4],
            ],
        );
        if self.emcy_last.is_some_and(|last| now < last + self.emcy_inhibit_ms) || !self.emcy_waiting.is_empty() {
            let _ = self.emcy_waiting.push(frame);
            return;
        }
        self.emcy_last = Some(now);
        self.send(frame);
    }

    fn emcy_flush(&mut self, now: u64) {
        while !self.emcy_waiting.is_empty() && !self.emcy_last.is_some_and(|last| now < last + self.emcy_inhibit_ms) {
            if let Some(frame) = self.emcy_waiting.pop() {
                self.emcy_last = Some(now);
                self.send(frame);
            }
        }
    }

    /// An error: the error register's bits for it, the history in 0x1003, and an EMCY, unless it's already
    /// been raised.
    pub fn raise(&mut self, code: u16, register: u8, info: [u8; 5], now: u64) {
        if self.errors.iter().any(|(active, _)| *active == code) {
            return;
        }
        if let Some(slot) = self.errors.iter_mut().find(|(active, _)| *active == 0) {
            *slot = (code, register);
        }
        let _ = self.od.put(0x1001, 0, &[self.register()]);
        // The newest in 0x1003's first, the others moved down, and as many as it holds.
        let held = (1..=u8::MAX).take_while(|sub| self.od.has(0x1003, *sub)).count() as u8;
        if held > 0 {
            for sub in (2..=held).rev() {
                let older = self.od.get_u32(0x1003, sub - 1).unwrap_or(0);
                let _ = self.od.put_u32(0x1003, sub, older);
            }
            let _ = self.od.put_u32(0x1003, 1, u32::from(code));
            let count = (self.od.get_u32(0x1003, 0).unwrap_or(0) as u8 + 1).min(held);
            let _ = self.od.put(0x1003, 0, &[count]);
        }
        self.emcy(code, info, now);
    }

    /// An error gone: when none are left, an EMCY saying so, with code 0.
    pub fn clear(&mut self, code: u16, now: u64) {
        let Some(slot) = self.errors.iter_mut().find(|(active, _)| *active == code) else {
            return;
        };
        *slot = (0, 0);
        let register = self.register();
        let _ = self.od.put(0x1001, 0, &[register]);
        if register == 0 {
            self.emcy(0, [0; 5], now);
        }
    }

    /// Ends storing or restoring, as the application's done it or failed to.
    pub fn stored(&mut self, result: Result<(), ()>) {
        self.sdo.finish(result.map_err(|()| Abort::Store));
    }

    pub fn set_block_size(&mut self, block_size: u8) {
        self.options.block_size = block_size;
        self.sdo.set_block_size(block_size);
    }
}

#[cfg(test)]
mod tests;
