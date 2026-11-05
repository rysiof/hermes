//! A native subset of Thread on the 802.15.4 interface: `hermes_kcore::net::thread`'s MLE, run in the
//! link's own thread, as Zephyr's L2 for OpenThread runs OpenThread below the IPv6 stack. MLE's messages
//! never reach the stack: the link takes UDP to port 19788 for itself, and sends MLE's answers itself.
//! This isn't OpenThread: see `hermes_kcore::net::thread` for what's here and what isn't, and DESIGN.md
//! §7.50.
//!
//! ```ignore
//! hermes::net::ieee802154::start()?;
//! hermes::net::thread_native::start_child(dataset)?;
//! let rloc16 = hermes::net::thread_native::wait_attached(Timeout::from_millis(10_000))?;
//! // UDP to the leader's routing locator, on the mesh-local prefix, compressed by context 0.
//! ```

use super::ieee802154::{self, Work};
use crate::sync::Semaphore;
use crate::time::{self, Timeout};
use core::net::{IpAddr, Ipv6Addr};
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::ieee802154::Radio;
use hermes_kcore::net::thread::{self as mle_core, Crypto, Event, Node, mle};
pub use hermes_kcore::net::thread::{Dataset, Role};
use hermes_kcore::net::wire::{Udp, write_ipv6, write_udp};

/// How many children a leader takes.
const CHILDREN: usize = 4;
const HOP_LIMIT: u8 = 255;

/// The kernel's crypto: RustCrypto's HMAC and AES, through `hermes_crypto`.
struct Soft;

impl Crypto for Soft {
    fn hmac_sha256(&self, key: &[u8], data: &[u8]) -> [u8; 32] {
        hermes_crypto::hmac::hmac_sha256(key, data)
    }

    fn ccm_seal(&self, key: &[u8; 16], nonce: &[u8; 13], aad: &[u8], data: &mut [u8], tag: &mut [u8; 4]) {
        hermes_crypto::ccm::Aes128Ccm::new(key).seal(nonce, aad, data, tag);
    }

    fn ccm_open(&self, key: &[u8; 16], nonce: &[u8; 13], aad: &[u8], data: &mut [u8], tag: &[u8; 4]) -> bool {
        hermes_crypto::ccm::Aes128Ccm::new(key)
            .open(nonce, aad, data, tag)
            .is_ok()
    }
}

pub(crate) enum Request {
    Leader(Dataset),
    Child(Dataset),
}

/// What the link's thread keeps of Thread.
pub(crate) struct State {
    node: Option<Node<CHILDREN>>,
}

impl State {
    pub(crate) const fn new() -> Self {
        State { node: None }
    }

    pub(crate) fn next_deadline(&self) -> Option<u64> {
        self.node.as_ref()?.next_deadline()
    }
}

static ROLE: AtomicU8 = AtomicU8::new(0);
static RLOC16: AtomicU32 = AtomicU32::new(0xfffe);
static PARENT: AtomicU32 = AtomicU32::new(0xfffe);
static CHILD_COUNT: AtomicU32 = AtomicU32::new(0);
static REFUSED: AtomicU32 = AtomicU32::new(0);
static CHANGED: Semaphore = Semaphore::new(0, 1);

fn role_code(role: Role) -> u8 {
    match role {
        Role::Disabled => 0,
        Role::Detached => 1,
        Role::Child => 2,
        Role::Leader => 3,
    }
}

/// What this node is now.
pub fn role() -> Role {
    match ROLE.load(Ordering::Acquire) {
        1 => Role::Detached,
        2 => Role::Child,
        3 => Role::Leader,
        _ => Role::Disabled,
    }
}

/// Its RLOC16, once it's a leader or a child.
pub fn rloc16() -> Option<u16> {
    matches!(role(), Role::Child | Role::Leader).then(|| RLOC16.load(Ordering::Acquire) as u16)
}

