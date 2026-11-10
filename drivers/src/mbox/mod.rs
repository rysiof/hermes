//! Mailboxes. What one is and the BCM2835's protocol are in `hermes_kcore::mbox`.

pub use hermes_kcore::mbox::{Mbox, MboxError};

/// How to find a mailbox, by its class alone.
pub type MboxRef = &'static dyn Mbox;

#[cfg(CONFIG_MBOX_IVSHMEM)]
pub mod ivshmem;

#[cfg(CONFIG_MBOX_BCM2835)]
pub mod bcm2835 {
    //! Between the ARM and the VideoCore on a Raspberry Pi. It's polled: nothing's connected to its
    //! interrupt. The firmware's properties on top are `property`.

    use super::*;
    use crate::bus::{BusLock, Mmio};
    use core::cell::UnsafeCell;
    use hermes_kcore::mbox::bcm2835::{CHANNEL_PROPERTY, CHANNELS, Mailbox};
    use hermes_kcore::mbox::property;

    unsafe extern "Rust" {
        /// Puts what's been written where a device can see it.
        safe fn hermes_dma_clean(address: usize, size: usize);
        /// Has the next read of this come from where a device can have written it.
        safe fn hermes_dma_forget(address: usize, size: usize);
    }

    /// Bytes in a message: the word, which is 28 bits above the channel.
    const MTU: usize = 4;
    /// What the firmware's memory holds: its view of the ARM's memory, through the caches.
    const BUS_ALIAS: u32 = 0xc000_0000;

    /// Where a request goes for the firmware to answer in place. It has to be 16-aligned, as a message
    /// only has the top 28 bits of an address.
    #[repr(C, align(64))]
    struct RequestBuffer(UnsafeCell<[u32; property::WORDS]>);

    // SAFETY: only reached with `Chip::inner` held, and while the firmware's not looking.
    unsafe impl Sync for RequestBuffer {}

    static REQUEST: RequestBuffer = RequestBuffer(UnsafeCell::new([0; property::WORDS]));

    pub struct Chip {
        inner: BusLock<Mailbox<Mmio>>,
    }

    impl Chip {
        pub const fn new(base: usize) -> Self {
            Self {
                inner: BusLock::new(Mailbox::new(Mmio(base))),
            }
        }

        /// One tag to the firmware and back, as a request in shared memory.
        pub fn property(
            &self,
            tag: u32,
            values: &[u32],
            response_words: usize,
        ) -> Result<[u32; property::MAX_VALUES], MboxError> {
            let words = property::build(tag, values, response_words)?;
            let mut mailbox = self.inner.lock().ok_or(MboxError::Busy)?;
            let buffer = REQUEST.0.get();
            let address = buffer as usize;
            // SAFETY: the mailbox is held, so nobody else is using this, and the last request has been
            // answered, or the firmware's given up on it.
            unsafe { buffer.write_volatile(words) };
            hermes_dma_clean(address, core::mem::size_of_val(&words));
            mailbox.send(CHANNEL_PROPERTY, BUS_ALIAS | address as u32)?;
            let answer = mailbox.wait(CHANNEL_PROPERTY)?;
            if answer != BUS_ALIAS | address as u32 {
                return Err(MboxError::Device);
            }
            hermes_dma_forget(address, core::mem::size_of_val(&words));
            // SAFETY: as above, and the firmware's answered.
            let words = unsafe { buffer.read_volatile() };
            property::parse(&words, tag, response_words)
        }
    }

    impl Mbox for Chip {
        fn channels(&self) -> u32 {
            CHANNELS as u32
        }

        fn mtu(&self) -> usize {
            MTU
        }

        fn send(&self, channel: u32, message: &[u8]) -> Result<(), MboxError> {
            let word: [u8; MTU] = message.try_into().map_err(|_| MboxError::TooLong)?;
            self.inner
                .lock()
                .ok_or(MboxError::Busy)?
                .send(channel, u32::from_le_bytes(word))
        }

        fn receive(&self, channel: u32, out: &mut [u8]) -> Result<Option<usize>, MboxError> {
            let Some(word) = self.inner.lock().ok_or(MboxError::Busy)?.receive(channel)? else {
                return Ok(None);
            };
            let bytes = word.to_le_bytes();
            let out = out.get_mut(..MTU).ok_or(MboxError::TooLong)?;
            out.copy_from_slice(&bytes);
            Ok(Some(MTU))
        }
    }

    /// A machine has the one, which is what firmware's properties are for.
    pub static MBOX: Chip = Chip::new(hermes_dt::labels::mbox0::REG_ADDR);
    static API: MboxRef = &MBOX;

    hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::labels::mbox0, level = PreKernel1, api = &API);
}
