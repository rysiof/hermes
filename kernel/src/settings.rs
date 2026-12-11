//! Settings that outlast a reset: hierarchical keys and values of bytes, and subsystems that take the
//! ones below their name when asked. Like Zephyr's `subsys/settings`. Optional: `CONFIG_SETTINGS`.
//!
//! ```ignore
//! fn set(rest: &str, value: &[u8]) -> Result<(), i32> {          // rest is "ip/addr" for net/ip/addr
//!     if rest == "ip/addr" { remember(value) }
//!     Ok(())
//! }
//! hermes::settings_handler!("net", set = set);                   // also commit = ..., export = ...
//!
//! settings::use_nvs("storage_partition")?;                       // or use_file("/sd/SETTINGS.LOG")
//! settings::load()?;                                             // handlers hear about everything
//! settings::save_one("net/ip/addr", b"10.0.0.1")?;               // and it's kept
//! ```
//!
//! On ZMS, with `CONFIG_SETTINGS_ZMS` and `use_zms`, a key and its value are two entries named by the
//! key's hash, as in Zephyr's `settings_zms`, so a read finds them straight away.
//!
//! On NVS, a setting is one value holding its key too, so saving one survives losing power at any
//! point. In a file, it's no safer than FAT, which isn't very: see `hermes_kcore::settings::file_log`.
//!
//! One lock covers it all. It's held while handlers run, so they can't call back in here, and get
//! [`SettingsError::InHandler`] if they try, from `set` and `commit` alike.

use core::cell::UnsafeCell;
#[cfg(not(CONFIG_MULTITHREADING))]
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};
#[cfg(all(not(CONFIG_MULTITHREADING), not(target_has_atomic = "ptr")))]
use hermes_arch_api::atomic::*;
pub use hermes_kcore::settings::{MAX_KEY, SettingsError, check_key};
use hermes_kcore::settings::{below, best_handler};

const MAX_VALUE: usize = hermes_config::SETTINGS_MAX_VALUE as usize;
/// A key, its length and a value, however it's stored. Goes on the stack.
const RECORD: usize = 1 + MAX_KEY + MAX_VALUE;

/// Takes a value, with what's left of its key below the handler's name.
pub type SetFn = fn(&str, &[u8]) -> Result<(), i32>;
/// Told when everything's been loaded, to use it all together.
pub type CommitFn = fn() -> Result<(), i32>;
/// Where [`save`] gets what's to be saved. Calls what it's given with each key and value.
pub type ExportFn = fn(&mut dyn FnMut(&str, &[u8]) -> Result<(), SettingsError>) -> Result<(), SettingsError>;

/// A subsystem's settings, declared with `settings_handler!`.
pub struct Handler {
    /// The level of keys that are its own: `net`, or `net/ip`.
    pub prefix: &'static str,
    pub set: Option<SetFn>,
    pub commit: Option<CommitFn>,
    pub export: Option<ExportFn>,
}

/// A host link only defines a section's bounds if the section exists, so there's always this one, with
/// no name, which nothing belongs to.
#[used]
#[unsafe(link_section = "hermes_settings")]
static SENTINEL: Handler = Handler {
    prefix: "",
    set: None,
    commit: None,
    export: None,
};

unsafe extern "C" {
    // Only the addresses matter, so the type is an opaque placeholder.
    static __start_hermes_settings: u8;
    static __stop_hermes_settings: u8;
}

fn handlers() -> impl Iterator<Item = &'static Handler> {
    // SAFETY: the linker brackets the section, which holds only `Handler`s from the macro.
    let all = unsafe {
        let start = (&raw const __start_hermes_settings).cast::<Handler>();
        let end = (&raw const __stop_hermes_settings).cast::<Handler>();
        core::slice::from_raw_parts(start, end.offset_from(start) as usize)
    };
    all.iter().filter(|handler| !handler.prefix.is_empty())
}

