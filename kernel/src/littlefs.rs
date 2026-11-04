//! littlefs volumes, on flash partitions, mounted at names like `/lfs`. Optional:
//! `CONFIG_FILE_SYSTEM_LITTLEFS`.
//!
//! ```ignore
//! littlefs::mount_or_format("lfs", "storage_partition")?;   // a partition's node label or name
//! littlefs::write("/lfs/boot.log", b"booted")?;             // whole, or nothing, if the power goes
//! let mut file = littlefs::File::open("/lfs/data", OpenFlags::APPEND)?;
//! file.write(b"more")?;
//! file.sync()?;                                            // this, and only this, makes it stick
//! ```
//!
//! All of it is in `hermes_kcore::fs::littlefs`, which is littlefs's own on-disk format, so the host's
//! littlefs tools read and write the same partitions. A file's changes are kept by syncing or closing
//! it, as one commit; until then, losing power leaves it as it was. One lock covers every volume, as in
//! [`crate::fs`], whose FAT volumes these sit alongside under names of their own.

extern crate alloc;

use crate::flash_map::{self, FlashDevice, Partition};
use crate::sync::Mutex;
use crate::time::Timeout;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use hermes_kcore::fs::littlefs::{self as lfs, Config, Lfs};
pub use hermes_kcore::fs::littlefs::{Error, Info, OpenFlags, SeekFrom};

/// A cache for each open file, and for reading and programming; a quarter of a kilobyte of
/// lookahead, for 2048 blocks a sweep; and this many files open at once on a volume.
type Volume = Lfs<Partition<FlashDevice>, 512, 256, 4>;

const BLOCK_CYCLES: i32 = hermes_config::FILE_SYSTEM_LITTLEFS_BLOCK_CYCLES as i32;

struct Mount {
    name: String,
    volume: Box<Volume>,
}

struct Table(UnsafeCell<Vec<Mount>>);

// SAFETY: only reached while holding `LOCK`.
unsafe impl Sync for Table {}

static LOCK: Mutex = Mutex::new();
static TABLE: Table = Table(UnsafeCell::new(Vec::new()));

fn with_table<R>(body: impl FnOnce(&mut Vec<Mount>) -> R) -> R {
    LOCK.lock(Timeout::Forever).expect("waiting forever can't fail");
    // SAFETY: the lock gives this exclusive use, and nothing in `body` comes back in here.
    let result = body(unsafe { &mut *TABLE.0.get() });
    LOCK.unlock().expect("this thread just took the lock");
    result
}

/// Splits `/lfs/a/b` into the volume and what's within it, which is `/` for the volume itself.
fn find<'t, 'p>(table: &'t mut [Mount], path: &'p str) -> Result<(&'t mut Volume, &'p str), Error> {
    let trimmed = path.strip_prefix('/').ok_or(Error::Invalid)?;
    let (name, rest) = trimmed.split_once('/').unwrap_or((trimmed, ""));
    let mount = table.iter_mut().find(|m| m.name == name).ok_or(Error::NoEntry)?;
    Ok((&mut mount.volume, if rest.is_empty() { "/" } else { rest }))
}

fn open_partition(partition: &str) -> Result<(Partition<FlashDevice>, Config), Error> {
    let flash = flash_map::open(partition).map_err(Error::Io)?;
    let config = Config::for_flash(&flash, BLOCK_CYCLES);
    Ok((flash, config))
}

/// Makes an empty littlefs on a partition, which must not be mounted.
pub fn format(partition: &str) -> Result<(), Error> {
    let (flash, config) = open_partition(partition)?;
    Volume::format(flash, &config).map(drop).map_err(|(_, error)| error)
}

/// Makes a partition's littlefs reachable under `/name`.
pub fn mount(name: &str, partition: &str) -> Result<(), Error> {
    mount_inner(name, partition, false)
}

/// As [`mount`], formatting the partition first if there's no littlefs on it.
pub fn mount_or_format(name: &str, partition: &str) -> Result<(), Error> {
    mount_inner(name, partition, true)
}

fn mount_inner(name: &str, partition: &str, format: bool) -> Result<(), Error> {
    if name.is_empty() || name.contains('/') {
        return Err(Error::Invalid);
    }
    with_table(|table| {
        if table.iter().any(|m| m.name == name) {
            return Err(Error::Exists);
        }
        let (flash, config) = open_partition(partition)?;
        let volume = match Volume::mount(flash, &config) {
            Ok(volume) => volume,
            Err((flash, Error::Corrupt)) if format => Volume::format(flash, &config).map_err(|(_, error)| error)?,
            Err((_, error)) => return Err(error),
        };
        table.push(Mount {
            name: String::from(name),
            volume: Box::new(volume),
        });
        Ok(())
    })
}

/// Detaches a volume. Its files have to be closed first.
pub fn unmount(name: &str) -> Result<(), Error> {
    with_table(|table| {
        let index = table.iter().position(|m| m.name == name).ok_or(Error::NoEntry)?;
        table.remove(index);
        Ok(())
    })
}

