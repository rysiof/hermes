//! PPP over a modem pipe, after Zephyr's `drivers/net/ppp.c` and `subsys/net/l2/ppp`: a thread that reads the
//! pipe, finds RFC 1662's frames in it, and runs `hermes_kcore::net::ppp` on them, and a point-to-point
//! interface in the stack whose device is that thread's queue of IPv4 packets.
//!
//! ```ignore
//! let interface = hermes::net::ppp::start(pipe, b"user", b"secret")?;
//! let link = hermes::net::ppp::wait_up(Timeout::from_millis(30_000))?;
//! // Sockets now reach the far end, link.peer, and whatever's beyond it.
//! ```
//!
//! **Locks.** The stack's thread sends with the stack locked and then takes this link's lock; this thread
//! never takes the stack's while holding its own, so it tells the interface its address only after letting
//! go. There's one link.

use super::{Interface, InterfaceError, Ipv4Config};
use crate::modem::pipe::{self, Deadline, Pipe};
use crate::sync::{Locked, Semaphore};
use crate::thread;
use crate::time::{self, Timeout};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::ethernet::{Ethernet, EthernetError};
use hermes_kcore::buf::ring_buffer::RingBuffer;
use hermes_kcore::net::ppp::hdlc::{self, Decoder, TxConfig};
use hermes_kcore::net::ppp::{Config, DEFAULT_MRU, PROTOCOL_IPV4, Ppp};
pub use hermes_kcore::net::ppp::{Failure, Ipv4Link, Phase};

/// The longest frame taken, unstuffed: an MRU of 1500 and its header and FCS.
const FRAME: usize = 1512;
/// The longest a frame of the largest packet can be when stuffed.
const STUFFED: usize = 2 * (1500 + 6) + 2;
/// The least the interface can be told is the most to send. A far end that takes less than this is sent only what fits.
const LEAST_MTU: u16 = if cfg!(CONFIG_NET_IPV6) { 1280 } else { 576 };
/// IPv4 packets waiting for the stack, with two bytes of length each.
const RX_BYTES: usize = 8192;

struct Link {
    ppp: Option<Ppp<'static>>,
    decoder: Decoder<FRAME>,
    pipe: Option<&'static dyn Pipe>,
    tx: [u8; STUFFED],
    rx: RingBuffer<RX_BYTES>,
    /// What the interface was last told.
    announced: Option<Ipv4Link>,
    interface: Option<Interface>,
}

static LINK: Locked<Link> = Locked::new(Link {
    ppp: None,
    decoder: Decoder::new(),
    pipe: None,
    tx: [0; STUFFED],
    rx: RingBuffer::new(),
    announced: None,
    interface: None,
});
static STARTED: AtomicBool = AtomicBool::new(false);
static CHANGED: Semaphore = Semaphore::new(0, 1);
static RX_DROPPED: AtomicU32 = AtomicU32::new(0);

fn lock() -> crate::sync::LockedGuard<Link> {
    match LINK.lock(Timeout::Forever) {
        Ok(guard) => guard,
        Err(error) => panic!("the PPP link's lock: {error:?}"),
    }
}

fn send(pipe: &dyn Pipe, tx: &mut [u8], config: TxConfig, protocol: u16, packet: &[u8]) {
    if let Some(length) = hdlc::encode(config, protocol, packet, tx) {
        pipe.write(&tx[..length]);
    }
}

