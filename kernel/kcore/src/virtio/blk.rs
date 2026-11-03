//! The block device, as Zephyr's `drivers/disk/virtio_blk.c`. Each request is a chain of three: a
//! header for the device to read, the data, and a status byte for it to write. Data goes through
//! a block of shared memory, in as many requests as that takes, so a request is at most its size.

use super::queue::{Buffer, LINE, SplitQueue, rings_size};
use super::{DEVICE_BLK, SharedMemory, Transport, VirtioError, add_queue, begin, finish, read_config, wait_used};
use crate::storage::{BlockDevice, SECTOR_SIZE, StorageError, check_sectors};

const QUEUE: u16 = 0;
const QUEUE_SIZE: usize = 4;
const CHAIN: u16 = 3;

const F_RO: u64 = 1 << 5;
const F_BLK_SIZE: u64 = 1 << 6;
const F_FLUSH: u64 = 1 << 9;

const CONFIG_CAPACITY: usize = 0;
const CONFIG_BLK_SIZE: usize = 20;

const TYPE_IN: u32 = 0;
const TYPE_OUT: u32 = 1;
const TYPE_FLUSH: u32 = 4;

const STATUS_OK: u8 = 0;
const STATUS_UNSUPPORTED: u8 = 2;
/// Not something a device would say, so that one saying nothing can be told apart.
const STATUS_UNSET: u8 = 0xff;

const HEADER: usize = rings_size(QUEUE_SIZE);
const HEADER_SIZE: usize = 16;
/// The device writes this, and the CPU writes the header: so it's on a line of its own.
const STATUS: usize = (HEADER + HEADER_SIZE).next_multiple_of(LINE);
const DATA: usize = (STATUS + 1).next_multiple_of(SECTOR_SIZE);

/// How much can go in one request. Longer transfers take several.
pub const REQUEST_SECTORS: usize = 32;
const REQUEST_BYTES: usize = REQUEST_SECTORS * SECTOR_SIZE;

/// How much shared memory one needs.
pub const MEMORY: usize = DATA + REQUEST_BYTES;

/// A disk, up and running.
pub struct VirtioBlk<T, M> {
    transport: T,
    memory: M,
    queue: SplitQueue<QUEUE_SIZE>,
    sectors: u64,
    read_only: bool,
    can_flush: bool,
}

impl<T: Transport, M: SharedMemory> VirtioBlk<T, M> {
    /// Takes a device from reset to ready. Anything it was doing before is forgotten.
    pub fn new(mut transport: T, mut memory: M) -> Result<Self, VirtioError> {
        if transport.device_id() != DEVICE_BLK {
            return Err(VirtioError::NotFound);
        }
        if memory.size() < MEMORY {
            return Err(VirtioError::BadBuffer);
        }
        let agreed = begin(&mut transport, F_RO | F_BLK_SIZE | F_FLUSH)?;
        // Requests count in 512-byte units whatever the disk's size, but a disk of larger sectors
        // would refuse ours, and everything else here has them at 512.
        if agreed & F_BLK_SIZE != 0 {
            let size = read_config(&transport, |t| t.config32(CONFIG_BLK_SIZE))?;
            if size as usize != SECTOR_SIZE {
                return Err(VirtioError::Unsupported);
            }
        }
        let sectors = read_config(&transport, |t| {
            u64::from(t.config32(CONFIG_CAPACITY + 4)) << 32 | u64::from(t.config32(CONFIG_CAPACITY))
        })?;
        let queue = add_queue::<_, _, QUEUE_SIZE>(&mut transport, &mut memory, QUEUE, 0)?;
        if queue.size() < CHAIN {
            return Err(VirtioError::Unsupported);
        }
        finish(&mut transport);
        Ok(Self {
            transport,
            memory,
            queue,
            sectors,
            read_only: agreed & F_RO != 0,
            can_flush: agreed & F_FLUSH != 0,
        })
    }

