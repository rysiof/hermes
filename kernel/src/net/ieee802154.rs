//! IEEE 802.15.4 as a network interface, with 6LoWPAN: Zephyr's `subsys/net/l2/ieee802154` and its 6LoWPAN
//! adaptation. A thread of its own runs the MAC on the radio, CSMA-CA and retransmission from
//! `hermes_kcore::ieee802154::mac`, and 6LoWPAN from `hermes_kcore::net::sixlowpan` between it and an IPv6
//! interface of the stack's, whose device is this thread's two queues of datagrams. See DESIGN.md §7.50.
//!
//! ```ignore
//! let link = hermes::net::ieee802154::start()?;
//! let peer = hermes::net::ieee802154::link_local_of(0xf4ce_3600_0000_0002);
//! // UDP and CoAP sockets now reach `peer`, and anyone else on the PAN, by link-local addresses.
//! ```
//!
//! **Locks.** The stack's thread hands datagrams over with the stack locked, and takes this link's queues'
//! lock; this thread never takes the stack's while holding the queues', and everything else it has is its
//! own, so it can tell the stack of addresses while it holds that.
//!
//! **Where a datagram goes** on the link comes from its destination: multicast is broadcast, and anything
//! else is the link-layer address its interface identifier came from, or one heard from that address before.
//! There's no neighbour discovery, as RFC 6775 has none for hosts like these.

use super::{Interface, InterfaceError};
use crate::sync::{Locked, Semaphore};
use crate::thread;
use crate::time::{self, Timeout};
use core::net::Ipv6Addr;
use hermes_drivers::ethernet::{Ethernet, EthernetError};
use hermes_drivers::ieee802154::{Identity, Radio, RadioStats, TxState};
use hermes_kcore::buf::ring_buffer::RingBuffer;
use hermes_kcore::ieee802154::frame::{self, Address, BROADCAST, Frame, FrameType, Header, MAX_PSDU, NO_SHORT};
use hermes_kcore::ieee802154::mac::{self, ACK_WAIT_US, Outcome, Params, Phy};
use hermes_kcore::net::sixlowpan::{self, Fragmenter, Lowpan, MAX_COMPRESSED_HEADER, Neighbours};

/// The channel and PAN an interface starts on: `CONFIG_NET_CONFIG_IEEE802154_CHANNEL` and `_PAN_ID`.
pub const CHANNEL: u8 = hermes_config::NET_CONFIG_IEEE802154_CHANNEL as u8;
pub const PAN_ID: u16 = hermes_config::NET_CONFIG_IEEE802154_PAN_ID as u16;
/// The largest datagram taken or sent: the stack's own MTU, which is more than 6LoWPAN's 1280.
pub const MAX_DATAGRAM: usize = hermes_kcore::net::stack::ETHERNET_MTU;
#[cfg(CONFIG_NET_L2_IEEE802154_FRAGMENT)]
const SLOTS: usize = hermes_config::NET_L2_IEEE802154_REASSEMBLY_SLOTS as usize;
#[cfg(not(CONFIG_NET_L2_IEEE802154_FRAGMENT))]
const SLOTS: usize = 0;
/// Datagrams waiting each way, with two bytes of length each.
const QUEUE_BYTES: usize = 4 * (MAX_DATAGRAM + 2);
/// An MLE message's UDP port.
#[cfg(CONFIG_NET_L2_THREAD)]
const MLE_PORT: u16 = hermes_kcore::net::thread::mle::PORT;

/// How the interface is getting on.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    pub datagrams_out: u32,
    pub datagrams_in: u32,
    pub frames_out: u32,
    pub frames_in: u32,
    /// Transmissions after the first of a frame.
    pub retries: u32,
    pub no_ack: u32,
    pub channel_access_failures: u32,
    pub fragments_out: u32,
    pub reassembly_refused: u32,
    pub dropped: u32,
    pub radio: RadioStats,
}

/// Why the interface didn't start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// No radio is enabled in the devicetree.
    NoRadio,
    /// Already started.
    Started,
    Interface(InterfaceError),
}

