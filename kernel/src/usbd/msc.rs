//! Mass storage, `USBD_MSC_CLASS`, as Zephyr's `usbd_msc`: one logical unit, a RAM disk of
//! `DISK_RAM_VOLUME_SIZE` KiB, which the application can fill before the host looks and read after.

use super::lock;
pub use hermes_kcore::usbd::msc::BLOCK;
use hermes_kcore::usbd::msc::{Msc, RamDisk};

/// How many blocks the disk has.
pub const BLOCKS: usize = hermes_config::DISK_RAM_VOLUME_SIZE as usize * 1024 / BLOCK;

pub(crate) type Disk = Msc<RamDisk<BLOCKS>>;

pub(crate) const fn new_disk() -> Disk {
    Msc::new(RamDisk::new(), *b"Hermes  ", *b"RAM disk        ")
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

/// Whether the host may write to it.
pub fn set_read_only(read_only: bool) {
    lock().functions.msc.lun().read_only = read_only;
}
