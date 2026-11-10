//! QEMU's inter-VM shared memory device, `ivshmem-plain` and `ivshmem-doorbell`, as Zephyr's `virt_ivshmem`
//! drives it, from QEMU's docs/specs/ivshmem-spec.rst: what's decided about it, apart from the device. See
//! docs/DESIGN.md §7.65.
//!
//! It's a PCI function, 1af4:1110, with up to three regions: BAR 0, 256 bytes of registers; BAR 1, the MSI-X
//! table, only for a doorbell; and BAR 2, the shared memory, which every machine on the same memory sees. A
//! doorbell's peers each have an ID from the server, which `IVPosition` says, and interrupt one another by
//! writing a peer's ID and a vector to `Doorbell`. A doorbell interrupts only by MSI-X: a vector's message is
//! dropped, not held, while MSI-X is off.
//!
//! Where nothing takes a message, as on Arm's and RISC-V's `virt` here, which have no ITS or IMSIC, each vector's
//! message is sent to a word in memory, a [`Mailbox`], which is looked at instead.

use crate::regs::Regs;

pub const VENDOR: u16 = 0x1af4;
pub const DEVICE: u16 = 0x1110;
/// Revision 1, since QEMU 2.6, has `IVPosition` right from the start and no INTx at all.
pub const REVISION: u8 = 1;

pub const BAR_REGISTERS: u8 = 0;
pub const BAR_MSIX: u8 = 1;
pub const BAR_SHARED: u8 = 2;

/// Registers in BAR 0.
pub const INTR_MASK: usize = 0x00;
pub const INTR_STATUS: usize = 0x04;
pub const IV_POSITION: usize = 0x08;
pub const DOORBELL: usize = 0x0c;
pub const REGISTERS_SIZE: usize = 0x100;
/// How much room BAR 1 is given, for the MSI-X table and its pending bits.
pub const MSIX_SIZE: usize = 0x1000;

/// The most vectors a doorbell can be rung on: QEMU takes the vector from the bottom 8 bits of the doorbell,
/// not the 16 the spec gives it, so a higher one would ring another.
pub const MAX_VECTORS: u16 = 256;
pub const MAX_PEER: u32 = 0xffff;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IvshmemError {
    /// It's `ivshmem-plain`, which has no doorbell.
    NoDoorbell,
    NoSuchVector,
    NoSuchPeer,
    /// The regions don't fit where the devicetree puts them.
    Placement,
    NotStarted,
}

impl IvshmemError {
    pub const fn errno(self) -> i32 {
        match self {
            Self::NoDoorbell => -134,                                       // ENOTSUP
            Self::NoSuchVector | Self::NoSuchPeer | Self::Placement => -22, // EINVAL
            Self::NotStarted => -19,                                        // ENODEV
        }
    }
}

/// The word that rings `peer` on `vector`, for a device with `vectors` of them.
pub fn doorbell(peer: u32, vector: u16, vectors: u16) -> Result<u32, IvshmemError> {
    if vectors == 0 {
        return Err(IvshmemError::NoDoorbell);
    }
    if vector >= vectors.min(MAX_VECTORS) {
        return Err(IvshmemError::NoSuchVector);
    }
    if peer > MAX_PEER {
        return Err(IvshmemError::NoSuchPeer);
    }
    Ok(peer << 16 | u32::from(vector))
}

/// Rings `peer` on `vector`.
pub fn ring(regs: &mut impl Regs, peer: u32, vector: u16, vectors: u16) -> Result<(), IvshmemError> {
    let word = doorbell(peer, vector, vectors)?;
    regs.write(DOORBELL, word);
    Ok(())
}

/// This machine's ID among the peers. It's 0 for `ivshmem-plain`, which has none, as it is for peer 0.
pub fn position(regs: &mut impl Regs) -> u32 {
    regs.read(IV_POSITION)
}

/// Where each region goes: the shared memory at the bottom of the devicetree's window, aligned to its size
/// as a BAR must be, then the registers, then the MSI-X table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Placement {
    pub shared: u64,
    pub registers: u64,
    pub msix: u64,
    /// How much of the window it takes, all of it.
    pub end: u64,
}

pub fn place(window: u64, window_size: u64, shared_size: u64) -> Result<Placement, IvshmemError> {
    if !shared_size.is_power_of_two() || !window.is_multiple_of(shared_size) {
        return Err(IvshmemError::Placement);
    }
    let registers = window + shared_size;
    let msix = registers + MSIX_SIZE as u64;
    let end = msix + MSIX_SIZE as u64;
    if end - window > window_size {
        return Err(IvshmemError::Placement);
    }
    Ok(Placement {
        shared: window,
        registers,
        msix,
        end,
    })
}

// It swaps, which a core without read-modify-write atomics can't: none of those has PCI here.
#[cfg(target_has_atomic = "32")]
/// Where a vector's message goes when nothing takes messages: a word each, which the device writes its data to,
/// [`MESSAGE`], and which is taken back to 0 when it's been seen.
pub struct Mailbox<const N: usize> {
    words: [core::sync::atomic::AtomicU32; N],
}

/// What's written: anything but 0 would do.
pub const MESSAGE: u32 = 1;

#[cfg(target_has_atomic = "32")]
impl<const N: usize> Mailbox<N> {
    pub const fn new() -> Self {
        Self {
            words: [const { core::sync::atomic::AtomicU32::new(0) }; N],
        }
    }

