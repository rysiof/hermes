//! Bluetooth Mesh, Zephyr's `subsys/bluetooth/mesh`: a node on the advertising bearer, as the Mesh Protocol 1.1
//! has it. No radio and no clock: what the bearer heard goes in with the time ([`Mesh::received`]), and what it's
//! to send comes out ([`Mesh::take_adv`]), each an advertisement's data to send as non-connectable advertising so
//! many times; [`Mesh::tick`] runs the timers, [`Mesh::deadline`] says when they next want it. See
//! docs/DESIGN.md §7.74.
//!
//! - [`crypto`]: s1, k1 to k4, AES-CCM, network privacy, against the specification's sample data.
//! - [`net`]: network PDUs, the message cache, relaying with TTL, and the replay protection list.
//! - [`transport`]: the lower and upper transport layers: segmentation and reassembly, acknowledgments, and the
//!   application and device keys' encryption.
//! - [`prov`] and [`pb_adv`]: provisioning over PB-ADV, as a device or a provisioner.
//! - [`access`]: the access layer, opcodes and models: the Configuration Server and Client, the Health Server, and
//!   the Generic OnOff Server and Client.
//!
//! Mesh's numbers are big-endian in its network, transport and provisioning PDUs, and little-endian in access
//! messages' parameters, as the specification has them.

pub mod access;
pub mod crypto;
pub mod net;
pub mod pb_adv;
pub mod prov;
pub mod transport;

#[cfg(test)]
mod tests;

use crate::bluetooth::{Buf, Queue};
use crypto::{Crypto, NetKeys};
use net::{Cache, NetPdu, Rpl};
use pb_adv::{Link, LinkEvent};
use prov::{Outcome, ProvCrypto, ProvData, Session};
use transport::{Key, Lower, Reassembly, Sending};

/// The AD types of mesh's advertising bearer, Mesh Protocol 3.3.1 and 5.2.1.
pub const AD_PB_ADV: u8 = 0x29;
pub const AD_MESSAGE: u8 = 0x2a;
pub const AD_BEACON: u8 = 0x2b;

/// An AD structure: its length, its type and its data, as an advertisement carries it.
pub type AdData = Buf<31>;

pub const UNASSIGNED: u16 = 0x0000;
pub const ALL_RELAYS: u16 = 0xfffe;
pub const ALL_NODES: u16 = 0xffff;

pub const fn is_unicast(addr: u16) -> bool {
    addr != UNASSIGNED && addr < 0x8000
}

pub const fn is_group(addr: u16) -> bool {
    addr >= 0xc000
}

/// The Default TTL, Zephyr's `BT_MESH_DEFAULT_TTL`.
pub const DEFAULT_TTL: u8 = 7;
/// How many entries the message cache keeps: Zephyr's `BT_MESH_MSG_CACHE_SIZE`.
pub const MSG_CACHE_SIZE: usize = 32;
/// How many sources the replay protection list keeps: Zephyr's `BT_MESH_CRPL`.
pub const CRPL: usize = 16;
/// How many application keys a node keeps.
pub const APP_KEYS: usize = 2;
/// How many models element 0 may have, each with this many keys bound and groups subscribed.
pub const MAX_MODELS: usize = 6;
pub const MODEL_KEYS: usize = 2;
pub const MODEL_GROUPS: usize = 2;
/// How many nodes a provisioner remembers the device keys of.
pub const MAX_NODES: usize = 4;
/// How many messages are put back together at once.
const REASSEMBLIES: usize = 2;
/// How long a reassembly may wait for its next segment, 3.5.3.4: Zephyr's SAR discard timeout's at least this.
const INCOMPLETE_MS: u32 = 10_000;
/// How many times a segmented message's unacknowledged segments are sent again to a unicast destination, and to a
/// group, where nothing acknowledges them: Zephyr's `BT_MESH_SAR_TX_UNICAST_RETRANS_COUNT` and `MULTICAST`'s.
const UNICAST_RETRANSMITS: u8 = 4;
const GROUP_RETRANSMITS: u8 = 2;
/// The advertising interval of everything sent, and how many times each network PDU goes: Zephyr's
/// `BT_MESH_NETWORK_TRANSMIT_COUNT` + 1 at `INTERVAL`, and a relay's `BT_MESH_RELAY_RETRANSMIT_*`.
pub const ADV_INTERVAL_MS: u16 = 20;
const NET_TRANSMITS: u8 = 3;
pub(crate) const RELAY_TRANSMITS: u8 = 3;
/// An unprovisioned device's beacon, every `BT_MESH_UNPROV_BEACON_INT`; a node's secure network beacon, every 10 s.
const UNPROV_BEACON_MS: u32 = 5_000;
const NET_BEACON_MS: u32 = 10_000;
/// How long a Generic OnOff Set's TID, source and destination mark it a retransmission, 3.3.1.2.2 of the Model
/// specification.
const TID_WINDOW_MS: u32 = 6_000;

/// Something to advertise: an advertisement's data, sent `transmits` times every `interval_ms`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Adv {
    pub data: AdData,
    pub transmits: u8,
    pub interval_ms: u16,
}

