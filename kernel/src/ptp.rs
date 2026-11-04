//! PTP, after Zephyr's `subsys/net/lib/ptp` and `subsys/net/l2/ethernet/gptp`: an ordinary clock's one port, as
//! `kcore::ptp::port` decides everything, on an Ethernet device of its own, steering [`crate::ptp_clock`].
//!
//! ```ignore
//! hermes::ptp::start("eth0", Transport::UdpIpv4(Ipv4Addr::new(192, 0, 2, 2)), Config::DEFAULT)?;
//! let status = hermes::ptp::status().unwrap();      // state, offset, path delay, frequency
//! while let Some(event) = hermes::ptp::take_event() { /* state changes, steps */ }
//! ```
//!
//! **Timestamps are software's.** The device is the port's alone, looked at by its thread every
//! `CONFIG_PTP_POLL_INTERVAL_US`: a frame's arrival is the local time it's found, and an event message's
//! departure is the local time just before it's handed to the device. Neither QEMU's virtio-net nor anything
//! else this runs on has a timestamping unit to do better with.
//!
//! **The device isn't shared.** Nothing else may take frames from it while PTP runs, the IP stack included,
//! as a frame taken by one is gone from the other. In UDP, the port makes and reads its own IPv4 and UDP headers,
//! and as everything goes to PTP's multicast addresses, it needs no ARP.

use crate::ptp_clock;
use crate::sync::Locked;
use crate::time::{self, Timeout};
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

/// Takes in everything that's come, then sends everything that's due.
fn run_once(shared: &mut Shared) {
    let Shared { running, rx, tx } = shared;
    let Some(running) = running.as_mut() else { return };
    loop {
        let length = match running.device.receive(rx) {
            Ok(Some(length)) => length,
            Ok(None) | Err(_) => break,
        };
        // As soon as it's known to be here: that's this timestamp's whole error.
        let arrived = ptp_clock::local_nanos();
        if let Some(message) = transport::unframe(running.transport, running.mac, &rx[..length]) {
            ptp_clock::with(|clock, _| running.port.receive(clock, message, arrived));
        }
    }
    ptp_clock::with(|clock, now| running.port.poll(clock, now));
    let at = transport::offset(running.transport);
    loop {
        let sent = ptp_clock::with(|clock, now| running.port.transmit(clock, now, &mut tx[at..at + MAX_MESSAGE]));
        let Some(sent) = sent else { break };
        running.ip_id = running.ip_id.wrapping_add(1);
        let length = transport::frame(running.transport, running.mac, &sent, running.ip_id, tx);
        let leaving = ptp_clock::local_nanos();
        // A device that's full loses this one, which PTP gets over as a network would.
        let _ = running.device.send(&tx[..length]);
        if sent.event {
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
