//! A mailbox on an ivshmem doorbell, between two machines: channel `n` is vector `n`, and a message carries no
//! data, as on most of Zephyr's mailboxes for the IPC service. It's for ICMsg and RPMsg, whose data is in the
//! shared memory. Not in Zephyr, which only has IPM on ivshmem.
//!
//! The server numbers machines as they connect, so neither knows the other's ID from its devicetree: each says
//! its own in its slot of a table in the shared memory, `hermes_kcore::ivshmem::peers`, and rings whoever's in the
//! other. Until the other's said, there's nobody to ring.

use super::{Mbox, MboxError};
use crate::bus::{IrqCell, Mmio};
use crate::virtualization::ivshmem::{Ivshmem, VECTORS};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_kcore::ivshmem::peers;
use hermes_kcore::mbox::MboxCallback;

pub struct IvshmemMbox {
    table: usize,
    slot: usize,
    callbacks: IrqCell<[Option<MboxCallback>; VECTORS]>,
    enabled: AtomicU32,
    /// Channels rung and not yet taken by `receive`.
    pending: AtomicU32,
}

impl IvshmemMbox {
    pub const fn new(table: usize, slot: usize) -> Self {
        Self {
            table,
            slot,
            callbacks: IrqCell::new([None; VECTORS]),
            enabled: AtomicU32::new(0),
            pending: AtomicU32::new(0),
        }
    }

    /// Says this machine's ID in its slot, and has `ring` called for each vector.
    pub fn init(&self, ivshmem: &'static Ivshmem, ring: fn(usize, u16)) -> Result<(), i32> {
        if !ivshmem.is_started() || ivshmem.vectors() == 0 || self.slot >= peers::SLOTS {
            return Err(-19);
        }
        let (shared, size) = ivshmem.mem();
        if self.table + peers::SIZE > size {
            return Err(-22);
        }
        peers::publish(&mut Mmio(shared), self.table, self.slot, ivshmem.id());
        for vector in 0..ivshmem.vectors() {
            ivshmem
                .set_handler(vector, Some((ring, 0)))
                .map_err(|error| error.errno())?;
        }
        Ok(())
    }

    /// The other machine's ID, once it's said it.
    pub fn peer(&self, ivshmem: &Ivshmem) -> Option<u32> {
        let (shared, _) = ivshmem.mem();
        peers::other(&mut Mmio(shared), self.table, self.slot)
    }

    /// For a ring of `vector`: its callback if it's enabled, and it's pending for `receive`.
    pub fn ring(&self, vector: u16) {
        let channel = u32::from(vector);
        self.pending.fetch_or(1 << channel, Ordering::AcqRel);
        if self.enabled.load(Ordering::Acquire) & 1 << channel == 0 {
            return;
        }
        if let Some((callback, arg)) = self.callbacks.with(|callbacks| callbacks[usize::from(vector)]) {
            callback(arg, channel);
        }
    }

    pub fn send(&self, ivshmem: &Ivshmem, channel: u32, message: &[u8]) -> Result<(), MboxError> {
        if !message.is_empty() {
            return Err(MboxError::TooLong);
        }
        let vector = u16::try_from(channel).map_err(|_| MboxError::InvalidChannel)?;
        let peer = self.peer(ivshmem).ok_or(MboxError::NoPeer)?;
        ivshmem.int_peer(peer, vector).map_err(|_| MboxError::InvalidChannel)
    }

    pub fn receive(&self, channels: u32, channel: u32) -> Result<Option<usize>, MboxError> {
        if channel >= channels {
            return Err(MboxError::InvalidChannel);
        }
        let was = self.pending.fetch_and(!(1 << channel), Ordering::AcqRel);
        Ok((was & 1 << channel != 0).then_some(0))
    }

    pub fn register_callback(
        &self,
        channels: u32,
        channel: u32,
        callback: Option<MboxCallback>,
    ) -> Result<(), MboxError> {
        if channel >= channels {
            return Err(MboxError::InvalidChannel);
        }
        self.callbacks.with(|callbacks| callbacks[channel as usize] = callback);
        Ok(())
    }

    pub fn set_enabled(&self, channels: u32, channel: u32, enabled: bool) -> Result<(), MboxError> {
        if channel >= channels {
            return Err(MboxError::InvalidChannel);
        }
        if enabled {
            self.enabled.fetch_or(1 << channel, Ordering::AcqRel);
        } else {
            self.enabled.fetch_and(!(1 << channel), Ordering::AcqRel);
        }
        Ok(())
    }
}

macro_rules! define_ivshmem_mbox {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static MBOX: IvshmemMbox = IvshmemMbox::new(node::PEER_TABLE as usize, node::SLOT as usize);

            /// The doorbell the devicetree names, once it's started.
            static IVSHMEM: crate::bus::SetOnce<Ivshmem> = crate::bus::SetOnce::new();

            fn ivshmem() -> &'static Ivshmem {
                // Only reached through the device, which isn't ready until `init` has set it.
                IVSHMEM.get().expect("ivshmem mailbox before its doorbell")
            }

            struct Api;

            impl Mbox for Api {
                fn channels(&self) -> u32 {
                    u32::from(ivshmem().vectors())
                }
                fn mtu(&self) -> usize {
                    0
                }
                fn send(&self, channel: u32, message: &[u8]) -> Result<(), MboxError> {
                    MBOX.send(ivshmem(), channel, message)
                }
                fn receive(&self, channel: u32, _out: &mut [u8]) -> Result<Option<usize>, MboxError> {
                    MBOX.receive(self.channels(), channel)
                }
                fn register_callback(&self, channel: u32, callback: Option<MboxCallback>) -> Result<(), MboxError> {
                    MBOX.register_callback(self.channels(), channel, callback)
                }
                fn set_enabled(&self, channel: u32, enabled: bool) -> Result<(), MboxError> {
                    MBOX.set_enabled(self.channels(), channel, enabled)
                }
            }

            static API: crate::mbox::MboxRef = &Api;

            fn ring(_arg: usize, vector: u16) {
                MBOX.ring(vector);
            }

            fn init(_device: &'static Device) -> Result<(), i32> {
                let doorbell = *crate::bus::parent_api::<&'static Ivshmem>(node::IVSHMEM::PATH)?;
                IVSHMEM.set(doorbell);
                MBOX.init(doorbell, ring)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PostKernel,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_hermes_ivshmem_mbox!(define_ivshmem_mbox);
