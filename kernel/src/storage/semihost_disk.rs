//! A disk that's a file on the host, opened by semihosting, as Zephyr's `semihost_disk`: the devicetree's
//! `zephyr,semihost-disk` names the file, relative to the directory the host runs in, and its size. A file
//! that isn't there is made, and one that's shorter is filled out with zeros, so what's on it outlives the run.

use crate::semihost::{self, Fd, OpenMode};
use core::ffi::CStr;
use hermes_kcore::storage::{BlockDevice, SECTOR_SIZE, StorageError, check_sectors};

/// The longest file name, with its terminating zero.
const NAME: usize = 64;

/// An open disk. Closing it is dropping it.
pub struct SemihostDisk {
    fd: Fd,
    sectors: u64,
}

fn host(_: semihost::Error) -> StorageError {
    StorageError::Device
}

impl SemihostDisk {
    /// Opens `filename`, making it if there's none, of `sectors` sectors of 512 bytes.
    pub fn open(filename: &str, sectors: u64) -> Result<Self, StorageError> {
        let mut name = [0u8; NAME];
        if filename.len() >= NAME || filename.as_bytes().contains(&0) {
            return Err(StorageError::Unsupported);
        }
        name[..filename.len()].copy_from_slice(filename.as_bytes());
        let path = CStr::from_bytes_until_nul(&name).map_err(|_| StorageError::Unsupported)?;
        let fd = match semihost::open(path, OpenMode::RPlusB) {
            Ok(fd) => fd,
            Err(_) => semihost::open(path, OpenMode::WPlusB).map_err(host)?,
        };
        let disk = Self { fd, sectors };
        let size = sectors * SECTOR_SIZE as u64;
        let have = semihost::flen(fd).map_err(host)? as u64;
        if have < size {
            semihost::seek(fd, have as usize).map_err(host)?;
            let zeros = [0u8; SECTOR_SIZE];
            let mut at = have;
            while at < size {
                let piece = (size - at).min(SECTOR_SIZE as u64) as usize;
                semihost::write(fd, &zeros[..piece]).map_err(host)?;
                at += piece as u64;
            }
        }
        Ok(disk)
    }
}

impl Drop for SemihostDisk {
    fn drop(&mut self) {
        let _ = semihost::close(self.fd);
    }
}

impl BlockDevice for SemihostDisk {
    fn sector_count(&self) -> u64 {
        self.sectors
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_sectors(sector, buffer.len(), self.sectors)?;
        semihost::seek(self.fd, sector as usize * SECTOR_SIZE).map_err(host)?;
        let mut done = 0;
        while done < buffer.len() {
            // A short read is only at the end of the file, which the size checked against isn't past.
            match semihost::read(self.fd, &mut buffer[done..]) {
                Ok(0) | Err(_) => return Err(StorageError::Device),
                Ok(count) => done += count,
            }
        }
        Ok(())
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        check_sectors(sector, data.len(), self.sectors)?;
        semihost::seek(self.fd, sector as usize * SECTOR_SIZE).map_err(host)?;
        semihost::write(self.fd, data).map_err(host)
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        // Each write is the host's own write, which it has by the time it answers.
        Ok(())
    }
}

/// The devicetree's first semihosted disk, opened.
pub fn open() -> Result<SemihostDisk, StorageError> {
    let mut found = Err(StorageError::NoDevice);
    let mut first = true;
    macro_rules! try_node {
        ($node:ident) => {
            if first {
                first = false;
                let node = hermes_dt::nodes::$node::FILENAME;
                if hermes_dt::nodes::$node::SECTOR_SIZE as usize != SECTOR_SIZE {
                    found = Err(StorageError::Unsupported);
                } else {
                    found = SemihostDisk::open(node, u64::from(hermes_dt::nodes::$node::SECTOR_COUNT));
                }
            }
        };
    }
    hermes_dt::dt_foreach_okay_zephyr_semihost_disk!(try_node);
    let _ = first;
    found
}
