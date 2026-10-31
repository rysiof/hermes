//! Where a page goes when it's not in memory: numbered slots, each a page.

use crate::pagetable::PAGE_SIZE;
use crate::storage::{BlockDevice, SECTOR_SIZE, StorageError};

/// A failure to read or write a page. There's nothing to do about one but report it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StoreError {
    OutOfRange,
    Device(StorageError),
}

/// Somewhere to keep pages. Calls may block, and it's only called by one thread at a time.
///
/// **What it may do while a page is on its way.** Code here runs on behalf of a thread in the middle of
/// a page fault, so it mustn't touch paged memory itself: a nested fault would need the store that's
/// already busy. The kernel refuses that loudly rather than hanging.
pub trait PageStore {
    /// How many pages there's room for.
    fn slots(&self) -> usize;
    fn read(&mut self, slot: usize, page: &mut [u8]) -> Result<(), StoreError>;
    fn write(&mut self, slot: usize, page: &[u8]) -> Result<(), StoreError>;
}

/// In RAM, as Zephyr's `backing_store_ram.c`: for tests and to show the rest works, as what it saves
/// is memory for other pages only if something else provides more memory.
pub struct RamStore<M> {
    memory: M,
}

impl<M: AsRef<[u8]> + AsMut<[u8]>> RamStore<M> {
    pub fn new(memory: M) -> Self {
        Self { memory }
    }
}

impl<M: AsRef<[u8]> + AsMut<[u8]>> PageStore for RamStore<M> {
    fn slots(&self) -> usize {
        self.memory.as_ref().len() / PAGE_SIZE
    }

    fn read(&mut self, slot: usize, page: &mut [u8]) -> Result<(), StoreError> {
        let start = slot.checked_mul(PAGE_SIZE).ok_or(StoreError::OutOfRange)?;
        let from = self
            .memory
            .as_ref()
            .get(start..start + PAGE_SIZE)
            .ok_or(StoreError::OutOfRange)?;
        page.copy_from_slice(from);
        Ok(())
    }

    fn write(&mut self, slot: usize, page: &[u8]) -> Result<(), StoreError> {
        let start = slot.checked_mul(PAGE_SIZE).ok_or(StoreError::OutOfRange)?;
        let to = self
            .memory
            .as_mut()
            .get_mut(start..start + PAGE_SIZE)
            .ok_or(StoreError::OutOfRange)?;
        to.copy_from_slice(page);
        Ok(())
    }
}

/// On a disk, as swap: slots are consecutive pages of sectors from `first_sector`.
pub struct DiskStore<D> {
    disk: D,
    first_sector: u64,
    slots: usize,
}

const SECTORS_PER_PAGE: u64 = (PAGE_SIZE / SECTOR_SIZE) as u64;

impl<D: BlockDevice> DiskStore<D> {
    /// All of the disk from `first_sector` on, up to `max_slots` pages.
    pub fn new(disk: D, first_sector: u64, max_slots: usize) -> Self {
        let room = disk.sector_count().saturating_sub(first_sector) / SECTORS_PER_PAGE;
        Self {
            first_sector,
            slots: (room as usize).min(max_slots),
            disk,
        }
    }

    fn sector_of(&self, slot: usize) -> Result<u64, StoreError> {
        if slot >= self.slots {
            return Err(StoreError::OutOfRange);
        }
        Ok(self.first_sector + slot as u64 * SECTORS_PER_PAGE)
    }

    pub fn disk(&mut self) -> &mut D {
        &mut self.disk
    }
}

impl<D: BlockDevice> PageStore for DiskStore<D> {
    fn slots(&self) -> usize {
        self.slots
    }

    fn read(&mut self, slot: usize, page: &mut [u8]) -> Result<(), StoreError> {
        let sector = self.sector_of(slot)?;
        self.disk.read(sector, page).map_err(StoreError::Device)
    }

    /// Nothing needs what's written to survive a reset, so nothing asks the disk to flush.
    fn write(&mut self, slot: usize, page: &[u8]) -> Result<(), StoreError> {
        let sector = self.sector_of(slot)?;
        self.disk.write(sector, page).map_err(StoreError::Device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sim::RamDisk;
    use std::vec;

    fn page_of(value: u8) -> [u8; PAGE_SIZE] {
        [value; PAGE_SIZE]
    }

    fn keeps_pages(store: &mut impl PageStore) {
        for slot in 0..store.slots() {
            store.write(slot, &page_of(slot as u8 + 1)).unwrap();
        }
        let mut out = page_of(0);
        for slot in (0..store.slots()).rev() {
            store.read(slot, &mut out).unwrap();
            assert_eq!(out, page_of(slot as u8 + 1));
        }
        let past = store.slots();
        assert_eq!(store.read(past, &mut out), Err(StoreError::OutOfRange));
        assert_eq!(store.write(past, &out), Err(StoreError::OutOfRange));
    }

    #[test]
    fn a_ram_store_keeps_pages() {
        let mut store = RamStore::new(vec![0; 8 * PAGE_SIZE]);
        assert_eq!(store.slots(), 8);
        keeps_pages(&mut store);
    }

    #[test]
    fn a_disk_store_keeps_pages_and_stays_in_its_part_of_the_disk() {
        let disk = RamDisk::new(vec![0xee; 32 * SECTOR_SIZE]);
        let mut store = DiskStore::new(disk, 8, 100);
        assert_eq!(store.slots(), 3);
        keeps_pages(&mut store);
        let mut first = [0; SECTOR_SIZE];
        store.disk().read(7, &mut first).unwrap();
        assert_eq!(first, [0xee; SECTOR_SIZE], "before where it was told to start");
        store.disk().read(8, &mut first).unwrap();
        assert_eq!(first, [1; SECTOR_SIZE], "the first slot, at the first sector");
    }

    #[test]
    fn a_disk_store_stops_at_what_it_was_told() {
        let store = DiskStore::new(RamDisk::new(vec![0; 64 * SECTOR_SIZE]), 0, 2);
        assert_eq!(store.slots(), 2);
    }
}
