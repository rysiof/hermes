//! A disk made of flash. Sectors are smaller than erase blocks, so changing one means reading
//! its block, erasing it and writing it all back. A few blocks are kept in RAM to gather writes,
//! because a filesystem goes back and forth between its tables and its data, and with only one
//! block cached, each change of direction would cost a whole erase.
//!
//! This is not a flash translation layer: blocks are in fixed places, so a filesystem's busiest
//! ones wear out first, and losing power between an erase and its rewrite loses the whole block.

use super::{BlockDevice, Flash, SECTOR_SIZE, StorageError, check_sectors};

/// The most blocks that can be cached.
const MAX_WAYS: usize = 8;

#[derive(Clone, Copy)]
struct Way {
    block: usize,
    dirty: bool,
    last_used: u64,
}

pub struct FlashDisk<F: Flash, C: AsMut<[u8]> + AsRef<[u8]>> {
    flash: F,
    cache: C,
    erase_size: usize,
    ways: [Option<Way>; MAX_WAYS],
    way_count: usize,
    clock: u64,
}

impl<F: Flash, C: AsMut<[u8]> + AsRef<[u8]>> FlashDisk<F, C> {
    /// `cache` holds some number of erase blocks, which must be multiples of the sector size.
    pub fn new(flash: F, cache: C) -> Result<Self, StorageError> {
        let geometry = flash.geometry();
        let bytes = cache.as_ref().len();
        if !geometry.erase_size.is_multiple_of(SECTOR_SIZE)
            || bytes == 0
            || !bytes.is_multiple_of(geometry.erase_size)
            || bytes / geometry.erase_size > MAX_WAYS
        {
            return Err(StorageError::Misaligned);
        }
        if !SECTOR_SIZE.is_multiple_of(geometry.write_size) {
            return Err(StorageError::Unsupported);
        }
        Ok(Self {
            flash,
            cache,
            erase_size: geometry.erase_size,
            ways: [None; MAX_WAYS],
            way_count: bytes / geometry.erase_size,
            clock: 0,
        })
    }

    /// Gives the flash back, without flushing.
    pub fn into_flash(self) -> F {
        self.flash
    }

    fn way_of(&self, block: usize) -> Option<usize> {
        self.ways[..self.way_count]
            .iter()
            .position(|w| w.is_some_and(|w| w.block == block))
    }

    fn way_bytes(&self, way: usize) -> core::ops::Range<usize> {
        way * self.erase_size..(way + 1) * self.erase_size
    }

    fn write_back(&mut self, way: usize) -> Result<(), StorageError> {
        let Some(entry) = self.ways[way].filter(|e| e.dirty) else {
            return Ok(());
        };
        let offset = entry.block * self.erase_size;
        self.flash.erase(offset, self.erase_size)?;
        // Anything already all ones is as good as written.
        let range = self.way_bytes(way);
        for (index, chunk) in self.cache.as_ref()[range].chunks(SECTOR_SIZE).enumerate() {
            if chunk.iter().any(|byte| *byte != 0xff) {
                self.flash.write(offset + index * SECTOR_SIZE, chunk)?;
            }
        }
        if let Some(entry) = &mut self.ways[way] {
            entry.dirty = false;
        }
        Ok(())
    }

    /// The way holding a block, loading it into the least recently used one if need be.
    fn load(&mut self, block: usize) -> Result<usize, StorageError> {
        self.clock += 1;
        let way = match self.way_of(block) {
            Some(way) => way,
            None => {
                let way = (0..self.way_count)
                    .min_by_key(|way| self.ways[*way].map_or(0, |e| e.last_used))
                    .unwrap_or(0);
                self.write_back(way)?;
                // If reading fails, the way no longer holds what it said it did.
                self.ways[way] = None;
                let range = self.way_bytes(way);
                self.flash
                    .read(block * self.erase_size, &mut self.cache.as_mut()[range])?;
                self.ways[way] = Some(Way {
                    block,
                    dirty: false,
                    last_used: 0,
                });
                way
            }
        };
        if let Some(entry) = &mut self.ways[way] {
            entry.last_used = self.clock;
        }
        Ok(way)
    }
}

