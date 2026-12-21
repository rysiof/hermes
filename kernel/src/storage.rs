//! Disks and flash: what's on this board, ready to use directly or to put a filesystem on.

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
pub use hermes_kcore::storage::flash_disk::FlashDisk;
pub use hermes_kcore::storage::sdmmc::{Card, CardKind};
pub use hermes_kcore::storage::sim::{RamDisk, SimFlash};
pub use hermes_kcore::storage::spi_nor::{SpiBus, SpiNor};
pub use hermes_kcore::storage::{BlockDevice, Flash, FlashGeometry, SECTOR_SIZE, StorageError};

#[cfg(CONFIG_AHCI)]
pub mod ahci;
#[cfg(CONFIG_NVME)]
pub mod nvme;
#[cfg(CONFIG_DISK_DRIVER_SEMIHOST)]
pub mod semihost_disk;

/// A disk in the heap, gone when it's dropped. Good for tests and for scratch space.
pub fn ram_disk(bytes: usize) -> RamDisk<Vec<u8>> {
    RamDisk::new(vec![0; bytes])
}

/// Flash simulated in the heap, keeping to all of real flash's rules.
pub fn sim_flash(bytes: usize, erase_size: usize, write_size: usize) -> SimFlash<Vec<u8>> {
    SimFlash::new(vec![0; bytes], erase_size, write_size)
}

/// How many erase blocks a flash disk keeps in RAM. A filesystem's table, directory and data
/// each get one, which is what keeps it from erasing a block every time it changes direction.
const FLASH_DISK_BLOCKS: usize = 4;

/// Makes a disk of flash, by the erase block, using a cache from the heap.
///
/// It has no wear levelling, and losing power during a write can lose the erase block being
/// written, so it's fine for data that changes rarely, and wrong for anything else.
pub fn flash_as_disk<F: Flash>(flash: F) -> Result<FlashDisk<F, Box<[u8]>>, StorageError> {
    let cache = vec![0; FLASH_DISK_BLOCKS * flash.geometry().erase_size].into_boxed_slice();
    FlashDisk::new(flash, cache)
}

/// The SD card or eMMC in the board's slot, identified and ready.
#[cfg(CONFIG_STORAGE_SDHCI)]
pub fn sd_card() -> Result<Card<hermes_drivers::storage::sdhci::Sdhci>, StorageError> {
    let host = hermes_drivers::storage::sdhci::Sdhci::find().ok_or(StorageError::NoDevice)?;
    Card::new(host)
}

/// The SD card in the devicetree's first SPI slot, in SPI mode, identified and ready.
#[cfg(CONFIG_SPI_SDHC)]
pub fn spi_sd_card()
-> Result<hermes_kcore::storage::sd_spi::SpiCard<hermes_drivers::storage::sd_spi::SlotBus>, StorageError> {
    let slot = hermes_drivers::storage::sd_spi::first().ok_or(StorageError::NoDevice)?;
    hermes_kcore::storage::sd_spi::SpiCard::new(slot.bus()?)
}

/// The SD card on the BCM2835's SDHost, with GPIO 48 to 53 routed to it, identified and ready.
#[cfg(CONFIG_SDHC_BCM2835_SDHOST)]
pub fn sdhost_card() -> Result<Card<hermes_kcore::storage::sdhost::Sdhost<hermes_drivers::bus::Mmio>>, StorageError> {
    Card::new(hermes_drivers::storage::sdhost::open())
}

/// The SD card in the slot of the devicetree's first Xilinx SD host controller, identified and ready.
#[cfg(CONFIG_XLNX_SDHC)]
pub fn xlnx_sd_card() -> Result<Card<hermes_drivers::storage::sdhci::Sdhci>, StorageError> {
    let mut base = None;
    macro_rules! first {
        ($node:ident) => {
            base = base.or(Some(hermes_dt::nodes::$node::REG_ADDR));
        };
    }
    hermes_dt::dt_foreach_okay_xlnx_versal_8_9a!(first);
    Card::new(hermes_drivers::storage::sdhci::Sdhci::at(
        base.ok_or(StorageError::NoDevice)?,
    ))
}

/// The board's parallel NOR flash.
#[cfg(CONFIG_STORAGE_CFI_FLASH)]
pub fn cfi_flash() -> Result<hermes_drivers::storage::cfi_flash::CfiFlash, StorageError> {
    hermes_drivers::storage::cfi_flash::CfiFlash::probe()
}

/// A virtio disk, by its label in the devicetree. It starts afresh on being opened, and only one
/// can be open at a time.
#[cfg(CONFIG_VIRTIO_BLK)]
pub fn virtio_disk(label: &str) -> Result<hermes_drivers::storage::virtio_blk::VirtioDisk, StorageError> {
    let device = crate::device::get(label).ok_or(StorageError::NoDevice)?;
    let disk: &'static hermes_drivers::storage::virtio_blk::DiskSlot = device.api().ok_or(StorageError::NoDevice)?;
    disk.open()
}
