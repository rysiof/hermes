//! The link layer: Vol 6 Part B. It has no radio and no clock of its own. A driver tells it what the radio did,
//! at what time, and it answers with a [`Step`]: what the radio is to do next, and when to be woken if nothing
//! happens first. So the same code runs on an nRF52840's RADIO and against `air`'s simulated one on the host.
//!
//! Times are a packet's start, its first bit of preamble, except where they say otherwise. A receiver turned on
//! for a packet is ready [`RX_EARLY_US`] before it can first start, and gives up if no access address has come
//! [`RX_LATE_US`] after the last moment it could have ended. Standby, advertising or scanning (or initiating, which
//! is scanning for one advertiser), and beside that up to [`MAX_CONN`] connections, each as master or slave, whose
//! events come first: advertising and scanning go between them. See docs/DESIGN.md §7.67. Non-connectable
//! advertising can go on while scanning, as a mesh bearer has it: each advertising event between two listens, §7.74.

use super::ccm::{self, Aes, Session};
use super::chsel::{self, ChannelMap};
use super::pdu::{self, AdvPdu, AdvType, ConnectParams, DataHeader, Llid, MAX_ADV_DATA, MAX_DATA_PAYLOAD, MAX_PDU, op};
use super::{Address, Buf, Instant, Queue, Rng};

/// The inter frame space, Vol 6 Part B 4.1.1: from the end of one packet to the start of the next in an exchange.
pub const TIFS_US: u32 = 150;
/// From a packet's start to the end of its access address at 1M, when a receiver says it has an address.
pub const ADDRESS_US: u32 = 40;
/// How long before a packet's earliest start a receiver's ready for it.
pub const RX_EARLY_US: u32 = 80;
/// How long after a packet's latest start its access address may still come.
pub const RX_LATE_US: u32 = ADDRESS_US + 32;
/// How long before a scheduled exchange the link layer wants waking, to set the radio up.
pub const WAKE_AHEAD_US: u32 = 500;
/// The least time a driver's given to start anything.
pub const MIN_LEAD_US: u32 = 100;
/// How far into a transmit window a master sends its first packet.
pub const WINDOW_SEND_US: u32 = 500;
/// This link layer's sleep clock accuracy, as CONNECT_IND's SCA field, and in ppm: a crystal's.
const OUR_SCA: u8 = 5;
const OUR_PPM: u32 = 50;
/// The spacing of the advertising PDUs of one advertising event.
const ADV_CHANNEL_GAP_US: u32 = 200;
/// The handle of the first connection: each is its slot's index and one.
pub const HANDLE: u16 = 0x0001;
/// The most connections a link layer has room for: `BT_MAX_CONN` may be fewer.
pub const MAX_CONN: usize = 4;
/// The least an event of another connection is given, two exchanges of the longest PDUs: one starting later than this
/// before the next connection's is put off, or the other's skipped.
const EXCHANGE_US: u32 = 2 * (TIFS_US + airtime(MAX_DATA_PAYLOAD + ccm::MIC_LEN));
/// The LL version this one answers with: 0x09 is Bluetooth 5.0.
const VERSION: u8 = 0x09;
/// Not a company: the SIG's value for none.
const COMPANY: u16 = 0xffff;

/// How long a PDU with `len` bytes of payload is on air at 1M: preamble, access address, header, payload, CRC.
pub const fn airtime(len: usize) -> u32 {
    (1 + 4 + 2 + len as u32 + 3) * 8
}

/// Whether a receiver turned on at `enabled` could really have heard an access address by `address`. Before its
/// preamble and access address could have gone by it can't, as the receiver syncs on the preamble: a radio that
/// says otherwise is handing over what came before it was listening. Renode's does, as it queues what comes on
/// its channel while it's off and gives it at the next START.
pub const fn could_have_heard(enabled: Instant, address: Instant) -> bool {
    address.since(enabled) >= ADDRESS_US as i32
}

/// Where a radio sends or listens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Air {
    /// The channel index: 37 to 39 advertising, 0 to 36 data.
    pub channel: u8,
    pub access_address: u32,
    pub crc_init: u32,
}

impl Air {
    pub const fn advertising(channel: u8) -> Self {
        Self {
            channel,
            access_address: pdu::ADV_ACCESS_ADDRESS,
            crc_init: pdu::ADV_CRC_INIT,
        }
    }
}

/// What the radio is to do next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Send [`LinkLayer::tx_pdu`], starting at `at`.
    Transmit {
        at: Instant,
        air: Air,
    },
    /// Be ready to receive at `at`. If no access address comes by `deadline`, give up: [`LinkLayer::timed_out`].
    /// With none, listen until a packet comes or the link layer's woken.
    Receive {
        at: Instant,
        air: Air,
        deadline: Option<Instant>,
    },
    Idle,
}

/// What the link layer wants of its driver after each thing it's told.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Step {
    pub action: Action,
    /// When to call [`LinkLayer::wake`]. A driver doesn't while a Transmit or a Receive with a deadline is under way,
    /// but does abort a Receive without one for it.
    pub wake: Option<Instant>,
}

impl Step {
    const IDLE: Self = Self {
        action: Action::Idle,
        wake: None,
    };

    fn idle_until(wake: Instant) -> Self {
        Self {
            action: Action::Idle,
            wake: Some(wake),
        }
    }
}

/// HCI's error codes for what the link layer refuses or reports: Vol 1 Part F.
pub mod error {
    pub const SUCCESS: u8 = 0x00;
    pub const UNKNOWN_CONNECTION: u8 = 0x02;
    pub const PIN_OR_KEY_MISSING: u8 = 0x06;
    pub const MEMORY_FULL: u8 = 0x07;
    pub const CONNECTION_TIMEOUT: u8 = 0x08;
    pub const COMMAND_DISALLOWED: u8 = 0x0c;
    pub const UNSUPPORTED_FEATURE: u8 = 0x11;
    pub const INVALID_PARAMETERS: u8 = 0x12;
    pub const REMOTE_USER_TERMINATED: u8 = 0x13;
    pub const LOCAL_HOST_TERMINATED: u8 = 0x16;
    pub const UNSUPPORTED_REMOTE_FEATURE: u8 = 0x1a;
    pub const INSTANT_PASSED: u8 = 0x28;
    pub const DIFFERENT_TRANSACTION_COLLISION: u8 = 0x2a;
    pub const FAILED_TO_BE_ESTABLISHED: u8 = 0x3e;
    pub const MIC_FAILURE: u8 = 0x3d;
    pub const CONNECTION_LIMIT_EXCEEDED: u8 = 0x09;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Master,
    Slave,
}

/// How to advertise: HCI's LE Set Advertising Parameters.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AdvParams {
    pub interval_us: u32,
    /// ADV_IND, ADV_SCAN_IND or ADV_NONCONN_IND.
    pub kind: AdvType,
    /// Bit 0 for channel 37, 1 for 38, 2 for 39.
    pub channels: u8,
}

/// How to scan: HCI's LE Set Scan Parameters.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ScanParams {
    pub active: bool,
    pub interval_us: u32,
    pub window_us: u32,
}

/// What a connection's to be, as HCI's LE Create Connection and LE Connection Update give it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ConnParams {
    /// In 1.25 ms.
    pub interval: u16,
    pub latency: u16,
    /// In 10 ms.
    pub timeout: u16,
}

impl ConnParams {
    /// Vol 4 Part E 7.8.12's ranges, and a timeout longer than an interval's worth of latency twice over.
    pub fn is_valid(&self) -> bool {
        (6..=3200).contains(&self.interval)
            && self.latency <= 499
            && (10..=3200).contains(&self.timeout)
            && u32::from(self.timeout) * 10_000 > (1 + u32::from(self.latency)) * u32::from(self.interval) * 1250 * 2
    }
}

/// A data channel PDU's payload, and its LLID, on its way between the host and the air.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DataPdu {
    /// The connection it's on.
    pub handle: u16,
    pub llid: u8,
    pub len: u8,
    pub data: [u8; MAX_DATA_PAYLOAD],
    /// Whether the host gave it, so that its going counts as a completed packet.
    pub from_host: bool,
    /// An LL_TERMINATE_IND, whose acknowledgement ends the connection.
    terminate: bool,
}

impl DataPdu {
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn new(llid: u8, payload: &[u8]) -> Self {
        let mut data = [0; MAX_DATA_PAYLOAD];
        let len = payload.len().min(MAX_DATA_PAYLOAD);
        data[..len].copy_from_slice(&payload[..len]);
        Self {
            handle: 0,
            llid,
            len: len as u8,
            data,
            from_host: false,
            terminate: false,
        }
    }

    pub fn payload(&self) -> &[u8] {
        &self.data[..self.len as usize]
    }
}

/// What the link layer has to tell the host, through the controller's HCI events.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LlEvent {
    /// HCI's advertising report: its event type is `kind`.
    AdvReport {
        kind: u8,
        address: Address,
        rssi: i8,
        data: Buf<MAX_ADV_DATA>,
    },
    Connected {
        handle: u16,
        role: Role,
        peer: Address,
        params: ConnParams,
        csa2: bool,
        master_sca: u8,
    },
    /// LE Create Connection was cancelled, and no connection made.
    ConnectCancelled,
    Disconnected {
        handle: u16,
        reason: u8,
    },
    ConnUpdated {
        handle: u16,
        params: ConnParams,
    },
    /// Data PDUs from the host that the peer has acknowledged.
    Completed {
        handle: u16,
        count: u8,
    },
    /// The master's asked to encrypt: the slave's host is to give the LTK for this Rand and EDIV, or say it has none.
    LtkRequest {
        handle: u16,
        rand: [u8; 8],
        ediv: u16,
    },
    /// Encryption started, or didn't, or was started again with a new key: HCI's Encryption Change, or Encryption
    /// Key Refresh Complete.
    EncryptionChanged {
        handle: u16,
        status: u8,
        enabled: bool,
        refreshed: bool,
    },
}

/// What can be asked of a connection that's up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ConnInfo {
    pub role: Role,
    pub peer: Address,
    pub params: ConnParams,
    pub channel_map: ChannelMap,
    pub csa2: bool,
    pub counter: u16,
    pub encrypted: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AdvPhase {
    /// Between advertising events, or before the first.
    Waiting,
    /// Sending on `channel`.
    Sending,
    /// Listening on `channel` for a SCAN_REQ or CONNECT_IND.
    Listening,
    /// Sending a SCAN_RSP.
    Responding,
}

