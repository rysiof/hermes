//! Logging: messages per module, filtered when compiling and when logging, and written to any
//! number of backends.
//!
//! By default a message goes in a queue with interrupts masked, for as long as one copy takes, and
//! a low-priority thread does the rest. So logging works anywhere and never blocks, and a full
//! queue costs messages, counted and reported, rather than anyone's time. A panic writes out what
//! was still queued. See §7.13 of the design.

mod backend;
#[cfg(CONFIG_LOG_BACKEND_FILE)]
pub mod file;
#[cfg(CONFIG_LOG_BACKEND_MEMORY)]
pub mod memory;
#[cfg(CONFIG_LOG_BACKEND_NET)]
pub mod net;
#[cfg(CONFIG_LOG_BACKEND_SEMIHOST)]
mod semihost;
#[cfg(CONFIG_USERSPACE)]
pub(crate) mod user;

pub use backend::{Backend, add_backend};
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
pub use hermes_kcore::log::record::{Arg, Body, DecodeError, Header, Record, ToArg, decode};
use hermes_kcore::log::record::{HEADER_MAX, Writer};
pub use hermes_kcore::log::{Level, Threshold, filter, id};

use crate::lock::{KCell, KernelGuard};
#[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
use hermes_kcore::log::queue::{Queue, Totals};

#[doc(hidden)]
pub use hermes_kcore::log::format::check as check_format;
#[doc(hidden)]
pub use hermes_kcore::log::id::{module_id, site_id};

const MAX_LEVEL: u8 = hermes_config::LOG_MAX_LEVEL as u8;
const MAX_MESSAGE: usize = hermes_config::LOG_MAX_MESSAGE as usize;

/// The most one record takes up.
pub const MAX_RECORD: usize = MAX_MESSAGE + HEADER_MAX;

#[allow(dead_code)] // Only what formats or describes times uses it.
const TICK_HZ: u64 = hermes_drivers::timer::TICK_HZ;

/// Whether a call stays in the image.
#[doc(hidden)]
pub const fn compiled_in(level: Level, ceiling: u8) -> bool {
    filter::compiled_in(level, MAX_LEVEL, ceiling)
}

/// A log module: a name, and how verbose it is right now. Declared with `log_module!`.
pub struct Module {
    name: &'static str,
    ceiling: u8,
    current: AtomicU8,
}

impl Module {
    #[doc(hidden)]
    pub const fn new(name: &'static str, ceiling: u8) -> Self {
        Self {
            name,
            ceiling,
            current: AtomicU8::new(ceiling),
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Whether a message at this level gets through right now.
    pub fn passes(&self, level: Level) -> bool {
        filter::passes(level, self.current.load(Ordering::Relaxed))
    }

    /// The module's level right now.
    pub fn level(&self) -> Threshold {
        Threshold::from_raw(self.current.load(Ordering::Relaxed))
    }

    fn set(&self, level: Threshold) -> Threshold {
        let level = filter::clamp(level, self.ceiling);
        self.current.store(level as u8, Ordering::Relaxed);
        level
    }
}

// Named so that a host linker, with no script of ours, provides these bounds itself.
unsafe extern "C" {
    static __start_hermes_log_modules: u8;
    static __stop_hermes_log_modules: u8;
}

/// A host link only defines a section's bounds if the section exists, so there's always one
/// module, with no name, which nothing can ask for.
static NO_MODULE: Module = Module::new("", 0);

#[used]
#[unsafe(link_section = "hermes_log_modules")]
static SENTINEL: &Module = &NO_MODULE;

fn modules() -> &'static [&'static Module] {
    // SAFETY: the linker brackets the section, which holds only the references from
    // `log_module!` and above.
    unsafe {
        let start = (&raw const __start_hermes_log_modules).cast::<&Module>();
        let end = (&raw const __stop_hermes_log_modules).cast::<&Module>();
        core::slice::from_raw_parts(start, end.offset_from(start) as usize)
    }
}

/// Sets how verbose a module is, from now on. It can't go past the level it was declared with, as
/// more verbose calls aren't in the image. Returns the level it now has, or `None` if there's no
/// module of that name. Safe from anywhere.
pub fn set_level(name: &str, level: Threshold) -> Option<Threshold> {
    let mut result = None;
    for module in modules().iter().filter(|m| !m.name.is_empty() && m.name == name) {
        result = Some(module.set(level));
    }
    result
}

/// How verbose a module is right now.
pub fn level(name: &str) -> Option<Threshold> {
    modules()
        .iter()
        .find(|m| !m.name.is_empty() && m.name == name)
        .map(|m| m.level())
}

/// The modules in this image.
pub fn all_modules() -> impl Iterator<Item = &'static Module> {
    modules().iter().copied().filter(|m| !m.name.is_empty())
}

