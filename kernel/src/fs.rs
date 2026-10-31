//! Files, on FAT volumes mounted at names like `/sd`. Optional: `CONFIG_FILE_SYSTEM`.
//!
//! One lock covers every volume, so one thread's operation waits for another's to finish, disk
//! time included. Files are kernel API: user mode and modules have no system call for them.

extern crate alloc;

use crate::sync::Mutex;
use crate::time::Timeout;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use hermes_kcore::fs::fat::{self, Volume};
pub use hermes_kcore::fs::fat::{FatKind, FsError, FsStats, Metadata, OpenOptions, SeekFrom};
use hermes_kcore::storage::{BlockDevice, StorageError};

/// A disk of any kind, as a filesystem holds it.
pub struct Disk(Box<dyn BlockDevice + Send>);

impl Disk {
    pub fn new(disk: impl BlockDevice + Send + 'static) -> Self {
        Self(Box::new(disk))
    }
}

impl BlockDevice for Disk {
    fn sector_count(&self) -> u64 {
        self.0.sector_count()
    }

    fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
        self.0.read(sector, buffer)
    }

    fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
        self.0.write(sector, data)
    }

    fn flush(&mut self) -> Result<(), StorageError> {
        self.0.flush()
    }
}

struct Mount {
    name: String,
    id: u32,
    volume: Volume<Disk>,
    open: Vec<(u64, usize)>,
}

struct Table(UnsafeCell<Mounts>);

struct Mounts {
    mounts: Vec<Mount>,
    next_id: u32,
}

// SAFETY: only reached while holding `LOCK`.
unsafe impl Sync for Table {}

static LOCK: Mutex = Mutex::new();
static TABLE: Table = Table(UnsafeCell::new(Mounts {
    mounts: Vec::new(),
    next_id: 0,
}));

/// Runs `body` with the lock held and the table to itself.
fn with_table<R>(body: impl FnOnce(&mut Mounts) -> R) -> R {
    LOCK.lock(Timeout::Forever).expect("waiting forever can't fail");
    // SAFETY: the lock gives this exclusive use, and `body` can't call back in here because
    // only this module's functions do, none of them from inside a body.
    let result = body(unsafe { &mut *TABLE.0.get() });
    LOCK.unlock().expect("this thread just took the lock");
    result
}

/// Splits `/sd/a/b.txt` into the mount and what's within it.
fn find<'t, 'p>(table: &'t mut Mounts, path: &'p str) -> Result<(&'t mut Mount, &'p str), FsError> {
    let trimmed = path.strip_prefix('/').ok_or(FsError::InvalidName)?;
    let (name, rest) = trimmed.split_once('/').unwrap_or((trimmed, ""));
    let mount = table
        .mounts
        .iter_mut()
        .find(|m| m.name == name)
        .ok_or(FsError::NotMounted)?;
    Ok((mount, rest))
}

/// Makes a new, empty filesystem on a disk, of the kind that suits its size.
pub fn format(disk: &mut impl BlockDevice) -> Result<FatKind, FsError> {
    fat::format(disk)
}

/// As [`format`], insisting on a kind of FAT.
pub fn format_as(disk: &mut impl BlockDevice, kind: FatKind) -> Result<FatKind, FsError> {
    fat::format_as(disk, Some(kind))
}

/// Makes a disk's filesystem reachable under `/name`. On failure, the disk is dropped.
pub fn mount(name: &str, disk: impl BlockDevice + Send + 'static) -> Result<FatKind, FsError> {
    if name.is_empty() || name.contains('/') {
        return Err(FsError::InvalidName);
    }
    with_table(|table| {
        if table.mounts.iter().any(|m| m.name == name) {
            return Err(FsError::AlreadyExists);
        }
        let mut volume = Volume::mount(Disk::new(disk)).map_err(|(_, error)| error)?;
        // Asked at each write, so that a clock set after this still counts. With no clock, or one
        // that hasn't got a date, FAT writes what it always has.
        volume.set_clock(Some(crate::clocks::rtc::system_time));
        let kind = volume.kind();
        table.next_id += 1;
        let id = table.next_id;
        table.mounts.push(Mount {
            name: String::from(name),
            id,
            volume,
            open: Vec::new(),
        });
        Ok(kind)
    })
}

/// Saves everything and detaches a volume, giving the disk back. Not while a file is open.
pub fn unmount(name: &str) -> Result<Disk, FsError> {
    with_table(|table| {
        let index = table
            .mounts
            .iter()
            .position(|m| m.name == name)
            .ok_or(FsError::NotMounted)?;
        if !table.mounts[index].open.is_empty() {
            return Err(FsError::Busy);
        }
        table.mounts[index].volume.sync()?;
        let disk = table.mounts.remove(index).volume.into_disk();
        table.mounts.shrink_to_fit();
        Ok(disk)
    })
}

/// An open file. Dropping it closes it, saving what was written; use [`File::close`] to find
/// out whether that worked.
pub struct File {
    mount: u32,
    mount_name: String,
    inner: fat::File,
    open: bool,
}

impl File {
    /// Opens a file by its full path, such as `/sd/LOG.TXT`. A file can only be open once.
    pub fn open(path: &str, options: OpenOptions) -> Result<Self, FsError> {
        with_table(|table| {
            let (mount, rest) = find(table, path)?;
            let inner = mount.volume.open(rest, options)?;
            if mount.open.contains(&inner.identity()) {
                return Err(FsError::Busy);
            }
            mount.open.push(inner.identity());
            Ok(Self {
                mount: mount.id,
                mount_name: String::from(mount.name.as_str()),
                inner,
                open: true,
            })
        })
    }