struct Queues {
    to_radio: RingBuffer<QUEUE_BYTES>,
    to_stack: RingBuffer<QUEUE_BYTES>,
    interface: Option<Interface>,
    /// What the user's asked for, for the thread to do.
    identity: Option<Identity>,
    #[cfg(CONFIG_NET_L2_THREAD)]
    thread_request: Option<super::thread_native::Request>,
    stats: Stats,
}

static QUEUES: Locked<Queues> = Locked::new(Queues {
    to_radio: RingBuffer::new(),
    to_stack: RingBuffer::new(),
    interface: None,
    identity: None,
    #[cfg(CONFIG_NET_L2_THREAD)]
    thread_request: None,
    stats: Stats {
        datagrams_out: 0,
        datagrams_in: 0,
        frames_out: 0,
        frames_in: 0,
        retries: 0,
        no_ack: 0,
        channel_access_failures: 0,
        fragments_out: 0,
        reassembly_refused: 0,
        dropped: 0,
        radio: RadioStats {
            rx_frames: 0,
            rx_bad_fcs: 0,
            rx_not_for_us: 0,
            rx_dropped_full: 0,
            acks_sent: 0,
            tx_frames: 0,
            acks_received: 0,
        },
    },
});

/// What only this link's thread touches.
pub(crate) struct Work {
    pub(crate) lowpan: Lowpan<SLOTS, MAX_DATAGRAM>,
    neighbours: Neighbours<8>,
    pub(crate) identity: Identity,
    seq: u8,
    pub(crate) datagram: [u8; MAX_DATAGRAM],
    #[cfg(CONFIG_NET_L2_THREAD)]
    pub(crate) thread: super::thread_native::State,
}

static WORK: Locked<Work> = Locked::new(Work {
    lowpan: Lowpan::new(),
    neighbours: Neighbours::new(),
    identity: Identity {
        pan: PAN_ID,
        short: NO_SHORT,
        extended: 0,
        coordinator: false,
    },
    seq: 0,
    datagram: [0; MAX_DATAGRAM],
    #[cfg(CONFIG_NET_L2_THREAD)]
    thread: super::thread_native::State::new(),
});

/// Something for the thread to do: a frame in, a datagram to send, or a request.
static EVENT: Semaphore = Semaphore::new(0, 1);
/// The radio's said how a transmission's going.
static TX_EVENT: Semaphore = Semaphore::new(0, 1);
static RADIO: Locked<Option<&'static dyn Radio>> = Locked::new(None);

fn lock<T>(cell: &'static Locked<T>) -> crate::sync::LockedGuard<T> {
    match cell.lock(Timeout::Forever) {
        Ok(guard) => guard,
        Err(error) => panic!("the 802.15.4 link's lock: {error:?}"),
    }
}

fn radio() -> Option<&'static dyn Radio> {
    *lock(&RADIO)
}

/// The radio's interrupt handler, and what it tells.
fn notified() {
    TX_EVENT.give();
    EVENT.give();
}

#[cfg(CONFIG_IEEE802154_NRF5)]
fn find_radio() -> Option<&'static dyn Radio> {
    use hermes_drivers::ieee802154::nrf5;
    crate::irq::connect(nrf5::IRQ, nrf5::IRQ_PRIORITY, nrf5::interrupt).ok()?;
    Some(&nrf5::RADIO)
}

#[cfg(not(CONFIG_IEEE802154_NRF5))]
fn find_radio() -> Option<&'static dyn Radio> {
    None
}

/// The link-local address of a device with this extended address.
pub fn link_local_of(extended: u64) -> Ipv6Addr {
    let mut o = [0; 16];
    o[..2].copy_from_slice(&[0xfe, 0x80]);
    o[8..].copy_from_slice(&sixlowpan::iphc::interface_id(Address::Extended(extended)).unwrap_or([0; 8]));
    Ipv6Addr::from(o)
}

/// This device's extended address, once started.
pub fn extended_address() -> Option<u64> {
    radio().map(|r| r.extended_address())
}