/// How a node's made: what it is, and the cryptography it's done with.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub crypto: Option<ProvCrypto>,
    /// Composition data page 0's company, product and version.
    pub cid: u16,
    pub pid: u16,
    pub vid: u16,
    /// Element 0's SIG models, [`access::model`]'s, the Configuration Server among them.
    pub models: &'static [u16],
    /// Whether it can relay, Zephyr's `BT_MESH_RELAY`, and does from the start.
    pub relay: bool,
    /// A static OOB value, if it has one, for provisioning's authentication.
    pub static_oob: Option<[u8; 16]>,
}

impl core::fmt::Debug for ProvCrypto {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("ProvCrypto")
    }
}

/// What happened, for the application.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// This node's been provisioned: its address.
    Provisioned { address: u16 },
    /// Provisioning stopped, this end or the other failing it, or the link closing, with Provisioning Failed's
    /// error or [`pb_adv::close`]'s reason.
    ProvisioningFailed { reason: u8 },
    /// A provisioner heard a device that isn't provisioned.
    UnprovisionedBeacon { uuid: [u8; 16] },
    /// A provisioner provisioned a node.
    NodeAdded { address: u16, elements: u8 },
    /// A Configuration Client's answer: the status message's opcode, its status and its source.
    ConfigStatus { src: u16, opcode: u16, status: u8 },
    /// A Generic OnOff Server was set, by whom, to what.
    OnOffSet { src: u16, on: bool },
    /// A Generic OnOff Client heard a status.
    OnOffStatus { src: u16, on: bool },
    /// A Health Server's attention timer was set.
    Attention { seconds: u8 },
    /// A segmented message to a unicast address was acknowledged, or given up on.
    Sent { dst: u16, ok: bool },
    /// The node was reset by its Configuration Server, and is unprovisioned again.
    Reset,
}

/// What the network layer was asked to send an access message with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SendKey {
    /// This node's own device key: what a Configuration Server answers with.
    Device,
    /// A node's device key, which a provisioner's Configuration Client configures it with.
    NodeDevice(u16),
    /// The application key at this index.
    App(u16),
}

/// How a message to a model came: under which key, from and to whom.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ctx {
    pub src: u16,
    pub dst: u16,
    pub key: SendKey,
    pub ttl: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AppKey {
    pub index: u16,
    pub key: [u8; 16],
    pub aid: u8,
}

/// A model's bindings, subscriptions and publication.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ModelState {
    pub keys: [Option<u16>; MODEL_KEYS],
    pub groups: [u16; MODEL_GROUPS],
    pub publish: Option<Publish>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Publish {
    pub address: u16,
    pub app_index: u16,
    pub ttl: u8,
    pub period: u8,
    pub retransmit: u8,
}

/// A node a provisioner made: its address, device key and elements.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Node {
    pub address: u16,
    pub dev_key: [u8; 16],
    pub elements: u8,
}

/// A node on the mesh.
pub struct Mesh {
    pub(crate) config: Config,
    uuid: [u8; 16],
    now_ms: u32,
    /// Unprovisioned and beaconing, as Zephyr's `bt_mesh_prov_enable(BT_MESH_PROV_ADV)`.
    prov_enabled: bool,
    next_unprov_beacon_ms: u32,
    link: Link,
    session: Session,
    pub(crate) provisioned: bool,
    pub(crate) net: NetKeys,
    pub(crate) net_index: u16,
    pub(crate) iv_index: u32,
    pub(crate) address: u16,
    pub(crate) dev_key: [u8; 16],
    seq: u32,
    pub(crate) app_keys: [Option<AppKey>; APP_KEYS],
    pub(crate) default_ttl: u8,
    pub(crate) relay: bool,
    pub(crate) beacon: bool,
    next_net_beacon_ms: u32,
    pub(crate) models: [ModelState; MAX_MODELS],
    cache: Cache<MSG_CACHE_SIZE>,
    rpl: Rpl<CRPL>,
    rx: [Option<Reassembly>; REASSEMBLIES],
    tx: Option<Sending>,
    out: Queue<Adv, 16>,
    events: Queue<Event, 16>,
    /// A provisioner's: the nodes it's provisioned, the next address it gives, and the network it gives them.
    pub(crate) nodes: [Option<Node>; MAX_NODES],
    next_address: u16,
    pub(crate) onoff: bool,
    pub(crate) onoff_last: Option<(u16, u16, u8, u32)>,
    pub(crate) attention: u8,
    pub(crate) health_period: u8,
    /// The last Composition Data Status a Configuration Client heard: its source and its page's data.
    pub(crate) composition: Option<(u16, Buf<64>)>,
}

impl core::fmt::Debug for Mesh {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "Mesh {{ provisioned: {}, address: {:#06x}, seq: {} }}",
            self.provisioned, self.address, self.seq
        )
    }
}

fn due(now: u32, at: u32) -> bool {
    now.wrapping_sub(at) as i32 >= 0
}

fn sooner(a: Option<u32>, b: Option<u32>, now: u32) -> Option<u32> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a.wrapping_sub(now) as i32 <= b.wrapping_sub(now) as i32 {
            a
        } else {
            b
        }),
        (a, None) => a,
        (None, b) => b,
    }
}

