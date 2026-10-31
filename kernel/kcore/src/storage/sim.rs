//! Storage in RAM: for testing, and for boards with nothing better.

use super::{BlockDevice, Flash, FlashGeometry, SECTOR_SIZE, StorageError, check_range, check_sectors};

/// A disk in memory.
pub struct RamDisk<M: AsMut<[u8]> + AsRef<[u8]>> {
    memory: M,
}

impl<M: AsMut<[u8]> + AsRef<[u8]>> RamDisk<M> {
    pub fn new(memory: M) -> Self {
        Self { memory }
    }
}

impl<M: AsMut<[u8]> + AsRef<[u8]>> BlockDevice for RamDisk<M> {
    fn sector_count(&self) -> u64 {
        (self.memory.as_ref().len() / SECTOR_SIZE) as u64
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_sectors(sector, buffer.len(), self.sector_count())?;
        let at = sector as usize * SECTOR_SIZE;
        buffer.copy_from_slice(&self.memory.as_ref()[at..at + buffer.len()]);
        Ok(())
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        check_sectors(sector, data.len(), self.sector_count())?;
        let at = sector as usize * SECTOR_SIZE;
        self.memory.as_mut()[at..at + data.len()].copy_from_slice(data);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        Ok(())
    }
}

/// Flash in memory, holding its user to all of flash's rules, like Zephyr's flash simulator.
pub struct SimFlash<M: AsMut<[u8]> + AsRef<[u8]>> {
    memory: M,
    erase_size: usize,
    write_size: usize,
    /// How many times each erase block has been erased, for checking wear.
    pub erases: usize,
}

impl<M: AsMut<[u8]> + AsRef<[u8]>> SimFlash<M> {
    /// `memory` starts out erased, whatever it held.
    pub fn new(mut memory: M, erase_size: usize, write_size: usize) -> Self {
        memory.as_mut().fill(0xff);
        Self {
            memory,
            erase_size,
            write_size,
            erases: 0,
        }
    }
}

impl<M: AsMut<[u8]> + AsRef<[u8]>> Flash for SimFlash<M> {
    fn geometry(&self) -> FlashGeometry {
        FlashGeometry {
            size: self.memory.as_ref().len(),
            erase_size: self.erase_size,
            write_size: self.write_size,
        }
    }

    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_range(offset, buffer.len(), self.memory.as_ref().len())?;
        buffer.copy_from_slice(&self.memory.as_ref()[offset..offset + buffer.len()]);
        Ok(())
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        check_range(offset, data.len(), self.memory.as_ref().len())?;
        if !offset.is_multiple_of(self.write_size) || !data.len().is_multiple_of(self.write_size) {
            return Err(StorageError::Misaligned);
        }
        let target = &mut self.memory.as_mut()[offset..offset + data.len()];
        if target.iter().zip(data).any(|(old, new)| new & !old != 0) {
            return Err(StorageError::NotErased);
        }
        target.copy_from_slice(data);
        Ok(())
    }

    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
        check_range(offset, length, self.memory.as_ref().len())?;
        if !offset.is_multiple_of(self.erase_size) || !length.is_multiple_of(self.erase_size) {
            return Err(StorageError::Misaligned);
        }
        self.memory.as_mut()[offset..offset + length].fill(0xff);
        self.erases += length / self.erase_size;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;

    #[test]
    fn a_ram_disk_stays_in_bounds_and_whole_sectors() {
        let mut memory = vec![0; 4 * SECTOR_SIZE];
        let mut disk = RamDisk::new(&mut memory[..]);
        let mut sector = [0; SECTOR_SIZE];
        assert_eq!(disk.write(4, &sector), Err(StorageError::OutOfRange));
        assert_eq!(disk.read(u64::MAX, &mut sector), Err(StorageError::OutOfRange));
        assert_eq!(disk.read(0, &mut sector[..10]), Err(StorageError::Misaligned));
        sector[3] = 9;
        disk.write(3, &sector).unwrap();
        let mut back = [0; SECTOR_SIZE];
        disk.read(3, &mut back).unwrap();
        assert_eq!(back[3], 9);
    }

    #[test]
    fn simulated_flash_keeps_to_the_rules() {
        let mut memory = vec![0; 8192];
        let mut flash = SimFlash::new(&mut memory[..], 4096, 4);
        assert_eq!(flash.write(1, &[0; 4]), Err(StorageError::Misaligned));
        assert_eq!(flash.write(0, &[0; 3]), Err(StorageError::Misaligned));
        assert_eq!(flash.erase(1, 4096), Err(StorageError::Misaligned));
        assert_eq!(flash.write(8192, &[0; 4]), Err(StorageError::OutOfRange));
        flash.write(0, &[0xf0; 4]).unwrap();
        // Clearing more bits is what flash can do. Setting any back isn't.
        flash.write(0, &[0x70; 4]).unwrap();
        assert_eq!(flash.write(0, &[0xf0; 4]), Err(StorageError::NotErased));
        flash.erase(0, 4096).unwrap();
        flash.write(0, &[0xf0; 4]).unwrap();
    }
}
