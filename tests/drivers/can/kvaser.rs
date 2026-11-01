//! Two of QEMU's `kvaser_pci`, each an SJA1000, on one bus. QEMU's doesn't do self test mode, so
//! `Mode::Loopback` is only checked against the model of the part in `kcore`.
#![no_std]
#![no_main]

/// What goes in a FIFO of 64 bytes, at 11 bytes each for 8 of data and a standard identifier.
const FIFO_FRAMES: u32 = 5;
/// What's sent to overrun it, which is when it says so.
const OVERRUN_AFTER: u32 = FIFO_FRAMES + 1;

/// QEMU's SJA1000 stores a remote frame with as many bytes of nothing after it as it says it wants, and
/// then lets go of it without them, so that what follows is read from the wrong place. A real one
/// stores no data for it. So remote frames here can only ask for nothing, and those that ask for
/// something are only checked against the model of the part in `kcore`.
const REMOTE_LENS: [u8; 2] = [0, 0];

include!("common.rs");

hermes::ktest_main!("can_kvaser");
