//! CDC ECM, `USBD_CDC_ECM_CLASS`: an Ethernet link to the host, as Zephyr's `usbd_cdc_ecm`. [`link`] is a
//! [`hermes_drivers::ethernet::Ethernet`], so the network stack has it as an interface like any other:
//!
//! ```ignore
//! hermes::usbd::enable(identity, hermes::usbd::Speed::High)?;
//! let interface = hermes::net::attach_device(hermes::usbd::cdc_ecm::link())?;
//! ```
//!
//! Two frames wait each way. The host's end of the link has [`HOST_MAC`], which it's told in the
//! descriptors' iMACAddress; this end has [`OWN_MAC`].

use super::{kick, lock};
use hermes_drivers::bus::SetOnce;
use hermes_drivers::ethernet::{Ethernet, EthernetError};
use hermes_kcore::usbd::cdc_ecm::CdcEcm;
pub use hermes_kcore::usbd::cdc_ecm::Counts;

/// This end's address, and the host's.
pub const OWN_MAC: [u8; 6] = [0x02, 0x48, 0x52, 0x4d, 0xec, 0x01];
pub const HOST_MAC: [u8; 6] = [0x02, 0x48, 0x52, 0x4d, 0xec, 0x02];

pub(crate) type Ecm = CdcEcm<2, 2>;

pub(crate) const fn new() -> Ecm {
    Ecm::new(HOST_MAC)
}

/// The link, as the network stack sees it.
pub struct Link {
    wake: SetOnce<fn()>,
}

static LINK: Link = Link { wake: SetOnce::new() };

pub fn link() -> &'static Link {
    &LINK
}

/// Called whenever the controller's moved something: the stack is woken for frames from the host.
pub(crate) fn moved() {
    if let Some(wake) = LINK.wake.get() {
        wake();
    }
}

impl Link {
    /// Whether the host has started the link.
    pub fn is_up(&self) -> bool {
        lock().functions.ecm.is_up()
    }

    pub fn counts(&self) -> Counts {
        lock().functions.ecm.counts()
    }

    /// The host's SET_ETHERNET_PACKET_FILTER.
    pub fn packet_filter(&self) -> u16 {
        lock().functions.ecm.packet_filter()
    }
}

impl Ethernet for Link {
    fn mac_address(&self) -> [u8; 6] {
        OWN_MAC
    }

    fn link_up(&self) -> bool {
        self.is_up()
    }

    fn send(&self, frame: &[u8]) -> Result<(), EthernetError> {
        let (up, sent) = {
            let mut stack = lock();
            (stack.functions.ecm.is_up(), stack.functions.ecm.send(frame))
        };
        kick();
        match (up, sent) {
            (_, true) => Ok(()),
            // Lost, as anything sent on a link that's down is.
            (false, false) => Err(EthernetError::BadLength),
            (true, false) => Err(EthernetError::Busy),
        }
    }

    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
        let frame = lock().functions.ecm.receive(buffer);
        if frame.is_some() {
            // Room for the next, which may be waiting.
            kick();
        }
        Ok(frame)
    }

    fn set_wake(&self, wake: &'static fn()) {
        self.wake.set(wake);
    }
}
