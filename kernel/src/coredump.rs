//! Core dumps, as Zephyr's `subsys/debug/coredump` makes them: on a fatal error, the registers the CPU
//! had, the top of the stack in use and whatever memory was asked for, in Zephyr's own format, for its
//! `coredump_gdbserver.py` to hand to GDB. Optional: `CONFIG_DEBUG_COREDUMP`.
//!
//! ```ignore
//! hermes::coredump::add_region(&raw const STATE as usize, size_of_val(&STATE)); // dumped too
//! // ... a fault: the console gets #CD:BEGIN#, its hex, and #CD:END#,
//! // or with DEBUG_COREDUMP_BACKEND_FLASH_PARTITION, `coredump_partition` gets it, and then:
//! if let Some(info) = hermes::coredump::stored::verify()? {
//!     hermes::coredump::stored::print(info)?;          // the same lines, after the next boot
//!     hermes::coredump::stored::invalidate()?;
//! }
//! ```
//!
//! What's dumped, as `CONFIG_DEBUG_COREDUMP_MEMORY_DUMP_*` chooses:
//!
//! | Choice | Memory |
//! |---|---|
//! | `MIN` | From the stack pointer up, as far as `THREAD_STACK_TOP_LIMIT_FOR_CURRENT` bytes or the end of RAM |
//! | `LINKER_RAM` | `.data`, `.bss` and the boot and interrupt stacks, which hold every static thread's stack |
//!
//! and in both, what [`add_region`] was given. The registers are the port's to save, on its way to
//! `hermes_fatal`, which only some do: see [`hermes_arch_api::Arch::coredump_registers`]. A panic has
//! none, as in Zephyr, whose `k_panic()` has no exception frame either, and its stack is dumped from
//! where the panic handler is.
//!
//! A dump is taken once a boot. A fault while dumping ends the image without a second.

use crate::{Arch, Cpu};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::coredump::{self as format, Sink, Writer, reason};

static TAKEN: AtomicBool = AtomicBool::new(false);
static REASON: AtomicU32 = AtomicU32::new(reason::KERNEL_PANIC);

/// How many regions [`add_region`] can have.
pub const MAX_REGIONS: usize = 4;

static REGIONS: [(AtomicUsize, AtomicUsize); MAX_REGIONS] =
    [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; MAX_REGIONS];

/// Why a region couldn't be added.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NoRoom;

/// Has `length` bytes from `start` dumped as well, as Zephyr's `coredump_memory_dump` would at the time
/// of the dump. Only memory that's always readable belongs here: it's read with the machine in
/// whatever state the fault left it.
pub fn add_region(start: usize, length: usize) -> Result<(), NoRoom> {
    for (base, size) in &REGIONS {
        if base.compare_exchange(0, start, SeqCst, SeqCst).is_ok() {
            size.store(length, SeqCst);
            return Ok(());
        }
    }
    Err(NoRoom)
}

/// Says the fatal error on its way is a CPU exception, not a panic.
pub(crate) fn cpu_exception() {
    REASON.store(reason::CPU_EXCEPTION, SeqCst);
}

const POINTER: usize = size_of::<usize>();

/// RAM the image has, from its first static to the end of the heap: where a stack can be.
#[cfg(CONFIG_DEBUG_COREDUMP_MEMORY_DUMP_MIN)]
fn ram() -> core::ops::Range<u64> {
    unsafe extern "C" {
        // Only the addresses matter, so the type is an opaque placeholder.
        static __data_start: u8;
        static __retained_start: u8;
    }
    (&raw const __data_start) as u64..(&raw const __retained_start) as u64
}

/// The image's own RAM, as the linker placed it: `.data`, `.bss` and the stacks after them.
#[cfg(CONFIG_DEBUG_COREDUMP_MEMORY_DUMP_LINKER_RAM)]
fn linker_ram() -> core::ops::Range<u64> {
    unsafe extern "C" {
        static __data_start: u8;
        static __irq_stack_top: u8;
    }
    (&raw const __data_start) as u64..(&raw const __irq_stack_top) as u64
}

/// Puts memory in a dump, a piece at a time, from where it is.
fn dump_memory<S: Sink>(writer: &mut Writer<S>, range: core::ops::Range<u64>) {
    if range.is_empty() {
        return;
    }
    writer.memory_header(range.start, range.end - range.start);
    let mut at = range.start as usize;
    let mut piece = [0u8; 64];
    while at < range.end as usize {
        let length = piece.len().min(range.end as usize - at);
        for (index, byte) in piece[..length].iter_mut().enumerate() {
            // SAFETY: memory the image owns, or that the application said may be read. Read a byte at a
            // time, volatile, as anything may be in it.
            *byte = unsafe { ((at + index) as *const u8).read_volatile() };
        }
        writer.bytes(&piece[..length]);
        at += length;
    }
}

