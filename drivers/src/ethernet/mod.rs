//! The network interface class: frames in and out, and nothing above them. There's no stack here.

use hermes_kcore::device::Device;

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
}

/// The interface a device provides, if it does.
pub fn of(device: &Device) -> Option<&'static dyn Ethernet> {
    device.api::<&'static dyn Ethernet>().copied()
}