impl Mesh {
    /// A node that isn't provisioned, made as `config` says: in a static, as it's a few KiB.
    pub const fn new(config: Config) -> Self {
        Self {
            config,
            uuid: [0; 16],
            now_ms: 0,
            prov_enabled: false,
            next_unprov_beacon_ms: 0,
            link: Link::IDLE,
            session: Session::IDLE,
            provisioned: false,
            net: NetKeys::NONE,
            net_index: 0,
            iv_index: 0,
            address: UNASSIGNED,
            dev_key: [0; 16],
            seq: 0,
            app_keys: [None; APP_KEYS],
            default_ttl: DEFAULT_TTL,
            relay: config.relay,
            beacon: true,
            next_net_beacon_ms: 0,
            models: [ModelState {
                keys: [None; MODEL_KEYS],
                groups: [0; MODEL_GROUPS],
                publish: None,
            }; MAX_MODELS],
            cache: Cache::new(),
            rpl: Rpl::new(),
            rx: [None; REASSEMBLIES],
            tx: None,
            out: Queue::new(),
            events: Queue::new(),
            nodes: [None; MAX_NODES],
            next_address: 2,
            onoff: false,
            onoff_last: None,
            attention: 0,
            health_period: 0,
            composition: None,
        }
    }

    /// Makes it as `config` says, which is what a node made in a static before it knew its models needs.
    pub fn set_config(&mut self, config: Config) {
        self.config = config;
        self.relay = config.relay;
    }

    fn crypto(&self) -> Option<ProvCrypto> {
        self.config.crypto
    }

    fn c(&self) -> Option<Crypto> {
        self.config.crypto.map(|c| c.mesh)
    }

    pub fn uuid(&self) -> [u8; 16] {
        self.uuid
    }

    pub fn is_provisioned(&self) -> bool {
        self.provisioned
    }

    pub fn address(&self) -> u16 {
        self.address
    }

    pub fn iv_index(&self) -> u32 {
        self.iv_index
    }

    pub fn seq(&self) -> u32 {
        self.seq
    }

    pub fn onoff(&self) -> bool {
        self.onoff
    }

    pub fn relay_enabled(&self) -> bool {
        self.relay
    }

    pub fn set_relay(&mut self, on: bool) {
        self.relay = on && self.config.relay;
    }

    pub fn app_key(&self, index: u16) -> Option<AppKey> {
        self.app_keys.iter().flatten().find(|k| k.index == index).copied()
    }

    pub fn model(&self, id: u16) -> Option<&ModelState> {
        let i = self.config.models.iter().position(|&m| m == id)?;
        self.models.get(i)
    }

    pub(crate) fn model_mut(&mut self, id: u16) -> Option<&mut ModelState> {
        let i = self.config.models.iter().position(|&m| m == id)?;
        self.models.get_mut(i)
    }

    pub fn node(&self, address: u16) -> Option<Node> {
        self.nodes.iter().flatten().find(|n| n.address == address).copied()
    }

    /// The last Composition Data Status a Configuration Client heard.
    pub fn composition(&self) -> Option<(u16, &[u8])> {
        self.composition.as_ref().map(|(s, b)| (*s, b.as_slice()))
    }

    /// The next advertisement to send, and how.
    pub fn take_adv(&mut self) -> Option<Adv> {
        self.out.pop()
    }

    pub fn take_event(&mut self) -> Option<Event> {
        self.events.pop()
    }

    pub(crate) fn event(&mut self, e: Event) {
        if self.events.is_full() {
            self.events.pop();
        }
        let _ = self.events.push(e);
    }

    fn queue(&mut self, data: AdData, transmits: u8) {
        // A full queue loses it, as a busy bearer would: what matters is sent again.
        let _ = self.out.push(Adv {
            data,
            transmits,
            interval_ms: ADV_INTERVAL_MS,
        });
    }

    /// Sends unprovisioned device beacons and takes a Link Open to this UUID, Zephyr's `bt_mesh_prov_enable`.
    pub fn prov_enable(&mut self, uuid: [u8; 16], now_ms: u32) {
        self.uuid = uuid;
        self.now_ms = now_ms;
        if !self.provisioned {
            self.prov_enabled = true;
            self.next_unprov_beacon_ms = now_ms;
            self.tick(now_ms);
        }
    }

    /// Provisions this node by its own hand, as Zephyr's `bt_mesh_provision`: what a provisioner does to itself.
    pub fn provision(&mut self, data: ProvData, dev_key: [u8; 16], now_ms: u32) -> bool {
        let Some(c) = self.c() else { return false };
        if self.provisioned || !is_unicast(data.address) {
            return false;
        }
        self.now_ms = now_ms;
        self.net = NetKeys::derive(&c, &data.net_key);
        self.net_index = data.key_index;
        self.iv_index = data.iv_index;
        self.address = data.address;
        self.dev_key = dev_key;
        self.seq = 0;
        self.provisioned = true;
        self.prov_enabled = false;
        self.next_net_beacon_ms = now_ms;
        self.cache = Cache::new();
        self.rpl.clear();
        self.next_address = data.address.saturating_add(1);
        true
    }

