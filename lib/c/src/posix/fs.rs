//! `POSIX_FILE_SYSTEM`: files and directories by path, on `hermes::fs`'s FAT volumes, such as `/ram/LOG.TXT`.
//! Names are FAT's: 8.3, without case. A file can only be open once at a time, as the kernel has it, so a
//! second `open` of one is EBUSY.

use crate::errno::{self, code};
use crate::fd::{self, Kind, O_ACCMODE, O_APPEND, O_CREAT, O_EXCL, O_RDWR, O_TRUNC, O_WRONLY};
use crate::time::Timespec;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong};
use hermes::fs::{self as kfs, File, FsError, Metadata, OpenOptions, SeekFrom};

const SEEK_SET: c_int = 0;
const SEEK_CUR: c_int = 1;
const SEEK_END: c_int = 2;
const S_IFREG: c_uint = 0o100000;
const S_IFDIR: c_uint = 0o040000;
const S_IFCHR: c_uint = 0o020000;

pub fn error(error: FsError) -> c_int {
    match error {
        FsError::NotFound | FsError::NotMounted => code::ENOENT,
        FsError::AlreadyExists => code::EEXIST,
        FsError::InvalidName => code::EINVAL,
        FsError::NotADirectory => code::ENOTDIR,
        FsError::IsADirectory => code::EISDIR,
        FsError::DirectoryNotEmpty => code::ENOTEMPTY,
        FsError::NoSpace => code::ENOSPC,
        FsError::NotPermitted => code::EBADF,
        FsError::TooBig => code::EFBIG,
        FsError::Busy => code::EBUSY,
        FsError::Unsupported => code::ENOTSUP,
        FsError::Storage(_) | FsError::Corrupt => code::EIO,
    }
}

/// An open file, as a descriptor holds it, or a directory's entries as they were when it was opened.
pub enum OpenFile {
    File(File),
    Dir(Vec<Metadata>),
}

impl OpenFile {
    fn file(&mut self) -> Result<&mut File, c_int> {
        match self {
            OpenFile::File(file) => Ok(file),
            OpenFile::Dir(_) => Err(code::EISDIR),
        }
    }

    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, c_int> {
        self.file()?.read(out).map_err(error)
    }

    pub fn write(&mut self, data: &[u8], flags: c_int) -> Result<usize, c_int> {
        let file = self.file()?;
        if flags & O_APPEND != 0 {
            file.seek(SeekFrom::End(0)).map_err(error)?;
        }
        file.write(data).map_err(error)
    }

    pub fn seek(&mut self, offset: i64, whence: c_int) -> Result<i64, c_int> {
        let to = match whence {
            SEEK_SET => SeekFrom::Start(u32::try_from(offset).map_err(|_| code::EINVAL)?),
            SEEK_CUR => SeekFrom::Current(offset),
            SEEK_END => SeekFrom::End(offset),
            _ => return Err(code::EINVAL),
        };
        self.file()?.seek(to).map(i64::from).map_err(|e| match e {
            FsError::InvalidName => code::EINVAL,
            e => error(e),
        })
    }

    pub fn sync(&mut self) -> Result<(), c_int> {
        self.file()?.sync().map_err(error)
    }

    pub fn close(&mut self) -> Result<(), c_int> {
        match core::mem::replace(self, OpenFile::Dir(Vec::new())) {
            OpenFile::File(file) => file.close().map_err(error),
            OpenFile::Dir(_) => Ok(()),
        }
    }
}

/// # Safety
/// `path` is null or a C string.
unsafe fn path<'a>(path: *const c_char) -> Result<&'a str, c_int> {
    if path.is_null() {
        return Err(code::EFAULT);
    }
    // SAFETY: as the caller says.
    let path = unsafe { CStr::from_ptr(path) }.to_str().map_err(|_| code::EINVAL)?;
    if path.is_empty() {
        return Err(code::ENOENT);
    }
    if path.len() > 255 {
        return Err(code::ENAMETOOLONG);
    }
    Ok(path)
}