enum Backend {
    None,
    #[cfg(CONFIG_FLASH_MAP)]
    Nvs(nvs_backend::Store),
    #[cfg(CONFIG_SETTINGS_ZMS)]
    Zms(zms_backend::Store),
    #[cfg(CONFIG_FILE_SYSTEM)]
    File(file_backend::Store),
}

struct Shared(UnsafeCell<Backend>);

// SAFETY: only reached through `with_backend`, which keeps it to one at a time.
unsafe impl Sync for Shared {}

static BACKEND: Shared = Shared(UnsafeCell::new(Backend::None));

#[cfg(CONFIG_MULTITHREADING)]
static LOCK: crate::sync::Mutex = crate::sync::Mutex::new();
#[cfg(not(CONFIG_MULTITHREADING))]
static LOCKED: AtomicBool = AtomicBool::new(false);

/// Runs `body` with the backend to itself, or says that this is a handler trying to call back in.
fn with_backend<R>(body: impl FnOnce(&mut Backend) -> Result<R, SettingsError>) -> Result<R, SettingsError> {
    #[cfg(CONFIG_MULTITHREADING)]
    LOCK.lock_once(crate::time::Timeout::Forever)
        .map_err(|_| SettingsError::InHandler)?;
    #[cfg(not(CONFIG_MULTITHREADING))]
    if LOCKED.swap(true, Relaxed) {
        return Err(SettingsError::InHandler);
    }
    // SAFETY: the lock gives this exclusive use, and a nested call from `body` is what's just been
    // refused.
    let result = body(unsafe { &mut *BACKEND.0.get() });
    #[cfg(CONFIG_MULTITHREADING)]
    LOCK.unlock().expect("this thread just took the lock");
    #[cfg(not(CONFIG_MULTITHREADING))]
    LOCKED.store(false, Relaxed);
    result
}

/// Keeps settings in an NVS store on this partition from now on. If there's nothing on it that makes
/// sense it's started afresh, as a partition given to settings belongs to them.
#[cfg(CONFIG_FLASH_MAP)]
pub fn use_nvs(partition: &str) -> Result<(), SettingsError> {
    let store = nvs_backend::open(partition)?;
    with_backend(|backend| {
        *backend = Backend::Nvs(store);
        Ok(())
    })
}

/// Keeps settings in a ZMS store on this partition from now on, as Zephyr's `settings_zms` does. If
/// there's nothing on it that ZMS can use it's started afresh. An empty value is a deletion here.
#[cfg(CONFIG_SETTINGS_ZMS)]
pub fn use_zms(partition: &str) -> Result<(), SettingsError> {
    let store = zms_backend::open(partition)?;
    with_backend(|backend| {
        *backend = Backend::Zms(store);
        Ok(())
    })
}

/// Keeps settings in this file from now on, which has to be on a mounted volume.
#[cfg(CONFIG_FILE_SYSTEM)]
pub fn use_file(path: &'static str) -> Result<(), SettingsError> {
    let store = file_backend::Store::open(path)?;
    with_backend(|backend| {
        *backend = Backend::File(store);
        Ok(())
    })
}

/// Saves a setting. Handlers aren't told, as it's assumed whoever's saving already knows.
pub fn save_one(key: &str, value: &[u8]) -> Result<(), SettingsError> {
    check_key(key)?;
    if value.len() > MAX_VALUE {
        return Err(SettingsError::ValueTooLong);
    }
    with_backend(|backend| save_in(backend, key, value))
}

fn save_in(backend: &mut Backend, key: &str, value: &[u8]) -> Result<(), SettingsError> {
    match backend {
        Backend::None => {
            let _ = (key, value);
            Err(SettingsError::NoBackend)
        }
        #[cfg(CONFIG_FLASH_MAP)]
        Backend::Nvs(store) => store.save(key, value),
        #[cfg(CONFIG_SETTINGS_ZMS)]
        Backend::Zms(store) => store.save(key, value),
        #[cfg(CONFIG_FILE_SYSTEM)]
        Backend::File(store) => store.save(key, value),
    }
}