    /// Forgets the network and keys, and is a device to provision again, as Zephyr's `bt_mesh_reset`.
    /// Field by field, in place, as it runs deep in the host's thread, which a whole node made anew on its stack
    /// would take some 4 KiB of; what's queued to send stays, a Config Node Reset's status among it.
    pub fn reset(&mut self) {
        self.prov_enabled = false;
        self.link = Link::IDLE;
        self.session = Session::IDLE;
        self.provisioned = false;
        self.net = NetKeys::NONE;
        self.net_index = 0;
        self.iv_index = 0;
        self.address = UNASSIGNED;
        self.dev_key = [0; 16];
        self.seq = 0;
        self.app_keys = [None; APP_KEYS];
        self.default_ttl = DEFAULT_TTL;
        self.relay = self.config.relay;
        self.beacon = true;
        for m in self.models.iter_mut() {
            *m = ModelState::default();
        }
        self.cache = Cache::new();
        self.rpl.clear();
        self.rx = [None; REASSEMBLIES];
        self.tx = None;
        self.nodes = [None; MAX_NODES];
        self.next_address = 2;
        self.onoff = false;
        self.onoff_last = None;
        self.attention = 0;
        self.health_period = 0;
        self.composition = None;
    }

    /// Adds an application key, as a Configuration Server's AppKey Add does: a status code.
    pub fn app_key_add(&mut self, net_index: u16, index: u16, key: [u8; 16]) -> u8 {
        let Some(c) = self.c() else {
            return access::status::UNSPECIFIED;
        };
        if net_index != self.net_index {
            return access::status::INVALID_NETKEY_INDEX;
        }
        if let Some(k) = self.app_key(index) {
            return if k.key == key {
                access::status::SUCCESS
            } else {
                access::status::KEY_INDEX_ALREADY_STORED
            };
        }
        let Some(slot) = self.app_keys.iter_mut().find(|k| k.is_none()) else {
            return access::status::INSUFFICIENT_RESOURCES;
        };
        *slot = Some(AppKey {
            index,
            key,
            aid: c.k4(&key),
        });
        access::status::SUCCESS
    }

    /// Binds a model to an application key, as a Configuration Server's Model App Bind does: a status code.
    pub fn bind(&mut self, model: u16, app_index: u16) -> u8 {
        if self.app_key(app_index).is_none() {
            return access::status::INVALID_APPKEY_INDEX;
        }
        if matches!(model, access::model::CFG_SRV | access::model::CFG_CLI) {
            return access::status::CANNOT_BIND;
        }
        let Some(m) = self.model_mut(model) else {
            return access::status::INVALID_MODEL;
        };
        if m.keys.contains(&Some(app_index)) {
            return access::status::SUCCESS;
        }
        let Some(slot) = m.keys.iter_mut().find(|k| k.is_none()) else {
            return access::status::INSUFFICIENT_RESOURCES;
        };
        *slot = Some(app_index);
        access::status::SUCCESS
    }

    /// Subscribes a model to a group address: a status code.
    pub fn subscribe(&mut self, model: u16, group: u16) -> u8 {
        if !is_group(group) || group == ALL_NODES {
            return access::status::INVALID_ADDRESS;
        }
        let Some(m) = self.model_mut(model) else {
            return access::status::INVALID_MODEL;
        };
        if m.groups.contains(&group) {
            return access::status::SUCCESS;
        }
        let Some(slot) = m.groups.iter_mut().find(|g| **g == 0) else {
            return access::status::INSUFFICIENT_RESOURCES;
        };
        *slot = group;
        access::status::SUCCESS
    }

    /// When [`Mesh::tick`] next has something to do.
    pub fn deadline(&self) -> Option<u32> {
        let now = self.now_ms;
        let mut d = self.link.deadline();
        if self.prov_enabled && !self.provisioned && self.link.is_idle() {
            d = sooner(d, Some(self.next_unprov_beacon_ms), now);
        }
        if self.provisioned && self.beacon {
            d = sooner(d, Some(self.next_net_beacon_ms), now);
        }
        for r in self.rx.iter().flatten() {
            d = sooner(d, Some(r.expires_ms), now);
            d = sooner(d, r.ack_ms, now);
        }
        if let Some(t) = &self.tx {
            d = sooner(d, Some(t.next_ms), now);
        }
        d
    }

    /// Runs whatever timers are due.
    pub fn tick(&mut self, now_ms: u32) {
        self.now_ms = now_ms;
        if self.prov_enabled && !self.provisioned && self.link.is_idle() && due(now_ms, self.next_unprov_beacon_ms) {
            self.unprov_beacon();
            self.next_unprov_beacon_ms = now_ms.wrapping_add(UNPROV_BEACON_MS);
        }
        if self.provisioned && self.beacon && due(now_ms, self.next_net_beacon_ms) {
            self.net_beacon();
            self.next_net_beacon_ms = now_ms.wrapping_add(NET_BEACON_MS);
        }
        self.link.tick(now_ms);
        self.link_events();
        self.flush_link();
        self.sar_tick(now_ms);
    }