/// Starts the radio on `CONFIG_NET_CONFIG_IEEE802154_CHANNEL` and PAN, with the device's own extended
/// address, and an interface on it with the link-local address that comes from that.
pub fn start() -> Result<Interface, Error> {
    let mut slot = lock(&RADIO);
    if slot.is_some() {
        return Err(Error::Started);
    }
    let radio = find_radio().ok_or(Error::NoRadio)?;
    let extended = radio.extended_address();
    // Backoffs differ from node to node only if their numbers do.
    crate::random::seed(extended ^ time::cycles());
    let identity = {
        let mut work = lock(&WORK);
        work.identity.extended = extended;
        work.seq = extended as u8;
        work.identity
    };
    radio.start(CHANNEL, identity, notified).map_err(|_| Error::NoRadio)?;
    *slot = Some(radio);
    drop(slot);
    let interface = super::attach_ip_interface(&DEVICE, link_local_of(extended)).map_err(Error::Interface)?;
    lock(&QUEUES).interface = Some(interface);
    L2_THREAD.start();
    Ok(interface)
}

/// The interface, once started.
pub fn interface() -> Option<Interface> {
    lock(&QUEUES).interface
}

/// Sets the PAN ID and short address frames are taken and acknowledged for, and sent from.
pub fn set_identity(pan: u16, short: u16) {
    let mut queues = lock(&QUEUES);
    let mut identity = queues.identity.unwrap_or(Identity {
        pan,
        short,
        extended: 0,
        coordinator: false,
    });
    identity.pan = pan;
    identity.short = short;
    queues.identity = Some(identity);
    drop(queues);
    EVENT.give();
}

pub fn stats() -> Stats {
    let mut stats = lock(&QUEUES).stats;
    if let Some(radio) = radio() {
        stats.radio = radio.stats();
    }
    stats
}

#[cfg(CONFIG_NET_L2_THREAD)]
pub(crate) fn request_thread(request: super::thread_native::Request) {
    lock(&QUEUES).thread_request = Some(request);
    EVENT.give();
}

fn count(f: impl FnOnce(&mut Stats)) {
    f(&mut lock(&QUEUES).stats);
}