fn ppp_thread() {
    let mut buffer = [0; 256];
    loop {
        let (line, wait) = {
            let guard = lock();
            let wait = guard
                .ppp
                .as_ref()
                .and_then(Ppp::next_deadline)
                .map_or(Timeout::from_millis(100), |at| {
                    Timeout::from_millis(at.saturating_sub(time::uptime_millis()).clamp(1, 100))
                });
            (guard.pipe, wait)
        };
        let Some(line) = line else {
            thread::sleep(20);
            continue;
        };
        let count = pipe::read(line, &mut buffer, wait);
        let (interface, change, mtu) = {
            let mut guard = lock();
            let now = time::uptime_millis();
            let link = &mut *guard;
            let Some(ppp) = link.ppp.as_mut() else { continue };
            let mut delivered = false;
            for byte in &buffer[..count] {
                let Some(length) = link.decoder.push(*byte) else {
                    continue;
                };
                let config = ppp.tx_config();
                let tx = &mut link.tx;
                let mut out = |protocol: u16, packet: &[u8]| send(line, tx, config, protocol, packet);
                if let Some(packet) = ppp.input(link.decoder.frame(length), now, &mut out) {
                    if link.rx.space() >= packet.len() + 2 {
                        link.rx.put(&(packet.len() as u16).to_be_bytes());
                        link.rx.put(packet);
                        delivered = true;
                    } else {
                        RX_DROPPED.fetch_add(1, Ordering::Relaxed);
                    }
                }
                link.decoder.rx_accm = ppp.rx_accm();
            }
            let config = ppp.tx_config();
            let tx = &mut link.tx;
            ppp.poll(now, &mut |protocol, packet| send(line, tx, config, protocol, packet));
            link.decoder.rx_accm = ppp.rx_accm();
            if delivered {
                super::kick();
            }
            let now_up = ppp.ipv4();
            // As much as the far end asked to be sent at once, by its LCP.
            let mtu = ppp.peer_mru().clamp(LEAST_MTU, DEFAULT_MRU);
            let change = (now_up != link.announced).then_some(now_up);
            if change.is_some() || ppp.phase() == Phase::Dead {
                CHANGED.give();
            }
            (link.interface, change, mtu)
        };
        // With this link's lock let go, as the stack's thread takes them the other way round.
        if let (Some(interface), Some(change)) = (interface, change) {
            let config = change.map(|l| Ipv4Config {
                address: l.local,
                prefix: 32,
                gateway: Some(l.peer),
                dns: l.dns,
            });
            if change.is_some() {
                let _ = interface.set_mtu(mtu);
            }
            let _ = interface.set_ipv4(config);
            lock().announced = change;
            CHANGED.give();
        }
    }
}

thread!(
    PPP_THREAD,
    stack = hermes_config::NET_PPP_STACK_SIZE as usize,
    priority = 5,
    ppp_thread
);

/// The stack's view of the link: IPv4 packets in and out.
struct PppDevice;

static DEVICE: PppDevice = PppDevice;

impl Ethernet for PppDevice {
    fn mac_address(&self) -> [u8; 6] {
        [0; 6]
    }

    fn link_up(&self) -> bool {
        true
    }

    fn send(&self, packet: &[u8]) -> Result<(), EthernetError> {
        let mut guard = lock();
        let link = &mut *guard;
        let (Some(ppp), Some(line)) = (link.ppp.as_ref(), link.pipe) else {
            return Err(EthernetError::BadLength);
        };
        // Lost, as anything sent on a link that's not up is.
        if ppp.ipv4().is_none() || packet.len() > usize::from(ppp.peer_mru()) {
            return Err(EthernetError::BadLength);
        }
        let config = ppp.tx_config();
        send(line, &mut link.tx, config, PROTOCOL_IPV4, packet);
        Ok(())
    }

    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
        let mut guard = lock();
        let mut header = [0; 2];
        if guard.rx.peek(&mut header) < 2 {
            return Ok(None);
        }
        let length = usize::from(u16::from_be_bytes(header));
        guard.rx.skip(2);
        if length > buffer.len() {
            guard.rx.skip(length);
            return Err(EthernetError::TooSmall);
        }
        guard.rx.get(&mut buffer[..length]);
        Ok(Some(length))
    }
}

/// Why the link couldn't be had.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PppError {
    /// No room for another interface.
    Interface(InterfaceError),
    /// It went down: why, by PPP.
    Failed(Failure),
    TimedOut,
}

