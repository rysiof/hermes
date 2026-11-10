//! Mass storage, `USBD_MSC_CLASS`, as Zephyr's `usbd_msc`: one logical unit, a RAM disk of
//! `DISK_RAM_VOLUME_SIZE` KiB, which the application can fill before the host looks and read after.

use super::lock;
use hermes_kcore::storage::StorageError;
pub use hermes_kcore::usbd::msc::BLOCK;
use hermes_kcore::usbd::msc::Msc;

/// How many blocks the disk has.
pub const BLOCKS: usize = hermes_config::DISK_RAM_VOLUME_SIZE as usize * 1024 / BLOCK;

pub(crate) type Disk = Msc<hermes_kcore::usbd::msc::RamDisk<BLOCKS>>;

pub(crate) const fn new_disk() -> Disk {
    Msc::new(
        hermes_kcore::usbd::msc::RamDisk::new(),
        *b"Hermes  ",
        *b"RAM disk        ",
    )
}

/// Reads a block of the disk, as the host left it.
pub fn read_block(block: usize, out: &mut [u8; BLOCK]) -> bool {
    if block >= BLOCKS {
        return false;
    }
    out.copy_from_slice(lock().functions.msc.lun().block(block));
    true
}

/// Writes a block of the disk, for the host to find.
pub fn write_block(block: usize, data: &[u8; BLOCK]) -> bool {
    if block >= BLOCKS {
        return false;
    }
    lock().functions.msc.lun().block_mut(block).copy_from_slice(data);
    true
}

/// The disk as the device's own block device, for its own filesystem: what the host wrote, and what it's
/// to find. Nothing stops both at once, so the device's application has to leave it to the host while it
/// uses it, as with any removable disk.
pub struct RamDisk;

/// The RAM disk, as a block device.
pub fn disk() -> RamDisk {
    RamDisk
}

impl hermes_kcore::storage::BlockDevice for RamDisk {
    fn sector_count(&self) -> u64 {
        BLOCKS as u64
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        let count = hermes_kcore::storage::check_sectors(sector, buffer.len(), BLOCKS as u64)?;
        let mut stack = lock();
        for (index, out) in buffer.chunks_mut(BLOCK).enumerate().take(count as usize) {
            out.copy_from_slice(stack.functions.msc.lun().block(sector as usize + index));
        }
        Ok(())
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        let count = hermes_kcore::storage::check_sectors(sector, data.len(), BLOCKS as u64)?;
        let mut stack = lock();
        let lun = stack.functions.msc.lun();
        if lun.read_only {
            return Err(StorageError::ReadOnly);
        }
        for (index, block) in data.chunks(BLOCK).enumerate().take(count as usize) {
            lun.block_mut(sector as usize + index).copy_from_slice(block);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        Ok(())
    }
}

/// Whether the host may write to it.
pub fn set_read_only(read_only: bool) {
    lock().functions.msc.lun().read_only = read_only;
}