/// The MAC's view of the radio and the clock.
struct KernelPhy(&'static dyn Radio);

impl Phy for KernelPhy {
    fn random(&mut self) -> u32 {
        crate::random::u32()
    }

    fn delay_us(&mut self, us: u32) {
        if us > 0 {
            thread::sleep_us(u64::from(us));
        }
    }

    fn channel_clear(&mut self) -> bool {
        self.0.channel_clear()
    }

    fn send(&mut self, psdu: &[u8], ack: Option<u8>) -> bool {
        // A frame might have started coming in since the channel was found clear: give it time.
        let mut tries = 0;
        while self.0.transmit(psdu, ack).is_err() {
            tries += 1;
            if tries > 8 {
                return false;
            }
            thread::sleep_us(1000);
        }
        let deadline = time::uptime_micros() + 20_000;
        while self.0.tx_state(false) == TxState::Sending && time::uptime_micros() < deadline {
            let _ = TX_EVENT.take(Timeout::from_millis(1));
        }
        // How long to listen for the acknowledgement: macAckWaitDuration, and a tick more, as a wait is
        // rounded to ticks and could otherwise end just short of it.
        let until = time::uptime_micros()
            + u64::from(ACK_WAIT_US)
            + 1_000_000 / u64::from(hermes_config::SYS_CLOCK_TICKS_PER_SEC);
        loop {
            match self.0.tx_state(false) {
                TxState::AwaitingAck if time::uptime_micros() < until => {
                    let _ = TX_EVENT.take(Timeout::from_micros(until.saturating_sub(time::uptime_micros()).max(1)));
                }
                state => {
                    self.0.tx_state(true);
                    return matches!(state, TxState::Done { acked: true });
                }
            }
        }
    }
}

impl Work {
    /// The link-layer address frames go from: the short one if there is one.
    fn source(&self) -> Address {
        if self.identity.short != NO_SHORT && self.identity.short != BROADCAST {
            Address::Short(self.identity.short)
        } else {
            Address::Extended(self.identity.extended)
        }
    }

    /// Sends one datagram, which is in `self.datagram[..length]`, in as many frames as it takes. Says if
    /// they all went.
    pub(crate) fn send_datagram(&mut self, radio: &'static dyn Radio, length: usize) -> bool {
        let datagram = &self.datagram[..length];
        if datagram.len() < 40 || datagram[0] >> 4 != 6 {
            return false;
        }
        let mut dst_ip = [0; 16];
        dst_ip.copy_from_slice(&datagram[24..40]);
        let dst = sixlowpan::next_hop(Ipv6Addr::from(dst_ip), |ip| self.neighbours.get(ip));
        let src = self.source();
        let mut header = [0; MAX_COMPRESSED_HEADER];
        let mac_header = Header::data(0, self.identity.pan, dst, src);
        let room = MAX_PSDU - mac_header.len() - frame::FCS_LEN;
        let fragments = if cfg!(CONFIG_NET_6LO) {
            self.lowpan.output(datagram, src, dst, room, &mut header)
        } else {
            header[0] = sixlowpan::iphc::DISPATCH_IPV6;
            header[1..41].copy_from_slice(&datagram[..40]);
            Fragmenter::new(&header[..41], 40, datagram, self.seq.into(), room)
        };
        let Ok(mut fragments) = fragments else {
            return false;
        };
        let mut phy = KernelPhy(radio);
        let mut payload = [0; MAX_PSDU];
        let mut psdu = [0; MAX_PSDU];
        let mut sent = 0u32;
        while let Some(length) = fragments.next(&mut payload) {
            if !cfg!(CONFIG_NET_L2_IEEE802154_FRAGMENT) && sent > 0 {
                return false;
            }
            let mut header = mac_header;
            header.seq = self.seq;
            self.seq = self.seq.wrapping_add(1);
            let Ok(psdu_len) = frame::write(&mut psdu, &header, &payload[..length]) else {
                return false;
            };
            let ack = header.ack_request.then_some(header.seq);
            let outcome = mac::transmit(&mut phy, Params::DEFAULT, &psdu[..psdu_len], ack);
            sent += 1;
            match outcome {
                Outcome::Sent { transmissions } => count(|s| {
                    s.frames_out += 1;
                    s.retries += u32::from(transmissions) - 1;
                }),
                Outcome::NoAck { transmissions } => {
                    count(|s| {
                        s.no_ack += 1;
                        s.retries += u32::from(transmissions) - 1;
                    });
                    return false;
                }
                Outcome::ChannelAccessFailure { .. } => {
                    count(|s| s.channel_access_failures += 1);
                    return false;
                }
            }
        }
        if sent > 1 {
            count(|s| s.fragments_out += sent);
        }
        true
    }

    /// Takes the frames the radio has, and passes what they make up.
    fn receive(&mut self, radio: &'static dyn Radio) {
        let mut psdu = [0; MAX_PSDU];
        while let Some(length) = radio.receive(&mut psdu) {
            count(|s| s.frames_in += 1);
            let Ok(frame) = Frame::parse(&psdu[..length]) else {
                continue;
            };
            if frame.header.frame_type != FrameType::Data {
                continue;
            }
            let (src, dst) = (frame.header.src, frame.header.dst);
            let now = time::uptime_millis();
            let Work {
                lowpan,
                neighbours,
                datagram,
                ..
            } = self;
            let mut delivered = 0;
            let result = lowpan.input(frame.payload, src, dst, now, |d| {
                if d.len() >= 40 {
                    let mut src_ip = [0; 16];
                    src_ip.copy_from_slice(&d[8..24]);
                    neighbours.heard(Ipv6Addr::from(src_ip), src);
                }
                datagram[..d.len()].copy_from_slice(d);
                delivered = d.len();
            });
            if result.is_err() {
                count(|s| s.reassembly_refused += 1);
            }
            if delivered > 0 {
                self.deliver(radio, delivered);
            }
        }
    }

    /// A whole datagram's in `self.datagram`: MLE's, or the stack's.
    fn deliver(&mut self, radio: &'static dyn Radio, length: usize) {
        #[cfg(CONFIG_NET_L2_THREAD)]
        if is_udp_to(&self.datagram[..length], MLE_PORT) {
            super::thread_native::input(self, radio, length);
            return;
        }
        let _ = radio;
        let mut queues = lock(&QUEUES);
        let header = (length as u16).to_be_bytes();
        if queues.to_stack.space() >= length + 2 {
            queues.to_stack.put(&header);
            queues.to_stack.put(&self.datagram[..length]);
            queues.stats.datagrams_in += 1;
        } else {
            queues.stats.dropped += 1;
        }
        drop(queues);
        super::kick();
    }
}

#[cfg(CONFIG_NET_L2_THREAD)]
fn is_udp_to(datagram: &[u8], port: u16) -> bool {
    datagram.len() >= 48 && datagram[6] == 17 && u16::from_be_bytes([datagram[42], datagram[43]]) == port
}

fn l2_thread() {
    let Some(radio) = radio() else {
        return;
    };
    loop {
        let wait = {
            #[cfg(CONFIG_NET_L2_THREAD)]
            {
                let deadline = lock(&WORK).thread.next_deadline();
                match deadline {
                    Some(at) => Timeout::from_millis(at.saturating_sub(time::uptime_millis()).clamp(1, 1000)),
                    None => Timeout::from_millis(1000),
                }
            }
            #[cfg(not(CONFIG_NET_L2_THREAD))]
            Timeout::from_millis(1000)
        };
        let _ = EVENT.take(wait);
        let mut work = lock(&WORK);
        let (identity, _request) = {
            let mut queues = lock(&QUEUES);
            #[cfg(CONFIG_NET_L2_THREAD)]
            let request = queues.thread_request.take();
            #[cfg(not(CONFIG_NET_L2_THREAD))]
            let request = ();
            (queues.identity.take(), request)
        };
        if let Some(mut identity) = identity {
            identity.extended = work.identity.extended;
            work.identity = identity;
            radio.set_identity(identity);
        }
        #[cfg(CONFIG_NET_L2_THREAD)]
        if let Some(request) = _request {
            super::thread_native::start(&mut work, radio, request);
        }
        work.receive(radio);
        #[cfg(CONFIG_NET_L2_THREAD)]
        super::thread_native::poll(&mut work, radio);
        // One datagram at a time, so frames coming in are looked at between them.
        let length = {
            let mut queues = lock(&QUEUES);
            let mut header = [0; 2];
            if queues.to_radio.peek(&mut header) == 2 {
                let length = usize::from(u16::from_be_bytes(header));
                queues.to_radio.skip(2);
                queues.to_radio.get(&mut work.datagram[..length]);
                Some(length)
            } else {
                None
            }
        };
        if let Some(length) = length {
            let sent = work.send_datagram(radio, length);
            count(|s| if sent { s.datagrams_out += 1 } else { s.dropped += 1 });
            EVENT.give();
        }
    }
}

thread!(
    L2_THREAD,
    stack = hermes_config::NET_L2_IEEE802154_STACK_SIZE as usize,
    priority = 4,
    l2_thread
);

/// The stack's view of the link: IPv6 datagrams in and out.
struct LowpanDevice;

static DEVICE: LowpanDevice = LowpanDevice;

impl Ethernet for LowpanDevice {
    fn mac_address(&self) -> [u8; 6] {
        [0; 6]
    }

    fn link_up(&self) -> bool {
        true
    }

    fn send(&self, packet: &[u8]) -> Result<(), EthernetError> {
        if packet.len() > MAX_DATAGRAM {
            return Err(EthernetError::BadLength);
        }
        let mut queues = lock(&QUEUES);
        if queues.to_radio.space() < packet.len() + 2 {
            return Err(EthernetError::Busy);
        }
        queues.to_radio.put(&(packet.len() as u16).to_be_bytes());
        queues.to_radio.put(packet);
        drop(queues);
        EVENT.give();
        Ok(())
    }

    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
        let mut queues = lock(&QUEUES);
        let mut header = [0; 2];
        if queues.to_stack.peek(&mut header) < 2 {
            return Ok(None);
        }
        let length = usize::from(u16::from_be_bytes(header));
        queues.to_stack.skip(2);
        if length > buffer.len() {
            queues.to_stack.skip(length);
            return Err(EthernetError::TooSmall);
        }
        queues.to_stack.get(&mut buffer[..length]);
        Ok(Some(length))
    }
}
