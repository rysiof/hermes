//! IEEE 802.15.4, the MAC under 6LoWPAN and Thread: its frames in [`frame`], and in [`mac`] how a device
//! that isn't beaconing gets the channel, retransmits until it's acknowledged, and decides what's for it.
//! The radio is the driver's, and the kernel's `hermes::net::ieee802154` puts the two together. See
//! docs/DESIGN.md §7.50.
//!
//! What isn't here: beacons and the superframe, so slotted CSMA-CA and GTS; association, scanning and the
//! rest of the MAC's commands; frame security, which Thread puts on every data frame; 2015's frames and
//! their information elements, and with them CSL and enhanced acknowledgements.

pub mod frame;
pub mod mac;

#[cfg(test)]
mod tests;