/// # Safety
/// `name` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn __hermes_open(name: *const c_char, flags: c_int, _mode: u32) -> c_int {
    // SAFETY: as the caller says.
    let result = unsafe { path(name) }.and_then(|path| {
        let access = flags & O_ACCMODE;
        if flags & O_CREAT != 0 && flags & O_EXCL != 0 && kfs::metadata(path).is_ok() {
            return Err(code::EEXIST);
        }
        if let Ok(metadata) = kfs::metadata(path)
            && metadata.is_dir
        {
            if access != 0 {
                return Err(code::EISDIR);
            }
            let entries = kfs::read_dir(path).map_err(error)?;
            return fd::install(Kind::File(OpenFile::Dir(entries)), flags);
        }
        let options = OpenOptions {
            read: access == 0 || access == O_RDWR,
            write: access == O_WRONLY || access == O_RDWR,
            create: flags & O_CREAT != 0,
            truncate: flags & O_TRUNC != 0,
            append: flags & O_APPEND != 0,
        };
        let file = File::open(path, options).map_err(error)?;
        fd::install(Kind::File(OpenFile::File(file)), flags)
    });
    match result {
        Ok(fd) => fd,
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// As for `__hermes_open`.
#[unsafe(no_mangle)]
unsafe extern "C" fn __hermes_dir_open(name: *const c_char) -> c_int {
    // SAFETY: as the caller says.
    let result = unsafe { path(name) }.and_then(|path| {
        let entries = kfs::read_dir(path).map_err(error)?;
        fd::install(Kind::File(OpenFile::Dir(entries)), 0)
    });
    match result {
        Ok(fd) => fd,
        Err(error) => errno::fail(error),
    }
}

/// C's `struct dirent`.
#[repr(C)]
pub struct Dirent {
    d_ino: c_ulong,
    d_type: u8,
    d_name: [u8; 256],
}

/// # Safety
/// `out` is somewhere C can write a `struct dirent`.
#[unsafe(no_mangle)]
unsafe extern "C" fn __hermes_dir_read(dir: c_int, index: usize, out: *mut Dirent) -> c_int {
    let open = match fd::get(dir) {
        Ok(open) => open,
        Err(error) => return errno::fail(error),
    };
    let Kind::File(OpenFile::Dir(entries)) = &*open.lock() else {
        return errno::fail(code::ENOTDIR);
    };
    let Some(entry) = entries.get(index) else {
        return 1;
    };
    let mut name = [0; 256];
    name[..entry.name().len()].copy_from_slice(entry.name().as_bytes());
    // SAFETY: as the caller says.
    unsafe {
        out.write(Dirent {
            d_ino: index as c_ulong + 1,
            d_type: if entry.is_dir { 4 } else { 8 },
            d_name: name,
        })
    };
    0
}

#[unsafe(no_mangle)]
extern "C" fn __hermes_dir_close(dir: c_int) -> c_int {
    match fd::release(dir) {
        Ok(()) => 0,
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// `name` is a C string.
unsafe fn by_path(name: *const c_char, call: impl FnOnce(&str) -> Result<(), FsError>) -> c_int {
    // SAFETY: as the caller says.
    match unsafe { path(name) }.and_then(|path| call(path).map_err(error)) {
        Ok(()) => 0,
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// `name` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn unlink(name: *const c_char) -> c_int {
    // SAFETY: as the caller says.
    unsafe {
        by_path(name, |path| match kfs::metadata(path) {
            Ok(metadata) if metadata.is_dir => Err(FsError::IsADirectory),
            _ => kfs::remove_file(path),
        })
    }
}

/// # Safety
/// `name` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn rmdir(name: *const c_char) -> c_int {
    // SAFETY: as the caller says.
    unsafe { by_path(name, kfs::remove_dir) }
}

/// # Safety
/// `name` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn mkdir(name: *const c_char, _mode: c_uint) -> c_int {
    // SAFETY: as the caller says.
    unsafe {
        by_path(name, |path| {
            if kfs::metadata(path).is_ok() {
                return Err(FsError::AlreadyExists);
            }
            kfs::create_dir(path)
        })
    }
}

/// # Safety
/// `from` and `to` are C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn rename(from: *const c_char, to: *const c_char) -> c_int {
    // SAFETY: as the caller says.
    let to = match unsafe { path(to) } {
        Ok(to) => to,
        Err(error) => return errno::fail(error),
    };
    // SAFETY: as the caller says.
    unsafe {
        by_path(from, |from| {
            // POSIX replaces what's there; FAT's rename doesn't, so a file in the way goes first.
            if let Ok(existing) = kfs::metadata(to)
                && !existing.is_dir
                && from != to
            {
                kfs::remove_file(to)?;
            }
            kfs::rename(from, to)
        })
    }
}

/// # Safety
/// `name` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn access(name: *const c_char, _mode: c_int) -> c_int {
    // SAFETY: as the caller says.
    unsafe { by_path(name, |path| kfs::metadata(path).map(|_| ())) }
}

