//! The network interface class: frames in and out, and nothing above them. There's no stack here.

use crate::ptp_clock::PtpClock;
use hermes_kcore::device::Device;

#[cfg(any(
    CONFIG_ETH_E1000,
    CONFIG_ETH_E1000E,
    CONFIG_ETH_IGB,
    CONFIG_ETH_XLNX_GEM,
    CONFIG_NVME,
    CONFIG_AHCI,
    CONFIG_QEMU_RAMFB_DISPLAY
))]
pub mod dma;
#[cfg(CONFIG_ETH_XLNX_GEM)]
pub mod gem;
#[cfg(any(CONFIG_ETH_E1000, CONFIG_ETH_E1000E, CONFIG_ETH_IGB))]
pub mod intel;
#[cfg(CONFIG_ETH_SMSC911X)]
pub mod smsc911x;
#[cfg(CONFIG_ETH_STELLARIS)]
pub mod stellaris;
#[cfg(CONFIG_VIRTIO_NET)]
pub mod virtio;

/// Why a frame couldn't be sent or received.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EthernetError {
    /// A frame longer or shorter than Ethernet has.
    BadLength,
    /// The buffer given was too small for the frame that came, which is lost.
    TooSmall,
    /// Another thread is using the device, or all its buffers are full. Try again.
    Busy,
    /// The device isn't there, or has gone wrong, and won't be back.
    Failed,
}

impl From<hermes_kcore::ethernet::FrameError> for EthernetError {
    fn from(error: hermes_kcore::ethernet::FrameError) -> Self {
        use hermes_kcore::ethernet::FrameError;
        match error {
            FrameError::BadLength => Self::BadLength,
            FrameError::TooSmall => Self::TooSmall,
            FrameError::Full => Self::Busy,
            FrameError::Failed => Self::Failed,
        }
    }
}

/// A frame that's come, and when, by the interface's own clock, if it has one and said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Arrival {
    pub length: usize,
    /// The counter of [`Ethernet::ptp_clock`], [`PtpClock::local`], as the frame arrived.
    pub timestamp: Option<i64>,
}

/// A network interface, found through its device as `&'static dyn Ethernet`, which `of` does.
pub trait Ethernet: Sync {
    /// Its address.
    fn mac_address(&self) -> [u8; 6];
    /// Whether anything's connected. An interface that can't tell says yes.
    fn link_up(&self) -> bool;
    /// Hands over a whole frame from the destination address on, without its checksum. It doesn't
    /// wait for it to go.
    fn send(&self, frame: &[u8]) -> Result<(), EthernetError>;
    /// Takes a frame that has arrived, if there is one, and returns its length. It doesn't wait.
    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError>;

    /// Its PTP hardware clock, if it has one.
    fn ptp_clock(&self) -> Option<&'static dyn PtpClock> {
        None
    }

    /// Sends a frame, and says when it went by the clock's counter, if the interface can. It may wait a
    /// little, for the frame to go.
    fn send_timestamped(&self, frame: &[u8]) -> Result<Option<i64>, EthernetError> {
        self.send(frame).map(|()| None)
    }

    /// Takes a frame, with when it came by the clock's counter, if the interface timestamped it.
    fn receive_timestamped(&self, buffer: &mut [u8]) -> Result<Option<Arrival>, EthernetError> {
        Ok(self.receive(buffer)?.map(|length| Arrival {
            length,
            timestamp: None,
        }))
    }

    /// Which PTP messages to timestamp on arrival, if it can only do some, by the first byte of their header:
    /// transportSpecific and messageType.
    fn timestamp_kind(&self, _first_byte: u8) {}

    /// Has `wake` called, from its interrupt handler, whenever frames may have come. One that has no
    /// interrupt never calls it, and has to be looked at.
    fn set_wake(&self, _wake: &'static fn()) {}

    /// Lets in multicast frames to these addresses only, as far as its filter can tell them apart, or every
    /// multicast frame with none given, which is how it starts. One with no filter takes them all anyway, as
    /// virtio-net without its control queue does. `Busy` is to be tried again.
    fn set_multicast_filter(&self, _groups: Option<&[[u8; 6]]>) -> Result<(), EthernetError> {
        Ok(())
    }

    /// How many interrupts it's had, for tests and anyone curious. Zero for one that's looked at instead.
    fn interrupts(&self) -> u32 {
        0
    }
}

/// The interface a device provides, if it does.
pub fn of(device: &Device) -> Option<&'static dyn Ethernet> {
    device.api::<&'static dyn Ethernet>().copied()
}
