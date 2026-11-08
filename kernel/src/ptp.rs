//! PTP, after Zephyr's `subsys/net/lib/ptp` and `subsys/net/l2/ethernet/gptp`: an ordinary clock's one port, as
//! `kcore::ptp::port` decides everything, on an Ethernet device of its own, steering [`crate::ptp_clock`].
//!
//! ```ignore
//! hermes::ptp::start("eth0", Transport::UdpIpv4(Ipv4Addr::new(192, 0, 2, 2)), Config::DEFAULT)?;
//! let status = hermes::ptp::status().unwrap();      // state, offset, path delay, frequency
//! while let Some(event) = hermes::ptp::take_event() { /* state changes, steps */ }
//! ```
//!
//! **Timestamps.** The device is the port's alone, looked at by its thread every `CONFIG_PTP_POLL_INTERVAL_US`.
//! In software, a frame's arrival is the local time it's found, and an event message's departure is the local
//! time just before it's handed to the device. With `CONFIG_NET_PKT_TIMESTAMP` and a device with a clock of
//! its own, `hermes::ptp_clock` is that clock, and the device's timestamps are used wherever it has them: on
//! QEMU's 82576, every event message sent, and on arrival one kind of message at a time, on Ethernet only,
//! which [`stamp_kind`](hermes_kcore::ptp::transport::stamp_kind) picks. What it doesn't stamp is stamped in
//! software, by the same clock.
//!
//! **The device isn't shared.** Nothing else may take frames from it while PTP runs, the IP stack included,
//! as a frame taken by one is gone from the other. In UDP, the port makes and reads its own IPv4 and UDP headers,
//! and as everything goes to PTP's multicast addresses, it needs no ARP.

use crate::ptp_clock;
use crate::sync::Locked;
use crate::time::{self, Timeout};
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::ethernet::{self, Ethernet};
use hermes_kcore::ptp::message::MAX_MESSAGE;
use hermes_kcore::ptp::port::Port;
pub use hermes_kcore::ptp::port::{Config, DelayMechanism, Event, State, Status};
pub use hermes_kcore::ptp::servo::{ServoConfig, ServoState};
use hermes_kcore::ptp::transport::{self, MAX_FRAME};

/// How the port's messages go.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Transport {
    /// In UDP over IPv4, from this address (annex C).
    #[cfg(CONFIG_PTP_UDP_IPv4_PROTOCOL)]
    UdpIpv4(core::net::Ipv4Addr),
    /// On Ethernet itself, by PTP's EtherType (annex E), as gPTP has to be.
    #[cfg(CONFIG_NET_L2_PTP)]
    Ethernet,
}

/// Why the port couldn't start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// There's no Ethernet device by that name, or it isn't ready.
    NoDevice,
    /// It's started already.
    Running,
    /// gPTP was asked for without `CONFIG_NET_GPTP`, or on UDP.
    NotBuilt,
}

struct Running {
    port: Port,
    device: &'static dyn Ethernet,
    transport: transport::Transport,
    mac: [u8; 6],
    ip_id: u16,
    /// Whether the device's clock is the one PTP steers, so that its timestamps are good.
    hardware: bool,
    /// Since when a Pdelay_Req that's gone has been waiting for its Pdelay_Resp, in local nanoseconds.
    awaiting_pdelay_resp: Option<i64>,
    /// What the device was last told to timestamp on arrival.
    stamp_kind: Option<u8>,
}

/// How long a Pdelay_Resp is waited for before the device goes back to stamping something else.
const PDELAY_RESP_WAIT_NS: i64 = 20_000_000;

/// How many of the timestamps used were the device's, received and sent.
static HARDWARE_RX: AtomicU32 = AtomicU32::new(0);
static HARDWARE_TX: AtomicU32 = AtomicU32::new(0);

/// How many of the timestamps used have been the device's own, received and sent.
pub fn hardware_timestamps() -> (u32, u32) {
    (HARDWARE_RX.load(Ordering::Relaxed), HARDWARE_TX.load(Ordering::Relaxed))
}

struct Shared {
    running: Option<Running>,
    rx: [u8; 1536],
    tx: [u8; MAX_FRAME],
}

static SHARED: Locked<Shared> = Locked::new(Shared {
    running: None,
    rx: [0; 1536],
    tx: [0; MAX_FRAME],
});

fn lock() -> crate::sync::LockedGuard<Shared> {
    match SHARED.lock(Timeout::Forever) {
        Ok(guard) => guard,
        Err(error) => panic!("PTP's lock: {error:?}"),
    }
}

/// A clock identity from a MAC address, as EUI-48 to EUI-64 makes it, and as linuxptp does.
pub fn clock_identity(mac: [u8; 6]) -> [u8; 8] {
    [mac[0], mac[1], mac[2], 0xff, 0xfe, mac[3], mac[4], mac[5]]
}