#[derive(Clone, Copy, Debug)]
struct Advertising {
    event_start: Instant,
    channel: u8,
    phase: AdvPhase,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ScanPhase {
    /// Not in a window.
    Between,
    Listening,
    /// Sent a SCAN_REQ to this advertiser.
    Requesting(Address),
    /// Listening for its SCAN_RSP.
    AwaitingResponse(Address),
    /// Sending CONNECT_IND.
    Connecting,
}

/// Who an initiator's looking for, and what connection it'll ask for.
#[derive(Clone, Copy, Debug)]
struct Initiate {
    peer: Address,
    params: ConnParams,
}

#[derive(Clone, Copy, Debug)]
struct Scanning {
    params: ScanParams,
    filter_duplicates: bool,
    channel: u8,
    window_start: Instant,
    window_end: Instant,
    phase: ScanPhase,
    initiate: Option<Initiate>,
    /// What's been reported, for filtering duplicates, and what's answered a SCAN_REQ, so as not to ask again.
    reported: Queue<(Address, u8), 8>,
    scanned: Queue<Address, 8>,
    /// What CONNECT_IND's going to say, while it's sent.
    connect: Option<(ConnectParams, Address, bool)>,
}

/// A change agreed at an instant, Vol 6 Part B 5.1.1.
#[derive(Clone, Copy, Debug)]
struct Update {
    instant: u16,
    win_size: u8,
    win_offset: u16,
    params: ConnParams,
}

#[derive(Clone, Copy, Debug)]
struct Connection {
    role: Role,
    peer: Address,
    access_address: u32,
    crc_init: u32,
    params: ConnParams,
    map: ChannelMap,
    hop: u8,
    last_unmapped: u8,
    csa2: bool,
    channel_id: u16,
    /// The event counter of the event under way, or of the next.
    counter: u16,
    /// That event's channel.
    channel: u8,
    /// That event's anchor: when the master sends, or the slave expects it to.
    anchor: Instant,
    /// The slave's last anchor that it heard, which window widening is from.
    heard_anchor: Instant,
    /// A slave's transmit window, start and length, until the master's first packet in it.
    window: Option<(Instant, u32)>,
    peer_ppm: u32,
    established: bool,
    last_heard: Instant,
    /// transmitSeqNum and nextExpectedSeqNum.
    sn: bool,
    nesn: bool,
    /// Whether what was last sent hasn't been acknowledged, and whether it was the queue's head or an empty PDU.
    unacked: bool,
    unacked_is_head: bool,
    in_event: bool,
    heard_in_event: bool,
    crc_errors: u8,
    peer_md: bool,
    update: Option<Update>,
    map_update: Option<(u16, ChannelMap)>,
    /// A master's update or map change that's been asked for and not yet reached its instant.
    procedure_busy: bool,
    /// The peer's LL_TERMINATE_IND, and whether it's been acknowledged by something sent since.
    peer_terminated: Option<(u8, bool)>,
    version_sent: bool,
    enc: Encryption,
}

/// Where the encryption start and pause procedures are, Vol 6 Part B 5.1.3: what's awaited next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EncStep {
    Idle,
    /// The master's sent LL_PAUSE_ENC_REQ, and waits for the slave's LL_PAUSE_ENC_RSP.
    MasterPausing,
    /// The master's sent LL_ENC_REQ.
    AwaitingEncRsp,
    AwaitingStartEncReq,
    /// Each end's sent its LL_START_ENC_RSP, or the slave its LL_START_ENC_REQ, and waits for the other's.
    AwaitingStartEncRsp,
    /// The slave's sent LL_ENC_RSP, and waits for its host's LTK.
    AwaitingLtk,
    /// The slave's sent LL_PAUSE_ENC_RSP, and waits for the master's.
    SlavePausing,
}

/// A connection's encryption: Vol 6 Part E, and Part B 5.1.3's procedures.
#[derive(Clone, Copy, Debug)]
struct Encryption {
    step: EncStep,
    /// The key in use, or being started.
    session: Option<Session>,
    /// Whether what's sent, and what's received, is encrypted. They change at different moments, 5.1.3.1.
    tx: bool,
    rx: bool,
    tx_counter: u64,
    rx_counter: u64,
    /// The host's data held back while encryption starts or pauses: only LL control PDUs go.
    hold: bool,
    /// Whether it was on before: the change is then a refresh, 5.1.3.2.
    refresh: bool,
    /// The master's LL_ENC_REQ, and its LTK, most significant byte first, until the slave's LL_ENC_RSP.
    rand: [u8; 8],
    ediv: u16,
    ltk: [u8; 16],
    skd_m: [u8; 8],
    iv_m: [u8; 4],
    skd_s: [u8; 8],
    iv_s: [u8; 4],
    /// The unacknowledged PDU as it was encrypted for its first sending, its payload and MIC: what goes again,
    /// as the counter's moved on.
    sealed: Option<(u8, [u8; MAX_DATA_PAYLOAD + ccm::MIC_LEN])>,
}

impl Encryption {
    const OFF: Self = Self {
        step: EncStep::Idle,
        session: None,
        tx: false,
        rx: false,
        tx_counter: 0,
        rx_counter: 0,
        hold: false,
        refresh: false,
        rand: [0; 8],
        ediv: 0,
        ltk: [0; 16],
        skd_m: [0; 8],
        iv_m: [0; 4],
        skd_s: [0; 8],
        iv_s: [0; 4],
        sealed: None,
    };
}

#[derive(Clone, Copy, Debug)]
#[allow(clippy::large_enum_variant)]
enum State {
    Standby,
    Advertising(Advertising),
    Scanning(Scanning),
}

/// How a link layer's built.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub address: Address,
    pub seed: u32,
    /// Whether it has channel selection algorithm #2, and says so.
    pub csa2: bool,
    /// AES-128, if it encrypts, `BT_CTLR_LE_ENC`: without, LL_ENC_REQ is answered with LL_UNKNOWN_RSP.
    pub aes: Option<Aes>,
    /// How many connections it takes at once, `BT_MAX_CONN`, up to [`MAX_CONN`].
    pub max_conn: usize,
}

pub struct LinkLayer {
    address: Address,
    csa2: bool,
    aes: Option<Aes>,
    rng: Rng,
    state: State,
    /// Non-connectable advertising while scanning: its events cut into the scanner's windows.
    beside: Option<Advertising>,
    conns: [Option<Connection>; MAX_CONN],
    max_conn: usize,
    /// The connection whose event is under way.
    active: Option<usize>,
    /// The connection being worked on: each of the connection's functions is about `conns[cur]`.
    cur: usize,
    adv_params: AdvParams,
    adv_data: Buf<MAX_ADV_DATA>,
    scan_rsp_data: Buf<MAX_ADV_DATA>,
    scan_params: ScanParams,
    host_map: ChannelMap,
    tx_pdu: [u8; MAX_PDU],
    tx_len: usize,
    tx: [Queue<DataPdu, 8>; MAX_CONN],
    rx: Queue<DataPdu, 8>,
    events: Queue<LlEvent, 16>,
    /// Something's changed what the radio should be doing.
    reschedule: bool,
    /// Packets heard with a bad CRC, for a driver's statistics.
    pub crc_errors: u32,
}

impl LinkLayer {
    pub fn new(config: Config) -> Self {
        Self {
            address: config.address,
            csa2: config.csa2,
            aes: config.aes,
            rng: Rng::new(config.seed),
            state: State::Standby,
            beside: None,
            conns: [None; MAX_CONN],
            max_conn: config.max_conn.clamp(1, MAX_CONN),
            active: None,
            cur: 0,
            adv_params: AdvParams {
                interval_us: 1_280_000,
                kind: AdvType::AdvInd,
                channels: 7,
            },
            adv_data: Buf::new(),
            scan_rsp_data: Buf::new(),
            scan_params: ScanParams {
                active: false,
                interval_us: 10_000,
                window_us: 10_000,
            },
            host_map: ChannelMap::ALL,
            tx_pdu: [0; MAX_PDU],
            tx_len: 0,
            tx: [Queue::new(); MAX_CONN],
            rx: Queue::new(),
            events: Queue::new(),
            reschedule: false,
            crc_errors: 0,
        }
    }

    pub fn address(&self) -> Address {
        self.address
    }

    pub fn set_address(&mut self, address: Address) -> Result<(), u8> {
        if !matches!(self.state, State::Standby) {
            return Err(error::COMMAND_DISALLOWED);
        }
        self.address = address;
        Ok(())
    }

    /// What a Transmit sends: the PDU, header first.
    pub fn tx_pdu(&self) -> &[u8] {
        &self.tx_pdu[..self.tx_len]
    }

    /// Whether something's been asked of it that the radio should be rescheduled for, which this clears.
    pub fn take_reschedule(&mut self) -> bool {
        core::mem::take(&mut self.reschedule)
    }

    pub fn take_event(&mut self) -> Option<LlEvent> {
        self.events.pop()
    }

    /// A data PDU that's come, LLID 1 or 2.
    pub fn take_rx(&mut self) -> Option<DataPdu> {
        self.rx.pop()
    }

    /// Whether there's anything for the controller to tell its host.
    pub fn has_news(&self) -> bool {
        !self.events.is_empty() || !self.rx.is_empty()
    }

    pub fn is_advertising(&self) -> bool {
        matches!(self.state, State::Advertising(_)) || self.beside.is_some()
    }

    pub fn is_scanning(&self) -> bool {
        matches!(self.state, State::Scanning(Scanning { initiate: None, .. }))
    }

    pub fn is_initiating(&self) -> bool {
        matches!(self.state, State::Scanning(Scanning { initiate: Some(_), .. }))
    }

    /// The connection with `handle`, if it's up.
    pub fn connection(&self, handle: u16) -> Option<ConnInfo> {
        Self::slot(handle)
            .and_then(|i| self.conns[i].as_ref())
            .map(|c| ConnInfo {
                role: c.role,
                peer: c.peer,
                params: c.params,
                channel_map: c.map,
                csa2: c.csa2,
                counter: c.counter,
                encrypted: c.enc.tx && c.enc.rx,
            })
    }

