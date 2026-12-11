//! CDC NCM, `USBD_CDC_NCM_CLASS`: an Ethernet link to the host in NCM's transfer blocks, as Zephyr's
//! `usbd_cdc_ncm`. [`link`] is a
//! [`hermes_drivers::ethernet::Ethernet`], so the network stack has it as an interface like any other:
//!
//! ```ignore
//! hermes::usbd::enable(identity, hermes::usbd::Speed::High)?;
//! let interface = hermes::net::attach_device(hermes::usbd::cdc_ncm::link())?;
//! ```
//!
//! A block of 2048 bytes from the host and of `USBD_CDC_NCM_NTB_IN_SIZE` to it, and another to the host being
//! filled while one goes, for up to [`GATHER_MS`] unless it fills first; at most
//! `USBD_CDC_NCM_MAX_DGRAM_PER_NTB` frames are taken from one block from the host. The host's end of the link
//! has [`HOST_MAC`], which it's told in the descriptors' iMACAddress; this end has [`OWN_MAC`].

use super::{kick, lock};
use hermes_drivers::bus::SetOnce;
use hermes_drivers::ethernet::{Ethernet, EthernetError};
use hermes_kcore::usbd::cdc_ncm::CdcNcm;
pub use hermes_kcore::usbd::cdc_ncm::NcmCounts as Counts;

/// This end's address, and the host's.
pub const OWN_MAC: [u8; 6] = [0x02, 0x48, 0x52, 0x4d, 0x0c, 0x01];
pub const HOST_MAC: [u8; 6] = [0x02, 0x48, 0x52, 0x4d, 0x0c, 0x02];

const MAX_DATAGRAMS: usize = hermes_config::USBD_CDC_NCM_MAX_DGRAM_PER_NTB as usize;

/// Blocks to the host, at most: what GET_NTB_PARAMETERS says, `USBD_CDC_NCM_NTB_IN_SIZE`.
const IN: usize = hermes_config::USBD_CDC_NCM_NTB_IN_SIZE as usize;

pub(crate) type Ncm = CdcNcm<2048, IN, MAX_DATAGRAMS>;

/// How long the controller lets frames gather in a block before it sends it, in milliseconds, unless the
/// block fills first: Linux's `cdc_ncm` waits 400 µs for more, as NCM means it to.
pub(crate) const GATHER_MS: u64 = 1;

/// Whether frames are gathering in a block for the host, for the controller to look again soon.
pub(crate) fn gathering() -> bool {
    lock().functions.ncm.unsent() > 0
}

pub(crate) const fn new() -> Ncm {
    Ncm::new(HOST_MAC)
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
        lock().functions.ncm.is_up()
    }

    pub fn counts(&self) -> Counts {
        lock().functions.ncm.counts()
    }

    /// The host's SET_ETHERNET_PACKET_FILTER.
    pub fn packet_filter(&self) -> u16 {
        lock().functions.ncm.packet_filter()
    }

    /// What the host's asked blocks to it to be at most, by SET_NTB_INPUT_SIZE.
    pub fn in_limit(&self) -> usize {
        lock().functions.ncm.in_limit()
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
        let (up, sent, full) = {
            let mut stack = lock();
            let ncm = &mut stack.functions.ncm;
            let sent = ncm.send(frame);
            (ncm.is_up(), sent, !ncm.has_room_for_more())
        };
        // A block with room is sent at the controller's next look, within GATHER_MS, so that the frames sent
        // meanwhile go in it too; a full one now.
        if full || !sent {
            kick();
        }
        match (up, sent) {
            (_, true) => Ok(()),
            // Lost, as anything sent on a link that's down is.
            (false, false) => Err(EthernetError::BadLength),
            (true, false) => Err(EthernetError::Busy),
        }
    }

    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
        let frame = lock().functions.ncm.receive(buffer);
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