/// How many times everything has happened since boot.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Stats {
    /// Messages taken on. Includes those from user mode.
    pub accepted: u64,
    /// Messages lost because the queue was full.
    pub dropped: u64,
    /// Records given to backends. Includes reports of drops.
    pub written: u64,
    /// Messages from user mode refused by the rate limit.
    pub user_limited: u64,
    /// Whether a panic has already written out the queue.
    pub panicked: bool,
}

#[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
const BUFFER: usize = hermes_config::LOG_BUFFER_SIZE as usize;

#[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
static QUEUE: KCell<Queue<BUFFER>> = KCell::new(Queue::new());

#[cfg(CONFIG_LOG_MODE_IMMEDIATE)]
static ACCEPTED: AtomicU32 = AtomicU32::new(0);

static WRITTEN: AtomicU32 = AtomicU32::new(0);
pub(crate) static USER_LIMITED: AtomicU32 = AtomicU32::new(0);
static PANICKED: AtomicBool = AtomicBool::new(false);

/// Current numbers.
pub fn stats() -> Stats {
    #[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
    let Totals { accepted, dropped, .. } = {
        let mut guard = KernelGuard::lock();
        QUEUE.get(&mut guard.token).totals()
    };
    #[cfg(CONFIG_LOG_MODE_IMMEDIATE)]
    let (accepted, dropped) = (ACCEPTED.load(Ordering::Relaxed) as u64, 0);
    Stats {
        accepted,
        dropped,
        written: WRITTEN.load(Ordering::Relaxed) as u64,
        user_limited: USER_LIMITED.load(Ordering::Relaxed) as u64,
        panicked: PANICKED.load(Ordering::Relaxed),
    }
}

/// What a record says of where and when it was made.
fn stamp() -> Header {
    let mut guard = KernelGuard::lock();
    let ticks = {
        use hermes_drivers::timer::{SysTimer, Timer};
        SysTimer::now()
    };
    let from_isr = crate::irq::in_isr();
    #[cfg(CONFIG_MULTITHREADING)]
    let thread = crate::thread::current_or_none(&mut guard).map_or(0, |id| id.0);
    #[cfg(not(CONFIG_MULTITHREADING))]
    let thread = {
        let _ = &mut guard;
        0
    };
    Header {
        thread,
        ticks,
        from_isr,
    }
}

/// Where the text of a message goes when the macros have decided it's wanted.
#[doc(hidden)]
pub fn log_text(module: &Module, level: Level, args: fmt::Arguments<'_>) {
    let mut buffer = [0; MAX_RECORD];
    let header = stamp();
    let mut writer = Writer::text(&mut buffer, level, header, module.name);
    // Writing to a record can't fail, but a type's Display can, and there's nothing to do then.
    let _ = writer.write_fmt(args);
    let len = writer.finish();
    submit(&buffer[..len], header);
}