/// Starts the port on a device, by its label.
pub fn start(label: &str, how: Transport, config: Config) -> Result<(), Error> {
    let device = crate::device::get(label).ok_or(Error::NoDevice)?;
    if !device.is_ready() {
        return Err(Error::NoDevice);
    }
    let device = ethernet::of(device).ok_or(Error::NoDevice)?;
    let transport = match how {
        #[cfg(CONFIG_PTP_UDP_IPv4_PROTOCOL)]
        Transport::UdpIpv4(address) => {
            if config.gptp {
                return Err(Error::NotBuilt);
            }
            transport::Transport::UdpIpv4 { address }
        }
        #[cfg(CONFIG_NET_L2_PTP)]
        Transport::Ethernet => transport::Transport::Ethernet { gptp: config.gptp },
    };
    if config.gptp && !cfg!(CONFIG_NET_GPTP) {
        return Err(Error::NotBuilt);
    }
    let mac = device.mac_address();
    let hardware = uses_device_clock(device);
    {
        let mut shared = lock();
        if shared.running.is_some() {
            return Err(Error::Running);
        }
        let port = ptp_clock::with(|clock, local| Port::new(config, clock_identity(mac), clock, local));
        shared.running = Some(Running {
            port,
            device,
            transport,
            mac,
            ip_id: 0,
            hardware,
            awaiting_pdelay_resp: None,
            stamp_kind: None,
        });
    }
    PTP_THREAD.start();
    Ok(())
}

/// What the port knows now, if it's running.
pub fn status() -> Option<Status> {
    let shared = lock();
    let running = shared.running.as_ref()?;
    Some(ptp_clock::with(|clock, _| running.port.status(clock)))
}

/// The oldest thing that's happened that hasn't been asked for.
pub fn take_event() -> Option<Event> {
    lock().running.as_mut()?.port.take_event()
}

/// Whether a device's clock is the one `ptp_clock` is, so that what it stamps is in PTP's local time.
fn uses_device_clock(device: &'static dyn Ethernet) -> bool {
    #[cfg(CONFIG_NET_PKT_TIMESTAMP)]
    if let (Some(mine), Some(steered)) = (device.ptp_clock(), ptp_clock::hardware()) {
        return core::ptr::addr_eq(mine, steered);
    }
    let _ = device;
    false
}

/// Tells a device that stamps one kind of message on arrival which to watch for, when that changes.
fn choose_stamp_kind(running: &mut Running) {
    if !running.hardware {
        return;
    }
    let config = running.port.config();
    if let Some(since) = running.awaiting_pdelay_resp
        && ptp_clock::local_nanos() - since > PDELAY_RESP_WAIT_NS
    {
        running.awaiting_pdelay_resp = None;
    }
    let kind = transport::stamp_kind(
        config.gptp,
        config.delay,
        running.port.state(),
        running.awaiting_pdelay_resp.is_some(),
    );
    if running.stamp_kind != Some(kind) {
        running.stamp_kind = Some(kind);
        running.device.timestamp_kind(kind);
    }
}

/// Takes in everything that's come, then sends everything that's due.
fn run_once(shared: &mut Shared) {
    let Shared { running, rx, tx } = shared;
    let Some(running) = running.as_mut() else { return };
    loop {
        let found = if running.hardware {
            running.device.receive_timestamped(rx)
        } else {
            running.device.receive(rx).map(|length| {
                length.map(|length| ethernet::Arrival {
                    length,
                    timestamp: None,
                })
            })
        };
        let Ok(Some(arrival)) = found else { break };
        // As soon as it's known to be here, if the device didn't say: that's this timestamp's whole error.
        let arrived = match arrival.timestamp {
            Some(stamp) => {
                HARDWARE_RX.fetch_add(1, Ordering::Relaxed);
                stamp
            }
            None => ptp_clock::local_nanos(),
        };
        if let Some(message) = transport::unframe(running.transport, running.mac, &rx[..arrival.length]) {
            if message
                .first()
                .is_some_and(|byte| byte & 0x0f == hermes_kcore::ptp::message::PDELAY_RESP)
            {
                running.awaiting_pdelay_resp = None;
            }
            ptp_clock::with(|clock, _| running.port.receive(clock, message, arrived));
        }
        choose_stamp_kind(running);
    }
    ptp_clock::with(|clock, now| running.port.poll(clock, now));
    choose_stamp_kind(running);
    let at = transport::offset(running.transport);
    loop {
        let sent = ptp_clock::with(|clock, now| running.port.transmit(clock, now, &mut tx[at..at + MAX_MESSAGE]));
        let Some(sent) = sent else { break };
        running.ip_id = running.ip_id.wrapping_add(1);
        let length = transport::frame(running.transport, running.mac, &sent, running.ip_id, tx);
        if sent.kind == hermes_kcore::ptp::message::PDELAY_REQ {
            running.awaiting_pdelay_resp = Some(ptp_clock::local_nanos());
            choose_stamp_kind(running);
        }
        let leaving = ptp_clock::local_nanos();
        // A device that's full loses this one, which PTP gets over as a network would.
        let stamped = if running.hardware && sent.event {
            running.device.send_timestamped(&tx[..length]).ok().flatten()
        } else {
            let _ = running.device.send(&tx[..length]);
            None
        };
        if sent.event {
            let leaving = match stamped {
                Some(stamp) => {
                    HARDWARE_TX.fetch_add(1, Ordering::Relaxed);
                    stamp
                }
                None => leaving,
            };
            ptp_clock::with(|clock, _| running.port.transmitted(clock, leaving));
        }
    }
}

fn ptp_thread() {
    loop {
        run_once(&mut lock());
        time::sleep_us(u64::from(hermes_config::PTP_POLL_INTERVAL_US));
    }
}

crate::thread!(
    PTP_THREAD,
    stack = hermes_config::PTP_STACK_SIZE as usize,
    priority = hermes_config::PTP_THREAD_PRIORITY as hermes_kcore::Priority,
    ptp_thread
);