/// Starts PPP on `pipe`, with this name and secret for PAP or CHAP if the far end asks, and says which
/// interface it is. The interface has an address once [`wait_up`] says so.
pub fn start(line: &'static dyn Pipe, user: &'static [u8], password: &'static [u8]) -> Result<Interface, PppError> {
    let existing = lock().interface;
    let interface = match existing {
        Some(interface) => interface,
        None => {
            let interface = super::attach_point_to_point(&DEVICE).map_err(PppError::Interface)?;
            lock().interface = Some(interface);
            interface
        }
    };
    let mut seed = [0; 4];
    crate::random::fill(&mut seed);
    let config = Config {
        user,
        password,
        magic_seed: u32::from_le_bytes(seed),
        echo_interval_ms: u64::from(hermes_config::NET_L2_PPP_ECHO_INTERVAL_MS),
        ..Config::default()
    };
    {
        let mut guard = lock();
        let link = &mut *guard;
        link.decoder = Decoder::new();
        link.rx.reset();
        link.pipe = Some(line);
        let ppp = link.ppp.insert(Ppp::new(config));
        let tx = &mut link.tx;
        ppp.open(time::uptime_millis(), &mut |protocol, packet| {
            send(line, tx, TxConfig::DEFAULT, protocol, packet)
        });
    }
    if !STARTED.swap(true, Ordering::AcqRel) {
        PPP_THREAD.start();
    }
    Ok(interface)
}

/// Waits for IPCP to open and the interface to have its address.
pub fn wait_up(timeout: Timeout) -> Result<Ipv4Link, PppError> {
    let deadline = Deadline::new(timeout);
    loop {
        {
            let guard = lock();
            if let Some(up) = guard.announced {
                return Ok(up);
            }
            if let Some(ppp) = guard.ppp.as_ref()
                && ppp.phase() == Phase::Dead
            {
                return Err(PppError::Failed(ppp.failure().unwrap_or(Failure::Negotiation)));
            }
        }
        if deadline.passed() {
            return Err(PppError::TimedOut);
        }
        let _ = CHANGED.take(Timeout::from_millis(50));
    }
}

/// Ends the link politely, and waits for the far end to agree, or for LCP to give up asking.
pub fn stop(timeout: Timeout) -> Result<(), PppError> {
    {
        let mut guard = lock();
        let link = &mut *guard;
        let (Some(ppp), Some(line)) = (link.ppp.as_mut(), link.pipe) else {
            return Ok(());
        };
        let tx = &mut link.tx;
        ppp.close(time::uptime_millis(), &mut |protocol, packet| {
            send(line, tx, TxConfig::DEFAULT, protocol, packet)
        });
    }
    let deadline = Deadline::new(timeout);
    let result = loop {
        if lock().ppp.as_ref().is_none_or(|ppp| ppp.phase() == Phase::Dead) {
            break Ok(());
        }
        if deadline.passed() {
            break Err(PppError::TimedOut);
        }
        let _ = CHANGED.take(Timeout::from_millis(50));
    };
    // The pipe's the caller's again, as for a modem's AT commands after hanging up: this thread stops reading it.
    lock().pipe = None;
    result
}

/// How the link stands, and why it went down if it did.
pub fn phase() -> (Phase, Option<Failure>) {
    lock()
        .ppp
        .as_ref()
        .map_or((Phase::Dead, None), |ppp| (ppp.phase(), ppp.failure()))
}

/// What's been counted: frames with a good FCS, with a bad one, and LCP echo replies.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    pub good_frames: u32,
    pub bad_fcs: u32,
    pub echo_replies: u32,
    pub ip_in: u32,
    pub rx_dropped: u32,
}

pub fn stats() -> Stats {
    let guard = lock();
    let ppp = guard.ppp.as_ref().map(|p| p.stats).unwrap_or_default();
    Stats {
        good_frames: guard.decoder.stats.good,
        bad_fcs: guard.decoder.stats.bad_fcs,
        echo_replies: ppp.echo_replies,
        ip_in: ppp.ip_in,
        rx_dropped: RX_DROPPED.load(Ordering::Relaxed),
    }
}
