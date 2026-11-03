//! SAE J1939, as its -21 and -81 have it: parameter group numbers in 29-bit identifiers, NAMEs, claiming an
//! address with contention, and the transport protocol for messages of 9 to 1785 bytes, by broadcast (BAM) or
//! to one node with flow control (RTS/CTS). These are machines with time passed in, in milliseconds, and
//! `hermes::j1939` has the controller and the clock.

/// Requests: "send me this parameter group".
pub const PGN_REQUEST: u32 = 0xea00;
/// Address claimed, and cannot claim with the null address.
pub const PGN_ADDRESS_CLAIMED: u32 = 0xee00;
/// The transport protocol's connection management and data transfer.
pub const PGN_TP_CM: u32 = 0xec00;
pub const PGN_TP_DT: u32 = 0xeb00;

/// Every node, as a destination.
pub const GLOBAL: u8 = 0xff;
/// What a node that has no address sends from.
pub const NULL_ADDRESS: u8 = 0xfe;
/// The addresses a self-configurable node picks from when its own is taken.
pub const DYNAMIC_ADDRESSES: core::ops::RangeInclusive<u8> = 128..=247;

/// The most the transport protocol carries: 255 packets of 7.
pub const MAX_TP_MESSAGE: usize = 1785;
/// The default priority of the protocol's own frames, and of most.
pub const DEFAULT_PRIORITY: u8 = 6;

/// How long a claim has to stand unchallenged, by -81.
pub const CLAIM_TIMEOUT_MS: u64 = 250;
/// The transport protocol's timeouts and pacing, by -21.
pub const TR_MS: u64 = 200;
pub const T1_MS: u64 = 750;
pub const T2_MS: u64 = 1250;
pub const T3_MS: u64 = 1250;
pub const T4_MS: u64 = 1050;
/// Between a BAM's packets, from 50 to 200 ms.
pub const BAM_GAP_MS: u64 = 50;

/// A parameter group number: 18 bits, of data page, PDU format and, for PDU2, its specific.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub struct Pgn(pub u32);

impl Pgn {
    pub const fn pdu_format(self) -> u8 {
        (self.0 >> 8) as u8
    }

    /// PDU1, below 240, goes to one destination, which is in the identifier where PDU2 has its group extension.
    pub const fn is_pdu1(self) -> bool {
        self.pdu_format() < 240
    }
}

/// A frame's 29-bit identifier, taken apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    pub priority: u8,
    pub pgn: Pgn,
    /// `GLOBAL` for anything PDU2.
    pub destination: u8,
    pub source: u8,
}

impl Header {
    /// The identifier. For PDU2, the destination isn't anywhere in it.
    pub const fn id(&self) -> u32 {
        let pgn = self.pgn.0 & 0x3_ffff;
        let pgn = if self.pgn.is_pdu1() {
            pgn & 0x3_ff00 | self.destination as u32
        } else {
            pgn
        };
        (self.priority as u32 & 7) << 26 | pgn << 8 | self.source as u32
    }

    pub const fn from_id(id: u32) -> Self {
        let pgn = (id >> 8) & 0x3_ffff;
        let pdu_format = (pgn >> 8) & 0xff;
        let (pgn, destination) = if pdu_format < 240 {
            (pgn & 0x3_ff00, (pgn & 0xff) as u8)
        } else {
            (pgn, GLOBAL)
        };
        Self {
            priority: ((id >> 26) & 7) as u8,
            pgn: Pgn(pgn),
            destination,
            source: id as u8,
        }
    }
}

/// A node's NAME, of 64 bits: whose it is, and what. The lower one wins a contested address.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub struct Name(pub u64);

impl Name {
    /// From its fields, as -81 lays them out from the top.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        arbitrary_address: bool,
        industry_group: u8,
        vehicle_system_instance: u8,
        vehicle_system: u8,
        function: u8,
        function_instance: u8,
        ecu_instance: u8,
        manufacturer: u16,
        identity: u32,
    ) -> Self {
        Self(
            (arbitrary_address as u64) << 63
                | (industry_group as u64 & 7) << 60
                | (vehicle_system_instance as u64 & 0xf) << 56
                | (vehicle_system as u64 & 0x7f) << 49
                | (function as u64) << 40
                | (function_instance as u64 & 0x1f) << 35
                | (ecu_instance as u64 & 7) << 32
                | (manufacturer as u64 & 0x7ff) << 21
                | identity as u64 & 0x1f_ffff,
        )
    }

    /// Whether it can take another address if its own's taken.
    pub const fn arbitrary_address(self) -> bool {
        self.0 >> 63 != 0
    }

    pub const fn to_bytes(self) -> [u8; 8] {
        self.0.to_le_bytes()
    }

    pub const fn from_bytes(bytes: [u8; 8]) -> Self {
        Self(u64::from_le_bytes(bytes))
    }
}

/// A frame to send: an identifier and up to 8 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Out {
    pub header: Header,
    pub data: [u8; 8],
    pub len: u8,
}