    // Beacons, 3.10.

    fn unprov_beacon(&mut self) {
        let mut b = AdData::new();
        b.push(1 + 1 + 16 + 2);
        b.push(AD_BEACON);
        b.push(0x00);
        b.extend(&self.uuid);
        // No OOB information.
        b.extend(&[0, 0]);
        self.queue(b, 1);
    }

    fn net_beacon(&mut self) {
        let Some(c) = self.c() else { return };
        let auth = crypto::beacon_auth(&c, &self.net, 0, self.iv_index);
        let mut b = AdData::new();
        b.push(1 + 22);
        b.push(AD_BEACON);
        b.push(0x01);
        b.push(0);
        b.extend(&self.net.network_id);
        b.extend(&self.iv_index.to_be_bytes());
        b.extend(&auth);
        self.queue(b, 1);
    }

    // What the bearer heard.

    /// An advertisement's data, every AD structure in it, heard at `now_ms`: what a scanner reported of a
    /// non-connectable advertiser.
    pub fn received(&mut self, data: &[u8], now_ms: u32) {
        self.now_ms = now_ms;
        let mut rest = data;
        while let Some((&len, tail)) = rest.split_first() {
            let len = usize::from(len);
            if len == 0 || len > tail.len() {
                break;
            }
            let (ad, next) = tail.split_at(len);
            rest = next;
            match ad[0] {
                AD_MESSAGE if self.provisioned => self.net_received(&ad[1..]),
                AD_BEACON => self.beacon_received(&ad[1..]),
                AD_PB_ADV => {
                    let own = (self.prov_enabled && !self.provisioned).then_some(self.uuid);
                    self.link.received(&ad[1..], own.as_ref(), now_ms);
                    self.link_events();
                    self.flush_link();
                }
                _ => {}
            }
        }
    }

    fn beacon_received(&mut self, b: &[u8]) {
        // A provisioner hears devices; a secure network beacon is checked and, as there's no IV Update here, only
        // the IV index it's already at is taken: nothing more's done with it.
        if b.len() >= 19 && b[0] == 0x00 && self.provisioned && self.link.is_idle() {
            let mut uuid = [0u8; 16];
            uuid.copy_from_slice(&b[1..17]);
            self.event(Event::UnprovisionedBeacon { uuid });
        }
    }

    // Provisioning.

    fn flush_link(&mut self) {
        while let Some(ad) = self.link.take() {
            self.queue(ad, 2);
        }
    }

    /// Hands the link's news to the session, and the session's PDUs to the link.
    fn link_events(&mut self) {
        let Some(c) = self.crypto() else { return };
        while let Some(e) = self.link.take_event() {
            match e {
                LinkEvent::Opened if !self.session.is_active() && !self.link_is_provisioner() => {
                    let caps = prov::capabilities(1, self.config.static_oob.is_some());
                    self.session = Session::device(caps, self.config.static_oob.unwrap_or([0; 16]));
                }
                LinkEvent::Opened => {}
                LinkEvent::Pdu(p) => {
                    let outcome = self.session.received(&c, p.as_slice());
                    self.prov_outcome(outcome);
                }
                LinkEvent::Closed(reason) => {
                    if self.session.is_active() {
                        self.session = Session::IDLE;
                        self.event(Event::ProvisioningFailed { reason });
                    }
                }
            }
        }
        // The session's PDUs, one transaction at a time.
        if !self.link.busy()
            && self.link.is_open()
            && let Some(p) = self.session.take()
        {
            let now = self.now_ms;
            self.link.send(p.as_slice(), now);
        }
    }

    fn link_is_provisioner(&self) -> bool {
        self.provisioned
    }