/// A child's parent's RLOC16, once it's attached.
pub fn parent() -> Option<u16> {
    (role() == Role::Child).then(|| PARENT.load(Ordering::Acquire) as u16)
}

/// How many children have attached to this leader.
pub fn children() -> u32 {
    CHILD_COUNT.load(Ordering::Acquire)
}

/// How many MLE messages have been refused: unauthentic, replayed, under another key or malformed.
pub fn refused() -> u32 {
    REFUSED.load(Ordering::Acquire)
}

/// The routing locator of an RLOC16 on a mesh-local prefix.
pub fn rloc(dataset: &Dataset, rloc16: u16) -> Ipv6Addr {
    mle_core::address(dataset.mesh_local_prefix, mle_core::rloc_iid(rloc16))
}

/// Forms a partition and leads it. The 802.15.4 interface has to have been started.
pub fn start_leader(dataset: Dataset) {
    ieee802154::request_thread(Request::Leader(dataset));
}

/// Starts looking for a parent.
pub fn start_child(dataset: Dataset) {
    ieee802154::request_thread(Request::Child(dataset));
}

/// Waits until this node is a leader or an attached child, and says its RLOC16.
pub fn wait_attached(timeout: Timeout) -> Option<u16> {
    let deadline = time::uptime_millis().saturating_add(timeout_ms(timeout));
    loop {
        if let Some(rloc16) = rloc16() {
            return Some(rloc16);
        }
        let now = time::uptime_millis();
        if now >= deadline {
            return None;
        }
        let _ = CHANGED.take(Timeout::from_millis((deadline - now).min(100)));
    }
}

/// Waits until a leader has `count` children.
pub fn wait_children(count: u32, timeout: Timeout) -> bool {
    let deadline = time::uptime_millis().saturating_add(timeout_ms(timeout));
    while children() < count {
        let now = time::uptime_millis();
        if now >= deadline {
            return false;
        }
        let _ = CHANGED.take(Timeout::from_millis((deadline - now).min(100)));
    }
    true
}

fn timeout_ms(timeout: Timeout) -> u64 {
    match timeout {
        Timeout::NoWait => 0,
        Timeout::Forever => u64::MAX / 2,
        Timeout::Ticks(ticks) => time::ticks_to_millis(ticks),
    }
}

fn publish(node: &Node<CHILDREN>) {
    RLOC16.store(u32::from(node.rloc16()), Ordering::Release);
    ROLE.store(role_code(node.role()), Ordering::Release);
    CHILD_COUNT.store(node.children().count() as u32, Ordering::Release);
    CHANGED.give();
}

/// Takes this node's RLOC16 as its short address and the routing locator as an address of the interface.
fn take_rloc(work: &mut Work, radio: &'static dyn Radio, node: &Node<CHILDREN>) {
    work.identity.short = node.rloc16();
    work.identity.pan = node.dataset.pan_id;
    radio.set_identity(work.identity);
    if let Some(interface) = ieee802154::interface() {
        let _ = interface.add_ipv6(node.rloc(), 64);
    }
}

fn rng() -> impl FnMut() -> u32 {
    crate::random::u32
}

pub(crate) fn start(work: &mut Work, radio: &'static dyn Radio, request: Request) {
    let (dataset, leader) = match request {
        Request::Leader(dataset) => (dataset, true),
        Request::Child(dataset) => (dataset, false),
    };
    let mut node = Node::new(&Soft, dataset, work.identity.extended.to_be_bytes());
    work.lowpan.contexts = hermes_kcore::net::sixlowpan::NO_CONTEXTS;
    work.lowpan.contexts[0] = Some(dataset.mesh_local_prefix);
    work.identity.pan = dataset.pan_id;
    radio.set_identity(work.identity);
    if leader {
        node.start_leader(&mut rng());
        take_rloc(work, radio, &node);
    } else {
        node.start_child(time::uptime_millis());
    }
    publish(&node);
    work.thread.node = Some(node);
}

