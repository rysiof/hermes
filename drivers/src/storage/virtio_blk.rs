//! A virtio disk, as Zephyr's `drivers/disk/virtio_blk.c`. Found during boot and started when it's
//! opened, so that a disk costs nothing until something asks for it.

use crate::virtio::{DmaBlock, Memory, Transport, TryLock, find};
use core::sync::atomic::{AtomicBool, Ordering};
use hermes_kcore::storage::{BlockDevice, StorageError};
use hermes_kcore::virtio::blk::{MEMORY, VirtioBlk};
use hermes_kcore::virtio::{DEVICE_BLK, VirtioError};

/// A disk that may be open, found through its device.
pub struct DiskSlot {
    transport: TryLock<Option<Transport>>,
    open: AtomicBool,
    block: &'static DmaBlock<MEMORY>,
}

impl DiskSlot {
    const fn new(block: &'static DmaBlock<MEMORY>) -> Self {
        Self {
            transport: TryLock::new(None),
            open: AtomicBool::new(false),
            block,
        }
    }

    fn find(&self) -> Result<(), VirtioError> {
        *self.transport.try_lock().ok_or(VirtioError::Full)? = Some(find(DEVICE_BLK)?);
        Ok(())
    }

    /// Takes the device from reset to ready. Only one can be open at a time, as they share memory.
    pub fn open(&'static self) -> Result<VirtioDisk, StorageError> {
        if self.open.swap(true, Ordering::Acquire) {
            return Err(StorageError::Busy);
        }
        let opened = self
            .transport
            .try_lock()
            .and_then(|transport| *transport)
            .ok_or(StorageError::NoDevice)
            .and_then(|transport| Ok(VirtioBlk::new(transport, self.block.memory())?));
        match opened {
            Ok(disk) => Ok(VirtioDisk { disk, slot: self }),
            Err(error) => {
                self.open.store(false, Ordering::Release);
                Err(error)
            }
        }
    }
}

/// An open disk.
pub struct VirtioDisk {
    disk: VirtioBlk<Transport, Memory>,
    slot: &'static DiskSlot,
}

impl Drop for VirtioDisk {
    fn drop(&mut self) {
        self.slot.open.store(false, Ordering::Release);
    }
}

impl BlockDevice for VirtioDisk {
    fn sector_count(&self) -> u64 {
        self.disk.sector_count()
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        self.disk.read(sector, buffer)
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        self.disk.write(sector, data)
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        self.disk.flush()
    }
}

macro_rules! define_virtio_blk {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_kcore::device::Device;

            static BLOCK: DmaBlock<MEMORY> = DmaBlock::new();
            static SLOT: DiskSlot = DiskSlot::new(&BLOCK);

            fn init(_device: &'static Device) -> Result<(), i32> {
                SLOT.find().map_err(VirtioError::code)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                api = &SLOT,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_virtio_device2!(define_virtio_blk);
