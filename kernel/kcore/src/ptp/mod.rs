//! IEEE 1588-2019's Precision Time Protocol, and IEEE 802.1AS-2020's profile of it, gPTP, for an ordinary
//! clock with one port: the messages, the best master clock algorithm, the port's states, the delay
//! request-response and peer delay mechanisms, a PI servo, and a clock for it to steer.
//!
//! Nothing here has a clock or a device: `hermes::ptp` hands each frame in with the local time it came,
//! says when each event message went, and keeps the [`clock::SoftClock`] that's steered.

pub mod bmca;
pub mod clock;
pub mod message;
pub mod port;
pub mod servo;
pub mod transport;

#[cfg(test)]
mod tests;