/// Removes a setting. Not there to start with is fine.
pub fn delete(key: &str) -> Result<(), SettingsError> {
    check_key(key)?;
    with_backend(|backend| match backend {
        Backend::None => Err(SettingsError::NoBackend),
        #[cfg(CONFIG_FLASH_MAP)]
        Backend::Nvs(store) => store.delete(key),
        #[cfg(CONFIG_SETTINGS_ZMS)]
        Backend::Zms(store) => store.delete(key),
        #[cfg(CONFIG_FILE_SYSTEM)]
        Backend::File(store) => store.delete(key),
    })
}

/// Reads one setting directly, and returns how long it is.
pub fn read_one(key: &str, buffer: &mut [u8]) -> Result<usize, SettingsError> {
    check_key(key)?;
    with_backend(|backend| match backend {
        Backend::None => {
            let _ = &buffer;
            Err(SettingsError::NoBackend)
        }
        #[cfg(CONFIG_FLASH_MAP)]
        Backend::Nvs(store) => store.read(key, buffer),
        #[cfg(CONFIG_SETTINGS_ZMS)]
        Backend::Zms(store) => store.read(key, buffer),
        #[cfg(CONFIG_FILE_SYSTEM)]
        Backend::File(store) => store.read(key, buffer),
    })
}

/// Hands everything stored to the handlers it belongs to, then tells each to commit.
pub fn load() -> Result<(), SettingsError> {
    load_inner(None)
}

/// As [`load`], for what's below one level of key only.
pub fn load_subtree(subtree: &str) -> Result<(), SettingsError> {
    check_key(subtree)?;
    load_inner(Some(subtree))
}

fn deliver(key: &str, value: &[u8], first_error: &mut Option<SettingsError>) {
    let Some(prefix) = best_handler(handlers().map(|handler| handler.prefix), key) else {
        return;
    };
    for handler in handlers().filter(|handler| handler.prefix == prefix) {
        if let (Some(set), Some(rest)) = (handler.set, below(key, prefix))
            && let Err(code) = set(rest, value)
            && first_error.is_none()
        {
            *first_error = Some(SettingsError::Handler(code));
        }
    }
}

fn load_inner(subtree: Option<&str>) -> Result<(), SettingsError> {
    with_backend(|backend| {
        let mut first_error = None;
        let mut visit = |key: &str, value: &[u8]| {
            if subtree.is_none_or(|subtree| below(key, subtree).is_some()) {
                deliver(key, value, &mut first_error);
            }
        };
        let stored = match backend {
            Backend::None => Err(SettingsError::NoBackend),
            #[cfg(CONFIG_FLASH_MAP)]
            Backend::Nvs(store) => store.for_each(&mut visit),
            #[cfg(CONFIG_SETTINGS_ZMS)]
            Backend::Zms(store) => store.for_each(&mut visit),
            #[cfg(CONFIG_FILE_SYSTEM)]
            Backend::File(store) => store.for_each(&mut visit),
        };
        // Whatever could be read has been delivered. The handlers should know that's all there is.
        if stored != Err(SettingsError::NoBackend) {
            for handler in handlers() {
                let concerned = subtree.is_none_or(|subtree| {
                    below(handler.prefix, subtree).is_some() || below(subtree, handler.prefix).is_some()
                });
                if concerned
                    && let Some(commit) = handler.commit
                    && let Err(code) = commit()
                    && first_error.is_none()
                {
                    first_error = Some(SettingsError::Handler(code));
                }
            }
        }
        stored?;
        first_error.map_or(Ok(()), Err)
    })
}

/// Tells each handler to put what it's been given into effect, as Zephyr's `settings_commit`.
pub fn commit() -> Result<(), SettingsError> {
    with_backend(|_| {
        let mut first_error = None;
        for handler in handlers() {
            if let Some(commit) = handler.commit
                && let Err(code) = commit()
                && first_error.is_none()
            {
                first_error = Some(SettingsError::Handler(code));
            }
        }
        first_error.map_or(Ok(()), Err)
    })
}