/// The whole of a dump, into a sink.
fn write_dump<S: Sink>(sink: S, here: usize) -> S {
    let mut registers = [0u8; 512];
    let arch = Cpu::coredump_registers(&mut registers);
    let target = Cpu::coredump_target();
    let mut writer = Writer::begin(sink, target, POINTER, REASON.load(SeqCst));
    let mut sp = here as u64;
    if let Some((version, length)) = arch {
        writer.arch(version, &registers[..length]);
        sp = format::stack_pointer(target, &registers[..length]).unwrap_or(sp);
    }
    #[cfg(not(CONFIG_DEBUG_COREDUMP_MEMORY_DUMP_MIN))]
    let _ = sp;
    #[cfg(CONFIG_DEBUG_COREDUMP_MEMORY_DUMP_MIN)]
    {
        let limit = hermes_config::DEBUG_COREDUMP_THREAD_STACK_TOP_LIMIT_FOR_CURRENT as u64;
        if let Some(stack) = format::stack_top(sp, ram(), limit) {
            dump_memory(&mut writer, stack);
        }
    }
    #[cfg(CONFIG_DEBUG_COREDUMP_MEMORY_DUMP_LINKER_RAM)]
    dump_memory(&mut writer, linker_ram());
    for (base, size) in &REGIONS {
        let start = base.load(SeqCst) as u64;
        if start != 0 {
            dump_memory(&mut writer, start..start + size.load(SeqCst) as u64);
        }
    }
    writer.finish()
}

/// Takes the dump, unless one has been already. Called with interrupts masked, by the panic handler,
/// which every fatal error ends in.
pub(crate) fn take() {
    if TAKEN.swap(true, SeqCst) {
        return;
    }
    let here = 0u8;
    let here = &raw const here as usize;
    #[cfg(CONFIG_DEBUG_COREDUMP_BACKEND_LOGGING)]
    {
        let lines = format::HexLines::begin(|line: &str| crate::println!("{}", line));
        write_dump(lines, here).end(false);
    }
    #[cfg(CONFIG_DEBUG_COREDUMP_BACKEND_FLASH_PARTITION)]
    match stored::store(here) {
        Ok(info) => crate::println!("coredump: {} bytes stored in coredump_partition", info.length),
        Err(error) => crate::println!("coredump: not stored: {:?}", error),
    }
}

/// A dump kept in the flash partition with the node label `coredump_partition`, as Zephyr's
/// `DEBUG_COREDUMP_BACKEND_FLASH_PARTITION` keeps it, for after the next boot: Zephyr's
/// `coredump_query` and `coredump_cmd`, as functions. See `hermes_kcore::coredump::stored` for how it's
/// laid out, and why losing power while it's written leaves nothing that could be taken for a dump.
#[cfg(CONFIG_DEBUG_COREDUMP_BACKEND_FLASH_PARTITION)]
pub mod stored {
    use super::*;
    use crate::flash_map::{self, FlashDevice, Partition};
    pub use format::stored::Info;
    use format::stored::{self as layout, StoredSink};
    use hermes_kcore::storage::StorageError;

    /// The partition's node label, as Zephyr's.
    pub const PARTITION: &str = "coredump_partition";

    fn open() -> Result<Partition<FlashDevice>, StorageError> {
        flash_map::open(PARTITION)
    }

    pub(super) fn store(here: usize) -> Result<Info, StorageError> {
        // Whatever held the flash's lock was stopped by this, and won't be letting go.
        flash_map::enter_fatal();
        let sink = write_dump(StoredSink::new(open()?), here);
        sink.finish().0
    }

    /// Whether there's a dump, with a header that's whole. Zephyr's `COREDUMP_QUERY_HAS_STORED_DUMP`.
    pub fn find() -> Result<Option<Info>, StorageError> {
        layout::find(&mut open()?)
    }

    /// Whether there's a dump, and all of it is as it was written. Zephyr's
    /// `COREDUMP_CMD_VERIFY_STORED_DUMP`.
    pub fn verify() -> Result<Option<Info>, StorageError> {
        layout::verify(&mut open()?)
    }

    /// Copies from a dump, from `offset`, and returns how much. Zephyr's `COREDUMP_CMD_COPY_STORED_DUMP`.
    pub fn copy(info: Info, offset: usize, out: &mut [u8]) -> Result<usize, StorageError> {
        layout::copy(&mut open()?, info, offset, out)
    }

    /// Prints a stored dump as the logging backend would have, for the host's tools to read off the
    /// console. Says whether it was whole: if not, its last line is `#CD:ERROR CANNOT DUMP#`.
    pub fn print(info: Info) -> Result<bool, StorageError> {
        let mut flash = open()?;
        let mut lines = format::HexLines::begin(|line: &str| crate::println!("{}", line));
        let whole = layout::read_all(&mut flash, info, |piece| lines.put(piece))?;
        lines.end(!whole);
        Ok(whole)
    }

    /// Makes the dump unfindable, quickly. Zephyr's `COREDUMP_CMD_INVALIDATE_STORED_DUMP`.
    pub fn invalidate() -> Result<(), StorageError> {
        layout::invalidate(&mut open()?)
    }

    /// Erases the whole partition. Zephyr's `COREDUMP_CMD_ERASE_STORED_DUMP`.
    pub fn erase() -> Result<(), StorageError> {
        layout::erase(&mut open()?)
    }
}
