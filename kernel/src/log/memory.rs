//! Keeps the latest messages in memory, to read back. The oldest make way for the newest.

use super::backend::Backend;
use super::{KCell, KernelGuard, MAX_RECORD};
use hermes_kcore::log::queue::{Queue, Totals};
use hermes_kcore::log::record::Header;

const SIZE: usize = hermes_config::LOG_BACKEND_MEMORY_SIZE as usize;

static RING: KCell<Queue<SIZE>> = KCell::new(Queue::new());

pub(super) struct MemoryBackend;

pub(super) static MEMORY: MemoryBackend = MemoryBackend;

impl Backend for MemoryBackend {
    fn write(&self, record: &[u8]) {
        let mut guard = KernelGuard::lock();
        RING.get(&mut guard.token).push_evicting(record);
    }
}

/// Takes the oldest record kept, for `kcore::log::record::decode` to read. Returns its length.
/// `out` needs to be as big as [`MAX_RECORD`], or a record is cut short.
pub fn read(out: &mut [u8]) -> Option<usize> {
    let mut guard = KernelGuard::lock();
    let ring = RING.get(&mut guard.token);
    // A ring that evicts never has drops of its own to report, so this header goes unused.
    let header = Header {
        thread: 0,
        ticks: 0,
        from_isr: false,
    };
    let len = ring.peek(out, header)?;
    ring.commit();
    Some(len)
}

/// Forgets everything kept, leaving room for [`MAX_RECORD`] at a time.
pub fn clear() {
    let mut buffer = [0; MAX_RECORD];
    while read(&mut buffer).is_some() {}
}

/// What's happened to the ring since boot. `evicted` is how many records were lost.
pub fn totals() -> Totals {
    let mut guard = KernelGuard::lock();
    RING.get(&mut guard.token).totals()
}