/// Has each handler with an `export` say what it wants kept, and saves it all.
pub fn save() -> Result<(), SettingsError> {
    with_backend(|backend| {
        for handler in handlers() {
            if let Some(export) = handler.export {
                export(&mut |key, value| {
                    check_key(key)?;
                    if value.len() > MAX_VALUE {
                        return Err(SettingsError::ValueTooLong);
                    }
                    save_in(backend, key, value)
                })?;
            }
        }
        Ok(())
    })
}

#[cfg(CONFIG_FLASH_MAP)]
mod nvs_backend {
    use super::RECORD;
    use crate::flash_map::{self, FlashDevice, Partition};
    use hermes_kcore::settings::SettingsError;
    use hermes_kcore::settings::nvs_store::NvsSettings;

    const MEMORY: usize = (hermes_config::SETTINGS_MAX_ENTRIES as usize).div_ceil(8);

    pub(super) type Store = NvsSettings<Partition<FlashDevice>, [u8; MEMORY], RECORD>;

    pub(super) fn open(partition: &str) -> Result<Store, SettingsError> {
        let flash = flash_map::open(partition).map_err(|_| SettingsError::Storage)?;
        NvsSettings::new(flash, [0; MEMORY])
    }
}

#[cfg(CONFIG_SETTINGS_ZMS)]
mod zms_backend {
    use super::MAX_VALUE;
    use crate::flash_map::{self, FlashDevice, Partition};
    use hermes_kcore::settings::SettingsError;
    use hermes_kcore::settings::zms_store::ZmsSettings;
    use hermes_kcore::storage::zms::Zms;

    pub(super) type Store = ZmsSettings<Partition<FlashDevice>, MAX_VALUE>;

    pub(super) fn open(partition: &str) -> Result<Store, SettingsError> {
        let flash = flash_map::open(partition).map_err(|_| SettingsError::Storage)?;
        ZmsSettings::new(Zms::new(flash)?)
    }
}

#[cfg(CONFIG_FILE_SYSTEM)]
mod file_backend {
    extern crate alloc;

    use super::RECORD;
    use crate::fs::{self, FsError, OpenOptions};
    use alloc::string::String;
    use alloc::vec::Vec;
    use hermes_kcore::settings::SettingsError;
    use hermes_kcore::settings::file_log::{self, Records};

    const MAX_SIZE: usize = hermes_config::SETTINGS_FILE_MAX_SIZE as usize;
    const RECORD_ROOM: usize = RECORD + 16;

    fn storage(_: FsError) -> SettingsError {
        SettingsError::Storage
    }

    /// A log in a file, which only goes through a whole new file when it's got too long.
    pub(super) struct Store {
        path: &'static str,
        /// Where a new version goes first. On FAT's 8.3 names, that's the same name with this extension.
        temporary: String,
    }

    fn read_or_empty(path: &str) -> Result<Vec<u8>, SettingsError> {
        match fs::read(path) {
            Ok(log) => Ok(log),
            Err(FsError::NotFound) => Ok(Vec::new()),
            Err(error) => Err(storage(error)),
        }
    }

    impl Store {
        pub(super) fn open(path: &'static str) -> Result<Self, SettingsError> {
            let stem = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
            let mut temporary = String::from(stem);
            temporary.push_str(".TMP");
            let store = Self { path, temporary };
            // Rewriting got this far. If the old one's gone the new one is finished, and if the old one
            // is there, it may not be.
            match (fs::metadata(path), fs::metadata(&store.temporary)) {
                (Err(FsError::NotFound), Ok(_)) => fs::rename(&store.temporary, path).map_err(storage)?,
                (Ok(_), Ok(_)) => fs::remove_file(&store.temporary).map_err(storage)?,
                _ => {}
            }
            Ok(store)
        }