/// MLE messages waiting to go, as each is answered after the one it answers is done with.
struct Outbox {
    messages: [([u8; mle_core::MESSAGE_ROOM], usize, Ipv6Addr); 2],
    count: usize,
}

impl Outbox {
    fn new() -> Self {
        Outbox {
            messages: [([0; mle_core::MESSAGE_ROOM], 0, Ipv6Addr::UNSPECIFIED); 2],
            count: 0,
        }
    }

    fn push(&mut self, dst: Ipv6Addr, payload: &[u8]) {
        if self.count < self.messages.len() && payload.len() <= mle_core::MESSAGE_ROOM {
            let slot = &mut self.messages[self.count];
            slot.0[..payload.len()].copy_from_slice(payload);
            slot.1 = payload.len();
            slot.2 = dst;
            self.count += 1;
        }
    }

    /// Sends each in UDP from port 19788 to port 19788, from `src`.
    fn send(&self, work: &mut Work, radio: &'static dyn Radio, src: Ipv6Addr) {
        for (payload, length, dst) in &self.messages[..self.count] {
            let total = 40 + 8 + length;
            write_ipv6(&mut work.datagram, src, *dst, 17, HOP_LIMIT, 8 + length);
            work.datagram[48..total].copy_from_slice(&payload[..*length]);
            write_udp(
                &mut work.datagram[40..total],
                IpAddr::V6(src),
                IpAddr::V6(*dst),
                mle::PORT,
                mle::PORT,
            );
            work.send_datagram(radio, total);
        }
    }
}

fn handle(work: &mut Work, radio: &'static dyn Radio, event: Event) {
    let Some(node) = work.thread.node.take() else {
        return;
    };
    match event {
        Event::Attached { parent, .. } => {
            PARENT.store(u32::from(parent), Ordering::Release);
            take_rloc(work, radio, &node);
        }
        Event::Refused(_) => {
            REFUSED.fetch_add(1, Ordering::AcqRel);
        }
        Event::ChildAdded { .. } | Event::None => {}
    }
    publish(&node);
    work.thread.node = Some(node);
}

/// An MLE datagram's come in, in `work.datagram[..length]`.
pub(crate) fn input(work: &mut Work, radio: &'static dyn Radio, length: usize) {
    let datagram = &work.datagram[..length];
    let mut src = [0; 16];
    let mut dst = [0; 16];
    src.copy_from_slice(&datagram[8..24]);
    dst.copy_from_slice(&datagram[24..40]);
    let (src, dst) = (Ipv6Addr::from(src), Ipv6Addr::from(dst));
    // MLE is sent with a hop limit of 255, so what's come from further than the link is refused.
    if datagram[7] != HOP_LIMIT {
        return;
    }
    let Some(udp) = Udp::parse(&datagram[40..], IpAddr::V6(src), IpAddr::V6(dst)) else {
        return;
    };
    let mut payload = [0; mle_core::MESSAGE_ROOM];
    let n = udp.payload.len().min(payload.len());
    payload[..n].copy_from_slice(&udp.payload[..n]);
    let Some(mut node) = work.thread.node.take() else {
        return;
    };
    let mut outbox = Outbox::new();
    let event = node.input(&Soft, src, dst, &mut payload[..n], &mut rng(), &mut |d, p| {
        outbox.push(d, p)
    });
    let me = node.link_local();
    work.thread.node = Some(node);
    handle(work, radio, event);
    outbox.send(work, radio, me);
}

/// Does what MLE has due.
pub(crate) fn poll(work: &mut Work, radio: &'static dyn Radio) {
    let Some(mut node) = work.thread.node.take() else {
        return;
    };
    let mut outbox = Outbox::new();
    node.poll(&Soft, time::uptime_millis(), &mut rng(), &mut |d, p| outbox.push(d, p));
    let me = node.link_local();
    work.thread.node = Some(node);
    outbox.send(work, radio, me);
}
