//! The host, over HCI: bringing the controller up, GAP's roles by its commands, and on a connection, L2CAP's fixed
//! channels: ATT, for which this is a GATT server and a client, LE signalling, and SMP. It's a state machine with no
//! threads: packets from the controller go in, packets for it come out, and the application calls in and takes
//! [`HostEvent`]s. Zephyr's `subsys/bluetooth/host`, in the least that does.

use super::att::{self, Pdu, err, op};
use super::chsel::ChannelMap;
use super::controller::ACL_PACKETS;
use super::gatt::{self, Server, ServerEvent, Service, Session};
use super::hci::{self, event, le_event, opcode, pb};
use super::l2cap::{self, CID_ATT, CID_SIGNALING, CID_SMP, Reassembler, sig};
use super::ll::{ConnParams, MAX_CONN, Role};
use super::pdu::{MAX_ADV_DATA, MAX_DATA_PAYLOAD};
use super::smp::{self, Crypto, Pairing, PeerKeys};
use super::{Address, Buf, Queue, Uuid};

/// What an application hears.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HostEvent {
    /// The controller's up, and commands can be given.
    Ready,
    CommandFailed {
        opcode: u16,
        status: u8,
    },
    AdvReport {
        kind: u8,
        address: Address,
        rssi: i8,
        data: Buf<MAX_ADV_DATA>,
    },
    Connected {
        conn: u16,
        role: Role,
        peer: Address,
        params: ConnParams,
    },
    /// LE Create Connection ended with no connection, cancelled or refused.
    ConnectFailed {
        status: u8,
    },
    Disconnected {
        conn: u16,
        reason: u8,
    },
    ConnParamsUpdated {
        conn: u16,
        params: ConnParams,
    },
    /// The peer asked for other parameters by L2CAP, and whether they're taken. A central's host takes any that are
    /// valid, and asks its controller for them; a peripheral hears its central's answer.
    ConnParamsRequested {
        conn: u16,
        params: ConnParams,
        accepted: bool,
    },
    MtuExchanged {
        conn: u16,
        mtu: u16,
    },
    Notification {
        conn: u16,
        handle: u16,
        data: Buf<{ att::MAX_MTU as usize }>,
    },
    Indication {
        conn: u16,
        handle: u16,
        data: Buf<{ att::MAX_MTU as usize }>,
    },
    /// What a client did to this server.
    Server(ServerEvent),
    /// The client procedure under way is over: Ok, or ATT's error code.
    ClientDone {
        result: Result<(), u8>,
    },
    /// SMP's pairing finished, or failed with its reason.
    Paired {
        conn: u16,
        result: Result<(), u8>,
    },
    /// The link's encrypted, or isn't, with HCI's status; or its key was changed, by pausing and starting again.
    Encrypted {
        conn: u16,
        result: Result<(), u8>,
    },
    /// Phase 3's over and both ends bonded: what to keep, to encrypt with next time without pairing.
    Bonded {
        conn: u16,
        bond: Bond,
    },
}

/// What's kept of a peer this has bonded with: Zephyr's `bt_keys`, for LE Secure Connections.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bond {
    /// Its identity address, if it gave one, or the address it connected with.
    pub peer: Address,
    /// Most significant byte first.
    pub ltk: [u8; 16],
    /// The peer's IRK, most significant byte first, if it gave one.
    pub peer_irk: Option<[u8; 16]>,
}

impl Bond {
    /// As settings keep it: the address, its type, the LTK, and the IRK, if there is one, 23 or 39 bytes.
    pub fn to_bytes(&self, out: &mut [u8; 39]) -> usize {
        out[..6].copy_from_slice(&self.peer.bytes);
        out[6] = self.peer.kind();
        out[7..23].copy_from_slice(&self.ltk);
        match self.peer_irk {
            Some(irk) => {
                out[23..].copy_from_slice(&irk);
                39
            }
            None => 23,
        }
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() != 23 && b.len() != 39 {
            return None;
        }
        let mut a = [0u8; 6];
        a.copy_from_slice(&b[..6]);
        let mut ltk = [0u8; 16];
        ltk.copy_from_slice(&b[7..23]);
        let peer_irk = (b.len() == 39).then(|| {
            let mut irk = [0u8; 16];
            irk.copy_from_slice(&b[23..]);
            irk
        });
        Some(Self {
            peer: Address::new(a, b[6] & 1 != 0),
            ltk,
            peer_irk,
        })
    }
}

/// The most bonds a host keeps: `BT_MAX_PAIRED` may be fewer.
pub const MAX_BONDS: usize = 8;