        fn append(&mut self, key: &str, value: Option<&[u8]>) -> Result<(), SettingsError> {
            let mut record = [0; RECORD_ROOM];
            let size = file_log::encode(key, value, &mut record)?;
            let log = read_or_empty(self.path)?;
            let mut records = Records::new(&log);
            records.by_ref().for_each(drop);
            // What's after a bad record can't be reached, and neither could what's added after it. And
            // there's no point in a log that's grown beyond its limit.
            if records.stopped_early || log.len() + size > MAX_SIZE {
                return self.rewrite(&log, key, value);
            }
            let options = OpenOptions {
                read: false,
                write: true,
                create: true,
                truncate: false,
                append: true,
            };
            let mut file = fs::File::open(self.path, options).map_err(storage)?;
            let mut done = 0;
            while done < size {
                done += file.write(&record[done..size]).map_err(storage)?;
            }
            file.close().map_err(storage)
        }

        /// Writes a new file with what's live and this change, and only then lets go of the old one.
        fn rewrite(&mut self, log: &[u8], key: &str, value: Option<&[u8]>) -> Result<(), SettingsError> {
            let mut fresh = Vec::new();
            let mut record = [0; RECORD_ROOM];
            let mut failed = None;
            file_log::for_each_live(log, |live_key, live_value| {
                if live_key == key {
                    return;
                }
                match file_log::encode(live_key, Some(live_value), &mut record) {
                    Ok(size) => fresh.extend_from_slice(&record[..size]),
                    Err(error) => failed = Some(error),
                }
            });
            if let Some(error) = failed {
                return Err(error);
            }
            if value.is_some() {
                let size = file_log::encode(key, value, &mut record)?;
                fresh.extend_from_slice(&record[..size]);
            }
            if fresh.len() > MAX_SIZE {
                return Err(SettingsError::NoSpace);
            }
            fs::write(&self.temporary, &fresh).map_err(storage)?;
            match fs::remove_file(self.path) {
                Ok(()) | Err(FsError::NotFound) => {}
                Err(error) => return Err(storage(error)),
            }
            fs::rename(&self.temporary, self.path).map_err(storage)
        }

        pub(super) fn save(&mut self, key: &str, value: &[u8]) -> Result<(), SettingsError> {
            self.append(key, Some(value))
        }

        pub(super) fn delete(&mut self, key: &str) -> Result<(), SettingsError> {
            self.append(key, None)
        }

        pub(super) fn read(&mut self, key: &str, buffer: &mut [u8]) -> Result<usize, SettingsError> {
            let log = read_or_empty(self.path)?;
            let mut result = Err(SettingsError::NotFound);
            file_log::for_each_live(&log, |live_key, value| {
                if live_key == key {
                    result = match buffer.get_mut(..value.len()) {
                        Some(out) => {
                            out.copy_from_slice(value);
                            Ok(value.len())
                        }
                        None => Err(SettingsError::BufferTooSmall(value.len())),
                    };
                }
            });
            result
        }

        pub(super) fn for_each(&mut self, visit: &mut dyn FnMut(&str, &[u8])) -> Result<(), SettingsError> {
            let log = read_or_empty(self.path)?;
            if file_log::for_each_live(&log, visit) {
                Ok(())
            } else {
                Err(SettingsError::Corrupt)
            }
        }
    }
}

/// Registers what a subsystem does with its settings, all below this level of key.
///
/// ```ignore
/// hermes::settings_handler!("net", set = net_set, commit = net_commit, export = net_export);
/// ```
#[macro_export]
macro_rules! settings_handler {
    ($prefix:literal, set = $set:path $(, commit = $commit:path)? $(, export = $export:path)? $(,)?) => {
        const _: () = {
            #[used]
            #[unsafe(link_section = "hermes_settings")]
            static HANDLER: $crate::settings::Handler = $crate::settings::Handler {
                prefix: $prefix,
                set: Some($set),
                commit: $crate::settings_handler!(@optional $($commit)?),
                export: $crate::settings_handler!(@optional $($export)?),
            };
        };
    };
    (@optional) => { None };
    (@optional $function:path) => { Some($function) };
}
