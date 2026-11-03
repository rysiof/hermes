//! Threads made at run time, with stacks from the heap and a closure to run: Zephyr's `DYNAMIC_THREAD`,
//! with `k_thread_stack_alloc` and `k_thread_create` as one call.
//!
//! ```ignore
//! let worker = dynamic::spawn(4096, 5, move || compute(input))?;
//! let end = worker.join();
//! ```
//!
//! Each one takes a slot of `CONFIG_MAX_THREADS` until it's joined. If a handle is dropped instead, it's
//! tidied up by a later `spawn`, so its stack stays allocated until there is one.

use super::*;
use alloc::alloc::{alloc, dealloc};
use alloc::boxed::Box;
use core::alloc::Layout;

/// Whatever a stack's aligned to, as `Stack` is.
const STACK_ALIGN: usize = 16;
/// Too little to get anywhere with: the switch, the first call and an interrupt frame go on it.
const MIN_STACK: usize = 512;

/// Why a thread couldn't be made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpawnError {
    /// All of `CONFIG_MAX_THREADS` are in use.
    NoSlot,
    /// The heap hasn't got that much in one piece.
    NoMemory,
    /// Too small a stack, or a priority nobody may have.
    Invalid,
}

type Job = Box<dyn FnOnce() + Send>;

#[derive(Clone, Copy)]
struct Allocation {
    stack: *mut u8,
    layout: Layout,
    /// The handle's gone, so it's for a later `spawn` to free.
    orphan: bool,
}

// SAFETY: only used under the kernel lock, and the stack isn't touched through this except to free it,
// when its thread has gone.
unsafe impl Send for Allocation {}

struct Table {
    jobs: [Option<Job>; THREADS],
    stacks: [Option<Allocation>; THREADS],
}

static TABLE: KCell<Table> = KCell::new(Table {
    jobs: [const { None }; THREADS],
    stacks: [None; THREADS],
});

fn entry() {
    let job = {
        let mut guard = KernelGuard::lock();
        let index = kernel(&mut guard).current().index();
        TABLE.get(&mut guard.token).jobs[index].take()
    };
    job.expect("a dynamic thread with nothing to do")();
}

/// Frees what's left of threads whose handles were dropped and that have since finished.
fn tidy() {
    for index in 0..THREADS {
        let id = ThreadId(index as u16);
        let finished = {
            let mut guard = KernelGuard::lock();
            let orphan = TABLE.get(&mut guard.token).stacks[index].is_some_and(|stack| stack.orphan);
            orphan && kernel(&mut guard).slots[index].state == State::Exited
        };
        if finished {
            release(id);
        }
    }
}

/// Gives back a finished thread's slot and stack. Slot first, so that nothing can be running on it.
fn release(id: ThreadId) {
    reap(id);
    let allocation = {
        let mut guard = KernelGuard::lock();
        TABLE.get(&mut guard.token).stacks[id.index()].take()
    };
    if let Some(allocation) = allocation {
        // SAFETY: `spawn` got this from `alloc` with this layout, and the thread has finished.
        unsafe { dealloc(allocation.stack, allocation.layout) };
    }
}

/// Starts `job` on a new thread. It's run right away if it's more urgent than the caller.
pub fn spawn(
    stack_size: usize,
    priority: Priority,
    job: impl FnOnce() + Send + 'static,
) -> Result<DynThread, SpawnError> {
    assert!(!crate::irq::in_isr(), "starting a thread in an interrupt handler");
    if stack_size < MIN_STACK || priority >= IDLE_PRIORITY {
        return Err(SpawnError::Invalid);
    }
    tidy();
    let layout = Layout::from_size_align(stack_size, STACK_ALIGN).map_err(|_| SpawnError::Invalid)?;
    let job: Job = Box::new(job);
    // SAFETY: the layout's size isn't zero, by the check above.
    let stack = unsafe { alloc(layout) };
    if stack.is_null() {
        return Err(SpawnError::NoMemory);
    }
    let mut guard = KernelGuard::lock();
    let k = kernel(&mut guard);
    if !k.slots.iter().any(|slot| slot.state == State::Free) {
        drop(guard);
        // SAFETY: from `alloc` just now, and nothing's used it.
        unsafe { dealloc(stack, layout) };
        return Err(SpawnError::NoSlot);
    }
    // The job has to be there before it can run, and that takes the lock, which this has. The slot is
    // what `allocate` is about to find, which only `spawn` knows, so it's stored after that.
    let id = super::spawn(k, entry, stack, stack_size, priority, None);
    let table = TABLE.get(&mut guard.token);
    table.jobs[id.index()] = Some(job);
    table.stacks[id.index()] = Some(Allocation {
        stack,
        layout,
        orphan: false,
    });
    reschedule_unless_isr();
    drop(guard);
    Ok(DynThread { id, joined: false })
}

/// A thread from [`spawn`].
pub struct DynThread {
    id: ThreadId,
    joined: bool,
}

impl DynThread {
    pub fn id(&self) -> ThreadId {
        self.id
    }

    /// How it finished, if it has.
    pub fn end(&self) -> Option<ThreadEnd> {
        end_of(self.id)
    }

    pub fn is_finished(&self) -> bool {
        self.end().is_some()
    }

    /// Waits for it to finish, checking once per millisecond, as `Thread::join` does. Its slot and stack
    /// are free after this.
    pub fn join(mut self) -> ThreadEnd {
        loop {
            if let Some(end) = self.end() {
                self.joined = true;
                release(self.id);
                return end;
            }
            sleep(1);
        }
    }

    /// As [`DynThread::join`], for a limited time. If that isn't enough, here's the handle again.
    pub fn join_timeout(self, ms: u64) -> Result<ThreadEnd, Self> {
        let deadline = crate::time::now().saturating_add(crate::time::millis_to_ticks(ms));
        while !self.is_finished() {
            if crate::time::now() >= deadline {
                return Err(self);
            }
            sleep(1);
        }
        Ok(self.join())
    }
}

impl Drop for DynThread {
    fn drop(&mut self) {
        if !self.joined {
            let mut guard = KernelGuard::lock();
            if let Some(allocation) = &mut TABLE.get(&mut guard.token).stacks[self.id.index()] {
                allocation.orphan = true;
            }
        }
    }
}