/// What a client's discovery found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Found {
    Service {
        start: u16,
        end: u16,
    },
    Characteristic {
        declaration: u16,
        properties: u8,
        value: u16,
        uuid: Uuid,
    },
    Descriptor {
        handle: u16,
        uuid: Uuid,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Procedure {
    Mtu,
    Services { uuid: Uuid },
    Characteristics { end: u16 },
    Descriptors { end: u16 },
    Read,
    Write,
}

#[derive(Clone, Copy)]
struct Connection {
    role: Role,
    params: ConnParams,
    mtu: u16,
    rx: Reassembler,
    /// The GATT server's CCCDs and ATT_MTU for this client, while the server's answering another.
    gatt: Session,
    indicating: bool,
    signal_id: u8,
    peer: Address,
    pairing: Option<Pairing>,
    encrypted: bool,
    /// The key the last pairing agreed, most significant byte first.
    ltk: Option<[u8; 16]>,
}

/// How a host's set up.
#[derive(Clone, Copy)]
pub struct HostConfig {
    pub address: Address,
    pub services: &'static [Service],
    /// SMP's cryptography, if pairing's built: without, every request for it is answered with Pairing Not Supported.
    pub smp: Option<Crypto>,
    /// Where SMP's private keys and nonces come from: the chip's random number generator.
    pub random: fn(&mut [u8]),
    /// What SMP gives in phase 3, and whether it bonds, `BT_BONDABLE`.
    pub keys: smp::Local,
    /// How many bonds are kept, `BT_MAX_PAIRED`, up to [`MAX_BONDS`]: the oldest goes to make room.
    pub max_bonds: usize,
}

pub struct Host {
    config: HostConfig,
    to_controller: Queue<(u8, hci::Packet), 24>,
    commands: Queue<hci::Packet, 8>,
    command_credits: u8,
    /// Commands sent and not yet answered.
    unanswered: u8,
    acl_credits: u8,
    acl: Queue<hci::Packet, 16>,
    ready: bool,
    /// Each connection, at its handle less one.
    conns: [Option<Connection>; MAX_CONN],
    /// The one being worked on, whose GATT session the server has.
    cur: usize,
    /// The GATT client's procedure under way, one at a time, and its connection's slot.
    client: Option<(usize, Procedure)>,
    pub server: Server,
    found: Queue<Found, 16>,
    read: Buf<{ att::MAX_MTU as usize }>,
    events: Queue<HostEvent, 24>,
    /// Bonds, oldest first.
    bonds: Queue<Bond, MAX_BONDS>,
}

/// The events this host asks for: Disconnection Complete, Encryption Change, Number of Completed Packets, Encryption
/// Key Refresh Complete and LE Meta among the rest.
const EVENT_MASK: u64 = 0x2000_9fff_ffff_ffff;
/// Connection Complete, Advertising Report, Connection Update Complete, Long Term Key Request.
const LE_EVENT_MASK: u64 = 0x17;

impl Host {
    pub fn new(config: HostConfig) -> Self {
        let mut h = Self {
            config,
            to_controller: Queue::new(),
            commands: Queue::new(),
            command_credits: 1,
            unanswered: 0,
            acl_credits: 0,
            acl: Queue::new(),
            ready: false,
            conns: [None; MAX_CONN],
            cur: 0,
            client: None,
            server: Server::new(config.services),
            found: Queue::new(),
            read: Buf::new(),
            events: Queue::new(),
            bonds: Queue::new(),
        };
        h.command(opcode::RESET, &[]);
        h.command(opcode::SET_EVENT_MASK, &EVENT_MASK.to_le_bytes());
        h.command(opcode::LE_SET_EVENT_MASK, &LE_EVENT_MASK.to_le_bytes());
        h.command(opcode::LE_READ_BUFFER_SIZE, &[]);
        h.command(opcode::LE_SET_RANDOM_ADDRESS, &config.address.bytes);
        h
    }

    pub fn address(&self) -> Address {
        self.config.address
    }

    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// Whether every command's been sent and answered.
    pub fn is_idle(&self) -> bool {
        self.commands.is_empty() && self.unanswered == 0
    }

    pub fn take_event(&mut self) -> Option<HostEvent> {
        self.events.pop()
    }

    fn event(&mut self, e: HostEvent) {
        let _ = self.events.push(e);
    }

    /// The connection with handle `conn`: its role, parameters and ATT_MTU.
    pub fn connection(&self, conn: u16) -> Option<(Role, ConnParams, u16)> {
        Self::slot(conn)
            .and_then(|i| self.conns[i])
            .map(|c| (c.role, c.params, c.mtu))
    }

    /// The handles of the connections that are up.
    pub fn connections(&self) -> impl Iterator<Item = u16> + '_ {
        (0..MAX_CONN).filter(|&i| self.conns[i].is_some()).map(|i| i as u16 + 1)
    }

    fn slot(conn: u16) -> Option<usize> {
        let i = usize::from(conn).checked_sub(1)?;
        (i < MAX_CONN).then_some(i)
    }

    /// The handle of the connection being worked on.
    fn handle(&self) -> u16 {
        self.cur as u16 + 1
    }

    /// Works on the connection in slot `i`: the GATT server's given its client's session, and keeps the last one's.
    fn select(&mut self, i: usize) {
        if i == self.cur {
            return;
        }
        if let Some(c) = self.conns[self.cur].as_mut() {
            self.server.swap_session(&mut c.gatt);
        }
        self.cur = i;
        if let Some(c) = self.conns[i].as_mut() {
            self.server.swap_session(&mut c.gatt);
        }
    }

    /// Works on the connection with handle `conn`, if it's up.
    fn on(&mut self, conn: u16) -> bool {
        match Self::slot(conn) {
            Some(i) if self.conns[i].is_some() => {
                self.select(i);
                true
            }
            _ => false,
        }
    }

    fn command(&mut self, op: u16, params: &[u8]) {
        let _ = self.commands.push(hci::command(op, params));
        self.flush();
    }

    /// Moves what's waiting on credits towards the controller.
    fn flush(&mut self) {
        while self.command_credits > 0 && !self.to_controller.is_full() {
            let Some(c) = self.commands.pop() else { break };
            self.command_credits -= 1;
            self.unanswered += 1;
            let _ = self.to_controller.push((hci::COMMAND, c));
        }
        while self.acl_credits > 0 && !self.to_controller.is_full() {
            let Some(a) = self.acl.pop() else { break };
            self.acl_credits -= 1;
            let _ = self.to_controller.push((hci::ACL, a));
        }
    }

    /// The next packet for the controller, and its H4 type.
    pub fn to_controller(&mut self) -> Option<(u8, hci::Packet)> {
        self.flush();
        self.to_controller.pop()
    }

    // GAP: Vol 3 Part C 9.

    /// Advertises every `interval_ms`: connectable and scannable, or neither, with `data` and `scan_response`.
    pub fn advertise(&mut self, interval_ms: u32, connectable: bool, data: &[u8], scan_response: &[u8]) {
        let units = (interval_ms * 1000 / 625) as u16;
        let mut p = Buf::<15>::new();
        p.push_u16(units);
        p.push_u16(units);
        p.push(if connectable { 0x00 } else { 0x03 });
        // Its own address is random, and no peer, all channels, and no filter.
        p.push(1);
        p.push(0);
        p.extend(&[0; 6]);
        p.push(7);
        p.push(0);
        self.command(opcode::LE_SET_ADV_PARAMS, p.as_slice());
        for (op, d) in [
            (opcode::LE_SET_ADV_DATA, data),
            (opcode::LE_SET_SCAN_RSP_DATA, scan_response),
        ] {
            let mut b = [0u8; 32];
            let n = d.len().min(MAX_ADV_DATA);
            b[0] = n as u8;
            b[1..1 + n].copy_from_slice(&d[..n]);
            self.command(op, &b);
        }
        self.command(opcode::LE_SET_ADV_ENABLE, &[1]);
    }

    pub fn stop_advertising(&mut self) {
        self.command(opcode::LE_SET_ADV_ENABLE, &[0]);
    }

    /// Scans continuously, every `interval_ms` for `window_ms`, actively or not.
    pub fn scan(&mut self, active: bool, interval_ms: u32, window_ms: u32, filter_duplicates: bool) {
        let mut p = Buf::<7>::new();
        p.push(active as u8);
        p.push_u16((interval_ms * 1000 / 625) as u16);
        p.push_u16((window_ms * 1000 / 625) as u16);
        p.push(1);
        p.push(0);
        self.command(opcode::LE_SET_SCAN_PARAMS, p.as_slice());
        self.command(opcode::LE_SET_SCAN_ENABLE, &[1, filter_duplicates as u8]);
    }

    pub fn stop_scan(&mut self) {
        self.command(opcode::LE_SET_SCAN_ENABLE, &[0, 0]);
    }

    /// Connects to `peer`, scanning for it every 60 ms for 30, as Zephyr's BT_GAP_SCAN_FAST_INTERVAL and WINDOW.
    pub fn connect(&mut self, peer: Address, params: ConnParams) {
        let mut p = Buf::<25>::new();
        p.push_u16(96);
        p.push_u16(48);
        p.push(0);
        p.push(peer.kind());
        p.extend(&peer.bytes);
        p.push(1);
        p.push_u16(params.interval);
        p.push_u16(params.interval);
        p.push_u16(params.latency);
        p.push_u16(params.timeout);
        p.push_u16(0);
        p.push_u16(0);
        self.command(opcode::LE_CREATE_CONNECTION, p.as_slice());
    }

    pub fn cancel_connect(&mut self) {
        self.command(opcode::LE_CREATE_CONNECTION_CANCEL, &[]);
    }

    pub fn disconnect(&mut self, conn: u16, reason: u8) {
        let h = conn.to_le_bytes();
        self.command(opcode::DISCONNECT, &[h[0], h[1], reason]);
    }

    /// Other connection parameters: a central asks its controller, a peripheral its central, by L2CAP.
    pub fn update_connection(&mut self, conn: u16, params: ConnParams) {
        if !self.on(conn) {
            return;
        }
        let handle = self.handle();
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        match c.role {
            Role::Master => {
                let mut p = Buf::<14>::new();
                p.push_u16(handle);
                p.push_u16(params.interval);
                p.push_u16(params.interval);
                p.push_u16(params.latency);
                p.push_u16(params.timeout);
                p.push_u16(0);
                p.push_u16(0);
                self.command(opcode::LE_CONNECTION_UPDATE, p.as_slice());
            }
            Role::Slave => {
                c.signal_id = c.signal_id.wrapping_add(1).max(1);
                let id = c.signal_id;
                let mut d = Buf::<8>::new();
                d.push_u16(params.interval);
                d.push_u16(params.interval);
                d.push_u16(params.latency);
                d.push_u16(params.timeout);
                let s = l2cap::signal(sig::CONNECTION_PARAMETER_UPDATE_REQUEST, id, d.as_slice());
                self.send(CID_SIGNALING, s.as_slice());
            }
        }
    }

    /// The channels the host says are usable, which a central's controller moves its connection to.
    pub fn set_channel_map(&mut self, map: ChannelMap) {
        self.command(opcode::LE_SET_HOST_CHANNEL_CLASSIFICATION, &map.0);
    }

    /// An L2CAP frame on a fixed channel, cut into ACL packets for the controller.
    fn send(&mut self, cid: u16, payload: &[u8]) {
        if self.conns[self.cur].is_none() {
            return;
        }
        let frame = l2cap::frame(cid, payload);
        for (i, chunk) in frame.as_slice().chunks(MAX_DATA_PAYLOAD).enumerate() {
            let flag = if i == 0 {
                pb::FIRST_NON_FLUSHABLE
            } else {
                pb::CONTINUING
            };
            let _ = self.acl.push(hci::acl(self.handle(), flag, chunk));
        }
        self.flush();
    }

    // GATT's client: Vol 3 Part G 4.

    fn begin(&mut self, conn: u16, procedure: Procedure, pdu: Pdu) -> bool {
        if self.client.is_some() || !self.on(conn) {
            return false;
        }
        self.client = Some((self.cur, procedure));
        self.found.clear();
        self.read.clear();
        self.send(CID_ATT, pdu.as_slice());
        true
    }

    /// Exchange MTU, Vol 3 Part G 4.3.1. Returns false if a procedure's already under way, or there's no connection.
    pub fn exchange_mtu(&mut self, conn: u16) -> bool {
        let mut p = Pdu::new();
        p.push(op::EXCHANGE_MTU_REQ);
        p.push_u16(att::MAX_MTU);
        self.begin(conn, Procedure::Mtu, p)
    }

    /// Discover Primary Service by Service UUID, 4.4.2.
    pub fn discover_service(&mut self, conn: u16, uuid: Uuid) -> bool {
        self.begin(
            conn,
            Procedure::Services { uuid },
            att::find_service_req(1, 0xffff, uuid),
        )
    }

    /// Discover All Characteristics of a Service, 4.6.1.
    pub fn discover_characteristics(&mut self, conn: u16, start: u16, end: u16) -> bool {
        let p = att::range_req(op::READ_BY_TYPE_REQ, start, end, Uuid::U16(att::uuid::CHARACTERISTIC));
        self.begin(conn, Procedure::Characteristics { end }, p)
    }

    /// Discover All Characteristic Descriptors, 4.7.1.
    pub fn discover_descriptors(&mut self, conn: u16, start: u16, end: u16) -> bool {
        if start > end {
            return false;
        }
        self.begin(
            conn,
            Procedure::Descriptors { end },
            att::find_information_req(start, end),
        )
    }

    pub fn read(&mut self, conn: u16, handle: u16) -> bool {
        self.begin(conn, Procedure::Read, att::handle_req(op::READ_REQ, handle, &[]))
    }

    pub fn write(&mut self, conn: u16, handle: u16, value: &[u8]) -> bool {
        self.begin(conn, Procedure::Write, att::handle_req(op::WRITE_REQ, handle, value))
    }

    pub fn write_without_response(&mut self, conn: u16, handle: u16, value: &[u8]) {
        if !self.on(conn) {
            return;
        }
        self.send(CID_ATT, att::handle_req(op::WRITE_CMD, handle, value).as_slice());
    }

    /// What discovery found, in order.
    pub fn found(&self) -> impl Iterator<Item = Found> + '_ {
        (0..self.found.len()).filter_map(|i| self.found.get(i).copied())
    }

    /// What the last read read.
    pub fn read_value(&self) -> &[u8] {
        self.read.as_slice()
    }

    fn done(&mut self, result: Result<(), u8>) {
        self.client = None;
        self.event(HostEvent::ClientDone { result });
    }

    /// A response to the client's request.
    fn response(&mut self, pdu: &[u8]) {
        let Some((slot, procedure)) = self.client else { return };
        if slot != self.cur {
            // An answer to nothing asked on this connection.
            return;
        }
        if let Some((_, _, code)) = att::parse_error(pdu) {
            // Discovery ends with Attribute Not Found when there's no more.
            let finished = code == err::ATTRIBUTE_NOT_FOUND
                && matches!(
                    procedure,
                    Procedure::Services { .. } | Procedure::Characteristics { .. } | Procedure::Descriptors { .. }
                );
            return self.done(if finished { Ok(()) } else { Err(code) });
        }
        let expected = match procedure {
            Procedure::Mtu => op::EXCHANGE_MTU_RSP,
            Procedure::Services { .. } => op::FIND_BY_TYPE_VALUE_RSP,
            Procedure::Characteristics { .. } => op::READ_BY_TYPE_RSP,
            Procedure::Descriptors { .. } => op::FIND_INFORMATION_RSP,
            Procedure::Read => op::READ_RSP,
            Procedure::Write => op::WRITE_RSP,
        };
        if pdu.first() != Some(&expected) {
            return self.done(Err(err::INVALID_PDU));
        }
        // Where to go on from, if the discovery isn't over; None if it is, or what came was malformed.
        let next = match procedure {
            Procedure::Mtu => {
                if pdu.len() != 3 {
                    return self.done(Err(err::INVALID_PDU));
                }
                let server = u16::from_le_bytes([pdu[1], pdu[2]]).max(att::DEFAULT_MTU);
                let mtu = server.min(att::MAX_MTU);
                self.server.mtu = mtu;
                if let Some(c) = self.conns[self.cur].as_mut() {
                    c.mtu = mtu;
                }
                let conn = self.handle();
                self.event(HostEvent::MtuExchanged { conn, mtu });
                None
            }
            Procedure::Services { .. } => {
                let mut last = None;
                for (start, end) in att::found_ranges(pdu) {
                    // Each range has to be after the last, or a server could keep this going forever.
                    if end < start || last.is_some_and(|l| start <= l) {
                        return self.done(Err(err::INVALID_PDU));
                    }
                    let _ = self.found.push(Found::Service { start, end });
                    last = Some(end);
                }
                match last {
                    None => return self.done(Err(err::INVALID_PDU)),
                    Some(0xffff) => None,
                    Some(end) => Some(end + 1),
                }
            }
            Procedure::Characteristics { end } => {
                let mut last = None;
                for (declaration, v) in att::entries(pdu) {
                    let uuid = Uuid::from_le(v.get(3..).unwrap_or(&[]));
                    let (Some(uuid), true) = (uuid, last.is_none_or(|l| declaration > l)) else {
                        return self.done(Err(err::INVALID_PDU));
                    };
                    let value = u16::from_le_bytes([v[1], v[2]]);
                    let _ = self.found.push(Found::Characteristic {
                        declaration,
                        properties: v[0],
                        value,
                        uuid,
                    });
                    last = Some(declaration);
                }
                match last {
                    None => return self.done(Err(err::INVALID_PDU)),
                    Some(l) if l >= end => None,
                    Some(l) => Some(l + 1),
                }
            }
            Procedure::Descriptors { end } => {
                let mut last = None;
                for (handle, uuid) in att::information(pdu) {
                    if last.is_some_and(|l| handle <= l) {
                        return self.done(Err(err::INVALID_PDU));
                    }
                    let _ = self.found.push(Found::Descriptor { handle, uuid });
                    last = Some(handle);
                }
                match last {
                    None => return self.done(Err(err::INVALID_PDU)),
                    Some(l) if l >= end => None,
                    Some(l) => Some(l + 1),
                }
            }
            Procedure::Read => {
                self.read = Buf::from_slice(&pdu[1..]).unwrap_or_default();
                None
            }
            Procedure::Write => None,
        };
        let Some(next) = next else { return self.done(Ok(())) };
        let p = match procedure {
            Procedure::Services { uuid } => att::find_service_req(next, 0xffff, uuid),
            Procedure::Characteristics { end } => {
                att::range_req(op::READ_BY_TYPE_REQ, next, end, Uuid::U16(att::uuid::CHARACTERISTIC))
            }
            Procedure::Descriptors { end } => att::find_information_req(next, end),
            _ => return self.done(Ok(())),
        };
        self.send(CID_ATT, p.as_slice());
    }

    // GATT's server.

    /// Notifies the client of a characteristic's new value, if it's asked to be. Returns whether it was.
    pub fn notify(&mut self, handle: u16, value: &[u8]) -> bool {
        self.server.set_value(handle, value);
        let mut any = false;
        for i in 0..MAX_CONN {
            if self.conns[i].is_some() {
                self.select(i);
                any |= self.notify_one(handle, value);
            }
        }
        any
    }

    fn notify_one(&mut self, handle: u16, value: &[u8]) -> bool {
        let Some(c) = &self.conns[self.cur] else { return false };
        if self.server.subscribed(handle) & 1 == 0 {
            return false;
        }
        let len = value.len().min(usize::from(c.mtu) - 3);
        self.send(
            CID_ATT,
            att::handle_req(op::HANDLE_VALUE_NTF, handle, &value[..len]).as_slice(),
        );
        true
    }

    /// Indicates, if the client's asked for it and there's no indication still unconfirmed.
    pub fn indicate(&mut self, handle: u16, value: &[u8]) -> bool {
        self.server.set_value(handle, value);
        let mut any = false;
        for i in 0..MAX_CONN {
            if self.conns[i].is_some() {
                self.select(i);
                any |= self.indicate_one(handle, value);
            }
        }
        any
    }

    fn indicate_one(&mut self, handle: u16, value: &[u8]) -> bool {
        let Some(c) = self.conns[self.cur].as_mut() else {
            return false;
        };
        if self.server.subscribed(handle) & 2 == 0 || c.indicating {
            return false;
        }
        c.indicating = true;
        let len = value.len().min(usize::from(c.mtu) - 3);
        self.send(
            CID_ATT,
            att::handle_req(op::HANDLE_VALUE_IND, handle, &value[..len]).as_slice(),
        );
        true
    }

    // SMP: Vol 3 Part H.

    /// Asks for the link to be secure: a central encrypts with the bond it has with the peer, if it has one, and
    /// otherwise sends Pairing Request; a peripheral sends Security Request, which its central answers either way.
    /// If the peer's already begun, that's the pairing asked for, and it's left to go on. False with no
    /// connection, or no SMP.
    pub fn pair(&mut self, conn: u16) -> bool {
        if !self.on(conn) {
            return false;
        }
        let Some(c) = self.conns[self.cur].as_mut() else {
            return false;
        };
        let Some(crypto) = self.config.smp else { return false };
        if c.pairing.is_some_and(|p| !p.is_done()) {
            return true;
        }
        let (role, peer) = (c.role, c.peer);
        if role == Role::Master
            && let Some(bond) = self.bond(peer)
        {
            self.start_encryption(bond.ltk);
            return true;
        }
        let Some(c) = self.conns[self.cur].as_mut() else {
            return false;
        };
        let mut p = Pairing::new(role == Role::Master, crypto, self.config.random).with_keys(self.config.keys);
        let out = p.start();
        c.pairing = Some(p);
        self.send(CID_SMP, out.as_slice());
        true
    }

    /// HCI's LE Start Encryption, with a key of LE Secure Connections', whose Rand and EDIV are zero.
    fn start_encryption(&mut self, ltk: [u8; 16]) {
        let mut p = Buf::<28>::new();
        p.push_u16(self.handle());
        p.extend(&[0; 10]);
        p.extend(&reversed(&ltk));
        self.command(opcode::LE_START_ENCRYPTION, p.as_slice());
    }

    /// The bond with `peer`, if there is one.
    pub fn bond(&self, peer: Address) -> Option<Bond> {
        (0..self.bonds.len())
            .filter_map(|i| self.bonds.get(i))
            .find(|b| b.peer == peer)
            .copied()
    }

    pub fn bonds(&self) -> impl Iterator<Item = Bond> + '_ {
        (0..self.bonds.len()).filter_map(|i| self.bonds.get(i).copied())
    }

    /// Keeps a bond, as settings had it, or a new one: in place of one with the same peer, and the oldest going if
    /// there are as many as there may be.
    pub fn add_bond(&mut self, bond: Bond) {
        let mut kept = Queue::<Bond, MAX_BONDS>::new();
        while let Some(b) = self.bonds.pop() {
            if b.peer != bond.peer {
                let _ = kept.push(b);
            }
        }
        while kept.len() >= self.config.max_bonds.clamp(1, MAX_BONDS) {
            kept.pop();
        }
        let _ = kept.push(bond);
        self.bonds = kept;
    }

    /// Whether the connection with handle `conn` is encrypted.
    pub fn is_encrypted(&self, conn: u16) -> bool {
        Self::slot(conn)
            .and_then(|i| self.conns[i])
            .is_some_and(|c| c.encrypted)
    }

    /// The key the last pairing on the connection with handle `conn` agreed, most significant byte first.
    pub fn ltk(&self, conn: u16) -> Option<[u8; 16]> {
        Self::slot(conn).and_then(|i| self.conns[i]).and_then(|c| c.ltk)
    }

    fn smp(&mut self, pdu: &[u8]) {
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        let Some(crypto) = self.config.smp else {
            // Vol 3 Part H 3.5.5: anything asking to pair is told it's not supported.
            if matches!(
                pdu.first(),
                Some(&smp::code::PAIRING_REQUEST) | Some(&smp::code::SECURITY_REQUEST)
            ) {
                self.send(
                    CID_SMP,
                    &[smp::code::PAIRING_FAILED, smp::reason::PAIRING_NOT_SUPPORTED],
                );
            }
            return;
        };
        let (initiator, random, peer, keys) = (c.role == Role::Master, self.config.random, c.peer, self.config.keys);
        // A Security Request from a peer that's bonded is answered by encrypting with the bond: 2.4.6.
        if initiator
            && c.pairing.is_none()
            && pdu.first() == Some(&smp::code::SECURITY_REQUEST)
            && let Some(bond) = self.bond(peer)
        {
            return self.start_encryption(bond.ltk);
        }
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        let pairing = c
            .pairing
            .get_or_insert_with(|| Pairing::new(initiator, crypto, random).with_keys(keys));
        let outcome = pairing.receive(pdu, self.config.address, peer);
        let ltk = pairing.ltk;
        if matches!(outcome.result, Some(Err(_))) {
            c.pairing = None;
        }
        self.smp_outcome(outcome);
        if let Some(result) = outcome.result {
            if result.is_ok() {
                if let Some(c) = self.conns[self.cur].as_mut() {
                    c.ltk = Some(ltk);
                }
                // The initiator encrypts with the key at once; the responder's controller will be asked for it.
                if initiator {
                    self.start_encryption(ltk);
                }
            }
            let conn = self.handle();
            self.event(HostEvent::Paired { conn, result });
        }
    }

    /// Sends what SMP says to, and keeps the bond if phase 3's over.
    fn smp_outcome(&mut self, outcome: smp::Outcome) {
        for p in outcome.send.iter().flatten() {
            self.send(CID_SMP, p.as_slice());
        }
        let Some(keys) = outcome.distributed else { return };
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        let pairing = c.pairing.take();
        if let Some(p) = pairing
            && p.bonding
        {
            let PeerKeys { irk, identity } = keys;
            let bond = Bond {
                peer: identity.unwrap_or(c.peer),
                ltk: p.ltk,
                peer_irk: irk,
            };
            self.add_bond(bond);
            let conn = self.handle();
            self.event(HostEvent::Bonded { conn, bond });
        }
    }

    /// The slave's controller asks for the key the master's encrypting with: the pairing's, just agreed, or the
    /// bond's with this peer, both of LE Secure Connections, whose Rand and EDIV are zero; or there's none.
    fn ltk_request(&mut self, rand: &[u8], ediv: u16) {
        let Some(c) = self.conns[self.cur] else { return };
        let secure_connections = rand.iter().all(|&b| b == 0) && ediv == 0;
        let ltk = match c.pairing {
            Some(p) if p.is_done() => Some(p.ltk),
            _ => self.bond(c.peer).map(|b| b.ltk),
        }
        .filter(|_| secure_connections);
        match ltk {
            Some(ltk) => {
                let mut p = Buf::<18>::new();
                p.push_u16(self.handle());
                p.extend(&reversed(&ltk));
                self.command(opcode::LE_LTK_REQUEST_REPLY, p.as_slice());
            }
            None => self.command(opcode::LE_LTK_REQUEST_NEGATIVE_REPLY, &self.handle().to_le_bytes()),
        }
    }

    /// Encryption Change, or Encryption Key Refresh Complete: phase 3 goes on if pairing's just done.
    fn encryption_changed(&mut self, status: u8, enabled: bool) {
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        c.encrypted = status == 0 && enabled;
        let result = if c.encrypted { Ok(()) } else { Err(status) };
        let conn = self.handle();
        self.event(HostEvent::Encrypted { conn, result });
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        if !c.encrypted {
            return;
        }
        if let Some(p) = &mut c.pairing
            && p.is_done()
        {
            let outcome = p.encrypted();
            self.smp_outcome(outcome);
        }
    }

    // What the controller says.

    pub fn from_controller(&mut self, kind: u8, packet: &[u8]) {
        match kind {
            hci::EVENT => {
                if let Some((code, p)) = hci::parse_event(packet) {
                    self.hci_event(code, p);
                }
            }
            hci::ACL => {
                if let Some((handle, flag, data)) = hci::parse_acl(packet)
                    && self.on(handle)
                {
                    self.acl_in(flag != pb::CONTINUING, data);
                }
            }
            _ => {}
        }
        self.flush();
    }

    fn answered(&mut self, credits: u8) {
        self.command_credits = credits;
        self.unanswered = self.unanswered.saturating_sub(1);
    }

    fn hci_event(&mut self, code: u8, p: &[u8]) {
        let u16_at = |i: usize| p.get(i..i + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        match code {
            event::COMMAND_COMPLETE if p.len() >= 4 => {
                self.answered(p[0]);
                let (op, status) = (u16_at(1), p[3]);
                if status != 0 {
                    self.event(HostEvent::CommandFailed { opcode: op, status });
                } else if op == opcode::LE_READ_BUFFER_SIZE && p.len() >= 7 {
                    self.acl_credits = p[6].min(ACL_PACKETS);
                }
                if op == opcode::LE_SET_RANDOM_ADDRESS && !self.ready {
                    self.ready = true;
                    self.event(HostEvent::Ready);
                }
            }
            event::COMMAND_STATUS if p.len() == 4 => {
                self.answered(p[1]);
                if p[0] != 0 {
                    let op = u16_at(2);
                    self.event(if op == opcode::LE_CREATE_CONNECTION {
                        HostEvent::ConnectFailed { status: p[0] }
                    } else {
                        HostEvent::CommandFailed {
                            opcode: op,
                            status: p[0],
                        }
                    });
                }
            }
            event::NUMBER_OF_COMPLETED_PACKETS if p.len() >= 5 => {
                self.acl_credits = (self.acl_credits + p[3]).min(ACL_PACKETS);
            }
            event::ENCRYPTION_CHANGE if p.len() == 4 && self.on(u16_at(1)) => {
                self.encryption_changed(p[0], p[3] != 0);
            }
            event::KEY_REFRESH_COMPLETE if p.len() == 3 && self.on(u16_at(1)) => {
                self.encryption_changed(p[0], true);
            }
            event::DISCONNECTION_COMPLETE if p.len() == 4 && self.on(u16_at(1)) => {
                let conn = self.handle();
                self.conns[self.cur] = None;
                if self.client.is_some_and(|(slot, _)| slot == self.cur) {
                    self.done(Err(err::UNLIKELY));
                }
                self.acl.clear();
                self.acl_credits = ACL_PACKETS;
                self.server.reset();
                self.event(HostEvent::Disconnected { conn, reason: p[3] });
            }
            event::LE_META if !p.is_empty() => self.le_meta(p[0], &p[1..]),
            _ => {}
        }
    }

    fn le_meta(&mut self, subevent: u8, p: &[u8]) {
        let u16_at = |i: usize| p.get(i..i + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        match subevent {
            le_event::ADVERTISING_REPORT if p.len() >= 11 && p[0] == 1 => {
                let len = usize::from(p[9]);
                let Some(data) = p.get(10..10 + len) else { return };
                let mut address = [0; 6];
                address.copy_from_slice(&p[3..9]);
                self.event(HostEvent::AdvReport {
                    kind: p[1],
                    address: Address::new(address, p[2] & 1 != 0),
                    rssi: p.get(10 + len).map_or(0, |&r| r as i8),
                    data: Buf::from_slice(data).unwrap_or_default(),
                });
            }
            le_event::CONNECTION_COMPLETE if p.len() == 18 => {
                if p[0] != 0 {
                    return self.event(HostEvent::ConnectFailed { status: p[0] });
                }
                let role = if p[3] == 0 { Role::Master } else { Role::Slave };
                let mut address = [0; 6];
                address.copy_from_slice(&p[5..11]);
                let peer = Address::new(address, p[4] & 1 != 0);
                let params = ConnParams {
                    interval: u16_at(11),
                    latency: u16_at(13),
                    timeout: u16_at(15),
                };
                let Some(i) = Self::slot(u16_at(1)) else { return };
                self.select(i);
                self.conns[i] = Some(Connection {
                    role,
                    params,
                    mtu: att::DEFAULT_MTU,
                    rx: Reassembler::new(),
                    gatt: Session::NEW,
                    indicating: false,
                    signal_id: 0,
                    peer,
                    pairing: None,
                    encrypted: false,
                    ltk: None,
                });
                self.server.reset();
                self.acl_credits = ACL_PACKETS;
                self.event(HostEvent::Connected {
                    conn: i as u16 + 1,
                    role,
                    peer,
                    params,
                });
            }
            le_event::LTK_REQUEST if p.len() == 12 && self.on(u16_at(0)) => {
                self.ltk_request(&p[2..10], u16_at(10));
            }
            le_event::CONNECTION_UPDATE_COMPLETE if p.len() == 9 && p[0] == 0 && self.on(u16_at(1)) => {
                let params = ConnParams {
                    interval: u16_at(3),
                    latency: u16_at(5),
                    timeout: u16_at(7),
                };
                if let Some(c) = self.conns[self.cur].as_mut() {
                    c.params = params;
                }
                let conn = self.handle();
                self.event(HostEvent::ConnParamsUpdated { conn, params });
            }
            _ => {}
        }
    }

    fn acl_in(&mut self, start: bool, data: &[u8]) {
        let Some(c) = self.conns[self.cur].as_mut() else { return };
        let Some((cid, payload)) = c.rx.push(start, data) else {
            return;
        };
        let mut frame = Buf::<{ l2cap::MAX_FRAME }>::new();
        frame.extend(payload);
        match cid {
            CID_ATT => self.att(frame.as_slice()),
            CID_SIGNALING => self.signaling(frame.as_slice()),
            CID_SMP => self.smp(frame.as_slice()),
            // Nothing else is open.
            _ => {}
        }
    }

    fn att(&mut self, pdu: &[u8]) {
        let Some(&opcode) = pdu.first() else { return };
        match opcode {
            op::HANDLE_VALUE_NTF | op::HANDLE_VALUE_IND if pdu.len() >= 3 => {
                let handle = u16::from_le_bytes([pdu[1], pdu[2]]);
                let data = Buf::from_slice(&pdu[3..]).unwrap_or_default();
                if opcode == op::HANDLE_VALUE_IND {
                    self.send(CID_ATT, &[op::HANDLE_VALUE_CFM]);
                    let conn = self.handle();
                    self.event(HostEvent::Indication { conn, handle, data });
                } else {
                    let conn = self.handle();
                    self.event(HostEvent::Notification { conn, handle, data });
                }
            }
            op::ERROR_RSP
            | op::EXCHANGE_MTU_RSP
            | op::FIND_INFORMATION_RSP
            | op::FIND_BY_TYPE_VALUE_RSP
            | op::READ_BY_TYPE_RSP
            | op::READ_RSP
            | op::WRITE_RSP => self.response(pdu),
            _ => {
                let (response, e) = self.server.request(pdu);
                if opcode == op::EXCHANGE_MTU_REQ
                    && let Some(c) = self.conns[self.cur].as_mut()
                {
                    c.mtu = self.server.mtu;
                    let (conn, mtu) = (self.cur as u16 + 1, c.mtu);
                    self.event(HostEvent::MtuExchanged { conn, mtu });
                }
                if let Some(r) = response {
                    self.send(CID_ATT, r.as_slice());
                }
                if let Some(e) = e {
                    if e == ServerEvent::Confirmed
                        && let Some(c) = self.conns[self.cur].as_mut()
                    {
                        c.indicating = false;
                    }
                    self.event(HostEvent::Server(e));
                }
            }
        }
    }

    fn signaling(&mut self, payload: &[u8]) {
        let Some((code, id, data)) = l2cap::parse_signal(payload) else {
            return;
        };
        let Some(c) = self.conns[self.cur] else { return };
        let u16_at = |i: usize| data.get(i..i + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
        match code {
            sig::CONNECTION_PARAMETER_UPDATE_REQUEST if c.role == Role::Master && data.len() == 8 => {
                // The longest interval asked for, which is still within what was asked.
                let params = ConnParams {
                    interval: u16_at(2),
                    latency: u16_at(4),
                    timeout: u16_at(6),
                };
                let accepted = params.is_valid() && u16_at(0) <= u16_at(2) && u16_at(0) >= 6;
                let result = if accepted { sig::ACCEPTED } else { sig::REJECTED };
                let s = l2cap::signal(sig::CONNECTION_PARAMETER_UPDATE_RESPONSE, id, &result.to_le_bytes());
                self.send(CID_SIGNALING, s.as_slice());
                let conn = self.handle();
                self.event(HostEvent::ConnParamsRequested { conn, params, accepted });
                if accepted {
                    self.update_connection(conn, params);
                }
            }
            sig::CONNECTION_PARAMETER_UPDATE_RESPONSE if c.role == Role::Slave && data.len() == 2 => {
                let accepted = u16_at(0) == sig::ACCEPTED;
                self.event(HostEvent::ConnParamsRequested {
                    conn: self.cur as u16 + 1,
                    params: c.params,
                    accepted,
                });
            }
            sig::COMMAND_REJECT => {}
            _ => {
                // Including an update request to a peripheral, which only a central takes: Vol 3 Part A 4.20.
                let s = l2cap::signal(sig::COMMAND_REJECT, id, &sig::NOT_UNDERSTOOD.to_le_bytes());
                self.send(CID_SIGNALING, s.as_slice());
            }
        }
    }
}

/// A key, most significant byte first, as HCI has it, least significant first; or the other way.
fn reversed(b: &[u8; 16]) -> [u8; 16] {
    let mut out = *b;
    out.reverse();
    out
}

/// The value handle of the CCCD in what descriptor discovery found, for a characteristic whose value is at `value`.
pub fn cccd_of(found: impl Iterator<Item = Found>, value: u16) -> Option<u16> {
    found
        .filter_map(|f| match f {
            Found::Descriptor {
                handle,
                uuid: Uuid::U16(att::uuid::CCCD),
            } if handle > value => Some(handle),
            _ => None,
        })
        .next()
}

/// A characteristic in what discovery found, by its UUID: its value handle and properties.
pub fn find_characteristic(mut found: impl Iterator<Item = Found>, uuid: Uuid) -> Option<(u16, u8)> {
    found.find_map(|f| match f {
        Found::Characteristic {
            value,
            properties,
            uuid: u,
            ..
        } if u == uuid => Some((value, properties)),
        _ => None,
    })
}

/// The properties a characteristic needs for a CCCD to be worth writing to.
pub const SUBSCRIBABLE: u8 = gatt::NOTIFY | gatt::INDICATE;

#[cfg(test)]
mod tests;