    fn prov_outcome(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Continue => {}
            Outcome::Provisioned { data, dev_key } => {
                let now = self.now_ms;
                if self.provision(data, dev_key, now) {
                    self.event(Event::Provisioned { address: data.address });
                } else {
                    self.event(Event::ProvisioningFailed {
                        reason: prov::error::UNEXPECTED_ERROR,
                    });
                }
            }
            Outcome::Complete { dev_key, elements } => {
                let address = self.next_address;
                if let Some(slot) = self.nodes.iter_mut().find(|n| n.is_none()) {
                    *slot = Some(Node {
                        address,
                        dev_key,
                        elements,
                    });
                }
                self.next_address = address.saturating_add(u16::from(elements.max(1)));
                self.link.close(pb_adv::close::SUCCESS);
                self.event(Event::NodeAdded { address, elements });
            }
            Outcome::Failed(reason) => {
                if self.link_is_provisioner() {
                    self.link.close(pb_adv::close::FAIL);
                }
                self.event(Event::ProvisioningFailed { reason });
            }
        }
    }

    /// A provisioner provisions the device with `uuid` over PB-ADV, giving it the next free address, as Zephyr's
    /// `bt_mesh_provision_adv`. False if this isn't provisioned itself, a link's already open, or there's no room
    /// for another node.
    pub fn provision_adv(&mut self, uuid: [u8; 16], link_id: u32, now_ms: u32) -> bool {
        if !self.provisioned
            || !self.link.is_idle()
            || self.nodes.iter().all(|n| n.is_some())
            || !is_unicast(self.next_address)
        {
            return false;
        }
        self.now_ms = now_ms;
        let data = ProvData {
            net_key: self.net.key,
            key_index: self.net_index,
            flags: 0,
            iv_index: self.iv_index,
            address: self.next_address,
        };
        self.session = Session::provisioner(data, 0, self.config.static_oob);
        self.link.open(link_id, uuid, now_ms);
        self.flush_link();
        true
    }

    // The network layer, 3.4.

    fn next_seq(&mut self) -> Option<u32> {
        if self.seq > net::SEQ_MAX {
            // Out of sequence numbers, which only an IV Update would give more of.
            return None;
        }
        let s = self.seq;
        self.seq += 1;
        Some(s)
    }

    fn net_send(&mut self, ctl: bool, ttl: u8, dst: u16, transport: &[u8], transmits: u8) -> bool {
        let Some(c) = self.c() else { return false };
        let Some(seq) = self.next_seq() else { return false };
        let Some(transport) = Buf::from_slice(transport) else {
            return false;
        };
        let pdu = NetPdu {
            ctl,
            ttl,
            seq,
            src: self.address,
            dst,
            transport,
        };
        let Some(raw) = net::encode(&c, &self.net, self.iv_index, &pdu) else {
            return false;
        };
        // What this node sends, it's seen: heard back from a relay, it's dropped.
        self.cache.check_and_add(self.address, seq);
        let mut ad = AdData::new();
        ad.push(1 + raw.as_slice().len() as u8);
        ad.push(AD_MESSAGE);
        ad.extend(raw.as_slice());
        self.queue(ad, transmits);
        true
    }

    /// Whether a destination is this node's: its element's address, a group one of its models is subscribed to,
    /// or a fixed group it's in, 3.4.2.4.
    fn is_ours(&self, dst: u16) -> bool {
        dst == self.address
            || dst == ALL_NODES
            || (dst == ALL_RELAYS && self.relay)
            || self.models.iter().any(|m| m.groups.contains(&dst))
    }

    fn net_received(&mut self, raw: &[u8]) {
        let Some(c) = self.c() else { return };
        let Some((pdu, iv)) = net::decode(&c, &self.net, self.iv_index, raw) else {
            return;
        };
        if self.cache.check_and_add(pdu.src, pdu.seq) {
            return;
        }
        if pdu.src == self.address {
            return;
        }
        // Relaying, 3.4.6.3: with the relay feature on, TTL 2 or more, and not to this node alone; TTL one less.
        // Decided before the node takes the PDU, which may be a Config Node Reset that leaves it with no network.
        let relay = self.relay && pdu.ttl >= 2 && pdu.dst != self.address;
        if self.is_ours(pdu.dst) {
            self.lower_received(&pdu, iv);
        }
        if relay {
            let relayed = NetPdu {
                ttl: pdu.ttl - 1,
                ..pdu
            };
            if let Some(out) = net::encode(&c, &self.net, iv, &relayed) {
                let mut ad = AdData::new();
                ad.push(1 + out.as_slice().len() as u8);
                ad.push(AD_MESSAGE);
                ad.extend(out.as_slice());
                self.queue(ad, RELAY_TRANSMITS);
            }
        }
    }

    // The lower transport layer, 3.5.

    fn lower_received(&mut self, pdu: &NetPdu, iv: u32) {
        let Some(lower) = Lower::parse(pdu.ctl, pdu.transport.as_slice()) else {
            return;
        };
        // Replay protection, 3.9.8: a message no newer than the last taken from its source is dropped; the list's
        // moved on only once the message has been, its TransMIC checked.
        if !self.rpl.check(pdu.src, iv, pdu.seq) {
            return;
        }
        match lower {
            Lower::Access { akf, aid, upper } => {
                if self.upper_received(akf, aid, false, pdu.seq, pdu.src, pdu.dst, iv, pdu.ttl, upper) {
                    self.rpl.update(pdu.src, iv, pdu.seq, None);
                }
            }
            Lower::Segment {
                akf,
                aid,
                szmic,
                seq_zero,
                seg_o,
                seg_n,
                data,
            } => self.segment_received(pdu, iv, akf, aid, szmic, seq_zero, seg_o, seg_n, data),
            Lower::Ack { seq_zero, block, .. } => {
                // Only an acknowledgment of what's being sent moves the list on: control messages have no
                // TransMIC, and another would let anyone with the network key move a source past its own.
                if self.ack_received(pdu.src, seq_zero, block) {
                    self.rpl.update(pdu.src, iv, pdu.seq, None);
                }
            }
            Lower::Control { .. } => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn segment_received(
        &mut self,
        pdu: &NetPdu,
        iv: u32,
        akf: bool,
        aid: u8,
        szmic: bool,
        seq_zero: u16,
        seg_o: u8,
        seg_n: u8,
        data: &[u8],
    ) {
        let now = self.now_ms;
        let seq_auth = transport::seq_auth(pdu.seq, seq_zero);
        let unicast = is_unicast(pdu.dst);
        // A segmented message no newer than the last taken from its source, 3.5.3.4: the last itself again, its
        // acknowledgment lost, is acknowledged again; anything older is dropped.
        if let Some(last) = self.rpl.last_seg(pdu.src, iv)
            && seq_auth <= last
        {
            if seq_auth == last && unicast {
                self.send_ack(pdu.src, seq_zero, Reassembly::all(seg_n));
            }
            return;
        }
        if usize::from(seg_n) >= transport::MAX_SEGMENTS {
            // Too long to take: a BlockAck of none says so, 3.5.3.4.
            if unicast {
                self.send_ack(pdu.src, seq_zero, 0);
            }
            return;
        }
        // Every segment but the last is 12 bytes, and the last no more.
        let last = seg_o == seg_n;
        if data.is_empty() || data.len() > transport::SEGMENT_LEN || (!last && data.len() != transport::SEGMENT_LEN) {
            return;
        }
        let slot = match self
            .rx
            .iter()
            .position(|r| r.is_some_and(|r| r.src == pdu.src && r.seq_auth == seq_auth))
        {
            Some(i) => i,
            None => {
                // An older message from the same source is given up for this one, and a segment of an older one
                // than that's being put together is dropped; otherwise a free slot, or none.
                let same = self.rx.iter().position(|r| r.is_some_and(|r| r.src == pdu.src));
                if let Some(i) = same
                    && self.rx[i].is_some_and(|r| r.seq_auth > seq_auth)
                {
                    return;
                }
                let i = same.or_else(|| self.rx.iter().position(|r| r.is_none()));
                let Some(i) = i else { return };
                self.rx[i] = Some(Reassembly {
                    src: pdu.src,
                    dst: pdu.dst,
                    iv_index: iv,
                    seq_auth,
                    seg_n,
                    akf,
                    aid,
                    szmic,
                    ttl: pdu.ttl,
                    received: 0,
                    last_seq: pdu.seq,
                    data: [0; transport::MAX_UPPER],
                    len: 0,
                    expires_ms: now,
                    ack_ms: None,
                });
                i
            }
        };
        let Some(r) = self.rx[slot].as_mut() else { return };
        if r.seg_n != seg_n || r.akf != akf || r.aid != aid || r.szmic != szmic {
            return;
        }
        let at = usize::from(seg_o) * transport::SEGMENT_LEN;
        r.data[at..at + data.len()].copy_from_slice(data);
        if last {
            r.len = at + data.len();
        }
        r.received |= 1 << seg_o;
        r.last_seq = r.last_seq.max(pdu.seq);
        r.expires_ms = now.wrapping_add(INCOMPLETE_MS);
        if unicast && r.ack_ms.is_none() {
            // The acknowledgment timer, 3.5.3.4: 150 ms and 50 ms a hop.
            r.ack_ms = Some(now.wrapping_add(150 + 50 * u32::from(pdu.ttl)));
        }
        if !r.complete() {
            return;
        }
        let r = *r;
        self.rx[slot] = None;
        if unicast {
            self.send_ack(r.src, seq_zero, r.received);
        }
        let taken = self.upper_received(
            r.akf,
            r.aid,
            r.szmic,
            r.seq_auth,
            r.src,
            r.dst,
            r.iv_index,
            r.ttl,
            &r.data[..r.len],
        );
        if taken {
            self.rpl.update(r.src, r.iv_index, r.last_seq, Some(r.seq_auth));
        }
    }

    fn send_ack(&mut self, dst: u16, seq_zero: u16, block: u32) {
        let ack = transport::ack(seq_zero, block);
        let ttl = self.default_ttl;
        self.net_send(true, ttl, dst, ack.as_slice(), NET_TRANSMITS);
    }

    fn ack_received(&mut self, src: u16, seq_zero: u16, block: u32) -> bool {
        let Some(t) = self.tx.as_mut() else { return false };
        if t.dst != src || t.seq_zero != seq_zero {
            return false;
        }
        if block == 0 {
            // The receiver's refused it.
            let dst = t.dst;
            self.tx = None;
            self.event(Event::Sent { dst, ok: false });
            return true;
        }
        t.acked |= block & Reassembly::all(t.seg_n());
        if t.acked == Reassembly::all(t.seg_n()) {
            let dst = t.dst;
            self.tx = None;
            self.event(Event::Sent { dst, ok: true });
        }
        true
    }

    /// Acknowledgments due, reassemblies given up on, and segments sent again.
    fn sar_tick(&mut self, now: u32) {
        for i in 0..REASSEMBLIES {
            let Some(r) = self.rx[i] else { continue };
            if due(now, r.expires_ms) {
                self.rx[i] = None;
                continue;
            }
            if let Some(at) = r.ack_ms
                && due(now, at)
            {
                if let Some(r) = self.rx[i].as_mut() {
                    r.ack_ms = Some(now.wrapping_add(150 + 50 * u32::from(r.ttl)));
                }
                self.send_ack(r.src, (r.seq_auth & 0x1fff) as u16, r.received);
            }
        }
        let Some(t) = self.tx else { return };
        if !due(now, t.next_ms) {
            return;
        }
        if t.retransmits == 0 {
            self.tx = None;
            if is_unicast(t.dst) {
                self.event(Event::Sent { dst: t.dst, ok: false });
            }
            return;
        }
        self.send_segments(now);
    }

    /// Sends the unacknowledged segments of what's being sent, each with a SEQ of its own.
    fn send_segments(&mut self, now: u32) {
        let Some(t) = self.tx else { return };
        for seg_o in 0..=t.seg_n() {
            if t.acked & (1 << seg_o) != 0 {
                continue;
            }
            let s = transport::segment(t.akf, t.aid, t.seq_zero, seg_o, t.upper.as_slice());
            self.net_send(false, t.ttl, t.dst, s.as_slice(), NET_TRANSMITS);
        }
        if let Some(t) = self.tx.as_mut() {
            t.retransmits -= 1;
            // The segment transmission timer, 3.5.3.3: 200 ms and 50 ms a hop, after the segments have gone.
            let airtime = u32::from(t.seg_n() + 1) * u32::from(NET_TRANSMITS) * (u32::from(ADV_INTERVAL_MS) + 10);
            t.next_ms = now.wrapping_add(airtime + 200 + 50 * u32::from(t.ttl));
        }
    }

    // The upper transport layer, 3.6.

    /// The key a message's under, by what it says, AKF and AID, trying each that fits.
    #[allow(clippy::too_many_arguments)]
    fn upper_received(
        &mut self,
        akf: bool,
        aid: u8,
        szmic: bool,
        seq: u32,
        src: u16,
        dst: u16,
        iv: u32,
        ttl: u8,
        upper: &[u8],
    ) -> bool {
        let Some(c) = self.c() else { return false };
        if akf {
            let keys = self.app_keys;
            for k in keys.iter().flatten() {
                if k.aid != aid {
                    continue;
                }
                let key = Key::App { key: k.key, aid: k.aid };
                if let Some(p) = transport::open(&c, &key, szmic, seq, src, dst, iv, upper) {
                    let ctx = Ctx {
                        src,
                        dst,
                        key: SendKey::App(k.index),
                        ttl,
                    };
                    self.access_received(&ctx, p.as_slice());
                    return true;
                }
            }
            return false;
        }
        // A device key: this node's own, for a message to it, or a node's that a provisioner made, from it.
        let mut keys = [(SendKey::Device, self.dev_key); 1 + MAX_NODES];
        let mut n = 1;
        if let Some(node) = self.node(src) {
            keys[1] = (SendKey::NodeDevice(src), node.dev_key);
            n = 2;
        }
        for &(which, k) in &keys[..n] {
            if let Some(p) = transport::open(&c, &Key::Device(k), szmic, seq, src, dst, iv, upper) {
                let ctx = Ctx {
                    src,
                    dst,
                    key: which,
                    ttl,
                };
                self.access_received(&ctx, p.as_slice());
                return true;
            }
        }
        false
    }

    /// Sends an access message from element 0: unsegmented if it fits, or segmented, which one at a time is. False
    /// if it can't be sent: no such key, too long, or a segmented message still going.
    pub fn send_access(&mut self, dst: u16, key: SendKey, ttl: Option<u8>, payload: &[u8]) -> bool {
        let Some(c) = self.c() else { return false };
        if !self.provisioned || dst == UNASSIGNED {
            return false;
        }
        let key = match key {
            SendKey::Device => Key::Device(self.dev_key),
            SendKey::NodeDevice(a) => match self.node(a) {
                Some(n) => Key::Device(n.dev_key),
                None => return false,
            },
            SendKey::App(i) => match self.app_key(i) {
                Some(k) => Key::App { key: k.key, aid: k.aid },
                None => return false,
            },
        };
        let ttl = ttl.unwrap_or(self.default_ttl);
        let seq = self.seq;
        let Some(upper) = transport::seal(&c, &key, seq, self.address, dst, self.iv_index, payload) else {
            return false;
        };
        if upper.as_slice().len() <= transport::MAX_UNSEGMENTED {
            let Some(lower) = transport::unsegmented(key.akf(), key.aid(), upper.as_slice()) else {
                return false;
            };
            return self.net_send(false, ttl, dst, lower.as_slice(), NET_TRANSMITS);
        }
        if self.tx.is_some() {
            return false;
        }
        self.tx = Some(Sending {
            dst,
            ttl,
            akf: key.akf(),
            aid: key.aid(),
            seq_zero: (seq & 0x1fff) as u16,
            upper,
            acked: 0,
            retransmits: if is_unicast(dst) {
                UNICAST_RETRANSMITS
            } else {
                GROUP_RETRANSMITS
            },
            next_ms: self.now_ms,
        });
        // The first segment's SEQ is the one the upper transport PDU was sealed with.
        let now = self.now_ms;
        self.send_segments(now);
        true
    }

    /// Whether a segmented message is still being sent.
    pub fn sending(&self) -> bool {
        self.tx.is_some()
    }
}
