//! Storage, with no hardware in sight: what a disk and a flash chip are, and the protocols
//! spoken to them. Hardware drivers implement the small traits at the bottom of each protocol.

pub mod ahci;
pub mod flash_disk;
pub mod nvme;
pub mod nvs;
pub mod partition;
#[cfg(test)]
pub(crate) mod power_flash;
pub mod sd_spi;
pub mod sdhost;
pub mod sdmmc;
pub mod sim;
pub mod spi_nor;
pub mod zms;

/// All disks here use this sector size. 4 KiB native disks aren't handled.
pub const SECTOR_SIZE: usize = 512;

/// Why a storage operation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StorageError {
    /// Past the end of the device.
    OutOfRange,
    /// Not aligned as the device needs, or a buffer of the wrong size.
    Misaligned,
    /// Nothing is there: no card in the slot, or no chip answering.
    NoDevice,
    /// The device didn't answer in time.
    Timeout,
    /// The device reported a failure.
    Device,
    /// A flash write would need bits to go from 0 to 1, so it needs erasing first.
    NotErased,
    /// The device is something this code doesn't handle.
    Unsupported,
    /// Someone else has the device open.
    Busy,
    /// It's marked as not to be changed.
    ReadOnly,
}

/// A disk: fixed-size sectors, each readable and writable.
pub trait BlockDevice {
    fn sector_count(&self) -> u64;
    /// Reads whole sectors, as many as `buffer` holds.
    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError>;
    /// Writes whole sectors, as many as `data` holds.
    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError>;
    /// Makes sure everything written so far has reached the medium.
    fn flush(&mut self) -> Result<(), StorageError>;
}

/// What a flash device looks like.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FlashGeometry {
    pub size: usize,
    /// The smallest amount that can be erased.
    pub erase_size: usize,
    /// Writes must be a multiple of this, at an offset that's one too.
    pub write_size: usize,
}

/// Flash: readable by byte, but erased in big blocks, and a write can only clear bits.
pub trait Flash {
    fn geometry(&self) -> FlashGeometry;
    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError>;
    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError>;
    /// Sets a range to all ones. Offset and length are multiples of the erase size.
    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError>;
}

/// Checks a request against a device's size, as every implementation has to.
pub fn check_range(offset: usize, length: usize, size: usize) -> Result<(), StorageError> {
    match offset.checked_add(length) {
        Some(end) if end <= size => Ok(()),
        _ => Err(StorageError::OutOfRange),
    }
}

/// Checks whole sectors in range, and returns how many a buffer covers.
pub fn check_sectors(sector: u64, length: usize, count: u64) -> Result<u64, StorageError> {
    if !length.is_multiple_of(SECTOR_SIZE) {
        return Err(StorageError::Misaligned);
    }
    let sectors = (length / SECTOR_SIZE) as u64;
    match sector.checked_add(sectors) {
        Some(end) if end <= count => Ok(sectors),
        _ => Err(StorageError::OutOfRange),
    }
}