/// C's `struct stat`.
#[repr(C)]
pub struct Stat {
    st_dev: c_ulong,
    st_ino: c_ulong,
    st_mode: c_uint,
    st_nlink: c_uint,
    st_uid: c_uint,
    st_gid: c_uint,
    st_rdev: c_ulong,
    st_size: c_long,
    st_blksize: c_long,
    st_blocks: c_long,
    st_atim: Timespec,
    st_mtim: Timespec,
    st_ctim: Timespec,
}

fn stat_of(mode: c_uint, size: u64, modified: i64) -> Stat {
    let time = Timespec {
        tv_sec: modified,
        tv_nsec: 0,
    };
    Stat {
        st_dev: 1,
        st_ino: 0,
        st_mode: mode | 0o777,
        st_nlink: 1,
        st_uid: 0,
        st_gid: 0,
        st_rdev: 0,
        st_size: size as c_long,
        st_blksize: 512,
        st_blocks: size.div_ceil(512) as c_long,
        st_atim: time,
        st_mtim: time,
        st_ctim: time,
    }
}

/// # Safety
/// `name` is a C string, and `out` somewhere C can write a `struct stat`.
#[unsafe(no_mangle)]
unsafe extern "C" fn stat(name: *const c_char, out: *mut Stat) -> c_int {
    if out.is_null() {
        return errno::fail(code::EFAULT);
    }
    // SAFETY: as the caller says.
    let result = unsafe { path(name) }.and_then(|path| kfs::metadata(path).map_err(error));
    match result {
        Ok(metadata) => {
            let modified = metadata.modified.and_then(|time| time.to_unix()).unwrap_or(0) as i64;
            let mode = if metadata.is_dir { S_IFDIR } else { S_IFREG };
            // SAFETY: as the caller says.
            unsafe { out.write(stat_of(mode, u64::from(metadata.size), modified)) };
            0
        }
        Err(error) => errno::fail(error),
    }
}

/// # Safety
/// `out` is somewhere C can write a `struct stat`.
#[unsafe(no_mangle)]
unsafe extern "C" fn fstat(fd: c_int, out: *mut Stat) -> c_int {
    if out.is_null() {
        return errno::fail(code::EFAULT);
    }
    let stat = if (0..3).contains(&fd) {
        stat_of(S_IFCHR, 0, 0)
    } else {
        let open = match fd::get(fd) {
            Ok(open) => open,
            Err(error) => return errno::fail(error),
        };
        match &*open.lock() {
            Kind::File(OpenFile::File(file)) => stat_of(S_IFREG, u64::from(file.size()), 0),
            Kind::File(OpenFile::Dir(_)) => stat_of(S_IFDIR, 0, 0),
            #[allow(unreachable_patterns)]
            _ => stat_of(0o140000, 0, 0),
        }
    };
    // SAFETY: as the caller says.
    unsafe { out.write(stat) };
    0
}

/// There's only the root, as there's no current directory to change.
///
/// # Safety
/// `out` is `size` bytes C can write.
#[unsafe(no_mangle)]
unsafe extern "C" fn getcwd(out: *mut c_char, size: usize) -> *mut c_char {
    if out.is_null() || size < 2 {
        errno::set(code::ERANGE);
        return core::ptr::null_mut();
    }
    // SAFETY: as the caller says, and there's room for two bytes.
    unsafe { core::ptr::copy_nonoverlapping(c"/".as_ptr(), out, 2) };
    out
}

/// Mounts a FAT RAM disk of `bytes` at `/name`, formatted, for C to have somewhere to keep files: hermes.h.
///
/// # Safety
/// `name` is a C string.
#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_fs_mount_ram(name: *const c_char, bytes: usize) -> c_int {
    if name.is_null() {
        return -code::EINVAL;
    }
    // SAFETY: as the caller says.
    let Ok(name) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return -code::EINVAL;
    };
    let mut disk = hermes::storage::ram_disk(bytes);
    if let Err(e) = kfs::format(&mut disk) {
        return -error(e);
    }
    match kfs::mount(name.trim_start_matches('/'), disk) {
        Ok(_) => 0,
        Err(e) => -error(e),
    }
}