impl Out {
    fn new(header: Header, bytes: &[u8]) -> Self {
        let mut data = [0xff; 8];
        data[..bytes.len()].copy_from_slice(bytes);
        Self {
            header,
            data,
            len: bytes.len() as u8,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data[..usize::from(self.len)]
    }
}

/// A claim for an address, or with the null address, a node saying it has none.
pub fn claim_frame(name: Name, address: u8) -> Out {
    Out::new(
        Header {
            priority: DEFAULT_PRIORITY,
            pgn: Pgn(PGN_ADDRESS_CLAIMED),
            destination: GLOBAL,
            source: address,
        },
        &name.to_bytes(),
    )
}

/// A request for a parameter group, as a node with no address yet sends for everyone's claims.
pub fn request_frame(pgn: Pgn, source: u8, destination: u8) -> Out {
    let bytes = pgn.0.to_le_bytes();
    Out::new(
        Header {
            priority: DEFAULT_PRIORITY,
            pgn: Pgn(PGN_REQUEST),
            destination,
            source,
        },
        &bytes[..3],
    )
}

/// Where a node is with its address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClaimState {
    /// Not started.
    Idle,
    /// It's claimed this one, and waits to see if anyone minds.
    Claiming(u8),
    /// It's this one's.
    Claimed(u8),
    /// It's lost, and there's none it can have. It's said so, or will at `until`.
    CannotClaim,
}

/// Claiming an address, by -81, against everyone else on the bus.
#[derive(Clone, Copy, Debug)]
pub struct AddressClaimer {
    name: Name,
    preferred: u8,
    state: ClaimState,
    deadline: u64,
    /// Addresses others have won from this node, which it doesn't try again.
    taken: [u64; 4],
    /// When a cannot claim is to be sent, after its pseudo-random delay.
    cannot_claim_at: Option<u64>,
}

impl AddressClaimer {
    pub const fn new(name: Name, preferred: u8) -> Self {
        Self {
            name,
            preferred,
            state: ClaimState::Idle,
            deadline: 0,
            taken: [0; 4],
            cannot_claim_at: None,
        }
    }

    pub const fn name(&self) -> Name {
        self.name
    }

    pub const fn state(&self) -> ClaimState {
        self.state
    }

    /// Its address, once it's claimed one and nobody's minded. Only then can it send anything else.
    pub const fn address(&self) -> Option<u8> {
        match self.state {
            ClaimState::Claimed(address) => Some(address),
            _ => None,
        }
    }

    /// What it's sending from: the address it's claiming or has, or the null address.
    pub const fn source(&self) -> u8 {
        match self.state {
            ClaimState::Claiming(address) | ClaimState::Claimed(address) => address,
            _ => NULL_ADDRESS,
        }
    }

    /// Starts claiming its preferred address.
    pub fn start(&mut self, now: u64) -> Out {
        self.claim(now, self.preferred)
    }

    fn claim(&mut self, now: u64, address: u8) -> Out {
        self.state = ClaimState::Claiming(address);
        self.deadline = now + CLAIM_TIMEOUT_MS;
        claim_frame(self.name, address)
    }

    fn is_taken(&self, address: u8) -> bool {
        self.taken[usize::from(address / 64)] & 1 << (address % 64) != 0
    }

    fn mark_taken(&mut self, address: u8) {
        self.taken[usize::from(address / 64)] |= 1 << (address % 64);
    }

    /// After losing an address: another if it can have one, or saying it can't, after a delay of up to 153 ms
    /// that's from its NAME, so that two that can't don't collide.
    fn lost(&mut self, now: u64, address: u8) -> Option<Out> {
        self.mark_taken(address);
        if self.name.arbitrary_address() {
            let next = DYNAMIC_ADDRESSES
                .clone()
                .chain(core::iter::once(self.preferred))
                .find(|candidate| !self.is_taken(*candidate));
            if let Some(next) = next {
                return Some(self.claim(now, next));
            }
        }
        self.state = ClaimState::CannotClaim;
        let delay = (self.name.0 ^ self.name.0 >> 32) % 154;
        self.cannot_claim_at = Some(now + delay);
        None
    }

    /// Takes a frame from the bus, and says what to send because of it.
    pub fn on_frame(&mut self, now: u64, header: Header, data: &[u8]) -> Option<Out> {
        match header.pgn.0 {
            PGN_ADDRESS_CLAIMED => {
                let bytes: [u8; 8] = data.get(..8)?.try_into().ok()?;
                let theirs = Name::from_bytes(bytes);
                // Our own, heard back.
                if theirs == self.name {
                    return None;
                }
                let ours = match self.state {
                    ClaimState::Claiming(address) | ClaimState::Claimed(address) => address,
                    ClaimState::CannotClaim | ClaimState::Idle => {
                        if header.source != NULL_ADDRESS {
                            self.mark_taken(header.source);
                        }
                        return None;
                    }
                };
                if header.source != ours {
                    if header.source != NULL_ADDRESS {
                        self.mark_taken(header.source);
                    }
                    return None;
                }
                if theirs < self.name {
                    self.lost(now, ours)
                } else {
                    // We win, and say so again, so that they know.
                    Some(claim_frame(self.name, ours))
                }
            }
            PGN_REQUEST => {
                let requested = data.get(..3)?;
                let requested = u32::from(requested[0]) | u32::from(requested[1]) << 8 | u32::from(requested[2]) << 16;
                let to_us = header.destination == GLOBAL || header.destination == self.source();
                if requested != PGN_ADDRESS_CLAIMED || !to_us {
                    return None;
                }
                match self.state {
                    ClaimState::Claiming(address) | ClaimState::Claimed(address) => {
                        Some(claim_frame(self.name, address))
                    }
                    ClaimState::CannotClaim => Some(claim_frame(self.name, NULL_ADDRESS)),
                    ClaimState::Idle => None,
                }
            }
            _ => None,
        }
    }