    fn with<R>(
        &mut self,
        body: impl FnOnce(&mut Volume<Disk>, &mut fat::File) -> Result<R, FsError>,
    ) -> Result<R, FsError> {
        let inner = &mut self.inner;
        let (id, name) = (self.mount, self.mount_name.as_str());
        with_table(|table| {
            let mount = table
                .mounts
                .iter_mut()
                .find(|m| m.id == id && m.name == name)
                .ok_or(FsError::NotMounted)?;
            body(&mut mount.volume, inner)
        })
    }

    pub fn read(&mut self, buffer: &mut [u8]) -> Result<usize, FsError> {
        self.with(|volume, file| volume.read(file, buffer))
    }

    pub fn write(&mut self, data: &[u8]) -> Result<usize, FsError> {
        self.with(|volume, file| volume.write(file, data))
    }

    pub fn seek(&mut self, to: SeekFrom) -> Result<u32, FsError> {
        self.with(|volume, file| volume.seek(file, to))
    }

    /// Makes sure what's been written so far is on the disk.
    pub fn sync(&mut self) -> Result<(), FsError> {
        self.with(|volume, file| volume.sync_file(file))
    }

    pub fn size(&self) -> u32 {
        self.inner.size()
    }

    pub fn position(&self) -> u32 {
        self.inner.position()
    }

    /// Reads from here to the end.
    pub fn read_to_end(&mut self) -> Result<Vec<u8>, FsError> {
        let mut data = alloc::vec![0; self.size().saturating_sub(self.position()) as usize];
        let mut done = 0;
        while done < data.len() {
            match self.read(&mut data[done..])? {
                0 => break,
                count => done += count,
            }
        }
        data.truncate(done);
        Ok(data)
    }

    /// Closes the file, reporting whether what was written got saved.
    pub fn close(mut self) -> Result<(), FsError> {
        self.finish()
    }

    fn finish(&mut self) -> Result<(), FsError> {
        if !core::mem::take(&mut self.open) {
            return Ok(());
        }
        let identity = self.inner.identity();
        self.with(|volume, file| volume.sync_file(file))?;
        let (id, name) = (self.mount, self.mount_name.as_str());
        with_table(|table| {
            if let Some(mount) = table.mounts.iter_mut().find(|m| m.id == id && m.name == name) {
                mount.open.retain(|open| *open != identity);
            }
        });
        Ok(())
    }
}

impl Drop for File {
    fn drop(&mut self) {
        // There's nobody to tell if this fails, which is what `close` is for.
        let _ = self.finish();
    }
}

fn is_open(mount: &mut Mount, path: &str) -> Result<bool, FsError> {
    match mount.volume.open(path, OpenOptions::READ) {
        Ok(file) => Ok(mount.open.contains(&file.identity())),
        Err(FsError::NotFound | FsError::IsADirectory) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Removes a file, which mustn't be open.
pub fn remove_file(path: &str) -> Result<(), FsError> {
    with_table(|table| {
        let (mount, rest) = find(table, path)?;
        if is_open(mount, rest)? {
            return Err(FsError::Busy);
        }
        mount.volume.remove_file(rest)
    })
}

/// Makes a directory, whose parent must exist.
pub fn create_dir(path: &str) -> Result<(), FsError> {
    with_table(|table| {
        let (mount, rest) = find(table, path)?;
        mount.volume.create_dir(rest)
    })
}

/// Removes an empty directory.
pub fn remove_dir(path: &str) -> Result<(), FsError> {
    with_table(|table| {
        let (mount, rest) = find(table, path)?;
        mount.volume.remove_dir(rest)
    })
}

/// Gives a file or directory a new path, on the same volume. A file mustn't be open.
pub fn rename(from: &str, to: &str) -> Result<(), FsError> {
    with_table(|table| {
        let (mount, old) = find(table, from)?;
        let name = mount.name.clone();
        let trimmed = to.strip_prefix('/').ok_or(FsError::InvalidName)?;
        let (target, new) = trimmed.split_once('/').ok_or(FsError::InvalidName)?;
        if target != name {
            return Err(FsError::Unsupported);
        }
        if is_open(mount, old)? {
            return Err(FsError::Busy);
        }
        mount.volume.rename(old, new)
    })
}

pub fn metadata(path: &str) -> Result<Metadata, FsError> {
    with_table(|table| {
        let (mount, rest) = find(table, path)?;
        mount.volume.metadata(rest)
    })
}

/// Lists a directory.
pub fn read_dir(path: &str) -> Result<Vec<Metadata>, FsError> {
    with_table(|table| {
        let (mount, rest) = find(table, path)?;
        let mut cursor = mount.volume.read_dir(rest)?;
        let mut entries = Vec::new();
        while let Some(entry) = mount.volume.next_entry(&mut cursor)? {
            entries.push(entry);
        }
        Ok(entries)
    })
}

/// Space on a volume, by the name it's mounted under. This reads its whole FAT.
pub fn stats(name: &str) -> Result<FsStats, FsError> {
    with_table(|table| {
        let mount = table
            .mounts
            .iter_mut()
            .find(|m| m.name == name)
            .ok_or(FsError::NotMounted)?;
        mount.volume.stats()
    })
}

/// Reads a whole file.
pub fn read(path: &str) -> Result<Vec<u8>, FsError> {
    File::open(path, OpenOptions::READ)?.read_to_end()
}

/// Writes a whole file, replacing what was there, and saves it.
pub fn write(path: &str, data: &[u8]) -> Result<(), FsError> {
    let mut file = File::open(path, OpenOptions::CREATE)?;
    let mut done = 0;
    while done < data.len() {
        done += file.write(&data[done..])?;
    }
    file.close()
}