    /// The handles of the connections that are up.
    pub fn handles(&self) -> impl Iterator<Item = u16> + '_ {
        (0..MAX_CONN).filter(|&i| self.conns[i].is_some()).map(|i| i as u16 + 1)
    }

    /// A handle's slot.
    fn slot(handle: u16) -> Option<usize> {
        let i = usize::from(handle).checked_sub(1)?;
        (i < MAX_CONN).then_some(i)
    }

    /// Works on the connection with `handle`, if it's up.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn select(&mut self, handle: u16) -> Result<(), u8> {
        let i = Self::slot(handle)
            .filter(|&i| self.conns[i].is_some())
            .ok_or(error::UNKNOWN_CONNECTION)?;
        self.cur = i;
        Ok(())
    }

    /// A slot for a new connection, if there's room for one.
    fn free_slot(&self) -> Option<usize> {
        (0..self.max_conn).find(|&i| self.conns[i].is_none())
    }

    pub fn features(&self) -> u64 {
        pdu::feature::PERIPHERAL_FEATURE_EXCHANGE
            | pdu::feature::LE_PING
            | if self.csa2 {
                pdu::feature::CHANNEL_SELECTION_2
            } else {
                0
            }
            | if self.aes.is_some() {
                pdu::feature::LE_ENCRYPTION
            } else {
                0
            }
    }

    // What the host asks, through HCI.

    pub fn set_adv_params(&mut self, params: AdvParams) -> Result<(), u8> {
        if self.is_advertising() {
            return Err(error::COMMAND_DISALLOWED);
        }
        if params.channels & 7 == 0 || !(20_000..=10_240_000).contains(&params.interval_us) {
            return Err(error::INVALID_PARAMETERS);
        }
        self.adv_params = params;
        Ok(())
    }

    pub fn set_adv_data(&mut self, data: &[u8]) -> Result<(), u8> {
        self.adv_data = Buf::from_slice(data).ok_or(error::INVALID_PARAMETERS)?;
        Ok(())
    }

    pub fn set_scan_rsp_data(&mut self, data: &[u8]) -> Result<(), u8> {
        self.scan_rsp_data = Buf::from_slice(data).ok_or(error::INVALID_PARAMETERS)?;
        Ok(())
    }

    pub fn set_advertising(&mut self, on: bool, now: Instant) -> Result<(), u8> {
        match (&self.state, on) {
            (State::Standby, true) if self.adv_params.kind == AdvType::AdvInd && self.free_slot().is_none() => {
                return Err(error::CONNECTION_LIMIT_EXCEEDED);
            }
            (State::Standby, true) => {
                let event_start = now.add(WAKE_AHEAD_US);
                self.state = State::Advertising(Advertising {
                    event_start,
                    channel: 0,
                    phase: AdvPhase::Waiting,
                });
            }
            (State::Advertising(_), false) => self.state = State::Standby,
            // Non-connectable advertising beside scanning, as Vol 6 Part B 1.1.1's state machine allows.
            (State::Scanning(Scanning { initiate: None, .. }), true)
                if self.adv_params.kind == AdvType::AdvNonconnInd && self.beside.is_none() =>
            {
                self.beside = Some(Advertising {
                    event_start: now.add(WAKE_AHEAD_US),
                    channel: 0,
                    phase: AdvPhase::Waiting,
                });
            }
            (State::Scanning(_), false) if self.beside.is_some() => self.beside = None,
            (State::Scanning(Scanning { initiate: None, .. }), true) if self.beside.is_some() => return Ok(()),
            // Vol 4 Part E 7.8.9: enabling again, or disabling what's off, is no error.
            (State::Advertising(_), true) | (_, false) => return Ok(()),
            _ => return Err(error::COMMAND_DISALLOWED),
        }
        self.reschedule = true;
        Ok(())
    }

    pub fn set_scan_params(&mut self, params: ScanParams) -> Result<(), u8> {
        if matches!(self.state, State::Scanning(_)) {
            return Err(error::COMMAND_DISALLOWED);
        }
        if params.window_us > params.interval_us || !(2500..=10_240_000).contains(&params.interval_us) {
            return Err(error::INVALID_PARAMETERS);
        }
        self.scan_params = params;
        Ok(())
    }

    fn start_scanning(
        &mut self,
        params: ScanParams,
        filter_duplicates: bool,
        initiate: Option<Initiate>,
        now: Instant,
    ) {
        let window_start = now.add(MIN_LEAD_US);
        self.state = State::Scanning(Scanning {
            params,
            filter_duplicates,
            channel: 37,
            window_start,
            window_end: window_start,
            phase: ScanPhase::Between,
            initiate,
            reported: Queue::new(),
            scanned: Queue::new(),
            connect: None,
        });
        self.reschedule = true;
    }

    pub fn set_scanning(&mut self, on: bool, filter_duplicates: bool, now: Instant) -> Result<(), u8> {
        match (&self.state, on) {
            (State::Standby, true) => self.start_scanning(self.scan_params, filter_duplicates, None, now),
            // Scanning beside non-connectable advertising, which carries on.
            (State::Advertising(adv), true) if self.adv_params.kind == AdvType::AdvNonconnInd => {
                let adv = *adv;
                self.start_scanning(self.scan_params, filter_duplicates, None, now);
                self.beside = Some(adv);
            }
            (State::Scanning(Scanning { initiate: None, .. }), false) => {
                self.state = match self.beside.take() {
                    Some(adv) => State::Advertising(adv),
                    None => State::Standby,
                };
                self.reschedule = true;
            }
            (State::Scanning(Scanning { initiate: None, .. }), true) | (State::Standby, false) => {}
            _ => return Err(error::COMMAND_DISALLOWED),
        }
        Ok(())
    }

    /// LE Create Connection: scan with `scan` until `peer` advertises, then connect to it.
    pub fn create_connection(
        &mut self,
        peer: Address,
        scan: ScanParams,
        params: ConnParams,
        now: Instant,
    ) -> Result<(), u8> {
        if !matches!(self.state, State::Standby) {
            return Err(error::COMMAND_DISALLOWED);
        }
        if self.free_slot().is_none() {
            return Err(error::CONNECTION_LIMIT_EXCEEDED);
        }
        if !params.is_valid() || scan.window_us > scan.interval_us {
            return Err(error::INVALID_PARAMETERS);
        }
        self.start_scanning(scan, false, Some(Initiate { peer, params }), now);
        Ok(())
    }

    pub fn cancel_connection(&mut self) -> Result<(), u8> {
        if !self.is_initiating() {
            return Err(error::COMMAND_DISALLOWED);
        }
        // Not once CONNECT_IND's on its way: the connection's then made, and reported as made.
        if let State::Scanning(Scanning {
            phase: ScanPhase::Connecting,
            ..
        }) = self.state
        {
            return Err(error::COMMAND_DISALLOWED);
        }
        self.state = State::Standby;
        self.reschedule = true;
        let _ = self.events.push(LlEvent::ConnectCancelled);
        Ok(())
    }

    /// Sends LL_TERMINATE_IND; the connection ends when the peer acknowledges it, or times out.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn disconnect(&mut self, handle: u16, reason: u8) -> Result<(), u8> {
        self.select(handle)?;
        if self.tx[self.cur].iter_terminating() {
            return Err(error::COMMAND_DISALLOWED);
        }
        if self.tx[self.cur].is_full() {
            return Err(error::MEMORY_FULL);
        }
        let mut pdu = DataPdu::new(Llid::Control as u8, &[op::TERMINATE_IND, reason]);
        pdu.terminate = true;
        self.tx[self.cur]
            .push_front_after_unacked(pdu, self.unacked_head())
            .map_err(|_| error::MEMORY_FULL)
    }

    fn unacked_head(&self) -> bool {
        self.conns[self.cur].is_some_and(|c| c.unacked && c.unacked_is_head)
    }

    /// A master's LE Connection Update: LL_CONNECTION_UPDATE_IND, for an instant six events on.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn update_connection(&mut self, handle: u16, params: ConnParams) -> Result<(), u8> {
        if !params.is_valid() {
            return Err(error::INVALID_PARAMETERS);
        }
        self.select(handle)?;
        let Some(c) = self.conns[self.cur].as_mut() else {
            return Err(error::UNKNOWN_CONNECTION);
        };
        if c.role != Role::Master {
            return Err(error::COMMAND_DISALLOWED);
        }
        if c.procedure_busy {
            return Err(error::DIFFERENT_TRANSACTION_COLLISION);
        }
        let instant = c.counter.wrapping_add(6 + c.params.latency);
        let update = Update {
            instant,
            win_size: 1,
            win_offset: 0,
            params,
        };
        let mut d = Buf::<12>::new();
        d.push(op::CONNECTION_UPDATE_IND);
        d.push(update.win_size);
        d.push_u16(update.win_offset);
        d.push_u16(params.interval);
        d.push_u16(params.latency);
        d.push_u16(params.timeout);
        d.push_u16(instant);
        self.tx[self.cur]
            .push(DataPdu::new(Llid::Control as u8, d.as_slice()))
            .map_err(|_| error::MEMORY_FULL)?;
        let Some(c) = self.conns[self.cur].as_mut() else {
            unreachable!()
        };
        c.update = Some(update);
        c.procedure_busy = true;
        Ok(())
    }

    /// LE Set Host Channel Classification: the channels the host says are usable. A master moves each of its
    /// connections to them, by LL_CHANNEL_MAP_IND.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn set_host_channel_map(&mut self, map: ChannelMap) -> Result<(), u8> {
        if !map.is_valid() {
            return Err(error::INVALID_PARAMETERS);
        }
        self.host_map = map;
        for i in 0..MAX_CONN {
            if self.conns[i].is_some() {
                self.cur = i;
                self.map_one(map)?;
            }
        }
        Ok(())
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn map_one(&mut self, map: ChannelMap) -> Result<(), u8> {
        let Some(c) = self.conns[self.cur].as_mut() else {
            return Ok(());
        };
        if c.role != Role::Master || c.map == map {
            return Ok(());
        }
        if c.procedure_busy {
            return Err(error::DIFFERENT_TRANSACTION_COLLISION);
        }
        let instant = c.counter.wrapping_add(6 + c.params.latency);
        let mut d = Buf::<8>::new();
        d.push(op::CHANNEL_MAP_IND);
        d.extend(&map.0);
        d.push_u16(instant);
        self.tx[self.cur]
            .push(DataPdu::new(Llid::Control as u8, d.as_slice()))
            .map_err(|_| error::MEMORY_FULL)?;
        let Some(c) = self.conns[self.cur].as_mut() else {
            unreachable!()
        };
        c.map_update = Some((instant, map));
        c.procedure_busy = true;
        Ok(())
    }

    /// HCI's LE Start Encryption, which only a master's host gives: LL_ENC_REQ with `rand` and `ediv`, for the slave's
    /// host to find `ltk` by, or, if it's encrypted already, LL_PAUSE_ENC_REQ first, Vol 6 Part B 5.1.3.2.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn start_encryption(&mut self, handle: u16, rand: [u8; 8], ediv: u16, ltk: [u8; 16]) -> Result<(), u8> {
        if self.aes.is_none() {
            return Err(error::UNSUPPORTED_FEATURE);
        }
        self.select(handle)?;
        let Some(c) = self.conns[self.cur].as_mut() else {
            return Err(error::UNKNOWN_CONNECTION);
        };
        if c.role != Role::Master || c.enc.step != EncStep::Idle {
            return Err(error::COMMAND_DISALLOWED);
        }
        if self.tx[self.cur].is_full() {
            return Err(error::MEMORY_FULL);
        }
        c.enc.rand = rand;
        c.enc.ediv = ediv;
        c.enc.ltk = ltk;
        c.enc.hold = true;
        c.enc.refresh = c.enc.tx;
        if c.enc.tx {
            c.enc.step = EncStep::MasterPausing;
            let _ = self.tx[self.cur].push(DataPdu::new(Llid::Control as u8, &[op::PAUSE_ENC_REQ]));
        } else {
            self.send_enc_req();
        }
        Ok(())
    }

    /// LL_ENC_REQ, with a new SKDm and IVm.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn send_enc_req(&mut self) {
        let skd_m: [u8; 8] = self.random();
        let iv_m: [u8; 4] = self.random();
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        c.enc.skd_m = skd_m;
        c.enc.iv_m = iv_m;
        c.enc.step = EncStep::AwaitingEncRsp;
        let mut d = Buf::<23>::new();
        d.push(op::ENC_REQ);
        d.extend(&c.enc.rand);
        d.push_u16(c.enc.ediv);
        d.extend(&skd_m);
        d.extend(&iv_m);
        let _ = self.tx[self.cur].push(DataPdu::new(Llid::Control as u8, d.as_slice()));
    }

    /// SKDs and IVs, and SKDm and IVm: not secrets, as they go on air, but each connection's own, Vol 6 Part B
    /// 5.1.3.1. From the link layer's generator, which the chip's RNG seeded.
    fn random<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0u8; N];
        for chunk in out.chunks_mut(4) {
            let r = self.rng.next_u32().to_le_bytes();
            chunk.copy_from_slice(&r[..chunk.len()]);
        }
        out
    }

    /// HCI's LE Long Term Key Request Reply, or its Negative Reply with None: the slave's host's answer to
    /// [`LlEvent::LtkRequest`]. With a key, LL_START_ENC_REQ, and what comes is encrypted from now; without,
    /// LL_REJECT_IND, PIN or Key Missing.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn ltk_reply(&mut self, handle: u16, ltk: Option<[u8; 16]>) -> Result<(), u8> {
        let aes = self.aes.ok_or(error::UNSUPPORTED_FEATURE)?;
        self.select(handle)?;
        let Some(c) = self.conns[self.cur].as_mut() else {
            return Err(error::UNKNOWN_CONNECTION);
        };
        if c.enc.step != EncStep::AwaitingLtk {
            return Err(error::COMMAND_DISALLOWED);
        }
        match ltk {
            Some(ltk) => {
                let e = &mut c.enc;
                e.session = Some(Session::new(aes, &ltk, &e.skd_m, &e.skd_s, &e.iv_m, &e.iv_s));
                e.tx_counter = 0;
                e.rx_counter = 0;
                e.rx = true;
                e.step = EncStep::AwaitingStartEncRsp;
                let _ = self.tx[self.cur].push(DataPdu::new(Llid::Control as u8, &[op::START_ENC_REQ]));
            }
            None => {
                c.enc.step = EncStep::Idle;
                c.enc.hold = false;
                let _ = self.tx[self.cur].push(DataPdu::new(
                    Llid::Control as u8,
                    &[op::REJECT_IND, error::PIN_OR_KEY_MISSING],
                ));
            }
        }
        Ok(())
    }

    /// How many more data PDUs the host may give for the connection with `handle`.
    pub fn tx_room(&self, handle: u16) -> usize {
        // Two kept for control PDUs, which answers need.
        Self::slot(handle).map_or(0, |i| 8usize.saturating_sub(self.tx[i].len() + 2))
    }

    /// Queues a data PDU from the host, LLID 1 or 2.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn send(&mut self, handle: u16, llid: Llid, payload: &[u8]) -> Result<(), u8> {
        self.select(handle)?;
        if payload.len() > MAX_DATA_PAYLOAD || llid == Llid::Control {
            return Err(error::INVALID_PARAMETERS);
        }
        if self.tx_room(handle) == 0 {
            return Err(error::MEMORY_FULL);
        }
        let mut pdu = DataPdu::new(llid as u8, payload);
        pdu.from_host = true;
        self.tx[self.cur].push(pdu).map_err(|_| error::MEMORY_FULL)
    }

    /// An LL control PDU, as if a procedure of this link layer's had sent it: for tests of the peer's answers.
    #[cfg(test)]
    pub fn queue_control(&mut self, handle: u16, payload: &[u8]) {
        self.select(handle).unwrap();
        self.tx[self.cur]
            .push(DataPdu::new(Llid::Control as u8, payload))
            .unwrap();
    }

    // What the radio did.

    /// It's time, or past it, for what was asked for.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn wake(&mut self, now: Instant) -> Step {
        if let Some(i) = self.active {
            // Woken mid-event, which a driver shouldn't: close it.
            self.cur = i;
            return self.close_event(now);
        }
        self.schedule(now)
    }

    /// The Transmit asked for has ended, at `end`.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn transmitted(&mut self, end: Instant, now: Instant) -> Step {
        if let Some(i) = self.active {
            self.cur = i;
            return self.conn_transmitted(end, now);
        }
        let step = match self.state {
            State::Standby => Step::IDLE,
            State::Advertising(_) => self.adv_transmitted(end, now),
            State::Scanning(_) if self.beside.is_some_and(|b| b.phase == AdvPhase::Sending) => {
                let step = self.adv_transmitted(end, now);
                self.beside_cap(step, now)
            }
            State::Scanning(_) => {
                let step = self.scan_transmitted(end, now);
                self.beside_cap(step, now)
            }
        };
        self.fit(step, now)
    }

    /// A packet came: its PDU, whether its CRC was right, its RSSI, when its access address ended, and when the
    /// packet did.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn received(
        &mut self,
        pdu: &[u8],
        crc_ok: bool,
        rssi: i8,
        address: Instant,
        end: Instant,
        now: Instant,
    ) -> Step {
        if !crc_ok {
            self.crc_errors += 1;
        }
        let start = address.sub(ADDRESS_US);
        if let Some(i) = self.active {
            self.cur = i;
            return self.conn_received(pdu, crc_ok, start, end, now);
        }
        let step = match self.state {
            State::Standby => Step::IDLE,
            State::Advertising(_) => self.adv_received(pdu, crc_ok, end, now),
            State::Scanning(_) => {
                let step = self.scan_received(pdu, crc_ok, rssi, end, now);
                self.beside_cap(step, now)
            }
        };
        self.fit(step, now)
    }

    /// A Receive's deadline came with no access address.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    pub fn timed_out(&mut self, now: Instant) -> Step {
        if let Some(i) = self.active {
            self.cur = i;
            return self.close_event(now);
        }
        let step = match self.state {
            State::Standby => Step::IDLE,
            State::Advertising(_) => self.adv_next_channel(now),
            State::Scanning(_) => {
                let step = self.scan_listen(now);
                self.beside_cap(step, now)
            }
        };
        self.fit(step, now)
    }

    // Several connections: Vol 6 Part B 4.5.14, as this does it.

    /// When the next connection event has to start, and its connection, of those that aren't under way.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn next_event(&self) -> Option<(usize, Instant)> {
        let mut best: Option<(usize, Instant)> = None;
        for (i, c) in self.conns.iter().enumerate() {
            if let Some(c) = c {
                let open = Self::event_open(c);
                // Compared by their difference, as times wrap.
                if best.is_none_or(|(_, b)| open.is_before(b)) {
                    best = Some((i, open));
                }
            }
        }
        best
    }

    /// What's next: the soonest connection's event, if it's time, after skipping any that have gone by; or advertising
    /// or scanning, fitted round it.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn schedule(&mut self, now: Instant) -> Step {
        self.active = None;
        for i in 0..MAX_CONN {
            self.cur = i;
            // An event too soon to start is missed, and the one after is tried, as a slave's latency would.
            while let Some(c) = &self.conns[i]
                && Self::event_open(c).since(now) < MIN_LEAD_US as i32
            {
                self.advance(now);
            }
        }
        if let Some((i, open)) = self.next_event()
            && open.since(now) <= WAKE_AHEAD_US as i32
        {
            self.cur = i;
            return self.conn_wake(now);
        }
        let step = match self.state {
            State::Standby => Step::IDLE,
            State::Advertising(_) => self.adv_wake(now),
            State::Scanning(_) => self.scanning_wake(now),
        };
        self.fit(step, now)
    }

    /// Scanning's wake, or the advertising beside it's, if its event's under way or due.
    fn scanning_wake(&mut self, now: Instant) -> Step {
        if let Some(b) = self.beside
            && (b.phase != AdvPhase::Waiting || b.event_start.since(now) <= WAKE_AHEAD_US as i32)
        {
            return self.adv_wake(now);
        }
        let step = self.scan_wake(now);
        self.beside_cap(step, now)
    }

    /// Scanning's `step`, woken for the advertising beside it in time for its next event: a listen with no end is
    /// cut short for it, and what can't be is let finish.
    fn beside_cap(&self, step: Step, now: Instant) -> Step {
        let Some(b) = self.beside else { return step };
        if b.phase != AdvPhase::Waiting {
            return step;
        }
        if matches!(
            step.action,
            Action::Transmit { .. } | Action::Receive { deadline: Some(_), .. }
        ) {
            return step;
        }
        let due = b.event_start.sub(WAKE_AHEAD_US);
        let due = if due.is_before(now) { now } else { due };
        let wake = match step.wake {
            Some(w) if w.is_before(due) => w,
            _ => due,
        };
        Step {
            action: step.action,
            wake: Some(wake),
        }
    }

    /// The advertising under way: the state's, or what's beside scanning.
    fn adv_now(&self) -> Option<Advertising> {
        match self.state {
            State::Advertising(a) => Some(a),
            State::Scanning(_) => self.beside,
            State::Standby => None,
        }
    }

    fn adv_mut(&mut self) -> Option<&mut Advertising> {
        match &mut self.state {
            State::Advertising(a) => Some(a),
            State::Scanning(_) => self.beside.as_mut(),
            State::Standby => None,
        }
    }

    /// Advertising's or scanning's `step`, made to leave the next connection event alone: woken for it, and anything
    /// that would still be on air then put off until after it.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn fit(&mut self, step: Step, now: Instant) -> Step {
        let Some((_, open)) = self.next_event() else {
            return step;
        };
        let due = open.sub(WAKE_AHEAD_US);
        let at = match step.action {
            Action::Transmit { at, .. }
            | Action::Receive {
                at, deadline: Some(_), ..
            } => Some(at),
            _ => None,
        };
        if let Some(at) = at
            && at.add(EXCHANGE_US).since(open) > 0
        {
            // It wouldn't be over in time: after the connection's event, it's tried again.
            return Step::idle_until(if due.is_before(now) { now } else { due });
        }
        let wake = match step.wake {
            Some(w) if w.is_before(due) => w,
            _ => due,
        };
        Step {
            action: step.action,
            wake: Some(wake),
        }
    }

    fn set_tx(&mut self, pdu: &AdvPdu) {
        self.tx_len = pdu.write(&mut self.tx_pdu);
    }

    /// When something's at `at`, or as soon as a driver can if that's too soon.
    fn soon(at: Instant, now: Instant) -> Instant {
        if at.since(now) < MIN_LEAD_US as i32 {
            now.add(MIN_LEAD_US)
        } else {
            at
        }
    }

    /// A Receive for a reply at TIFS after a packet that ended at `end`.
    fn tifs_receive(end: Instant, air: Air) -> Action {
        Action::Receive {
            at: end.add(TIFS_US - RX_EARLY_US),
            air,
            deadline: Some(end.add(TIFS_US + RX_LATE_US)),
        }
    }

    // Advertising: Vol 6 Part B 4.4.2.

    fn adv_channels(&self) -> impl Iterator<Item = u8> + '_ {
        (37..=39u8).filter(|c| self.adv_params.channels & (1 << (c - 37)) != 0)
    }

    fn adv_wake(&mut self, now: Instant) -> Step {
        let Some(adv) = self.adv_now() else {
            return Step::IDLE;
        };
        if adv.phase != AdvPhase::Waiting {
            // Woken mid-event, which a driver shouldn't: carry on from the next channel.
            return self.adv_next_channel(now);
        }
        if adv.event_start.since(now) > WAKE_AHEAD_US as i32 {
            return Step::idle_until(adv.event_start.sub(WAKE_AHEAD_US));
        }
        let first = self.adv_channels().next().unwrap_or(37);
        self.adv_send(first, Self::soon(adv.event_start, now))
    }

    fn adv_send(&mut self, channel: u8, at: Instant) -> Step {
        let data = self.adv_data;
        let pdu = AdvPdu::Adv {
            kind: self.adv_params.kind,
            adv: self.address,
            data: data.as_slice(),
            chsel: self.csa2,
        };
        self.set_tx(&pdu);
        if let Some(adv) = self.adv_mut() {
            adv.channel = channel;
            adv.phase = AdvPhase::Sending;
        }
        Step {
            action: Action::Transmit {
                at,
                air: Air::advertising(channel),
            },
            wake: None,
        }
    }

    fn adv_transmitted(&mut self, end: Instant, now: Instant) -> Step {
        let kind = self.adv_params.kind;
        let Some(adv) = self.adv_mut() else {
            return Step::IDLE;
        };
        match adv.phase {
            AdvPhase::Sending if kind != AdvType::AdvNonconnInd => {
                adv.phase = AdvPhase::Listening;
                Step {
                    action: Self::tifs_receive(end, Air::advertising(adv.channel)),
                    wake: None,
                }
            }
            _ => self.adv_next_channel(now),
        }
    }

    // Each kept out of `received`: inlined, the three make a frame LLVM's Xtensa backend can't spill in ("cannot
    // scavenge register without an emergency spill slot"), as dalek's field arithmetic did, §7.37.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn adv_received(&mut self, raw: &[u8], crc_ok: bool, end: Instant, now: Instant) -> Step {
        let State::Advertising(adv) = self.state else {
            return Step::IDLE;
        };
        if adv.phase != AdvPhase::Listening || !crc_ok {
            return self.adv_next_channel(now);
        }
        match AdvPdu::parse(raw) {
            Some(AdvPdu::ScanReq { adv: to, .. })
                if to == self.address && self.adv_params.kind != AdvType::AdvNonconnInd =>
            {
                let data = self.scan_rsp_data;
                self.set_tx(&AdvPdu::ScanRsp {
                    adv: self.address,
                    data: data.as_slice(),
                });
                if let State::Advertising(a) = &mut self.state {
                    a.phase = AdvPhase::Responding;
                }
                Step {
                    action: Action::Transmit {
                        at: end.add(TIFS_US),
                        air: Air::advertising(adv.channel),
                    },
                    wake: None,
                }
            }
            Some(AdvPdu::ConnectInd {
                initiator,
                adv: to,
                ll,
                chsel,
            }) if to == self.address && self.adv_params.kind == AdvType::AdvInd => {
                self.become_slave(initiator, ll, chsel && self.csa2, end, now)
            }
            _ => self.adv_next_channel(now),
        }
    }

    fn adv_next_channel(&mut self, now: Instant) -> Step {
        let Some(adv) = self.adv_now() else {
            return Step::IDLE;
        };
        let next = self.adv_channels().find(|&c| c > adv.channel);
        if let Some(next) = next {
            return self.adv_send(next, now.add(ADV_CHANNEL_GAP_US));
        }
        // advDelay, 0 to 10 ms, so two advertisers don't keep colliding.
        let delay = self.rng.below(10_001);
        let mut event_start = adv.event_start.add(self.adv_params.interval_us + delay);
        if event_start.is_before(now) {
            event_start = now.add(self.adv_params.interval_us);
        }
        if let Some(a) = self.adv_mut() {
            *a = Advertising {
                event_start,
                channel: 0,
                phase: AdvPhase::Waiting,
            };
        }
        if matches!(self.state, State::Scanning(_)) {
            // Back to scanning, until the next event.
            let step = self.scan_wake(now);
            return self.beside_cap(step, now);
        }
        Step::idle_until(event_start.sub(WAKE_AHEAD_US))
    }

    // Scanning and initiating: Vol 6 Part B 4.4.3 and 4.4.4.

    fn scan_wake(&mut self, now: Instant) -> Step {
        let State::Scanning(s) = &mut self.state else {
            return Step::IDLE;
        };
        match s.phase {
            ScanPhase::Between => {
                if s.window_start.since(now) > MIN_LEAD_US as i32 {
                    return Step::idle_until(s.window_start.sub(MIN_LEAD_US));
                }
                s.window_end = s.window_start.add(s.params.window_us);
                s.phase = ScanPhase::Listening;
                self.scan_listen(now)
            }
            _ if !now.is_before(s.window_end) => {
                // The window's over: the next is an interval on, on the next channel.
                s.channel = if s.channel == 39 { 37 } else { s.channel + 1 };
                s.window_start = s.window_start.add(s.params.interval_us);
                if s.window_start.is_before(now) {
                    s.window_start = now;
                }
                s.phase = ScanPhase::Between;
                s.connect = None;
                self.scan_wake(now)
            }
            _ => self.scan_listen(now),
        }
    }

    /// Listening for the rest of the window.
    fn scan_listen(&mut self, now: Instant) -> Step {
        let State::Scanning(s) = &mut self.state else {
            return Step::IDLE;
        };
        if !now.is_before(s.window_end) {
            return self.scan_wake(now);
        }
        s.phase = ScanPhase::Listening;
        Step {
            action: Action::Receive {
                at: now,
                air: Air::advertising(s.channel),
                deadline: None,
            },
            wake: Some(s.window_end),
        }
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn scan_received(&mut self, raw: &[u8], crc_ok: bool, rssi: i8, end: Instant, now: Instant) -> Step {
        let State::Scanning(s) = self.state else {
            return Step::IDLE;
        };
        if !crc_ok {
            return self.scan_listen(now);
        }
        let Some(pdu) = AdvPdu::parse(raw) else {
            return self.scan_listen(now);
        };
        let air = Air::advertising(s.channel);
        if let Some(initiate) = s.initiate {
            let connectable = match pdu {
                AdvPdu::Adv {
                    kind: AdvType::AdvInd,
                    adv,
                    chsel,
                    ..
                } if adv == initiate.peer => Some(chsel),
                AdvPdu::Direct { adv, target, chsel } if adv == initiate.peer && target == self.address => Some(chsel),
                _ => None,
            };
            let Some(chsel) = connectable else {
                return self.scan_listen(now);
            };
            // CONNECT_IND has to fit in what's left of the window.
            if end.add(TIFS_US + airtime(34)).since(s.window_end) > 0 {
                return self.scan_listen(now);
            }
            // CONNECT_IND ends at TIFS and its airtime after this, and the first anchor is reckoned from there.
            let ll = self.connect_params(initiate.params, end.add(TIFS_US + airtime(34)));
            let use_csa2 = chsel && self.csa2;
            self.set_tx(&AdvPdu::ConnectInd {
                initiator: self.address,
                adv: initiate.peer,
                ll,
                chsel: self.csa2,
            });
            if let State::Scanning(s) = &mut self.state {
                s.phase = ScanPhase::Connecting;
                s.connect = Some((ll, initiate.peer, use_csa2));
            }
            return Step {
                action: Action::Transmit {
                    at: end.add(TIFS_US),
                    air,
                },
                wake: None,
            };
        }
        let (kind, address, data, scannable) = match pdu {
            AdvPdu::Adv { kind, adv, data, .. } => {
                let event = match kind {
                    AdvType::AdvInd => 0x00,
                    AdvType::AdvScanInd => 0x02,
                    _ => 0x03,
                };
                (event, adv, data, kind != AdvType::AdvNonconnInd)
            }
            AdvPdu::Direct { adv, target, .. } if target == self.address => (0x01, adv, &[][..], false),
            AdvPdu::ScanRsp { adv, data } => match s.phase {
                ScanPhase::AwaitingResponse(asked) if asked == adv => {
                    if let State::Scanning(s) = &mut self.state {
                        if s.scanned.is_full() {
                            s.scanned.pop();
                        }
                        let _ = s.scanned.push(adv);
                    }
                    (0x04, adv, data, false)
                }
                _ => return self.scan_listen(now),
            },
            _ => return self.scan_listen(now),
        };
        self.report(kind, address, rssi, data);
        let State::Scanning(s) = &mut self.state else {
            return Step::IDLE;
        };
        let asked = (0..s.scanned.len()).any(|i| s.scanned.get(i) == Some(&address));
        if s.params.active && scannable && !asked && end.add(TIFS_US + airtime(12)).is_before(s.window_end) {
            s.phase = ScanPhase::Requesting(address);
            let request = AdvPdu::ScanReq {
                scanner: self.address,
                adv: address,
            };
            self.set_tx(&request);
            return Step {
                action: Action::Transmit {
                    at: end.add(TIFS_US),
                    air,
                },
                wake: None,
            };
        }
        self.scan_listen(now)
    }

    fn report(&mut self, kind: u8, address: Address, rssi: i8, data: &[u8]) {
        let State::Scanning(s) = &mut self.state else { return };
        if s.filter_duplicates {
            if (0..s.reported.len()).any(|i| s.reported.get(i) == Some(&(address, kind))) {
                return;
            }
            if s.reported.is_full() {
                s.reported.pop();
            }
            let _ = s.reported.push((address, kind));
        }
        let data = Buf::from_slice(&data[..data.len().min(MAX_ADV_DATA)]).unwrap_or_default();
        // A full queue loses reports, as a controller's would.
        let _ = self.events.push(LlEvent::AdvReport {
            kind,
            address,
            rssi,
            data,
        });
    }

    fn scan_transmitted(&mut self, end: Instant, now: Instant) -> Step {
        let State::Scanning(s) = &mut self.state else {
            return Step::IDLE;
        };
        match s.phase {
            ScanPhase::Requesting(asked) => {
                s.phase = ScanPhase::AwaitingResponse(asked);
                Step {
                    action: Self::tifs_receive(end, Air::advertising(s.channel)),
                    wake: None,
                }
            }
            ScanPhase::Connecting => match s.connect {
                Some((ll, peer, csa2)) => self.become_master(peer, ll, csa2, end, now),
                None => self.scan_listen(now),
            },
            _ => self.scan_listen(now),
        }
    }

    /// A new connection's access address: random, but as Vol 6 Part B 2.1.2 says it may be.
    fn access_address(&mut self) -> u32 {
        loop {
            let aa = self.rng.next_u32();
            if valid_access_address(aa) {
                return aa;
            }
        }
    }

    /// CONNECT_IND's parameters, for one that ends at `end`.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn connect_params(&mut self, params: ConnParams, end: Instant) -> ConnectParams {
        ConnectParams {
            access_address: self.access_address(),
            crc_init: self.rng.next_u32() & 0xff_ffff,
            win_size: 2,
            win_offset: self.win_offset(params.interval, end.add(1250 + WINDOW_SEND_US)),
            interval: params.interval,
            latency: params.latency,
            timeout: params.timeout,
            channel_map: self.host_map.0,
            hop: 5 + self.rng.below(12) as u8,
            sca: OUR_SCA,
        }
    }

    /// The transmit window's offset, in 1.25 ms, that puts a new connection's anchors, `anchor` with none, furthest
    /// from every other connection's: so that their events don't collide while their intervals are the same. With no
    /// other connection, none.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn win_offset(&self, interval: u16, anchor: Instant) -> u16 {
        let mut best = (0u16, 0u32);
        for k in 0..interval.min(256) {
            let at = anchor.add(u32::from(k) * 1250);
            let nearest = self
                .conns
                .iter()
                .flatten()
                .map(|c| {
                    let period = Self::interval_us(c);
                    let phase = at.since(c.anchor).rem_euclid(period as i32) as u32;
                    phase.min(period - phase)
                })
                .min()
                .unwrap_or(u32::MAX);
            if nearest > best.1 {
                best = (k, nearest);
            }
        }
        best.0
    }

    // Connections: Vol 6 Part B 4.5.

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn new_connection(role: Role, peer: Address, ll: &ConnectParams, csa2: bool, anchor: Instant) -> Connection {
        Connection {
            role,
            peer,
            access_address: ll.access_address,
            crc_init: ll.crc_init,
            params: ConnParams {
                interval: ll.interval,
                latency: ll.latency,
                timeout: ll.timeout,
            },
            map: ChannelMap(ll.channel_map),
            hop: ll.hop,
            last_unmapped: 0,
            csa2,
            channel_id: chsel::channel_identifier(ll.access_address),
            counter: 0,
            channel: 0,
            anchor,
            heard_anchor: anchor,
            window: None,
            peer_ppm: u32::from(pdu::SCA_PPM[ll.sca as usize & 7]),
            established: false,
            last_heard: anchor,
            sn: false,
            nesn: false,
            unacked: false,
            unacked_is_head: false,
            in_event: false,
            heard_in_event: false,
            crc_errors: 0,
            peer_md: false,
            update: None,
            map_update: None,
            procedure_busy: false,
            peer_terminated: None,
            version_sent: false,
            enc: Encryption::OFF,
        }
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn connected(&mut self, c: Connection, sca: u8, now: Instant) -> Step {
        let Some(slot) = self.free_slot() else {
            // No room, which advertising and initiating were refused for, so never.
            self.state = State::Standby;
            return Step::IDLE;
        };
        self.cur = slot;
        let _ = self.events.push(LlEvent::Connected {
            handle: slot as u16 + 1,
            role: c.role,
            peer: c.peer,
            params: c.params,
            csa2: c.csa2,
            master_sca: sca,
        });
        self.tx[self.cur].clear();
        let mut c = c;
        c.channel = Self::select_channel(&mut c);
        self.conns[slot] = Some(c);
        self.state = State::Standby;
        self.schedule(now)
    }

    /// CONNECT_IND sent at `end`: Vol 6 Part B 4.5.3. The first packet goes WINDOW_SEND_US into the transmit window.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn become_master(&mut self, peer: Address, ll: ConnectParams, csa2: bool, end: Instant, now: Instant) -> Step {
        let anchor = end.add(1250 + u32::from(ll.win_offset) * 1250 + WINDOW_SEND_US);
        let c = Self::new_connection(Role::Master, peer, &ll, csa2, anchor);
        self.connected(c, OUR_SCA, now)
    }

    /// CONNECT_IND heard, ending at `end`: listen through the transmit window for the master's first packet.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn become_slave(&mut self, peer: Address, ll: ConnectParams, csa2: bool, end: Instant, now: Instant) -> Step {
        if !ChannelMap(ll.channel_map).is_valid()
            || !(5..=16).contains(&ll.hop)
            || !(ConnParams {
                interval: ll.interval,
                latency: ll.latency,
                timeout: ll.timeout,
            })
            .is_valid()
            || u32::from(ll.win_size) * 1250 > (u32::from(ll.interval) * 1250).min(10_000)
            || ll.win_size == 0
        {
            // Not a connection that can be followed: keep advertising.
            return self.adv_next_channel(end);
        }
        let start = end.add(1250 + u32::from(ll.win_offset) * 1250);
        let mut c = Self::new_connection(Role::Slave, peer, &ll, csa2, start);
        c.heard_anchor = end;
        c.window = Some((start, u32::from(ll.win_size) * 1250));
        self.connected(c, ll.sca, now)
    }

    fn select_channel(c: &mut Connection) -> u8 {
        if c.csa2 {
            chsel::csa2(c.counter, c.channel_id, &c.map)
        } else {
            chsel::csa1(&mut c.last_unmapped, c.hop, &c.map)
        }
    }

    fn interval_us(c: &Connection) -> u32 {
        u32::from(c.params.interval) * 1250
    }

    /// A slave's window widening for its next event, Vol 6 Part B 4.2.4: both ends' drift since the last anchor
    /// it heard, and 16 µs, though never so much that the window would reach the event before.
    fn widening(c: &Connection) -> u32 {
        let since = c.anchor.since(c.heard_anchor).max(0) as u64;
        let drift = (since * u64::from(c.peer_ppm + OUR_PPM)).div_ceil(1_000_000) as u32 + 16;
        drift.min(Self::interval_us(c) / 2 - TIFS_US)
    }

    /// When the radio has to be on for the event: the master's send, or the slave's receiver.
    fn event_open(c: &Connection) -> Instant {
        match c.role {
            Role::Master => c.anchor,
            Role::Slave => {
                let start = c.window.map_or(c.anchor, |(start, _)| start);
                start.sub(Self::widening(c) + RX_EARLY_US)
            }
        }
    }

    fn air(c: &Connection) -> Air {
        Air {
            channel: c.channel,
            access_address: c.access_address,
            crc_init: c.crc_init,
        }
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn conn_wake(&mut self, now: Instant) -> Step {
        let Some(c) = self.conns[self.cur].as_mut() else {
            return Step::IDLE;
        };
        let open = Self::event_open(c);
        if open.since(now) < 0 {
            // Too late for this one: it's missed, as an event can't start late.
            c.in_event = true;
            return self.close_event(now);
        }
        self.active = Some(self.cur);
        let Some(c) = self.conns[self.cur].as_mut() else {
            return Step::IDLE;
        };
        c.in_event = true;
        c.heard_in_event = false;
        c.crc_errors = 0;
        match c.role {
            Role::Master => {
                let (at, air) = (c.anchor, Self::air(c));
                self.build_data_pdu();
                Step {
                    action: Action::Transmit { at, air },
                    wake: None,
                }
            }
            Role::Slave => {
                let (start, len) = c.window.unwrap_or((c.anchor, 0));
                let deadline = start.add(len + Self::widening(c) + RX_LATE_US);
                Step {
                    action: Action::Receive {
                        at: open,
                        air: Self::air(c),
                        deadline: Some(deadline),
                    },
                    wake: None,
                }
            }
        }
    }

    /// Puts what's to be sent next in `tx_pdu`: the unacknowledged PDU again, or the queue's head, or an empty
    /// PDU, with the sequence numbers and whether there's more data. Vol 6 Part B 4.5.9.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn build_data_pdu(&mut self) {
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        if !c.unacked {
            // Something new: the queue's head, or while data's held its first control PDU, which goes first.
            c.unacked = true;
            if c.enc.hold {
                self.tx[self.cur].control_first();
            }
            c.unacked_is_head = self.tx[self.cur]
                .front()
                .is_some_and(|p| !c.enc.hold || p.llid == Llid::Control as u8);
            c.enc.sealed = None;
            if let (true, true, Some(session), Some(head)) =
                (c.unacked_is_head, c.enc.tx, c.enc.session, self.tx[self.cur].front())
                && head.len > 0
            {
                // Encrypted once, with the next counter, and sent the same way until it's acknowledged.
                let n = usize::from(head.len);
                let mut sealed = [0u8; MAX_DATA_PAYLOAD + ccm::MIC_LEN];
                sealed[..n].copy_from_slice(head.payload());
                let first = DataHeader {
                    llid: head.llid,
                    nesn: false,
                    sn: false,
                    md: false,
                    len: 0,
                }
                .first_byte();
                let mic = session.seal(c.enc.tx_counter, c.role == Role::Master, first, &mut sealed[..n]);
                sealed[n..n + ccm::MIC_LEN].copy_from_slice(&mic);
                c.enc.sealed = Some(((n + ccm::MIC_LEN) as u8, sealed));
                c.enc.tx_counter += 1;
            }
        }
        let head = if c.unacked_is_head {
            self.tx[self.cur].front().copied()
        } else {
            None
        };
        let sendable = if c.enc.hold {
            (0..self.tx[self.cur].len())
                .filter(|&i| self.tx[self.cur].get(i).is_some_and(|p| p.llid == Llid::Control as u8))
                .count()
        } else {
            self.tx[self.cur].len()
        };
        let more = sendable > usize::from(c.unacked_is_head);
        let (llid, payload) = match (&head, &c.enc.sealed) {
            (Some(p), Some((n, sealed))) => (p.llid, &sealed[..usize::from(*n)]),
            (Some(p), None) => (p.llid, p.payload()),
            (None, _) => (Llid::Continuation as u8, &[][..]),
        };
        let header = DataHeader {
            llid,
            nesn: c.nesn,
            sn: c.sn,
            md: more,
            len: payload.len() as u8,
        };
        self.tx_pdu[0] = header.first_byte();
        self.tx_pdu[1] = header.len;
        self.tx_pdu[2..2 + payload.len()].copy_from_slice(payload);
        self.tx_len = 2 + payload.len();
        if let Some((_, acked)) = &mut c.peer_terminated {
            *acked = true;
        }
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn conn_transmitted(&mut self, end: Instant, now: Instant) -> Step {
        let room = self.room_for_more(end);
        let Some(c) = self.conns[self.cur].as_mut() else {
            return Step::IDLE;
        };
        let more = self.tx[self.cur].len() > usize::from(c.unacked && c.unacked_is_head);
        match c.role {
            Role::Master => Step {
                action: Self::tifs_receive(end, Self::air(c)),
                wake: None,
            },
            Role::Slave if (more || c.peer_md) && room => Step {
                action: Self::tifs_receive(end, Self::air(c)),
                wake: None,
            },
            Role::Slave => self.close_event(now),
        }
    }

    /// Whether another exchange of the longest PDUs fits before the next event.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn room_for_more(&self, end: Instant) -> bool {
        let Some(c) = &self.conns[self.cur] else {
            return false;
        };
        let exchange = 2 * (TIFS_US + airtime(MAX_DATA_PAYLOAD));
        let mut next = c.anchor.add(Self::interval_us(c));
        for (i, other) in self.conns.iter().enumerate() {
            if let (true, Some(o)) = (i != self.cur, other)
                && Self::event_open(o).is_before(next)
            {
                next = Self::event_open(o);
            }
        }
        end.add(exchange + WAKE_AHEAD_US).is_before(next)
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn conn_received(&mut self, raw: &[u8], crc_ok: bool, start: Instant, end: Instant, now: Instant) -> Step {
        let Some(c) = self.conns[self.cur].as_mut() else {
            return Step::IDLE;
        };
        let longest = MAX_DATA_PAYLOAD + if c.enc.rx { ccm::MIC_LEN } else { 0 };
        let header =
            DataHeader::parse(raw).filter(|h| usize::from(h.len) <= longest && raw.len() >= 2 + usize::from(h.len));
        if c.role == Role::Slave && !c.heard_in_event {
            // The master's first packet of the event is its anchor, Vol 6 Part B 4.5.7, whatever its CRC.
            c.anchor = start;
            c.heard_anchor = start;
            c.window = None;
        }
        c.heard_in_event = true;
        let good = crc_ok && header.is_some();
        if good {
            c.crc_errors = 0;
            c.last_heard = end;
            c.established = true;
        } else {
            c.crc_errors += 1;
        }
        let mut peer_md = false;
        if let (true, Some(h)) = (good, header) {
            peer_md = h.md;
            self.sequence(h, raw[0], &raw[2..2 + usize::from(h.len)]);
        }
        let room = self.room_for_more(end);
        let Some(c) = self.conns[self.cur].as_mut() else {
            // Ended by what came: a MIC that was wrong, or an instant gone by.
            return self.schedule(now);
        };
        c.peer_md = peer_md;
        match c.role {
            // The slave always answers, but not after two bad CRCs in a row: Vol 6 Part B 4.5.6.
            Role::Slave if c.crc_errors < 2 => {
                let air = Self::air(c);
                self.build_data_pdu();
                Step {
                    action: Action::Transmit {
                        at: end.add(TIFS_US),
                        air,
                    },
                    wake: None,
                }
            }
            Role::Slave => self.close_event(now),
            Role::Master => {
                let more = !self.tx[self.cur].is_empty() || c.unacked;
                if c.crc_errors < 2 && (more || peer_md || !good) && room {
                    let air = Self::air(c);
                    self.build_data_pdu();
                    Step {
                        action: Action::Transmit {
                            at: end.add(TIFS_US),
                            air,
                        },
                        wake: None,
                    }
                } else {
                    self.close_event(now)
                }
            }
        }
    }

    /// Acknowledgement and flow control, Vol 6 Part B 4.5.9, for a packet with a good CRC; and decryption, Vol 6
    /// Part E, of one that's new, with `first` its header's first byte.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn sequence(&mut self, h: DataHeader, first: u8, payload: &[u8]) {
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        if h.nesn != c.sn {
            // What was last sent got there.
            if c.unacked
                && c.unacked_is_head
                && let Some(done) = self.tx[self.cur].pop()
            {
                if done.from_host {
                    let handle = self.cur as u16 + 1;
                    let _ = self.events.push(LlEvent::Completed { handle, count: 1 });
                }
                if done.terminate {
                    let reason = error::LOCAL_HOST_TERMINATED;
                    return self.end_connection(reason);
                }
            }
            let Some(c) = self.conns[self.cur].as_mut() else { return };
            c.sn = !c.sn;
            c.unacked = false;
        }
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        if h.sn != c.nesn {
            // Seen it before: its acknowledgement didn't get there.
            return;
        }
        // Once encryption's on, everything that isn't empty is encrypted, and a MIC that's wrong, or missing, ends
        // the connection at once, Vol 6 Part B 5.1.3.1: whatever the cause, a forgery, a replay, or a PDU sent in
        // the clear.
        let mut plain = [0u8; MAX_DATA_PAYLOAD];
        let mut h = h;
        let mut payload = payload;
        let decrypted = c.enc.rx && h.len > 0;
        if decrypted {
            let n = payload.len().saturating_sub(ccm::MIC_LEN);
            let opened = payload.len() > ccm::MIC_LEN
                && c.enc.session.is_some_and(|s| {
                    plain[..n].copy_from_slice(&payload[..n]);
                    s.open(
                        c.enc.rx_counter,
                        c.role == Role::Slave,
                        first,
                        &mut plain[..n],
                        &payload[n..],
                    )
                });
            if !opened {
                return self.end_connection(error::MIC_FAILURE);
            }
            payload = &plain[..n];
            h.len = n as u8;
        }
        let taken = match h.llid {
            1 if h.len == 0 => true,
            1 | 2 => {
                let mut pdu = DataPdu::new(h.llid, payload);
                pdu.handle = self.cur as u16 + 1;
                self.rx.push(pdu).is_ok()
            }
            3 => self.control(payload),
            _ => true,
        };
        // A PDU that can't be taken isn't acknowledged, so it comes again: that's the flow control. Nor is its
        // counter used up, as it'll come again with the same.
        if taken && let Some(c) = self.conns[self.cur].as_mut() {
            c.nesn = !c.nesn;
            if decrypted {
                c.enc.rx_counter += 1;
            }
        }
    }

    /// An LL control PDU, returning whether it's taken. Answers need room in the queue.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn control(&mut self, payload: &[u8]) -> bool {
        let Some((&opcode, params)) = payload.split_first() else {
            return true;
        };
        let Some(c) = self.conns[self.cur].as_mut() else {
            return true;
        };
        let (role, counter) = (c.role, c.counter);
        if self.tx[self.cur].is_full() {
            return false;
        }
        let u16_at = |i: usize| params.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        let answer: Option<Buf<13>> = match opcode {
            op::CONNECTION_UPDATE_IND if role == Role::Slave && params.len() == 11 => {
                let update = Update {
                    win_size: params[0],
                    win_offset: u16_at(1).unwrap_or(0),
                    params: ConnParams {
                        interval: u16_at(3).unwrap_or(0),
                        latency: u16_at(5).unwrap_or(0),
                        timeout: u16_at(7).unwrap_or(0),
                    },
                    instant: u16_at(9).unwrap_or(0),
                };
                if instant_passed(update.instant, counter) {
                    self.end_connection(error::INSTANT_PASSED);
                    return true;
                }
                if let Some(c) = self.conns[self.cur].as_mut() {
                    c.update = Some(update);
                }
                None
            }
            op::CHANNEL_MAP_IND if role == Role::Slave && params.len() == 7 => {
                let mut map = [0; 5];
                map.copy_from_slice(&params[..5]);
                let instant = u16_at(5).unwrap_or(0);
                if instant_passed(instant, counter) {
                    self.end_connection(error::INSTANT_PASSED);
                    return true;
                }
                if let Some(c) = self.conns[self.cur].as_mut() {
                    c.map_update = Some((instant, ChannelMap(map)));
                }
                None
            }
            op::TERMINATE_IND if !params.is_empty() => {
                if let Some(c) = self.conns[self.cur].as_mut() {
                    c.peer_terminated = Some((params[0], false));
                }
                None
            }
            op::FEATURE_REQ | op::PERIPHERAL_FEATURE_REQ => {
                let mut b = Buf::new();
                b.push(op::FEATURE_RSP);
                b.extend(&self.features().to_le_bytes());
                Some(b)
            }
            op::VERSION_IND => {
                let Some(c) = self.conns[self.cur].as_mut() else {
                    return true;
                };
                if c.version_sent {
                    None
                } else {
                    c.version_sent = true;
                    let mut b = Buf::new();
                    b.push(op::VERSION_IND);
                    b.push(VERSION);
                    b.push_u16(COMPANY);
                    b.push_u16(0x0001);
                    Some(b)
                }
            }
            op::PING_REQ => Buf::from_slice(&[op::PING_RSP]),
            op::ENC_REQ
            | op::ENC_RSP
            | op::START_ENC_REQ
            | op::START_ENC_RSP
            | op::PAUSE_ENC_REQ
            | op::PAUSE_ENC_RSP
            | op::REJECT_IND
            | op::REJECT_EXT_IND
            | op::UNKNOWN_RSP
                if self.aes.is_some() =>
            {
                self.encryption_control(opcode, params);
                None
            }
            op::FEATURE_RSP | op::UNKNOWN_RSP | op::REJECT_IND | op::REJECT_EXT_IND | op::PING_RSP => None,
            // Anything else, LL_LENGTH_REQ and LL_CONNECTION_PARAM_REQ among them, this link layer hasn't got.
            _ => Buf::from_slice(&[op::UNKNOWN_RSP, opcode]),
        };
        if let Some(a) = answer {
            let _ = self.tx[self.cur].push(DataPdu::new(Llid::Control as u8, a.as_slice()));
        }
        true
    }

    /// The encryption start and pause procedures' PDUs, Vol 6 Part B 5.1.3, from either end; and a rejection of
    /// LL_ENC_REQ. Anything out of its turn is ignored.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn encryption_control(&mut self, opcode: u8, params: &[u8]) {
        let Some(aes) = self.aes else { return };
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        let control = |b: &[u8]| DataPdu::new(Llid::Control as u8, b);
        match (opcode, c.role, c.enc.step) {
            // The slave: asked to encrypt, it answers with its SKDs and IVs and asks its host for the key.
            (op::ENC_REQ, Role::Slave, EncStep::Idle) if params.len() == 22 && !c.enc.rx => {
                c.enc.rand.copy_from_slice(&params[..8]);
                c.enc.ediv = u16::from_le_bytes([params[8], params[9]]);
                c.enc.skd_m.copy_from_slice(&params[10..18]);
                c.enc.iv_m.copy_from_slice(&params[18..22]);
                c.enc.hold = true;
                c.enc.step = EncStep::AwaitingLtk;
                let (rand, ediv) = (c.enc.rand, c.enc.ediv);
                let skd_s: [u8; 8] = self.random();
                let iv_s: [u8; 4] = self.random();
                let Some(c) = self.conns[self.cur].as_mut() else { return };
                c.enc.skd_s = skd_s;
                c.enc.iv_s = iv_s;
                let mut d = Buf::<13>::new();
                d.push(op::ENC_RSP);
                d.extend(&skd_s);
                d.extend(&iv_s);
                let _ = self.tx[self.cur].push(control(d.as_slice()));
                let handle = self.cur as u16 + 1;
                let _ = self.events.push(LlEvent::LtkRequest { handle, rand, ediv });
            }
            // The master: the slave's half of the session key.
            (op::ENC_RSP, Role::Master, EncStep::AwaitingEncRsp) if params.len() == 12 => {
                let e = &mut c.enc;
                e.skd_s.copy_from_slice(&params[..8]);
                e.iv_s.copy_from_slice(&params[8..12]);
                e.session = Some(Session::new(aes, &e.ltk, &e.skd_m, &e.skd_s, &e.iv_m, &e.iv_s));
                e.tx_counter = 0;
                e.rx_counter = 0;
                e.step = EncStep::AwaitingStartEncReq;
            }
            // The slave has the key: from here the master both sends and receives encrypted.
            (op::START_ENC_REQ, Role::Master, EncStep::AwaitingStartEncReq) => {
                c.enc.tx = true;
                c.enc.rx = true;
                c.enc.step = EncStep::AwaitingStartEncRsp;
                let _ = self.tx[self.cur].push(control(&[op::START_ENC_RSP]));
            }
            // The master's LL_START_ENC_RSP, encrypted: the slave sends encrypted too, and answers with its own.
            (op::START_ENC_RSP, Role::Slave, EncStep::AwaitingStartEncRsp) => {
                c.enc.tx = true;
                // Ahead of the data that was held, which may go once it has.
                let unacked_head = c.unacked && c.unacked_is_head;
                let _ = self.tx[self.cur].push_front_after_unacked(control(&[op::START_ENC_RSP]), unacked_head);
                self.encryption_started(error::SUCCESS, true);
            }
            (op::START_ENC_RSP, Role::Master, EncStep::AwaitingStartEncRsp) => {
                self.encryption_started(error::SUCCESS, true);
            }
            // Pausing to change the key: the slave answers encrypted, then takes what comes in the clear.
            (op::PAUSE_ENC_REQ, Role::Slave, EncStep::Idle) if c.enc.rx && c.enc.tx => {
                c.enc.rx = false;
                c.enc.hold = true;
                c.enc.refresh = true;
                c.enc.step = EncStep::SlavePausing;
                let _ = self.tx[self.cur].push(control(&[op::PAUSE_ENC_RSP]));
            }
            // The master: both ways in the clear now, its own LL_PAUSE_ENC_RSP so, then LL_ENC_REQ.
            (op::PAUSE_ENC_RSP, Role::Master, EncStep::MasterPausing) => {
                c.enc.tx = false;
                c.enc.rx = false;
                let _ = self.tx[self.cur].push(control(&[op::PAUSE_ENC_RSP]));
                self.send_enc_req();
            }
            (op::PAUSE_ENC_RSP, Role::Slave, EncStep::SlavePausing) => {
                c.enc.tx = false;
                c.enc.step = EncStep::Idle;
            }
            // The slave's host had no key, or the slave no encryption: it's off.
            (
                op::REJECT_IND | op::REJECT_EXT_IND | op::UNKNOWN_RSP,
                Role::Master,
                EncStep::AwaitingEncRsp | EncStep::AwaitingStartEncReq,
            ) => {
                let status = match (opcode, params) {
                    (op::REJECT_IND, [code]) => *code,
                    (op::REJECT_EXT_IND, [op::ENC_REQ, code]) => *code,
                    (op::UNKNOWN_RSP, [op::ENC_REQ]) => error::UNSUPPORTED_REMOTE_FEATURE,
                    // Something else rejected.
                    _ => return,
                };
                c.enc.session = None;
                self.encryption_started(status, false);
            }
            _ => {}
        }
    }

    /// The procedure's over: data goes again, and the host's told.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn encryption_started(&mut self, status: u8, enabled: bool) {
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        c.enc.step = EncStep::Idle;
        c.enc.hold = false;
        let refreshed = c.enc.refresh && enabled;
        c.enc.refresh = false;
        let _ = self.events.push(LlEvent::EncryptionChanged {
            handle: self.cur as u16 + 1,
            status,
            enabled,
            refreshed,
        });
    }

    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn end_connection(&mut self, reason: u8) {
        let handle = self.cur as u16 + 1;
        self.conns[self.cur] = None;
        if self.active == Some(self.cur) {
            self.active = None;
        }
        self.tx[self.cur].clear();
        let _ = self.events.push(LlEvent::Disconnected { handle, reason });
        self.reschedule = true;
    }

    /// The event's over: on to the next, with whatever's reached its instant, unless the connection's gone.
    /// Vol 6 Part B 4.5.2 for the supervision timeout, 5.1.1 and 5.1.2 for instants.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn close_event(&mut self, now: Instant) -> Step {
        self.active = None;
        self.advance(now);
        self.schedule(now)
    }

    /// One event of `conns[cur]` over, whether it happened or not: the next one's counter, anchor and channel, with
    /// what's reached its instant, unless the connection's ended.
    #[cfg_attr(target_arch = "xtensa", inline(never))]
    fn advance(&mut self, now: Instant) {
        {
            let handle = self.cur as u16 + 1;
            let Some(c) = self.conns[self.cur].as_mut() else {
                return;
            };
            c.in_event = false;
            if let Some((reason, true)) = c.peer_terminated {
                return self.end_connection(reason);
            }
            let interval = Self::interval_us(c);
            if c.role == Role::Slave
                && !c.heard_in_event
                && let Some((start, _)) = &mut c.window
            {
                // Nothing in the transmit window: try again an interval later, Vol 6 Part B 4.5.3.
                *start = start.add(interval);
            }
            c.heard_in_event = false;
            c.counter = c.counter.wrapping_add(1);
            c.anchor = c.anchor.add(interval);
            if let Some(u) = c.update
                && u.instant == c.counter
            {
                // The new parameters start with a transmit window an old interval after the last old anchor.
                let start = c.anchor.add(u32::from(u.win_offset) * 1250);
                match c.role {
                    Role::Master => c.anchor = start.add(WINDOW_SEND_US.min(u32::from(u.win_size) * 1250 / 2)),
                    Role::Slave => {
                        c.anchor = start;
                        c.window = Some((start, u32::from(u.win_size) * 1250));
                    }
                }
                c.params = u.params;
                c.update = None;
                c.procedure_busy = c.map_update.is_some();
                let _ = self.events.push(LlEvent::ConnUpdated {
                    handle,
                    params: u.params,
                });
            }
            if let Some((instant, map)) = c.map_update
                && instant == c.counter
            {
                c.map = map;
                c.map_update = None;
                c.procedure_busy = c.update.is_some();
            }
            c.channel = Self::select_channel(c);
            let timeout_us = u32::from(c.params.timeout) * 10_000;
            let lost = if c.established {
                (now.since(c.last_heard) > timeout_us as i32).then_some(error::CONNECTION_TIMEOUT)
            } else {
                (c.counter >= 6).then_some(error::FAILED_TO_BE_ESTABLISHED)
            };
            if let Some(reason) = lost {
                self.end_connection(reason);
            }
        }
    }
}

