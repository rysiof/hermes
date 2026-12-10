//! Writes each message, as a line of text, or a frame in binary mode, to the host's console by semihosting:
//! Zephyr's `LOG_BACKEND_SEMIHOST`. Zephyr writes to handle 1; QEMU's Arm-compatible semihosting has no
//! handles open before the guest opens one, so this opens `:tt` for writing, which is that console, as Arm's
//! semihosting says, and writes there with `SYS_WRITE`. A trap answered there and then, so it's safe with
//! interrupts masked, and runs in a panic too.

use super::backend::{Backend, render};
use crate::semihost::{self, Fd, OpenMode};
use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::log::text::FixedText;

/// `CONFIG_LOG_BACKEND_SEMIHOST_BUFFER_SIZE`: a line's room. Longer ones are cut short.
const LINE: usize = hermes_config::LOG_BACKEND_SEMIHOST_BUFFER_SIZE as usize;

/// The host's handle for `:tt`, plus one, once it's been opened, or 0.
static HANDLE: AtomicUsize = AtomicUsize::new(0);

pub(super) struct SemihostBackend;

pub(super) static SEMIHOST: SemihostBackend = SemihostBackend;

fn console() -> Option<Fd> {
    let known = HANDLE.load(Ordering::Relaxed);
    if known > 0 {
        return Some(Fd(known as isize - 1));
    }
    let fd = semihost::open(c":tt", OpenMode::W).ok()?;
    HANDLE.store(fd.0 as usize + 1, Ordering::Relaxed);
    Some(fd)
}

impl Backend for SemihostBackend {
    fn write(&self, record: &[u8]) {
        let mut line = FixedText::<LINE>::new();
        let _ = render(record, &mut line as &mut dyn core::fmt::Write);
        match console() {
            Some(fd) if semihost::write(fd, line.as_bytes()).is_ok() => {}
            // A host that has no `:tt` may still have a console a byte at a time.
            _ => line.as_bytes().iter().for_each(|&byte| semihost::poll_out(byte)),
        }
    }
}