    /// What time passing does: a claim stands, or a cannot claim goes.
    pub fn poll(&mut self, now: u64) -> Option<Out> {
        match self.state {
            ClaimState::Claiming(address) if now >= self.deadline => {
                self.state = ClaimState::Claimed(address);
                None
            }
            ClaimState::CannotClaim => match self.cannot_claim_at {
                Some(at) if now >= at => {
                    self.cannot_claim_at = None;
                    Some(claim_frame(self.name, NULL_ADDRESS))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// When `poll` next has something to do.
    pub fn next_deadline(&self) -> Option<u64> {
        match self.state {
            ClaimState::Claiming(_) => Some(self.deadline),
            ClaimState::CannotClaim => self.cannot_claim_at,
            _ => None,
        }
    }
}

/// The transport protocol's control bytes.
const CM_RTS: u8 = 16;
const CM_CTS: u8 = 17;
const CM_EOM_ACK: u8 = 19;
const CM_BAM: u8 = 32;
const CM_ABORT: u8 = 255;

/// Why a transfer was given up, as an abort says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AbortReason {
    /// Already in a session with this node, and can't have another.
    Busy,
    /// No room.
    Resources,
    TimedOut,
    /// A data packet that isn't the one that was asked for.
    BadSequence,
    /// Too long, or no length at all.
    BadLength,
    /// Any other the other end gave.
    Other(u8),
}

impl AbortReason {
    pub const fn code(self) -> u8 {
        match self {
            Self::Busy => 1,
            Self::Resources => 2,
            Self::TimedOut => 3,
            Self::BadSequence => 7,
            Self::BadLength => 9,
            Self::Other(code) => code,
        }
    }

    pub const fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Busy,
            2 => Self::Resources,
            3 => Self::TimedOut,
            7 => Self::BadSequence,
            9 => Self::BadLength,
            other => Self::Other(other),
        }
    }
}

fn pgn_bytes(pgn: Pgn) -> [u8; 3] {
    let bytes = pgn.0.to_le_bytes();
    [bytes[0], bytes[1], bytes[2]]
}

fn cm(source: u8, destination: u8, bytes: [u8; 8]) -> Out {
    Out::new(
        Header {
            priority: DEFAULT_PRIORITY + 1,
            pgn: Pgn(PGN_TP_CM),
            destination,
            source,
        },
        &bytes,
    )
}

/// An abort of a transfer of this group, to the other end.
pub fn abort_frame(source: u8, destination: u8, pgn: Pgn, reason: AbortReason) -> Out {
    let p = pgn_bytes(pgn);
    cm(
        source,
        destination,
        [CM_ABORT, reason.code(), 0xff, 0xff, 0xff, p[0], p[1], p[2]],
    )
}

/// A packet count for this many bytes.
const fn packets(size: usize) -> usize {
    size.div_ceil(7)
}

/// What a sender does next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SendStep {
    Send(Out),
    /// Nothing until this time, or a frame from the other end.
    WaitUntil(u64),
    Finished,
    Failed(AbortReason),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SenderState {
    Announce,
    /// Sending packets, the next of which is this one, up to `until`, which a CTS gave.
    Sending {
        next: u8,
        until: u8,
    },
    /// Waiting for a CTS, or the end of message acknowledgement.
    Waiting,
    /// A CTS of none said to hold, until T4.
    Held,
    Finished,
    Failed(AbortReason),
}

/// Sending one message of 9 to 1785 bytes, by BAM to everyone or RTS/CTS to one.
#[derive(Clone, Copy, Debug)]
pub struct TpSender {
    pgn: Pgn,
    size: usize,
    source: u8,
    destination: u8,
    /// The most packets the sender lets a CTS ask for, as its RTS says.
    max_per_cts: u8,
    state: SenderState,
    deadline: u64,
}

impl TpSender {
    /// To `GLOBAL` it's a broadcast, and otherwise flow-controlled. The protocol's own frames go at priority 7.
    pub const fn new(pgn: Pgn, size: usize, source: u8, destination: u8) -> Result<Self, AbortReason> {
        if size <= 8 || size > MAX_TP_MESSAGE {
            return Err(AbortReason::BadLength);
        }
        Ok(Self {
            pgn,
            size,
            source,
            destination,
            max_per_cts: 0xff,
            state: SenderState::Announce,
            deadline: 0,
        })
    }

    pub const fn is_broadcast(&self) -> bool {
        self.destination == GLOBAL
    }

    pub const fn pgn(&self) -> Pgn {
        self.pgn
    }

    pub const fn destination(&self) -> u8 {
        self.destination
    }

    fn data_packet(&self, message: &[u8], sequence: u8) -> Out {
        let start = (usize::from(sequence) - 1) * 7;
        let end = (start + 7).min(self.size);
        let mut bytes = [0xff; 8];
        bytes[0] = sequence;
        bytes[1..1 + end - start].copy_from_slice(&message[start..end]);
        Out::new(
            Header {
                priority: DEFAULT_PRIORITY + 1,
                pgn: Pgn(PGN_TP_DT),
                destination: self.destination,
                source: self.source,
            },
            &bytes,
        )
    }