    /// Runs one request to its end. `data` is in the shared memory, and written by the device or
    /// not according to `device_writes`.
    fn request(&mut self, kind: u32, sector: u64, data: Option<(u32, bool)>) -> Result<u32, VirtioError> {
        let mut header = [0; HEADER_SIZE];
        header[0..4].copy_from_slice(&kind.to_le_bytes());
        header[8..16].copy_from_slice(&sector.to_le_bytes());
        self.memory.write(HEADER, &header);
        self.memory.write(STATUS, &[STATUS_UNSET]);
        let first = Buffer {
            offset: HEADER,
            len: HEADER_SIZE as u32,
            device_writes: false,
        };
        let last = Buffer {
            offset: STATUS,
            len: 1,
            device_writes: true,
        };
        match data {
            Some((len, device_writes)) => {
                let middle = Buffer {
                    offset: DATA,
                    len,
                    device_writes,
                };
                self.queue.add(&mut self.memory, &[first, middle, last])?;
            }
            None => {
                self.queue.add(&mut self.memory, &[first, last])?;
            }
        }
        if self.queue.should_notify(&self.memory) {
            self.transport.notify(QUEUE);
        }
        let used = wait_used::<T, M, QUEUE_SIZE>(&mut self.queue, &self.memory)?;
        let mut status = [0];
        self.memory.read(STATUS, &mut status);
        match status[0] {
            STATUS_OK => Ok(used.len),
            STATUS_UNSUPPORTED => Err(VirtioError::Unsupported),
            _ => Err(VirtioError::Device),
        }
    }

    /// A device that didn't answer, or answered nonsense, may yet write to the shared memory, so
    /// it's stopped before anything else can be asked of it.
    fn checked(&mut self, result: Result<u32, VirtioError>) -> Result<u32, VirtioError> {
        if matches!(result, Err(VirtioError::Timeout | VirtioError::Corrupt)) {
            self.queue.break_queue();
            self.transport.set_status(0);
        }
        result
    }
}

impl From<VirtioError> for StorageError {
    fn from(error: VirtioError) -> Self {
        match error {
            VirtioError::NotFound => StorageError::NoDevice,
            VirtioError::Timeout => StorageError::Timeout,
            VirtioError::Unsupported | VirtioError::FeaturesRefused => StorageError::Unsupported,
            VirtioError::Corrupt
            | VirtioError::Broken
            | VirtioError::Full
            | VirtioError::BadBuffer
            | VirtioError::Device => StorageError::Device,
        }
    }
}

impl<T: Transport, M: SharedMemory> BlockDevice for VirtioBlk<T, M> {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_sectors(sector, buffer.len(), self.sectors)?;
        let mut at = sector;
        for chunk in buffer.chunks_mut(REQUEST_BYTES) {
            let result = self.request(TYPE_IN, at, Some((chunk.len() as u32, true)));
            let written = self.checked(result)?;
            // Less than the data and its status means some of the data isn't really there.
            if written as usize != chunk.len() + 1 {
                return Err(StorageError::Device);
            }
            self.memory.read(DATA, chunk);
            at += (chunk.len() / SECTOR_SIZE) as u64;
        }
        Ok(())
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        check_sectors(sector, data.len(), self.sectors)?;
        if self.read_only {
            return Err(StorageError::Unsupported);
        }
        let mut at = sector;
        for chunk in data.chunks(REQUEST_BYTES) {
            self.memory.write(DATA, chunk);
            let result = self.request(TYPE_OUT, at, Some((chunk.len() as u32, false)));
            self.checked(result)?;
            at += (chunk.len() / SECTOR_SIZE) as u64;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        if !self.can_flush {
            return Ok(());
        }
        let result = self.request(TYPE_FLUSH, 0, None);
        self.checked(result)?;
        Ok(())
    }
}

#[cfg(test)]
mod mod_scenarios {
    use super::super::model::{Lie, ModelMemory, Personality, Shared, new_device};
    use super::super::{F_VERSION_1, VirtioError};
    use super::*;
    use crate::fs::fat;
    use crate::testutil::Rng;
    use std::vec;
    use std::vec::Vec;

    const SECTORS: usize = 4096;

    fn config(sectors: u64, block_size: u32) -> Vec<u8> {
        let mut config = vec![0; 60];
        config[0..8].copy_from_slice(&sectors.to_le_bytes());
        config[20..24].copy_from_slice(&block_size.to_le_bytes());
        config
    }

    fn device_with(features: u64) -> Shared {
        let disk: Vec<u8> = (0..SECTORS * 512).map(|i| (i / 512) as u8 ^ i as u8).collect();
        new_device(
            2,
            F_VERSION_1 | features,
            config(SECTORS as u64, 512),
            Personality::Disk {
                data: disk,
                log: Vec::new(),
                status: None,
                claim: None,
                no_status: false,
            },
            MEMORY,
        )
    }

    fn device() -> Shared {
        device_with(F_FLUSH | F_BLK_SIZE)
    }

