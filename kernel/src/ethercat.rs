//! An EtherCAT master on a network interface: raw frames of EtherType 0x88A4, with no network stack between
//! it and the wire. The master is `kcore::ethercat`; this is the device and the clock. An interface given to
//! it is its own: one the network stack has as well would have frames taken from under either.
//!
//! ```ignore
//! let mut master = hermes::ethercat::open("eth0")?;
//! master.scan()?;                                   // positions, station addresses, EEPROMs
//! master.request(State::PreOp)?;
//! master.configure()?;                              // sync managers and FMMUs, one image
//! master.request(State::SafeOp)?;
//! master.setup_clocks()?;                           // distributed clocks, if the slaves have them
//! let cycle = master.cycle(&outputs, &mut inputs)?; // one LRW, held to its working counter
//! ```

use crate::time::uptime_micros;
use hermes_drivers::ethernet::{self, Ethernet};
pub use hermes_kcore::ethercat::frame::Command;
pub use hermes_kcore::ethercat::{Cycle, Error, Link, Slave, State, Stats};

/// A network interface, as a master's link.
pub struct EthernetLink {
    device: &'static dyn Ethernet,
}

impl Link for EthernetLink {
    fn send(&mut self, frame: &[u8]) -> bool {
        self.device.send(frame).is_ok()
    }

    fn receive(&mut self, buffer: &mut [u8]) -> Option<usize> {
        self.device.receive(buffer).ok().flatten()
    }

    fn now_us(&mut self) -> u64 {
        uptime_micros()
    }

    fn idle(&mut self) {
        #[cfg(CONFIG_MULTITHREADING)]
        crate::thread::yield_now();
    }
}

/// A master on an interface, with room for 8 slaves.
pub type Master = hermes_kcore::ethercat::Master<EthernetLink, 8>;

/// Why there's no master.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OpenError {
    /// No device by that name, or it isn't a network interface, or it isn't ready.
    NoDevice,
}

/// A master on the interface with this devicetree label.
pub fn open(label: &str) -> Result<Master, OpenError> {
    let device = crate::device::get(label)
        .filter(|device| device.is_ready())
        .ok_or(OpenError::NoDevice)?;
    let device = ethernet::of(device).ok_or(OpenError::NoDevice)?;
    Ok(Master::new(EthernetLink { device }, device.mac_address()))
}