/// Whether an instant has passed for an event counter: Vol 6 Part B 5.5.1. The event under way counts as passed,
/// as it's too late to change.
pub fn instant_passed(instant: u16, counter: u16) -> bool {
    let ahead = instant.wrapping_sub(counter);
    ahead == 0 || ahead >= 32767
}

/// Vol 6 Part B 2.1.2's rules for a connection's access address.
pub fn valid_access_address(aa: u32) -> bool {
    let adv = pdu::ADV_ACCESS_ADDRESS;
    if aa == adv || (aa ^ adv).count_ones() == 1 {
        return false;
    }
    let b = aa.to_le_bytes();
    if b.iter().all(|&x| x == b[0]) {
        return false;
    }
    // No more than six consecutive zeros or ones.
    let mut run = 1;
    for i in 1..32 {
        if (aa >> i) & 1 == (aa >> (i - 1)) & 1 {
            run += 1;
            if run > 6 {
                return false;
            }
        } else {
            run = 1;
        }
    }
    // No more than 24 transitions, and at least two in the six most significant bits.
    let transitions = (aa ^ (aa >> 1)) & 0x7fff_ffff;
    transitions.count_ones() <= 24 && ((aa ^ (aa >> 1)) >> 26 & 0x1f).count_ones() >= 2
}