    /// The next thing to do. `message` has to be the same each time.
    pub fn next(&mut self, now: u64, message: &[u8]) -> SendStep {
        let count = packets(self.size) as u8;
        match self.state {
            SenderState::Announce => {
                let size = (self.size as u16).to_le_bytes();
                let p = pgn_bytes(self.pgn);
                let control = if self.is_broadcast() { CM_BAM } else { CM_RTS };
                let fifth = if self.is_broadcast() { 0xff } else { self.max_per_cts };
                let out = cm(
                    self.source,
                    self.destination,
                    [control, size[0], size[1], count, fifth, p[0], p[1], p[2]],
                );
                if self.is_broadcast() {
                    self.state = SenderState::Sending { next: 1, until: count };
                    self.deadline = now + BAM_GAP_MS;
                } else {
                    self.state = SenderState::Waiting;
                    self.deadline = now + T3_MS;
                }
                SendStep::Send(out)
            }
            SenderState::Sending { next, until } => {
                if self.is_broadcast() && now < self.deadline {
                    return SendStep::WaitUntil(self.deadline);
                }
                let out = self.data_packet(message, next);
                if next >= until {
                    if self.is_broadcast() {
                        self.state = SenderState::Finished;
                    } else {
                        self.state = SenderState::Waiting;
                        self.deadline = now + T3_MS;
                    }
                } else {
                    self.state = SenderState::Sending { next: next + 1, until };
                    self.deadline = now + BAM_GAP_MS;
                }
                SendStep::Send(out)
            }
            SenderState::Waiting | SenderState::Held => {
                if now >= self.deadline {
                    self.state = SenderState::Failed(AbortReason::TimedOut);
                    return SendStep::Send(abort_frame(
                        self.source,
                        self.destination,
                        self.pgn,
                        AbortReason::TimedOut,
                    ));
                }
                SendStep::WaitUntil(self.deadline)
            }
            SenderState::Finished => SendStep::Finished,
            SenderState::Failed(reason) => SendStep::Failed(reason),
        }
    }

