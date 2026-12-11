//! Where messages end up. A backend is anything that can take a record.

use super::{KCell, KernelGuard};

/// Somewhere for messages to go.
pub trait Backend: Sync {
    /// Takes one record, in the format of `kcore::log::record`.
    fn write(&self, record: &[u8]);

    /// Whether [`Backend::write`] is fine with interrupts masked, in an interrupt handler or
    /// during a panic. If not, it only ever runs on a thread that may block.
    fn safe_when_masked(&self) -> bool {
        true
    }

    /// A batch has finished, so it's a good time to save anything held back.
    fn flush(&self) {}
}

/// Four at once, built in or added: an image with more of the built-in ones than that doesn't build.
const MAX_BACKENDS: usize = 4;

type Table = [Option<&'static dyn Backend>; MAX_BACKENDS];

static TABLE: KCell<Table> = KCell::new(initial());

const fn initial() -> Table {
    #[allow(unused_mut)] // With no backends, nothing changes it.
    let mut table: Table = [None; MAX_BACKENDS];
    let mut _next = 0;
    #[cfg(CONFIG_LOG_BACKEND_CONSOLE)]
    {
        table[_next] = Some(&CONSOLE);
        _next += 1;
    }
    #[cfg(CONFIG_LOG_BACKEND_MEMORY)]
    {
        table[_next] = Some(&super::memory::MEMORY);
        _next += 1;
    }
    #[cfg(CONFIG_LOG_BACKEND_FILE)]
    {
        table[_next] = Some(&super::file::FILE);
        _next += 1;
    }
    #[cfg(CONFIG_LOG_BACKEND_NET)]
    {
        table[_next] = Some(&super::net::NET);
        _next += 1;
    }
    #[cfg(CONFIG_LOG_BACKEND_SEMIHOST)]
    {
        table[_next] = Some(&super::semihost::SEMIHOST);
        _next += 1;
    }
    table
}

/// Adds a backend. Returns false if there are already as many as there can be.
pub fn add_backend(backend: &'static dyn Backend) -> bool {
    let mut guard = KernelGuard::lock();
    let table = TABLE.get(&mut guard.token);
    match table.iter_mut().find(|b| b.is_none()) {
        Some(slot) => {
            *slot = Some(backend);
            true
        }
        None => false,
    }
}

fn table() -> Table {
    let mut guard = KernelGuard::lock();
    *TABLE.get(&mut guard.token)
}

/// To every backend. Runs on a thread that may block.
#[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
pub(super) fn write_all(record: &[u8]) {
    for backend in table().iter().flatten() {
        backend.write(record);
    }
}

#[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
pub(super) fn flush_all() {
    for backend in table().iter().flatten() {
        backend.flush();
    }
}

/// To the backends that don't mind interrupts being masked, with them masked, so that a message
/// from an interrupt can't land in the middle of another.
pub(super) fn write_masked(record: &[u8]) {
    let _guard = KernelGuard::lock();
    for backend in table().iter().flatten().filter(|b| b.safe_when_masked()) {
        backend.write(record);
    }
}

/// To the backends that do mind.
#[cfg(CONFIG_LOG_MODE_IMMEDIATE)]
pub(super) fn write_unmasked(record: &[u8]) {
    for backend in table().iter().flatten().filter(|b| !b.safe_when_masked()) {
        backend.write(record);
        backend.flush();
    }
}

/// A record the way it should appear in text: its line, or its frame in binary mode, in which
/// case the line can't be made here.
#[cfg(any(CONFIG_LOG_BACKEND_CONSOLE, CONFIG_LOG_BACKEND_FILE, CONFIG_LOG_BACKEND_SEMIHOST))]
pub(super) fn render<W: core::fmt::Write + ?Sized>(record: &[u8], out: &mut W) -> core::fmt::Result {
    if cfg!(CONFIG_LOG_DICTIONARY_SUPPORT) {
        hermes_kcore::log::frame::write_frame(record, out)?;
    } else if let Ok(decoded) = super::decode(record) {
        hermes_kcore::log::text::write_line(&decoded, super::TICK_HZ, out)?;
    }
    out.write_char('\n')
}

#[cfg(CONFIG_LOG_BACKEND_CONSOLE)]
struct ConsoleBackend;

#[cfg(CONFIG_LOG_BACKEND_CONSOLE)]
impl Backend for ConsoleBackend {
    fn write(&self, record: &[u8]) {
        crate::console::with_console(|console| {
            // The console cannot fail.
            let _ = render(record, console);
        });
    }
}

#[cfg(CONFIG_LOG_BACKEND_CONSOLE)]
static CONSOLE: ConsoleBackend = ConsoleBackend;
