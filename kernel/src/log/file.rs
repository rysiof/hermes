//! Appends messages to a file, as text, or as frames in binary mode, for `tools/log_decode`.
//!
//! The volume has to be mounted before messages can go there, and any that can't are lost and
//! counted, since a logger shouldn't be why anything else fails. Writing blocks, so this only ever
//! runs on the log thread, or on a thread logging in immediate mode. A panic can't wait for it.

use super::MAX_RECORD;
use super::backend::{Backend, render};
use crate::fs::{File, OpenOptions};
use core::cell::UnsafeCell;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_kcore::log::text::FixedText;

/// How many records couldn't be written.
static LOST: AtomicU32 = AtomicU32::new(0);

/// A line of a binary record takes a third more than the record.
const LINE: usize = MAX_RECORD * 2 + 16;

pub(super) struct FileBackend {
    file: UnsafeCell<Option<File>>,
}

// SAFETY: only the thread draining the queue uses it, of which there's one at a time. In immediate
// mode it's kept from running concurrently by the file system's own lock only for the file's
// contents, so there the table holds this behind the lock below.
unsafe impl Sync for FileBackend {}

pub(super) static FILE: FileBackend = FileBackend {
    file: UnsafeCell::new(None),
};

#[cfg(CONFIG_LOG_MODE_IMMEDIATE)]
static LOCK: crate::sync::Mutex = crate::sync::Mutex::new();

fn exclusive<R>(body: impl FnOnce() -> R) -> R {
    #[cfg(CONFIG_LOG_MODE_IMMEDIATE)]
    {
        use crate::time::Timeout;
        LOCK.lock(Timeout::Forever).expect("waiting forever can't fail");
        let result = body();
        LOCK.unlock().expect("this thread just took the lock");
        result
    }
    #[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
    body()
}

impl FileBackend {
    fn open() -> Result<File, crate::fs::FsError> {
        File::open(
            hermes_config::LOG_BACKEND_FILE_PATH,
            OpenOptions {
                write: true,
                create: true,
                append: true,
                ..OpenOptions::default()
            },
        )
    }
}

impl Backend for FileBackend {
    fn safe_when_masked(&self) -> bool {
        false
    }

    fn write(&self, record: &[u8]) {
        let mut line = FixedText::<LINE>::new();
        let _ = render(record, &mut line as &mut dyn Write);
        exclusive(|| {
            // SAFETY: see the Sync impl.
            let slot = unsafe { &mut *self.file.get() };
            if slot.is_none() {
                *slot = Self::open().ok();
            }
            let written = slot.as_mut().is_some_and(|file| file.write(line.as_bytes()).is_ok());
            if !written {
                LOST.fetch_add(1, Ordering::Relaxed);
                // The volume may have gone. Next time, start again.
                *slot = None;
            }
        });
    }

    fn flush(&self) {
        exclusive(|| {
            // SAFETY: see the Sync impl.
            if let Some(file) = unsafe { &mut *self.file.get() }
                && file.sync().is_err()
            {
                LOST.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
}

/// How many records couldn't be written.
pub fn lost() -> u32 {
    LOST.load(Ordering::Relaxed)
}

/// Closes the file, so that it can be read or its volume unmounted. The next message opens it again.
pub fn close() {
    exclusive(|| {
        // SAFETY: see the Sync impl.
        *unsafe { &mut *FILE.file.get() } = None;
    });
}