impl<F: Flash, C: AsMut<[u8]> + AsRef<[u8]>> BlockDevice for FlashDisk<F, C> {
    fn sector_count(&self) -> u64 {
        (self.flash.geometry().size / SECTOR_SIZE) as u64
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_sectors(sector, buffer.len(), self.sector_count())?;
        for (index, out) in buffer.chunks_mut(SECTOR_SIZE).enumerate() {
            let at = (sector as usize + index) * SECTOR_SIZE;
            match self.way_of(at / self.erase_size) {
                Some(way) => {
                    let start = way * self.erase_size + at % self.erase_size;
                    out.copy_from_slice(&self.cache.as_ref()[start..start + SECTOR_SIZE]);
                }
                None => self.flash.read(at, out)?,
            }
        }
        Ok(())
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        check_sectors(sector, data.len(), self.sector_count())?;
        for (index, chunk) in data.chunks(SECTOR_SIZE).enumerate() {
            let at = (sector as usize + index) * SECTOR_SIZE;
            let way = self.load(at / self.erase_size)?;
            let start = way * self.erase_size + at % self.erase_size;
            let slot = &mut self.cache.as_mut()[start..start + SECTOR_SIZE];
            if slot != chunk {
                slot.copy_from_slice(chunk);
                if let Some(entry) = &mut self.ways[way] {
                    entry.dirty = true;
                }
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        for way in 0..self.way_count {
            self.write_back(way)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sim::SimFlash;
    use std::vec;

    const ERASE: usize = 4096;
    const SECTORS_PER_BLOCK: u64 = (ERASE / SECTOR_SIZE) as u64;

    fn check(disk: &mut impl BlockDevice, sector: u64, value: u8) {
        let mut back = [0; SECTOR_SIZE];
        disk.read(sector, &mut back).unwrap();
        assert_eq!(back, [value; SECTOR_SIZE], "sector {sector}");
    }

    #[test]
    fn sectors_survive_a_flush_and_neighbours_are_kept() {
        let mut memory = vec![0; 4 * ERASE];
        let mut cache = vec![0; ERASE];
        let flash = SimFlash::new(&mut memory[..], ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache[..]).unwrap();
        assert_eq!(disk.sector_count(), 32);
        disk.write(0, &[1; SECTOR_SIZE]).unwrap();
        disk.write(1, &[2; SECTOR_SIZE]).unwrap();
        disk.flush().unwrap();
        // Rewriting a sector takes bits back to 1, which only works if its block was erased.
        disk.write(0, &[0xfe; SECTOR_SIZE]).unwrap();
        disk.flush().unwrap();
        check(&mut disk, 1, 2);
        check(&mut disk, 0, 0xfe);
    }

    #[test]
    fn unflushed_writes_are_visible_and_eviction_writes_them_back() {
        let mut memory = vec![0; 4 * ERASE];
        let mut cache = vec![0; ERASE];
        let flash = SimFlash::new(&mut memory[..], ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache[..]).unwrap();
        disk.write(0, &[7; SECTOR_SIZE]).unwrap();
        check(&mut disk, 0, 7);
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
        let flash = SimFlash::new(&mut memory[..], ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache[..]).unwrap();
        for _ in 0..50 {
            disk.write(0, &[3; SECTOR_SIZE]).unwrap();
            disk.flush().unwrap();
        }
        assert_eq!(disk.into_flash().erases, 1);
    }

    #[test]
    fn going_back_and_forth_within_the_cache_costs_no_erases() {
        // How a filesystem behaves: its table, then its data, over and over.
        let mut memory = vec![0; 8 * ERASE];
        let mut cache = vec![0; 2 * ERASE];
        let flash = SimFlash::new(&mut memory[..], ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache[..]).unwrap();
        for round in 0..100u8 {
            disk.write(0, &[round; SECTOR_SIZE]).unwrap();
            disk.write(SECTORS_PER_BLOCK * 3, &[round; SECTOR_SIZE]).unwrap();
        }
        disk.flush().unwrap();
        check(&mut disk, 0, 99);
        check(&mut disk, SECTORS_PER_BLOCK * 3, 99);
        assert_eq!(disk.into_flash().erases, 2);
    }

    #[test]
    fn the_least_recently_used_block_is_the_one_to_go() {
        let mut memory = vec![0; 8 * ERASE];
        let mut cache = vec![0; 2 * ERASE];
        let flash = SimFlash::new(&mut memory[..], ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache[..]).unwrap();
        disk.write(0, &[1; SECTOR_SIZE]).unwrap();
        disk.write(SECTORS_PER_BLOCK, &[2; SECTOR_SIZE]).unwrap();
        disk.write(0, &[3; SECTOR_SIZE]).unwrap();
        // Block 1 is older now, so block 2 pushes it out, and block 0 stays unerased.
        disk.write(SECTORS_PER_BLOCK * 2, &[4; SECTOR_SIZE]).unwrap();
        assert_eq!(disk.way_of(1), None);
        assert!(disk.way_of(0).is_some());
        check(&mut disk, SECTORS_PER_BLOCK, 2);
        assert_eq!(disk.into_flash().erases, 1);
    }

    #[test]
    fn caches_of_the_wrong_size_are_refused() {
        let mut memory = vec![0; 4 * ERASE];
        for bytes in [0, 100, ERASE + 1, 9 * ERASE] {
            let mut cache = vec![0; bytes];
            let flash = SimFlash::new(&mut memory[..], ERASE, 4);
            assert!(FlashDisk::new(flash, &mut cache[..]).is_err(), "{bytes}");
        }
    }

    #[test]
    fn bad_requests_are_reported() {
        let mut memory = vec![0; 4 * ERASE];
        let mut cache = vec![0; ERASE];
        let flash = SimFlash::new(&mut memory[..], ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache[..]).unwrap();
        assert_eq!(disk.write(32, &[0; SECTOR_SIZE]), Err(StorageError::OutOfRange));
        assert_eq!(disk.write(0, &[0; 3]), Err(StorageError::Misaligned));
    }

    #[test]
    fn random_writes_match_a_model_with_real_flash_rules() {
        let mut state = 0x5555_1234_u64;
        let mut rand = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let sectors = 16 * SECTORS_PER_BLOCK;
        let mut memory = vec![0; 16 * ERASE];
        let mut cache = vec![0; 3 * ERASE];
        let flash = SimFlash::new(&mut memory[..], ERASE, 4);
        let mut disk = FlashDisk::new(flash, &mut cache[..]).unwrap();
        let mut model = vec![0xffu8; sectors as usize];
        for step in 0..5000u64 {
            let sector = rand(sectors);
            if rand(3) == 0 {
                check(&mut disk, sector, model[sector as usize]);
            } else {
                let value = step as u8;
                disk.write(sector, &[value; SECTOR_SIZE]).unwrap();
                model[sector as usize] = value;
            }
            if rand(50) == 0 {
                disk.flush().unwrap();
            }
        }
        disk.flush().unwrap();
        drop(disk);
        for (sector, value) in model.iter().enumerate() {
            assert!(memory[sector * SECTOR_SIZE..][..SECTOR_SIZE].iter().all(|b| b == value));
        }
    }
}