    /// The address of a vector's word, for its MSI-X entry.
    pub fn address(&self, vector: usize) -> Option<usize> {
        self.words.get(vector).map(|word| word.as_ptr() as usize)
    }

    /// The vectors that have rung since this was last asked, a bit each, and each taken back.
    pub fn take(&self) -> u32 {
        let mut rung = 0;
        for (vector, word) in self.words.iter().enumerate().take(32) {
            if word.swap(0, core::sync::atomic::Ordering::AcqRel) != 0 {
                rung |= 1 << vector;
            }
        }
        rung
    }
}

#[cfg(target_has_atomic = "32")]
impl<const N: usize> Default for Mailbox<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Two machines on one memory, each told by its devicetree which of two slots is its own, say their IDs to one
/// another in a table in the shared memory, so that each knows whose doorbell to ring: the server gives IDs in
/// the order machines connect, which nothing here decides. Not in Zephyr, whose IPM is told the peer each time.
pub mod peers {
    use super::{MAX_PEER, Regs};

    /// "HP" above a published ID, so that memory that's only been zeroed says nobody's there.
    const TAG: u32 = 0x4850_0000;
    const TAG_MASK: u32 = 0xffff_0000;
    pub const SLOTS: usize = 2;
    /// The table's size in the shared memory.
    pub const SIZE: usize = 4 * SLOTS;

    /// Says that `slot` is this machine, with `id`.
    pub fn publish(shared: &mut impl Regs, table: usize, slot: usize, id: u32) {
        debug_assert!(slot < SLOTS && id <= MAX_PEER);
        shared.write(table + 4 * (slot % SLOTS), TAG | (id & MAX_PEER));
    }

    /// The other machine's ID, once it's said it.
    pub fn other(shared: &mut impl Regs, table: usize, slot: usize) -> Option<u32> {
        let word = shared.read(table + 4 * ((slot + 1) % SLOTS));
        (word & TAG_MASK == TAG).then_some(word & MAX_PEER)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    struct Words(Vec<u32>);

    impl Regs for Words {
        fn read(&mut self, offset: usize) -> u32 {
            self.0[offset / 4]
        }
        fn write(&mut self, offset: usize, value: u32) {
            self.0[offset / 4] = value;
        }
    }

    #[test]
    fn the_doorbell_has_the_peer_above_the_vector() {
        assert_eq!(doorbell(3, 1, 2), Ok(0x0003_0001));
        assert_eq!(doorbell(0xffff, 0, 1), Ok(0xffff_0000));
        let mut regs = Words(vec![0; 64]);
        ring(&mut regs, 7, 1, 4).unwrap();
        assert_eq!(regs.0[DOORBELL / 4], 0x0007_0001);
    }

    #[test]
    fn a_vector_or_peer_that_cant_be_is_refused() {
        assert_eq!(doorbell(1, 2, 2), Err(IvshmemError::NoSuchVector));
        assert_eq!(doorbell(0x1_0000, 0, 2), Err(IvshmemError::NoSuchPeer));
        assert_eq!(doorbell(1, 0, 0), Err(IvshmemError::NoDoorbell));
        // QEMU reads only the bottom byte for the vector, so 256 would be 0.
        assert_eq!(doorbell(1, 256, 1024), Err(IvshmemError::NoSuchVector));
        assert_eq!(doorbell(1, 255, 1024), Ok(0x0001_00ff));
        let mut regs = Words(vec![0; 64]);
        assert!(ring(&mut regs, 1, 2, 2).is_err());
        assert_eq!(regs.0[DOORBELL / 4], 0, "nothing's rung");
    }

    #[test]
    fn regions_go_in_the_window_with_the_shared_memory_aligned() {
        let placement = place(0xc100_0000, 0x20_0000, 0x10_0000).unwrap();
        assert_eq!(placement.shared, 0xc100_0000);
        assert_eq!(placement.registers, 0xc110_0000);
        assert_eq!(placement.msix, 0xc110_1000);
        assert_eq!(placement.end, 0xc110_2000);
        assert_eq!(place(0xc108_0000, 0x20_0000, 0x10_0000), Err(IvshmemError::Placement));
        assert_eq!(place(0xc100_0000, 0x10_0000, 0x10_0000), Err(IvshmemError::Placement));
        assert_eq!(place(0xc100_0000, 0x40_0000, 0x18_0000), Err(IvshmemError::Placement));
    }

    #[test]
    fn a_mailbox_word_is_taken_once() {
        let mailbox: Mailbox<4> = Mailbox::new();
        assert_eq!(mailbox.address(2), Some(mailbox.words[2].as_ptr() as usize));
        // As the device writes its message there.
        mailbox.words[2].store(MESSAGE, core::sync::atomic::Ordering::Relaxed);
        assert_eq!(mailbox.take(), 0b100);
        assert_eq!(mailbox.take(), 0);
        assert_eq!(mailbox.address(4), None);
    }

    #[test]
    fn each_machine_finds_the_other_in_the_table() {
        let mut shared = Words(vec![0; 16]);
        assert_eq!(peers::other(&mut shared, 8, 0), None, "zeroed memory is nobody");
        peers::publish(&mut shared, 8, 1, 0);
        assert_eq!(peers::other(&mut shared, 8, 0), Some(0), "ID 0 is somebody");
        assert_eq!(peers::other(&mut shared, 8, 1), None);
        peers::publish(&mut shared, 8, 0, 5);
        assert_eq!(peers::other(&mut shared, 8, 1), Some(5));
    }
}