    /// Takes a connection management frame from the destination.
    pub fn on_frame(&mut self, now: u64, header: Header, data: &[u8]) -> Result<(), AbortReason> {
        if self.is_broadcast()
            || header.pgn.0 != PGN_TP_CM
            || header.source != self.destination
            || header.destination != self.source
        {
            return Ok(());
        }
        let Some(bytes) = data.get(..8) else {
            return Ok(());
        };
        if bytes[5..8] != pgn_bytes(self.pgn) {
            return Ok(());
        }
        let count = packets(self.size) as u8;
        match bytes[0] {
            CM_CTS if matches!(self.state, SenderState::Waiting | SenderState::Held) => {
                let (asked, next) = (bytes[1], bytes[2]);
                if asked == 0 {
                    self.state = SenderState::Held;
                    self.deadline = now + T4_MS;
                    return Ok(());
                }
                if next == 0 || next > count {
                    self.state = SenderState::Failed(AbortReason::BadSequence);
                    return Err(AbortReason::BadSequence);
                }
                let until = (u16::from(next) + u16::from(asked) - 1).min(u16::from(count)) as u8;
                self.state = SenderState::Sending { next, until };
                Ok(())
            }
            CM_EOM_ACK if self.state == SenderState::Waiting => {
                self.state = SenderState::Finished;
                Ok(())
            }
            CM_ABORT => {
                let reason = AbortReason::from_code(bytes[1]);
                self.state = SenderState::Failed(reason);
                Err(reason)
            }
            _ => Ok(()),
        }
    }
}

/// What a receiver has for its node.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Received {
    Nothing,
    /// Send this.
    Send(Out),
    /// A whole message, this long, from this source, of this group, to this destination, and maybe a last
    /// frame to send as well.
    Message {
        pgn: Pgn,
        source: u8,
        destination: u8,
        size: usize,
        reply: Option<Out>,
    },
    /// The transfer's been given up, maybe saying so.
    Aborted(AbortReason, Option<Out>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ReceiverState {
    Idle,
    Receiving,
}

/// Receiving messages by the transport protocol from one source at a time, into a buffer of `N`. A node has
/// one of these for each source it'll take messages from at once.
#[derive(Clone, Copy, Debug)]
pub struct TpReceiver<const N: usize> {
    state: ReceiverState,
    own: u8,
    source: u8,
    destination: u8,
    pgn: Pgn,
    size: usize,
    next: u8,
    /// The last packet the current CTS asked for.
    until: u8,
    /// How many packets to ask for at once.
    per_cts: u8,
    deadline: u64,
    buffer: [u8; N],
}

impl<const N: usize> TpReceiver<N> {
    /// For a node at `own`, asking for `per_cts` packets at a time.
    pub const fn new(own: u8, per_cts: u8) -> Self {
        Self {
            state: ReceiverState::Idle,
            own,
            source: 0,
            destination: 0,
            pgn: Pgn(0),
            size: 0,
            next: 1,
            until: 0,
            per_cts: if per_cts == 0 { 1 } else { per_cts },
            deadline: 0,
            buffer: [0; N],
        }
    }

    /// Its node's address, once it has one.
    pub fn set_address(&mut self, own: u8) {
        self.own = own;
    }

    /// How many packets it asks for at once, from the next transfer on: fewer for a controller whose FIFO
    /// holds few, as a sender sends all it's asked for at once.
    pub fn set_per_cts(&mut self, per_cts: u8) {
        self.per_cts = per_cts.max(1);
    }

    pub fn is_busy(&self) -> bool {
        self.state != ReceiverState::Idle
    }

    pub const fn source(&self) -> u8 {
        self.source
    }

    /// The last whole message's bytes.
    pub fn message(&self) -> &[u8] {
        &self.buffer[..self.size.min(N)]
    }

    fn cts(&mut self, now: u64) -> Out {
        let count = packets(self.size) as u8;
        let asked = self.per_cts.min(count - self.next + 1);
        self.until = self.next + asked - 1;
        self.deadline = now + T2_MS;
        let p = pgn_bytes(self.pgn);
        cm(
            self.own,
            self.source,
            [CM_CTS, asked, self.next, 0xff, 0xff, p[0], p[1], p[2]],
        )
    }

    /// Takes a frame of the transport protocol, if it's for this node.
    pub fn on_frame(&mut self, now: u64, header: Header, data: &[u8]) -> Received {
        let for_us = header.destination == self.own || header.destination == GLOBAL;
        if !for_us || header.source == self.own {
            return Received::Nothing;
        }
        let Some(bytes) = data.get(..8) else {
            return Received::Nothing;
        };
        match header.pgn.0 {
            PGN_TP_CM => self.on_cm(now, header, bytes),
            PGN_TP_DT => self.on_dt(now, header, bytes),
            _ => Received::Nothing,
        }
    }

    fn on_cm(&mut self, now: u64, header: Header, bytes: &[u8]) -> Received {
        let size = usize::from(u16::from_le_bytes([bytes[1], bytes[2]]));
        let pgn = Pgn(u32::from(bytes[5]) | u32::from(bytes[6]) << 8 | u32::from(bytes[7]) << 16);
        let broadcast = header.destination == GLOBAL;
        match bytes[0] {
            CM_BAM | CM_RTS if broadcast == (bytes[0] == CM_BAM) => {
                if self.is_busy() && self.source == header.source {
                    // A new one from the same node ends the one before, as -21 says.
                    self.state = ReceiverState::Idle;
                } else if self.is_busy() {
                    return if broadcast {
                        Received::Nothing
                    } else {
                        Received::Send(abort_frame(self.own, header.source, pgn, AbortReason::Busy))
                    };
                }
                if size <= 8 || size > N.min(MAX_TP_MESSAGE) || usize::from(bytes[3]) != packets(size) {
                    return if broadcast {
                        Received::Nothing
                    } else {
                        Received::Send(abort_frame(self.own, header.source, pgn, AbortReason::Resources))
                    };
                }
                self.state = ReceiverState::Receiving;
                self.source = header.source;
                self.destination = header.destination;
                self.pgn = pgn;
                self.size = size;
                self.next = 1;
                if broadcast {
                    self.until = packets(size) as u8;
                    self.deadline = now + T1_MS;
                    Received::Nothing
                } else {
                    // The sender's limit on how many at once, if it set one.
                    if bytes[4] != 0xff && bytes[4] != 0 {
                        self.per_cts = self.per_cts.min(bytes[4]);
                    }
                    Received::Send(self.cts(now))
                }
            }
            CM_ABORT if self.is_busy() && header.source == self.source && pgn == self.pgn => {
                self.state = ReceiverState::Idle;
                Received::Aborted(AbortReason::from_code(bytes[1]), None)
            }
            _ => Received::Nothing,
        }
    }

    fn on_dt(&mut self, now: u64, header: Header, bytes: &[u8]) -> Received {
        if !self.is_busy() || header.source != self.source || header.destination != self.destination {
            return Received::Nothing;
        }
        let sequence = bytes[0];
        if sequence != self.next || sequence > self.until {
            let broadcast = self.destination == GLOBAL;
            self.state = ReceiverState::Idle;
            let abort = (!broadcast).then(|| abort_frame(self.own, self.source, self.pgn, AbortReason::BadSequence));
            return Received::Aborted(AbortReason::BadSequence, abort);
        }
        let start = (usize::from(sequence) - 1) * 7;
        let end = (start + 7).min(self.size);
        self.buffer[start..end].copy_from_slice(&bytes[1..1 + end - start]);
        self.next = sequence.wrapping_add(1);
        let count = packets(self.size) as u8;
        if sequence == count {
            self.state = ReceiverState::Idle;
            let reply = (self.destination != GLOBAL).then(|| {
                let size = (self.size as u16).to_le_bytes();
                let p = pgn_bytes(self.pgn);
                cm(
                    self.own,
                    self.source,
                    [CM_EOM_ACK, size[0], size[1], count, 0xff, p[0], p[1], p[2]],
                )
            });
            return Received::Message {
                pgn: self.pgn,
                source: self.source,
                destination: self.destination,
                size: self.size,
                reply,
            };
        }
        if self.destination != GLOBAL && sequence == self.until {
            return Received::Send(self.cts(now));
        }
        self.deadline = now + T1_MS;
        Received::Nothing
    }

    /// What time passing does: a transfer that's stopped coming is given up.
    pub fn poll(&mut self, now: u64) -> Received {
        if !self.is_busy() || now < self.deadline {
            return Received::Nothing;
        }
        self.state = ReceiverState::Idle;
        let abort =
            (self.destination != GLOBAL).then(|| abort_frame(self.own, self.source, self.pgn, AbortReason::TimedOut));
        Received::Aborted(AbortReason::TimedOut, abort)
    }

    pub fn next_deadline(&self) -> Option<u64> {
        self.is_busy().then_some(self.deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    fn name(identity: u32, arbitrary: bool) -> Name {
        Name::new(arbitrary, 0, 0, 0, 0x81, 0, 0, 0x123, identity)
    }

    #[test]
    fn identifiers_as_j1939_21_lays_them_out() {
        // Electronic engine controller 1, PGN 61444, priority 3, from the engine at 0.
        let eec1 = Header {
            priority: 3,
            pgn: Pgn(61444),
            destination: GLOBAL,
            source: 0x00,
        };
        assert_eq!(eec1.id(), 0x0cf0_0400);
        assert_eq!(Header::from_id(0x0cf0_0400), eec1);
        // A request (PDU1) from 0xf9 to 0x00: the destination is where a PDU2 has its group extension.
        let request = Header {
            priority: 6,
            pgn: Pgn(PGN_REQUEST),
            destination: 0x00,
            source: 0xf9,
        };
        assert_eq!(request.id(), 0x18ea_00f9);
        assert_eq!(Header::from_id(0x18ea_00f9), request);
        assert_eq!(Header::from_id(0x18ea_ff00).destination, GLOBAL);
        assert!(Pgn(PGN_TP_CM).is_pdu1() && !Pgn(61444).is_pdu1());
        // The data page is part of the group.
        assert_eq!(Header::from_id(0x19f0_0400).pgn, Pgn(0x1_f004));
        let mut rng = Rng::new(31);
        for _ in 0..10_000 {
            let id = rng.next() as u32 & 0x1fff_ffff;
            assert_eq!(Header::from_id(id).id(), id);
        }
    }

    #[test]
    fn a_name_is_laid_out_from_the_top_and_sent_little_end_first() {
        let name = Name::new(true, 2, 3, 4, 0x81, 5, 6, 0x7ff, 0x1f_ffff);
        assert_eq!(
            name.0,
            1 << 63 | 2 << 60 | 3 << 56 | 4 << 49 | 0x81 << 40 | 5 << 35 | 6 << 32 | 0x7ff << 21 | 0x1f_ffff
        );
        assert!(name.arbitrary_address());
        assert_eq!(name.to_bytes()[0], 0xff);
        assert_eq!(name.to_bytes()[7] >> 4, 0xa);
        assert_eq!(Name::from_bytes(name.to_bytes()), name);
    }

    /// Nodes on a bus where every frame reaches everyone else at once, in order, at times a millisecond apart.
    struct Bus {
        nodes: Vec<AddressClaimer>,
        sent: Vec<(usize, Out)>,
    }

    impl Bus {
        fn run(&mut self, start_at: &[u64], until: u64) {
            let mut queue: Vec<(usize, Out)> = Vec::new();
            for now in 0..until {
                for (index, node) in self.nodes.iter_mut().enumerate() {
                    if start_at[index] == now {
                        queue.push((index, node.start(now)));
                    }
                    if let Some(out) = node.poll(now) {
                        queue.push((index, out));
                    }
                }
                while let Some((from, out)) = (!queue.is_empty()).then(|| queue.remove(0)) {
                    self.sent.push((from, out));
                    for (index, node) in self.nodes.iter_mut().enumerate() {
                        if index != from
                            && let Some(reply) = node.on_frame(now, out.header, out.bytes())
                        {
                            queue.push((index, reply));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn an_address_nobody_else_wants_is_had_after_250_ms() {
        let mut node = AddressClaimer::new(name(1, false), 0x80);
        let claim = node.start(1000);
        assert_eq!(claim.header.id(), 0x18ee_ff80);
        assert_eq!(claim.bytes(), &name(1, false).to_bytes());
        assert_eq!(node.address(), None);
        assert_eq!(node.poll(1249), None);
        assert_eq!(node.address(), None);
        node.poll(1250);
        assert_eq!(node.address(), Some(0x80));
        // Asked for everyone's claims, it says its own again.
        let request = request_frame(Pgn(PGN_ADDRESS_CLAIMED), NULL_ADDRESS, GLOBAL);
        assert_eq!(node.on_frame(2000, request.header, request.bytes()), Some(claim));
        // A request for something else, or to someone else, isn't for it.
        let other = request_frame(Pgn(61444), 0x10, GLOBAL);
        assert_eq!(node.on_frame(2000, other.header, other.bytes()), None);
        let elsewhere = request_frame(Pgn(PGN_ADDRESS_CLAIMED), 0x10, 0x81);
        assert_eq!(node.on_frame(2000, elsewhere.header, elsewhere.bytes()), None);
    }

    #[test]
    fn of_two_wanting_one_address_the_lower_name_has_it_and_the_other_moves() {
        for (first, second) in [(0, 3), (3, 0), (0, 0), (100, 101)] {
            let mut bus = Bus {
                nodes: std::vec![
                    AddressClaimer::new(name(5, true), 0x30),
                    AddressClaimer::new(name(2, true), 0x30),
                ],
                sent: Vec::new(),
            };
            bus.run(&[first, second], 2000);
            assert_eq!(bus.nodes[1].address(), Some(0x30), "{first} {second}");
            assert_eq!(
                bus.nodes[0].address(),
                Some(*DYNAMIC_ADDRESSES.start()),
                "{first} {second}"
            );
        }
    }

    #[test]
    fn a_node_that_cannot_move_says_it_cannot_claim() {
        let mut bus = Bus {
            nodes: std::vec![
                AddressClaimer::new(name(2, false), 0x80),
                AddressClaimer::new(name(9, false), 0x80),
            ],
            sent: Vec::new(),
        };
        bus.run(&[0, 400], 2000);
        // The second came after the first had it, and lost.
        assert_eq!(bus.nodes[0].address(), Some(0x80));
        assert_eq!(bus.nodes[1].state(), ClaimState::CannotClaim);
        let (from, last) = bus.sent.last().unwrap();
        assert_eq!(*from, 1);
        assert_eq!(last.header.source, NULL_ADDRESS);
        assert_eq!(last.bytes(), &name(9, false).to_bytes());
        // And asked, it says so again.
        let request = request_frame(Pgn(PGN_ADDRESS_CLAIMED), NULL_ADDRESS, GLOBAL);
        assert_eq!(
            bus.nodes[1]
                .on_frame(3000, request.header, request.bytes())
                .unwrap()
                .header
                .source,
            NULL_ADDRESS
        );
    }

    #[test]
    fn a_claimed_address_is_defended_against_a_higher_name_and_given_up_to_a_lower() {
        let mut node = AddressClaimer::new(name(5, true), 0x30);
        node.start(0);
        node.poll(250);
        let higher = claim_frame(name(9, true), 0x30);
        assert_eq!(
            node.on_frame(300, higher.header, higher.bytes()),
            Some(claim_frame(name(5, true), 0x30))
        );
        assert_eq!(node.address(), Some(0x30));
        let lower = claim_frame(name(1, true), 0x30);
        let moved = node.on_frame(400, lower.header, lower.bytes()).unwrap();
        assert_eq!(moved.header.source, 128);
        assert_eq!(node.address(), None);
        node.poll(650);
        assert_eq!(node.address(), Some(128));
        // An address somebody else has isn't tried: 129 is claimed by another, and then 128 is lost too.
        let other = claim_frame(name(3, true), 129);
        node.on_frame(700, other.header, other.bytes());
        let lower = claim_frame(name(1, true), 128);
        assert_eq!(
            node.on_frame(800, lower.header, lower.bytes()).unwrap().header.source,
            130
        );
        // Its own claim, heard back on a loopback, changes nothing.
        let own = claim_frame(name(5, true), 130);
        assert_eq!(node.on_frame(900, own.header, own.bytes()), None);
    }

    #[test]
    fn many_nodes_end_with_an_address_each_and_none_the_same() {
        let mut rng = Rng::new(32);
        for round in 0..200 {
            let count = 2 + rng.below(8) as usize;
            let mut nodes = Vec::new();
            let mut starts = Vec::new();
            for index in 0..count {
                let preferred = 0x80 + rng.below(3) as u8;
                nodes.push(AddressClaimer::new(
                    name((rng.below(1 << 16) as u32) << 4 | index as u32, true),
                    preferred,
                ));
                starts.push(rng.below(500));
            }
            let mut bus = Bus {
                nodes,
                sent: Vec::new(),
            };
            bus.run(&starts, 3000);
            let mut addresses: Vec<u8> = bus.nodes.iter().map(|node| node.address().expect("claimed")).collect();
            addresses.sort();
            addresses.dedup();
            assert_eq!(addresses.len(), count, "round {round}");
        }
    }

    /// Two ends of the transport protocol, with frames that can be lost on the way.
    fn transfer(
        size: usize,
        destination: u8,
        per_cts: u8,
        lose: impl Fn(usize) -> bool,
    ) -> (Option<Vec<u8>>, Vec<Out>, SendStep) {
        let message: Vec<u8> = (0..size).map(|at| (at * 11 + 1) as u8).collect();
        let mut sender = TpSender::new(Pgn(0xfeca), size, 0x20, destination).unwrap();
        let mut receiver: TpReceiver<MAX_TP_MESSAGE> = TpReceiver::new(0x30, per_cts);
        let mut got = None;
        let mut frames = Vec::new();
        let mut now = 0;
        let mut index = 0;
        loop {
            now += 1;
            if now > 20_000 {
                panic!("never finished");
            }
            if let Received::Aborted(..) = receiver.poll(now) {}
            match sender.next(now, &message) {
                SendStep::Send(out) => {
                    frames.push(out);
                    index += 1;
                    if lose(index) {
                        continue;
                    }
                    match receiver.on_frame(now, out.header, out.bytes()) {
                        Received::Send(reply) | Received::Aborted(_, Some(reply)) => {
                            frames.push(reply);
                            let _ = sender.on_frame(now, reply.header, reply.bytes());
                        }
                        Received::Message { size, reply, .. } => {
                            got = Some(receiver.message()[..size].to_vec());
                            if let Some(reply) = reply {
                                frames.push(reply);
                                let _ = sender.on_frame(now, reply.header, reply.bytes());
                            }
                        }
                        _ => {}
                    }
                }
                SendStep::WaitUntil(_) => {}
                done => return (got.filter(|got| *got == message), frames, done),
            }
        }
    }

    #[test]
    fn a_broadcast_announces_itself_then_sends_its_packets_50_ms_apart() {
        let (got, frames, done) = transfer(20, GLOBAL, 0, |_| false);
        assert_eq!(done, SendStep::Finished);
        assert!(got.is_some());
        assert_eq!(frames.len(), 4);
        // 18ecff20: the connection management, to everyone.
        assert_eq!(frames[0].header.id(), 0x1cec_ff20);
        assert_eq!(frames[0].bytes(), &[32, 20, 0, 3, 0xff, 0xca, 0xfe, 0x00]);
        assert_eq!(frames[1].header.id(), 0x1ceb_ff20);
        assert_eq!(frames[1].bytes()[0], 1);
        // The last is filled out with 0xff.
        assert_eq!(frames[3].bytes(), &[3, 155, 166, 177, 188, 199, 210, 0xff]);
    }

    #[test]
    fn to_one_node_it_waits_to_be_asked_for_each_few_packets_and_is_acknowledged() {
        let (got, frames, done) = transfer(100, 0x30, 4, |_| false);
        assert_eq!(done, SendStep::Finished);
        assert!(got.is_some());
        // RTS, then a CTS for each 4 of 15 packets, then the acknowledgement.
        assert_eq!(frames[0].bytes(), &[16, 100, 0, 15, 0xff, 0xca, 0xfe, 0x00]);
        assert_eq!(frames[0].header.id() & 0xffff, 0x3020);
        assert_eq!(frames[1].bytes(), &[17, 4, 1, 0xff, 0xff, 0xca, 0xfe, 0x00]);
        let ctses: Vec<_> = frames
            .iter()
            .filter(|out| out.header.pgn.0 == PGN_TP_CM && out.data[0] == 17)
            .collect();
        assert_eq!(ctses.len(), 4);
        assert_eq!(ctses[3].bytes()[1..3], [3, 13]);
        assert_eq!(
            frames.last().unwrap().bytes(),
            &[19, 100, 0, 15, 0xff, 0xca, 0xfe, 0x00]
        );
    }

    #[test]
    fn any_size_either_way() {
        for size in [9, 14, 15, 100, 1000, MAX_TP_MESSAGE] {
            for (destination, per_cts) in [(GLOBAL, 0), (0x30, 1), (0x30, 16), (0x30, 255)] {
                let (got, _, done) = transfer(size, destination, per_cts, |_| false);
                assert_eq!(done, SendStep::Finished, "{size} {destination}");
                assert!(got.is_some(), "{size} {destination}");
            }
        }
        assert_eq!(TpSender::new(Pgn(1), 8, 0, 1).map(|_| ()), Err(AbortReason::BadLength));
        assert_eq!(
            TpSender::new(Pgn(1), 1786, 0, 1).map(|_| ()),
            Err(AbortReason::BadLength)
        );
    }

    #[test]
    fn a_lost_packet_is_an_abort_and_a_lost_answer_a_timeout() {
        // The third frame is the second packet: the receiver sees the third first.
        let (got, frames, done) = transfer(100, 0x30, 4, |index| index == 3);
        assert_eq!(got, None);
        assert_eq!(done, SendStep::Failed(AbortReason::BadSequence));
        assert!(frames.iter().any(|out| out.data[0] == CM_ABORT && out.data[1] == 7));
        // Losing the RTS: nobody asks, and the sender gives up after T3.
        let (got, frames, done) = transfer(100, 0x30, 4, |index| index == 1);
        assert_eq!((got, done), (None, SendStep::Failed(AbortReason::TimedOut)));
        assert_eq!(frames.last().unwrap().data[..2], [CM_ABORT, 3]);
        // A broadcast that stops coming is given up by the receiver after T1.
        let mut receiver: TpReceiver<64> = TpReceiver::new(0x30, 1);
        let mut sender = TpSender::new(Pgn(0xfeca), 20, 0x20, GLOBAL).unwrap();
        let SendStep::Send(bam) = sender.next(0, &[0; 20]) else {
            panic!()
        };
        receiver.on_frame(0, bam.header, bam.bytes());
        assert_eq!(receiver.poll(T1_MS - 1), Received::Nothing);
        assert_eq!(receiver.poll(T1_MS), Received::Aborted(AbortReason::TimedOut, None));
    }

    #[test]
    fn a_receiver_with_too_little_room_or_already_busy_says_so() {
        let mut receiver: TpReceiver<64> = TpReceiver::new(0x30, 1);
        let mut sender = TpSender::new(Pgn(0xfeca), 100, 0x20, 0x30).unwrap();
        let SendStep::Send(rts) = sender.next(0, &[0; 100]) else {
            panic!()
        };
        let Received::Send(abort) = receiver.on_frame(0, rts.header, rts.bytes()) else {
            panic!()
        };
        assert_eq!(abort.bytes()[..2], [CM_ABORT, 2]);
        assert_eq!(
            sender.on_frame(1, abort.header, abort.bytes()),
            Err(AbortReason::Resources)
        );
        let mut receiver: TpReceiver<64> = TpReceiver::new(0x30, 1);
        let mut first = TpSender::new(Pgn(0xfeca), 30, 0x20, 0x30).unwrap();
        let SendStep::Send(rts) = first.next(0, &[0; 30]) else {
            panic!()
        };
        assert!(matches!(
            receiver.on_frame(0, rts.header, rts.bytes()),
            Received::Send(_)
        ));
        let mut other = TpSender::new(Pgn(0xfeca), 30, 0x21, 0x30).unwrap();
        let SendStep::Send(rts) = other.next(0, &[0; 30]) else {
            panic!()
        };
        let Received::Send(abort) = receiver.on_frame(0, rts.header, rts.bytes()) else {
            panic!()
        };
        assert_eq!(abort.bytes()[..2], [CM_ABORT, 1]);
        // Something for another node isn't looked at.
        let mut elsewhere = TpSender::new(Pgn(0xfeca), 30, 0x21, 0x31).unwrap();
        let SendStep::Send(rts) = elsewhere.next(0, &[0; 30]) else {
            panic!()
        };
        assert_eq!(receiver.on_frame(0, rts.header, rts.bytes()), Received::Nothing);
    }

    #[test]
    fn nonsense_is_survived() {
        let mut rng = Rng::new(33);
        let mut receiver: TpReceiver<MAX_TP_MESSAGE> = TpReceiver::new(0x30, 4);
        let mut claimer = AddressClaimer::new(name(1, true), 0x30);
        claimer.start(0);
        let mut sender = TpSender::new(Pgn(0xfeca), 1000, 0x30, 0x20).unwrap();
        for now in 0..100_000u64 {
            let pgns = [PGN_TP_CM, PGN_TP_DT, PGN_ADDRESS_CLAIMED, PGN_REQUEST];
            let header = Header {
                priority: 7,
                pgn: Pgn(pgns[rng.below(4) as usize]),
                destination: [0x30, GLOBAL, 0x20][rng.below(3) as usize],
                source: [0x20, 0x21, 0x30][rng.below(3) as usize],
            };
            let mut data = [0u8; 8];
            for byte in &mut data {
                *byte = rng.next() as u8;
            }
            data[0] = [16, 17, 19, 32, 255, data[0]][rng.below(6) as usize];
            let length = rng.below(9) as usize;
            let _ = receiver.on_frame(now, header, &data[..length]);
            let _ = receiver.poll(now);
            let _ = claimer.on_frame(now, header, &data[..length]);
            let _ = sender.on_frame(now, header, &data[..length]);
            let _ = sender.next(now, &[0; 1000]);
        }
    }
}
