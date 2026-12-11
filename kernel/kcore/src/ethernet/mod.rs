//! Ethernet controllers with rings or FIFOs of their own, as opposed to virtio's: what each does with its
//! registers and the memory it shares, decided here and tested on the host against models of the parts.
//! The drivers in `hermes_drivers::ethernet` only open the real registers and memory.
//!
//! - [`intel`]: Intel's 82574L (`e1000e`) and 82576 (`igb`), on PCI, with descriptor rings in memory, and
//!   the 82576's IEEE 1588 clock and timestamps.
//! - [`gem`]: Cadence's GEM, as on the FU540, Zynq-7000 and ZynqMP, with descriptor rings in memory.
//! - [`lan9118`]: SMSC's LAN9118 family, as on Arm's MPS2 boards, whose frames go through FIFOs of
//!   registers.
//! - [`stellaris`]: TI's Stellaris controller, as on the LM3S6965, whose frames go through FIFOs too, each received
//!   one after its length.

pub mod gem;
pub mod intel;
pub mod lan9118;
#[cfg(test)]
pub(crate) mod models;
pub mod stellaris;

/// A frame with its destination address and all after it, but not its check sequence, which the
/// controller adds and takes off.
pub const MIN_FRAME: usize = 14;
pub const MAX_FRAME: usize = 14 + 1500;

/// Why a frame couldn't be sent or received.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameError {
    /// A frame longer or shorter than Ethernet has.
    BadLength,
    /// The buffer given is too small for this frame, which has been dropped.
    TooSmall,
    /// Everything the controller has to send from is in use. Try again soon.
    Full,
    /// The controller isn't answering as it should, and has been left alone.
    Failed,
}

/// Why a controller couldn't be started.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StartError {
    /// It didn't come out of reset, or isn't the part it's meant to be.
    NotResponding,
    /// Its shared memory isn't where it can reach, or isn't as big as it needs.
    BadMemory,
}

impl StartError {
    /// As a negative errno, as device init functions return.
    pub const fn code(self) -> i32 {
        match self {
            Self::NotResponding => -19,
            Self::BadMemory => -22,
        }
    }
}

/// What's been counted, for tests and for anyone who wants to know.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Counts {
    pub sent: u32,
    pub received: u32,
    /// Frames thrown away for errors the controller reported, for being too long for a buffer, or for
    /// being in pieces.
    pub dropped: u32,
}

/// A MAC address that could be a station's: not all zeros, and not a group address.
pub fn usable_mac(mac: [u8; 6]) -> bool {
    mac != [0; 6] && mac[0] & 1 == 0
}
