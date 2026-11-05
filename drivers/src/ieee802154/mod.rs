//! The IEEE 802.15.4 radio class, as Zephyr's `ieee802154_radio_api`: a radio that receives on a channel,
//! acknowledges what's for this device as it comes, and sends one frame at a time, waiting for its
//! acknowledgement. CSMA-CA and retransmission are the MAC's, in `hermes_kcore::ieee802154::mac`, and the
//! kernel's `hermes::net::ieee802154` drives them on this. See docs/DESIGN.md §7.50.
//!
//! Nothing here waits: an interrupt handler moves the radio on, and calls back when a frame's come or a
//! transmission's done, for the kernel to wake whoever's waiting.

use hermes_kcore::device::Device;
pub use hermes_kcore::ieee802154::mac::Identity;

#[cfg(CONFIG_IEEE802154_NRF5)]
pub mod nrf5;

/// Why the radio didn't do something.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RadioError {
    /// Busy receiving, or sending something else: try again.
    Busy,
    /// A channel the radio hasn't got, or a frame too long for it.
    Invalid,
    /// It isn't started.
    Off,
}

/// How a transmission is getting on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TxState {
    /// Nothing sent since the last was taken.
    Idle,
    /// On its way out.
    Sending,
    /// Gone, and listening for its acknowledgement.
    AwaitingAck,
    /// Gone, and acknowledged or not: a frame that didn't ask for one isn't.
    Done { acked: bool },
}

/// What a radio has been doing, for the shell and for tests.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RadioStats {
    pub rx_frames: u32,
    pub rx_bad_fcs: u32,
    pub rx_not_for_us: u32,
    pub rx_dropped_full: u32,
    pub acks_sent: u32,
    pub tx_frames: u32,
    pub acks_received: u32,
}

/// An 802.15.4 radio, found through its device as `&'static dyn Radio`, which `of` does.
pub trait Radio: Sync {
    /// The device's EUI-64, as it reads.
    fn extended_address(&self) -> u64;
    /// Starts it listening on a channel, 11 to 26, as this device, calling `notify` from its interrupt
    /// handler when a frame's come or a transmission's done.
    fn start(&self, channel: u8, identity: Identity, notify: fn()) -> Result<(), RadioError>;
    /// Who it acknowledges for, from now on: the PAN and short address can change after it's started.
    fn set_identity(&self, identity: Identity);
    /// A clear channel assessment: false while a frame's coming in.
    fn channel_clear(&self) -> bool;
    /// Starts sending a PSDU, its FCS and all, at once; with `ack`, then listens for an acknowledgement of
    /// that sequence number until [`Radio::tx_state`] is taken.
    fn transmit(&self, psdu: &[u8], ack: Option<u8>) -> Result<(), RadioError>;
    /// How the last transmission is getting on. Once it's gone, `AwaitingAck` or `Done`, taking it makes
    /// the radio `Idle` again, and any acknowledgement that comes after is too late.
    fn tx_state(&self, take: bool) -> TxState;
    /// Takes the next PSDU that's come in for this device, its FCS checked, and returns its length.
    fn receive(&self, buffer: &mut [u8]) -> Option<usize>;
    fn stats(&self) -> RadioStats;
}

/// The radio a device provides, if it does.
pub fn of(device: &Device) -> Option<&'static dyn Radio> {
    device.api::<&'static dyn Radio>().copied()
}