/// Where a dictionary message goes when the macros have decided it's wanted.
#[doc(hidden)]
pub fn log_dictionary(level: Level, module: u16, site: u32, args: &[Arg<'_>]) {
    let mut buffer = [0; MAX_RECORD];
    let header = stamp();
    let mut writer = Writer::dictionary(&mut buffer, level, header, module, site);
    for arg in args {
        writer.arg(*arg);
    }
    let len = writer.finish();
    submit(&buffer[..len], header);
}

/// Logs text that didn't come through the macros, for those without a static module to name,
/// which are user mode and loaded drivers. Whatever it says, it's text once it's in the record.
#[cfg(CONFIG_USERSPACE)]
pub(crate) fn log_raw(level: Level, module: &str, text: &str) {
    let mut buffer = [0; MAX_RECORD];
    let header = stamp();
    let mut writer = Writer::text(&mut buffer, level, header, module);
    let _ = writer.write_str(text);
    let len = writer.finish();
    submit(&buffer[..len], header);
}

#[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
fn submit(record: &[u8], header: Header) {
    if PANICKED.load(Ordering::Relaxed) {
        backend::write_masked(record);
        return;
    }
    let mut guard = KernelGuard::lock();
    QUEUE.get(&mut guard.token).push(record, header);
    #[cfg(CONFIG_LOG_THREAD)]
    wake_thread(&mut guard);
}

#[cfg(CONFIG_LOG_MODE_IMMEDIATE)]
fn submit(record: &[u8], _header: Header) {
    ACCEPTED.fetch_add(1, Ordering::Relaxed);
    backend::write_masked(record);
    WRITTEN.fetch_add(1, Ordering::Relaxed);
    if !crate::irq::in_isr() && !PANICKED.load(Ordering::Relaxed) {
        backend::write_unmasked(record);
    }
}

/// Only one thread at a time takes records off the queue, or they could overtake each other on
/// the way to a backend.
#[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
static DRAINING: AtomicBool = AtomicBool::new(false);

/// Writes everything queued to the backends, if nobody else is. Returns how many records it wrote.
#[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
fn drain() -> usize {
    {
        let _guard = KernelGuard::lock();
        if DRAINING.load(Ordering::Relaxed) {
            return 0;
        }
        DRAINING.store(true, Ordering::Relaxed);
    }
    let mut buffer = [0; MAX_RECORD];
    let mut written = 0;
    loop {
        let header = stamp();
        let len = {
            let mut guard = KernelGuard::lock();
            QUEUE.get(&mut guard.token).peek(&mut buffer, header)
        };
        let Some(len) = len else {
            break;
        };
        // A record stays queued until it's written, so a panic meanwhile can't lose it.
        backend::write_all(&buffer[..len]);
        let mut guard = KernelGuard::lock();
        QUEUE.get(&mut guard.token).commit();
        WRITTEN.fetch_add(1, Ordering::Relaxed);
        written += 1;
    }
    backend::flush_all();
    DRAINING.store(false, Ordering::Relaxed);
    written
}

/// Writes out what's queued, returning how many records that was. For the main loop of an image
/// without threads, and anyone else who wants it done. Thread context only, as a backend may
/// block. Does nothing if another thread is at it already: [`flush`] is what waits for that.
#[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
pub fn process() -> usize {
    if crate::irq::in_isr() {
        return 0;
    }
    drain()
}

/// Waits until everything logged before this call has been written, and returns true. An
/// interrupt handler can't wait, so there it does nothing and returns false.
pub fn flush() -> bool {
    if crate::irq::in_isr() {
        return false;
    }
    #[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
    loop {
        drain();
        let finished = {
            let mut guard = KernelGuard::lock();
            QUEUE.get(&mut guard.token).is_empty() && !DRAINING.load(Ordering::Relaxed)
        };
        if finished {
            break;
        }
        // Someone with a lower priority is part way through. It needs the CPU to finish.
        crate::time::sleep(1);
    }
    true
}

#[cfg(CONFIG_LOG_THREAD)]
mod thread {
    use super::*;
    use crate::thread::{self, Stack, Thread, WaitList, kernel};
    use crate::time::Timeout;

    static STACK: Stack<{ hermes_config::LOG_THREAD_STACK_SIZE as usize }> = Stack::new();
    static IDLE: KCell<WaitList> = KCell::new(WaitList::new());

    fn region() -> (*mut u8, usize) {
        STACK.region()
    }

    // Above idle whatever the configuration says, as that's the one thing a thread can't be.
    const PRIORITY: u8 = {
        let lowest = hermes_config::NUM_PRIORITIES - 2;
        let wanted = hermes_config::LOG_THREAD_PRIORITY;
        (if wanted < lowest { wanted } else { lowest }) as u8
    };

    static THREAD: Thread = Thread::new(main, region, PRIORITY);

    fn main() {
        loop {
            let wrote = drain();
            let mut guard = KernelGuard::lock();
            if QUEUE.get(&mut guard.token).is_empty() {
                let _ = thread::wait(guard, &IDLE, Timeout::Forever);
            } else if wrote == 0 {
                // A flush has it in hand, and may be blocked on a backend. Don't spin.
                drop(guard);
                thread::sleep(1);
            }
        }
    }

    /// Lets the thread know there's something to do. It stays low priority, so this doesn't put
    /// it ahead of the caller, and it's cheap when it's already awake.
    pub(super) fn wake(guard: &mut KernelGuard) {
        let list = IDLE.get(&mut guard.token) as *mut WaitList;
        // SAFETY: `list` came from a live KCell and the lock is still held.
        let _ = kernel(guard).wake_one(unsafe { &mut *list });
    }

    pub(super) fn start() {
        THREAD.start();
    }
}

#[cfg(CONFIG_LOG_THREAD)]
use thread::wake as wake_thread;

/// Starts what logging needs that can't be there from the start.
pub(crate) fn init() {
    #[cfg(CONFIG_LOG_THREAD)]
    thread::start();
}

/// Everything queued goes out now, by the most direct route, as nothing else will ever get to it.
/// Runs in the panic handler, with interrupts masked, on whichever stack that's on.
pub(crate) fn on_panic() {
    // If a backend panicked, whatever's left stays unwritten, rather than doing that forever.
    let again = PANICKED.swap(true, Ordering::Relaxed);
    #[cfg(not(CONFIG_LOG_MODE_IMMEDIATE))]
    if !again {
        let mut buffer = [0; MAX_RECORD];
        loop {
            let header = stamp();
            let len = {
                let mut guard = KernelGuard::lock();
                QUEUE.get(&mut guard.token).peek(&mut buffer, header)
            };
            let Some(len) = len else {
                break;
            };
            backend::write_masked(&buffer[..len]);
            let mut guard = KernelGuard::lock();
            QUEUE.get(&mut guard.token).commit();
            WRITTEN.fetch_add(1, Ordering::Relaxed);
        }
    }
    #[cfg(CONFIG_LOG_MODE_IMMEDIATE)]
    let _ = again;
}

/// How `tools/log_decode` learns what a tick is, from the image itself.
#[cfg(CONFIG_LOG_DICTIONARY_SUPPORT)]
mod dictionary {
    use super::*;

    /// Marks an entry in the dictionary section. Anything else in there is padding.
    pub const MAGIC: [u8; 2] = *b"HD";
    /// An entry for a call site.
    pub const KIND_SITE: u8 = 1;
    /// An entry for the image as a whole.
    pub const KIND_IMAGE: u8 = 2;
    /// What a site's entry takes up before its strings.
    pub const SITE_HEADER: usize = 2 + 1 + 2 + 4 + 1 + 4 + 1 + 2 + 2;
    /// The image's entry: magic, kind, length, ticks per second, and record format version.
    pub const IMAGE_LEN: usize = 2 + 1 + 2 + 4 + 1;

    const fn image_entry() -> [u8; IMAGE_LEN] {
        let hz = (TICK_HZ as u32).to_le_bytes();
        let len = (IMAGE_LEN as u16).to_le_bytes();
        [
            MAGIC[0], MAGIC[1], KIND_IMAGE, len[0], len[1], hz[0], hz[1], hz[2], hz[3], 1,
        ]
    }

    #[used]
    #[unsafe(link_section = "hermes_log_dict")]
    static IMAGE_ENTRY: [u8; IMAGE_LEN] = image_entry();
}

/// How long a call site's dictionary entry is.
#[cfg(CONFIG_LOG_DICTIONARY_SUPPORT)]
#[doc(hidden)]
pub const fn entry_len(module: &str, file: &str, format: &str) -> usize {
    dictionary::SITE_HEADER + module.len() + file.len() + format.len()
}

/// A call site's dictionary entry, in the section that's not loaded. All little-endian:
///
/// ```text
/// "HD", kind 1, 2 bytes total length, 4 bytes site ID, 1 byte level, 4 bytes line,
/// 1 byte module name length, 2 bytes file length, 2 bytes format length, then the three strings
/// ```
#[cfg(CONFIG_LOG_DICTIONARY_SUPPORT)]
#[doc(hidden)]
pub const fn entry<const N: usize>(
    site: u32,
    level: Level,
    line: u32,
    module: &str,
    file: &str,
    format: &str,
) -> [u8; N] {
    let mut out = [0; N];
    // Compiled out: nothing's wanted.
    if N == 0 {
        return out;
    }
    assert!(N <= u16::MAX as usize, "a log call's format and file name are too long");
    assert!(module.len() <= u8::MAX as usize, "a log module's name is too long");
    const fn put(out: &mut [u8], mut at: usize, bytes: &[u8]) -> usize {
        let mut i = 0;
        while i < bytes.len() {
            out[at] = bytes[i];
            at += 1;
            i += 1;
        }
        at
    }
    let mut at = put(&mut out, 0, &dictionary::MAGIC);
    at = put(&mut out, at, &[dictionary::KIND_SITE]);
    at = put(&mut out, at, &(N as u16).to_le_bytes());
    at = put(&mut out, at, &site.to_le_bytes());
    at = put(&mut out, at, &[level as u8]);
    at = put(&mut out, at, &line.to_le_bytes());
    at = put(&mut out, at, &[module.len() as u8]);
    at = put(&mut out, at, &(file.len() as u16).to_le_bytes());
    at = put(&mut out, at, &(format.len() as u16).to_le_bytes());
    at = put(&mut out, at, module.as_bytes());
    at = put(&mut out, at, file.as_bytes());
    let _ = put(&mut out, at, format.as_bytes());
    out
}