/// An open file. Dropping it closes it, keeping what was written; [`File::close`] says whether that
/// worked.
pub struct File {
    mount: String,
    inner: lfs::File,
    open: bool,
}

impl File {
    pub fn open(path: &str, flags: OpenFlags) -> Result<Self, Error> {
        with_table(|table| {
            let (volume, rest) = find(table, path)?;
            let inner = volume.open(rest, flags)?;
            let name = path.trim_start_matches('/').split('/').next().unwrap_or("");
            Ok(Self {
                mount: String::from(name),
                inner,
                open: true,
            })
        })
    }

    fn with<R>(&self, body: impl FnOnce(&mut Volume, &lfs::File) -> Result<R, Error>) -> Result<R, Error> {
        if !self.open {
            return Err(Error::BadHandle);
        }
        with_table(|table| {
            let mount = table.iter_mut().find(|m| m.name == self.mount).ok_or(Error::NoEntry)?;
            body(&mut mount.volume, &self.inner)
        })
    }

    pub fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Error> {
        self.with(|volume, file| volume.read(file, buffer))
    }

    pub fn write(&mut self, data: &[u8]) -> Result<usize, Error> {
        self.with(|volume, file| volume.write(file, data))
    }

    pub fn seek(&mut self, to: SeekFrom) -> Result<u32, Error> {
        self.with(|volume, file| volume.seek(file, to))
    }

    pub fn truncate(&mut self, size: u32) -> Result<(), Error> {
        self.with(|volume, file| volume.truncate(file, size))
    }

    /// Makes what's been written so far the file's contents, in one commit.
    pub fn sync(&mut self) -> Result<(), Error> {
        self.with(|volume, file| volume.sync(file))
    }

    pub fn size(&self) -> Result<u32, Error> {
        self.with(|volume, file| volume.size(file))
    }

    /// Reads from here to the end.
    pub fn read_to_end(&mut self) -> Result<Vec<u8>, Error> {
        let left = self.with(|volume, file| Ok(volume.size(file)?.saturating_sub(volume.position(file)?)))?;
        let mut data = alloc::vec![0; left as usize];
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

    pub fn close(mut self) -> Result<(), Error> {
        self.finish()
    }

    fn finish(&mut self) -> Result<(), Error> {
        if !self.open {
            return Ok(());
        }
        let result = self.with(|volume, file| volume.close(*file));
        self.open = false;
        result
    }
}

impl Drop for File {
    fn drop(&mut self) {
        // There's nobody to tell if this fails, which is what `close` is for.
        let _ = self.finish();
    }
}

fn on_volume<R>(path: &str, body: impl FnOnce(&mut Volume, &str) -> Result<R, Error>) -> Result<R, Error> {
    with_table(|table| {
        let (volume, rest) = find(table, path)?;
        body(volume, rest)
    })
}

pub fn mkdir(path: &str) -> Result<(), Error> {
    on_volume(path, |volume, rest| volume.mkdir(rest))
}

/// Removes a file, or an empty directory.
pub fn remove(path: &str) -> Result<(), Error> {
    on_volume(path, |volume, rest| volume.remove(rest))
}

/// Renames within one volume: both paths start with its name.
pub fn rename(from: &str, to: &str) -> Result<(), Error> {
    let volume_of = |path: &str| path.trim_start_matches('/').split('/').next().map(String::from);
    if volume_of(from) != volume_of(to) {
        return Err(Error::Invalid);
    }
    let target = to.trim_start_matches('/').split_once('/').map_or("/", |(_, rest)| rest);
    on_volume(from, |volume, rest| volume.rename(rest, target))
}

pub fn stat(path: &str) -> Result<Info, Error> {
    on_volume(path, |volume, rest| volume.stat(rest))
}

/// What's in a directory.
pub fn read_dir(path: &str) -> Result<Vec<Info>, Error> {
    on_volume(path, |volume, rest| {
        let mut entries = Vec::new();
        volume.read_dir(rest, &mut |info| {
            entries.push(*info);
            true
        })?;
        Ok(entries)
    })
}

/// Blocks in use on a volume, and how many there are.
pub fn usage(name: &str) -> Result<(u32, u32), Error> {
    with_table(|table| {
        let mount = table.iter_mut().find(|m| m.name == name).ok_or(Error::NoEntry)?;
        Ok((mount.volume.fs_size()?, mount.volume.block_count()))
    })
}

/// Reads a whole file.
pub fn read(path: &str) -> Result<Vec<u8>, Error> {
    File::open(path, OpenFlags::READ)?.read_to_end()
}

/// Writes a whole file, replacing what was there: after a power cut it's either all of the old
/// contents or all of the new, as it's one commit.
pub fn write(path: &str, data: &[u8]) -> Result<(), Error> {
    let mut file = File::open(path, OpenFlags::CREATE)?;
    let mut done = 0;
    while done < data.len() {
        done += file.write(&data[done..])?;
    }
    file.close()
}
