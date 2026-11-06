//! What can be asked about a thread: its name, its stack and how much of that it's used, and its CPU
//! time. Each is behind a symbol, and off is no field, no code and nothing at a context switch.

#[allow(unused_imports)]
use super::*;

/// A thread's name, kept in its slot, cut short at a character if it doesn't fit.
#[cfg(CONFIG_THREAD_NAME)]
#[derive(Clone, Copy)]
pub struct ThreadName {
    bytes: [u8; hermes_config::THREAD_MAX_NAME_LEN as usize],
    len: u8,
}

#[cfg(CONFIG_THREAD_NAME)]
impl ThreadName {
    pub(super) const EMPTY: Self = Self {
        bytes: [0; hermes_config::THREAD_MAX_NAME_LEN as usize],
        len: 0,
    };

    fn new(name: &str) -> Self {
        let mut this = Self::EMPTY;
        let kept = name.floor_char_boundary(this.bytes.len());
        this.bytes[..kept].copy_from_slice(&name.as_bytes()[..kept]);
        this.len = kept as u8;
        this
    }

    pub fn as_str(&self) -> &str {
        // Only ever whole characters of a `str`, by `new`.
        core::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }
}

#[cfg(CONFIG_THREAD_NAME)]
pub(super) fn name_slot(k: &mut Kernel, id: ThreadId, name: &str) {
    k.slots[id.index()].name = ThreadName::new(name);
}

/// Names a thread, replacing what it had. A slot's next thread doesn't keep this. False if there's no thread there.
#[cfg(CONFIG_THREAD_NAME)]
pub fn set_name(id: ThreadId, name: &str) -> bool {
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    if k.slots.get(id.index()).is_none_or(|slot| slot.state == State::Free) {
        return false;
    }
    name_slot(k, id, name);
    true
}

/// A thread's name, which is empty if it hasn't got one.
#[cfg(CONFIG_THREAD_NAME)]
pub fn name(id: ThreadId) -> Option<ThreadName> {
    let mut guard = KernelGuard::lock();
    let slot = kernel(&mut guard).slots.get(id.index())?;
    (slot.state != State::Free).then_some(slot.name)
}

/// Where a thread's stack is. For a user thread, it's the kernel stack: its other one is its domain's.
#[cfg(CONFIG_THREAD_STACK_INFO)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StackInfo {
    pub start: usize,
    pub size: usize,
}

#[cfg(CONFIG_THREAD_STACK_INFO)]
pub fn stack_info(id: ThreadId) -> Option<StackInfo> {
    let mut guard = KernelGuard::lock();
    let slot = kernel(&mut guard).slots.get(id.index())?;
    (slot.state != State::Free).then_some(StackInfo {
        start: slot.stack_bottom,
        size: slot.stack_size,
    })
}

/// What an untouched byte of stack holds. Zephyr's is the same.
#[cfg(CONFIG_INIT_STACKS)]
const STACK_PATTERN: u8 = 0xaa;

#[cfg(CONFIG_INIT_STACKS)]
pub(super) fn paint_stack(stack: *mut u8, size: usize) {
    // SAFETY: the stack is exclusively this thread's, and it isn't running yet.
    unsafe { core::ptr::write_bytes(stack, STACK_PATTERN, size) };
}

/// How many bytes of a thread's stack have never been used, so far: its low-water mark, in Zephyr
/// `k_thread_stack_space_get`. It's from the first byte not holding the pattern, so what skipped over
/// bytes, or wrote the pattern, is counted wrongly, always on the side of saying there's more left.
/// The word at the bottom that the canary and stack limit take isn't available, and isn't counted, nor
/// is the stack guard, which can't be read, nor what's between the two.
#[cfg(CONFIG_INIT_STACKS)]
pub fn stack_unused(id: ThreadId) -> Option<usize> {
    let info = stack_info(id)?;
    let reserved = super::reserved_bottom(info.start).min(info.size);
    let mut unused = 0;
    // Only ever reads downward from the top of what's unused, and the thread only ever goes on to write
    // more of it, so a stale answer is no worse than asking a moment ago. Interrupts stay enabled.
    for offset in reserved..info.size {
        // SAFETY: inside this thread's stack, which outlives its slot being in use, and a volatile read of
        // a byte can't tear. Nothing's assumed about what it holds.
        if unsafe { ((info.start + offset) as *const u8).read_volatile() } != STACK_PATTERN {
            break;
        }
        unused += 1;
    }
    Some(unused)
}

#[cfg(CONFIG_THREAD_RUNTIME_STATS)]
pub use hermes_kcore::thread_usage::UsageReport;

#[cfg(CONFIG_THREAD_RUNTIME_STATS)]
impl Kernel {
    /// Stops one thread's clock and starts another's. Whatever an interrupt takes is counted as
    /// whoever it interrupted. As the start is per thread, this works for any number of CPUs.
    pub(super) fn count_usage(&mut self, from: Option<ThreadId>, to: ThreadId) {
        if from == Some(to) {
            return;
        }
        let (now, mask) = crate::timing::counter_masked();
        if let Some(from) = from {
            self.slots[from.index()].usage.stop(now, mask);
        }
        self.slots[to.index()].usage.start(now);
    }
}

/// A thread's use of the CPU, in the cycles of [`crate::timing`], up to now.
#[cfg(CONFIG_THREAD_RUNTIME_STATS)]
pub fn runtime_stats(id: ThreadId) -> Option<UsageReport> {
    let mut guard = KernelGuard::lock();
    let (now, mask) = crate::timing::counter_masked();
    let slot = kernel(&mut guard).slots.get(id.index())?;
    (slot.state != State::Free).then(|| slot.usage.report(now, mask))
}

/// All the threads that still have a slot put together, the idle thread included, in one go. So with
/// threads never having been reaped, this is how long the CPU's been running threads.
#[cfg(CONFIG_THREAD_RUNTIME_STATS)]
pub fn runtime_stats_all() -> UsageReport {
    let mut guard = KernelGuard::lock();
    let (now, mask) = crate::timing::counter_masked();
    let mut all = UsageReport::default();
    for slot in kernel(&mut guard).slots.iter().filter(|slot| slot.state != State::Free) {
        let report = slot.usage.report(now, mask);
        all.total = all.total.saturating_add(report.total);
        all.current = all.current.max(report.current);
        all.longest = all.longest.max(report.longest);
        all.stints = all.stints.saturating_add(report.stints);
    }
    all.average = if all.stints == 0 {
        0
    } else {
        all.total / u64::from(all.stints)
    };
    all
}
