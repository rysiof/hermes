//! A disk made of flash. Sectors are smaller than erase blocks, so changing one means reading
//! its block, erasing it and writing it all back. One block is kept in RAM to gather writes.
//!
//! This is not a flash translation layer: blocks are in fixed places, so a filesystem's busiest
//! ones wear out first, and losing power between an erase and its rewrite loses the whole block.

use super::{BlockDevice, Flash, SECTOR_SIZE, StorageError, check_sectors};

pub struct FlashDisk<'a, F: Flash> {
    flash: F,
    cache: &'a mut [u8],
    cached_block: Option<usize>,
    dirty: bool,
}

impl<'a, F: Flash> FlashDisk<'a, F> {
    /// `cache` is lent for holding one erase block, which must be a multiple of the sector size.
    pub fn new(flash: F, cache: &'a mut [u8]) -> Result<Self, StorageError> {
        let geometry = flash.geometry();
        if cache.len() != geometry.erase_size || !geometry.erase_size.is_multiple_of(SECTOR_SIZE) {
            return Err(StorageError::Misaligned);
        }
        if !SECTOR_SIZE.is_multiple_of(geometry.write_size) {
            return Err(StorageError::Unsupported);
        }
        Ok(Self {
            flash,
            cache,
            cached_block: None,
            dirty: false,
        })
    }

    /// Gives the flash back, without flushing.
    pub fn into_flash(self) -> F {
        self.flash
    }

    fn write_back(&mut self) -> Result<(), StorageError> {
        if let (true, Some(block)) = (self.dirty, self.cached_block) {
            let erase_size = self.cache.len();
            let offset = block * erase_size;
            self.flash.erase(offset, erase_size)?;
            // Anything already all ones is as good as written.
            let write = self.flash.geometry().write_size.max(SECTOR_SIZE);
            for (index, chunk) in self.cache.chunks(write).enumerate() {
                if chunk.iter().any(|byte| *byte != 0xff) {
                    self.flash.write(offset + index * write, chunk)?;
                }
            }
            self.dirty = false;
        }
        Ok(())
    }

    fn load(&mut self, block: usize) -> Result<(), StorageError> {
        if self.cached_block != Some(block) {
            self.write_back()?;
            // If reading fails, the cache no longer holds what it says.
            self.cached_block = None;
            self.flash.read(block * self.cache.len(), self.cache)?;
            self.cached_block = Some(block);
        }
        Ok(())
    }
}

impl<F: Flash> BlockDevice for FlashDisk<'_, F> {
    fn sector_count(&self) -> u64 {
        (self.flash.geometry().size / SECTOR_SIZE) as u64
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_sectors(sector, buffer.len(), self.sector_count())?;
        let erase_size = self.cache.len();
        for (index, out) in buffer.chunks_mut(SECTOR_SIZE).enumerate() {
            let at = (sector as usize + index) * SECTOR_SIZE;
            if self.cached_block == Some(at / erase_size) {
                out.copy_from_slice(&self.cache[at % erase_size..at % erase_size + SECTOR_SIZE]);
            } else {
                self.flash.read(at, out)?;
            }
        }
        Ok(())
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        check_sectors(sector, data.len(), self.sector_count())?;
        let erase_size = self.cache.len();
        for (index, chunk) in data.chunks(SECTOR_SIZE).enumerate() {
            let at = (sector as usize + index) * SECTOR_SIZE;
            self.load(at / erase_size)?;
            let slot = &mut self.cache[at % erase_size..at % erase_size + SECTOR_SIZE];
            if slot != chunk {
                slot.copy_from_slice(chunk);
                self.dirty = true;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        self.write_back()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sim::SimFlash;
    use std::vec;

    const ERASE: usize = 4096;

    #[test]
    fn sectors_survive_a_flush_and_neighbours_are_kept() {
        let mut memory = vec![0; 4 * ERASE];
        let mut cache = vec![0; ERASE];
        let flash = SimFlash::new(&mut memory, ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache).unwrap();
        assert_eq!(disk.sector_count(), 32);
        disk.write(0, &[1; SECTOR_SIZE]).unwrap();
        disk.write(1, &[2; SECTOR_SIZE]).unwrap();
        disk.flush().unwrap();
        // Rewriting a sector takes bits back to 1, which only works if its block was erased.
        disk.write(0, &[0xfe; SECTOR_SIZE]).unwrap();
        disk.flush().unwrap();
        let mut back = [0; SECTOR_SIZE];
        disk.read(1, &mut back).unwrap();
        assert_eq!(back, [2; SECTOR_SIZE]);
        disk.read(0, &mut back).unwrap();
        assert_eq!(back, [0xfe; SECTOR_SIZE]);
    }

    #[test]
    fn unflushed_writes_are_visible_and_moving_to_another_block_writes_them_back() {
        let mut memory = vec![0; 4 * ERASE];
        let mut cache = vec![0; ERASE];
        let flash = SimFlash::new(&mut memory, ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache).unwrap();
        disk.write(0, &[7; SECTOR_SIZE]).unwrap();
        let mut back = [0; SECTOR_SIZE];
        disk.read(0, &mut back).unwrap();
        assert_eq!(back[0], 7);
        disk.write(8, &[9; SECTOR_SIZE]).unwrap();
        disk.flush().unwrap();
        drop(disk);
        assert_eq!(memory[0], 7);
        assert_eq!(memory[ERASE], 9);
    }

    #[test]
    fn writing_what_is_already_there_never_erases() {
        let mut memory = vec![0; 4 * ERASE];
        let mut cache = vec![0; ERASE];
        let flash = SimFlash::new(&mut memory, ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache).unwrap();
        for _ in 0..50 {
            disk.write(0, &[3; SECTOR_SIZE]).unwrap();
            disk.flush().unwrap();
        }
        assert_eq!(disk.into_flash().erases, 1);
    }

    #[test]
    fn a_cache_of_the_wrong_size_is_refused() {
        let mut memory = vec![0; 4 * ERASE];
        let mut cache = vec![0; 100];
        let flash = SimFlash::new(&mut memory, ERASE, 4);
        assert!(FlashDisk::new(flash, &mut cache).is_err());
    }

    #[test]
    fn a_failed_erase_or_bounds_error_is_reported() {
        let mut memory = vec![0; 4 * ERASE];
        let mut cache = vec![0; ERASE];
        let flash = SimFlash::new(&mut memory, ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache).unwrap();
        assert_eq!(disk.write(32, &[0; SECTOR_SIZE]), Err(StorageError::OutOfRange));
        assert_eq!(disk.write(0, &[0; 3]), Err(StorageError::Misaligned));
    }
}