impl Queue<DataPdu, 8> {
    /// Moves the first control PDU to the front, the rest in their order, while encryption holds back data.
    fn control_first(&mut self) {
        let Some(at) = (0..self.len()).find(|&i| self.get(i).is_some_and(|p| p.llid == Llid::Control as u8)) else {
            return;
        };
        let mut rest = Queue::<DataPdu, 8>::new();
        let mut chosen = None;
        let mut i = 0;
        while let Some(p) = self.pop() {
            if i == at {
                chosen = Some(p);
            } else {
                let _ = rest.push(p);
            }
            i += 1;
        }
        *self = rest;
        if let Some(p) = chosen {
            let _ = self.push_front(p);
        }
    }

    fn iter_terminating(&self) -> bool {
        (0..self.len()).any(|i| self.get(i).is_some_and(|p| p.terminate))
    }

    /// At the front, but after the PDU that's been sent and not acknowledged, which mustn't change.
    fn push_front_after_unacked(&mut self, pdu: DataPdu, unacked_head: bool) -> Result<(), DataPdu> {
        if !unacked_head {
            return self.push_front(pdu);
        }
        let head = self.pop().expect("an unacknowledged head");
        let pushed = self.push_front(pdu);
        let _ = self.push_front(head);
        pushed
    }
}

#[cfg(test)]
mod tests;