    fn start<T: Transport>(state: &Shared, make: fn(&Shared) -> T) -> VirtioBlk<T, ModelMemory> {
        VirtioBlk::new(make(state), ModelMemory(state.clone())).unwrap()
    }

    fn log(state: &Shared) -> Vec<(u32, u64, u32)> {
        match &state.borrow().personality {
            Personality::Disk { log, .. } => log.clone(),
            _ => panic!(),
        }
    }

    fn with_disk<R>(state: &Shared, f: impl FnOnce(&mut Vec<u8>) -> R) -> R {
        match &mut state.borrow_mut().personality {
            Personality::Disk { data, .. } => f(data),
            _ => panic!(),
        }
    }

    fn set_claim(state: &Shared, value: Option<u32>) {
        if let Personality::Disk { claim, .. } = &mut state.borrow_mut().personality {
            *claim = value;
        }
    }

    pub fn the_capacity_comes_from_the_device<T: Transport>(make: fn(&Shared) -> T) {
        assert_eq!(start(&device(), make).sector_count(), SECTORS as u64);
        let huge = new_device(2, F_VERSION_1, config(1 << 40, 512), Personality::Silent, MEMORY);
        assert_eq!(start(&huge, make).sector_count(), 1 << 40);
    }

    pub fn a_read_comes_back_as_on_the_disk<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut disk = start(&state, make);
        let mut buffer = vec![0; 512];
        disk.read(7, &mut buffer).unwrap();
        assert_eq!(buffer, with_disk(&state, |d| d[7 * 512..8 * 512].to_vec()));
    }

    pub fn a_write_ends_up_on_the_disk<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut disk = start(&state, make);
        disk.write(9, &[0x5a; 1024]).unwrap();
        with_disk(&state, |d| {
            assert!(d[9 * 512..11 * 512].iter().all(|b| *b == 0x5a));
            assert_ne!(d[8 * 512 + 3], 0x5a);
            assert_ne!(d[11 * 512 + 3], 0x5a);
        });
    }

    pub fn many_sectors_go_as_one_request<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut disk = start(&state, make);
        let mut buffer = vec![0; 8 * 512];
        disk.read(100, &mut buffer).unwrap();
        disk.write(100, &buffer).unwrap();
        assert_eq!(log(&state), [(TYPE_IN, 100, 8 * 512), (TYPE_OUT, 100, 8 * 512)]);
    }

    pub fn too_many_for_one_request_go_as_several<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut disk = start(&state, make);
        let sectors = REQUEST_SECTORS * 2 + 3;
        let mut buffer = vec![0; sectors * 512];
        disk.read(10, &mut buffer).unwrap();
        assert_eq!(
            buffer,
            with_disk(&state, |d| d[10 * 512..(10 + sectors) * 512].to_vec())
        );
        let bytes = (REQUEST_SECTORS * 512) as u32;
        assert_eq!(
            log(&state),
            [
                (TYPE_IN, 10, bytes),
                (TYPE_IN, 10 + REQUEST_SECTORS as u64, bytes),
                (TYPE_IN, 10 + 2 * REQUEST_SECTORS as u64, 3 * 512)
            ]
        );
        let pattern: Vec<u8> = (0..sectors * 512).map(|i| (i * 7) as u8).collect();
        disk.write(1000, &pattern).unwrap();
        assert_eq!(
            pattern,
            with_disk(&state, |d| d[1000 * 512..(1000 + sectors) * 512].to_vec())
        );
    }

    pub fn out_of_range_and_misaligned_never_reach_the_device<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut disk = start(&state, make);
        let mut buffer = vec![0; 1024];
        assert_eq!(
            disk.read(SECTORS as u64 - 1, &mut buffer),
            Err(StorageError::OutOfRange)
        );
        assert_eq!(
            disk.read(SECTORS as u64, &mut buffer[..512]),
            Err(StorageError::OutOfRange)
        );
        assert_eq!(disk.read(u64::MAX, &mut buffer[..512]), Err(StorageError::OutOfRange));
        assert_eq!(disk.write(SECTORS as u64 - 1, &buffer), Err(StorageError::OutOfRange));
        assert_eq!(disk.read(0, &mut buffer[..511]), Err(StorageError::Misaligned));
        assert_eq!(disk.write(0, &buffer[..513]), Err(StorageError::Misaligned));
        assert_eq!(log(&state), []);
    }

    pub fn flush_asks_the_device_if_it_can<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        start(&state, make).flush().unwrap();
        assert_eq!(log(&state), [(TYPE_FLUSH, 0, 0)]);
        let state = device_with(0);
        start(&state, make).flush().unwrap();
        assert_eq!(log(&state), []);
    }

    pub fn a_read_only_disk_refuses_writes_itself<T: Transport>(make: fn(&Shared) -> T) {
        let state = device_with(F_RO);
        let mut disk = start(&state, make);
        assert_eq!(disk.write(0, &[0; 512]), Err(StorageError::Unsupported));
        assert_eq!(log(&state), []);
        disk.read(0, &mut [0; 512]).unwrap();
    }

    pub fn a_disk_of_other_sectors_is_refused<T: Transport>(make: fn(&Shared) -> T) {
        let state = new_device(
            2,
            F_VERSION_1 | F_BLK_SIZE,
            config(8, 4096),
            Personality::Silent,
            MEMORY,
        );
        assert!(matches!(
            VirtioBlk::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::Unsupported)
        ));
    }

    pub fn a_queue_too_small_for_a_request_is_refused<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        state.borrow_mut().queue_max = [2, 2, 0, 0];
        assert!(matches!(
            VirtioBlk::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::Unsupported)
        ));
        let state = device();
        state.borrow_mut().queue_max = [3, 3, 0, 0];
        assert!(matches!(
            VirtioBlk::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::Unsupported)
        ));
        let state = device();
        state.borrow_mut().queue_max = [4, 4, 0, 0];
        start(&state, make).read(0, &mut [0; 512]).unwrap();
    }

    pub fn the_status_byte_decides<T: Transport>(make: fn(&Shared) -> T) {
        for (answer, expected) in [
            (1, StorageError::Device),
            (2, StorageError::Unsupported),
            (9, StorageError::Device),
        ] {
            let state = device();
            let mut disk = start(&state, make);
            if let Personality::Disk { status, .. } = &mut state.borrow_mut().personality {
                *status = Some(answer);
            }
            assert_eq!(disk.read(0, &mut [0; 512]), Err(expected));
            assert_eq!(disk.write(0, &[0; 512]), Err(expected));
            assert_eq!(disk.flush(), Err(expected));
            // A failed request doesn't make the device untrustworthy.
            if let Personality::Disk { status, .. } = &mut state.borrow_mut().personality {
                *status = None;
            }
            disk.read(0, &mut [0; 512]).unwrap();
        }
    }

    pub fn saying_nothing_is_not_success<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut disk = start(&state, make);
        disk.read(0, &mut [0; 512]).unwrap();
        if let Personality::Disk { no_status, .. } = &mut state.borrow_mut().personality {
            *no_status = true;
        }
        assert_eq!(disk.read(0, &mut [0; 512]), Err(StorageError::Device));
    }

    pub fn a_short_read_is_an_error<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut disk = start(&state, make);
        for claim in [0, 1, 512, 1024] {
            set_claim(&state, Some(claim));
            assert_eq!(disk.read(0, &mut [0; 1024]), Err(StorageError::Device), "{claim}");
        }
        set_claim(&state, None);
        disk.read(0, &mut [0; 1024]).unwrap();
    }

    pub fn a_length_too_long_stops_the_device<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut disk = start(&state, make);
        let resets = state.borrow().resets;
        state.borrow_mut().lie = Lie::Len(100_000);
        assert_eq!(disk.read(0, &mut [0; 512]), Err(StorageError::Device));
        assert_eq!(state.borrow().resets, resets + 1);
        assert_eq!(disk.read(0, &mut [0; 512]), Err(StorageError::Device));
        assert_eq!(disk.write(0, &[0; 512]), Err(StorageError::Device));
        assert_eq!(disk.flush(), Err(StorageError::Device));
        assert_eq!(log(&state).len(), 1);
    }

    pub fn wild_ids_stop_the_device<T: Transport>(make: fn(&Shared) -> T) {
        for id in [1, 2, 3, 4, 100, u32::MAX] {
            let state = device();
            let mut disk = start(&state, make);
            state.borrow_mut().lie = Lie::Id(id);
            assert_eq!(disk.read(0, &mut [0; 512]), Err(StorageError::Device), "{id}");
        }
    }

    pub fn a_silent_device_times_out_and_is_stopped<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut disk = start(&state, make);
        state.borrow_mut().delay = u32::MAX;
        let resets = state.borrow().resets;
        assert_eq!(disk.read(0, &mut [0; 512]), Err(StorageError::Timeout));
        assert_eq!(state.borrow().resets, resets + 1);
        assert_eq!(disk.write(0, &[0; 512]), Err(StorageError::Device));
    }

    pub fn a_device_that_wont_reset_gets_no_further<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        state.borrow_mut().never_stops_resetting = true;
        assert!(matches!(
            VirtioBlk::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::Timeout)
        ));
    }

    pub fn a_configuration_that_wont_settle_is_refused<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        state.borrow_mut().restless_config = true;
        assert!(matches!(
            VirtioBlk::new(make(&state), ModelMemory(state.clone())),
            Err(VirtioError::Corrupt)
        ));
    }

    pub fn random_requests_match_a_plain_copy<T: Transport>(make: fn(&Shared) -> T) {
        for seed in 1..=5 {
            let mut rng = Rng::new(seed);
            let state = device();
            let mut disk = start(&state, make);
            let mut copy = with_disk(&state, |d| d.clone());
            for _ in 0..200 {
                let sectors = rng.below(2 * REQUEST_SECTORS as u64) as usize + 1;
                let sector = rng.below((SECTORS - sectors) as u64) as usize;
                let range = sector * 512..(sector + sectors) * 512;
                if rng.below(2) == 0 {
                    let mut buffer = vec![0; range.len()];
                    disk.read(sector as u64, &mut buffer).unwrap();
                    assert_eq!(buffer, copy[range]);
                } else {
                    let data: Vec<u8> = (0..range.len()).map(|_| rng.next() as u8).collect();
                    disk.write(sector as u64, &data).unwrap();
                    copy[range].copy_from_slice(&data);
                }
            }
            assert!(with_disk(&state, |d| *d == copy));
            assert_eq!(state.borrow().notified_with_unfenced_writes, 0);
        }
    }

    pub fn fat_works_on_top<T: Transport>(make: fn(&Shared) -> T) {
        let state = device();
        let mut disk = start(&state, make);
        fat::format(&mut disk).unwrap();
        let mut volume = fat::Volume::mount(disk).ok().unwrap();
        let data: Vec<u8> = (0..100_000).map(|i| (i * 13) as u8).collect();
        let mut file = volume.open("/BIG.BIN", fat::OpenOptions::CREATE).unwrap();
        assert_eq!(volume.write(&mut file, &data).unwrap(), data.len());
        volume.close(file).unwrap();
        volume.sync().unwrap();
        let mut volume = fat::Volume::mount(volume.into_disk()).ok().unwrap();
        let mut file = volume.open("/BIG.BIN", fat::OpenOptions::READ).unwrap();
        let mut back = vec![0; data.len()];
        assert_eq!(volume.read(&mut file, &mut back).unwrap(), data.len());
        assert_eq!(back, data);
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn what_a_device_writes_is_on_lines_of_its_own() {
        assert_eq!(HEADER % LINE, 0);
        assert_eq!(STATUS % LINE, 0);
        const { assert!(HEADER + HEADER_SIZE <= STATUS) };
        assert_eq!(DATA % LINE, 0);
        const { assert!(STATUS + LINE <= DATA) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::on_both_transports;
    use super::mod_scenarios;

    on_both_transports!(the_capacity_comes_from_the_device);
    on_both_transports!(a_read_comes_back_as_on_the_disk);
    on_both_transports!(a_write_ends_up_on_the_disk);
    on_both_transports!(many_sectors_go_as_one_request);
    on_both_transports!(too_many_for_one_request_go_as_several);
    on_both_transports!(out_of_range_and_misaligned_never_reach_the_device);
    on_both_transports!(flush_asks_the_device_if_it_can);
    on_both_transports!(a_read_only_disk_refuses_writes_itself);
    on_both_transports!(a_disk_of_other_sectors_is_refused);
    on_both_transports!(a_queue_too_small_for_a_request_is_refused);
    on_both_transports!(the_status_byte_decides);
    on_both_transports!(saying_nothing_is_not_success);
    on_both_transports!(a_short_read_is_an_error);
    on_both_transports!(a_length_too_long_stops_the_device);
    on_both_transports!(wild_ids_stop_the_device);
    on_both_transports!(a_silent_device_times_out_and_is_stopped);
    on_both_transports!(a_device_that_wont_reset_gets_no_further);
    on_both_transports!(a_configuration_that_wont_settle_is_refused);
    on_both_transports!(random_requests_match_a_plain_copy);
    on_both_transports!(fat_works_on_top);
}
