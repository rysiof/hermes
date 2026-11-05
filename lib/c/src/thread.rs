//! Threads for C: hermes.h's and POSIX's, both the kernel's dynamic threads (`CONFIG_DYNAMIC_THREAD`),
//! with a record each, by the slot of the kernel's table the thread has.
//!
//! A handle, `pthread_t` and `hermes_thread_t` alike, is the slot and how many threads it's had, so one
//! for a thread that's gone and been joined isn't taken for whichever thread has its slot next. A thread
//! is started by a closure that captures nothing, so making one allocates nothing but its stack, and ending
//! one from deep in its calls, as `pthread_exit` does, leaves nothing behind: it reads what to run from
//! its record, which it waits for its creator to fill in.

use crate::errno::{self, code};
use core::ffi::{c_int, c_void};
use hermes::lock::{KCell, KernelGuard};
use hermes::sync::Semaphore;
use hermes::thread::dynamic::{self, DynThread, SpawnError};
use hermes::time::Timeout;
use hermes::{Priority, ThreadId};

pub const SLOTS: usize = hermes_config::MAX_THREADS as usize;
const INDEX_BITS: u32 = 12;
pub const SCHED_RR: c_int = 2;
const _: () = assert!(SLOTS < 1 << INDEX_BITS);

/// What a thread runs: POSIX's entry, which returns its value, or hermes.h's, which doesn't.
#[derive(Clone, Copy)]
pub enum Entry {
    Posix(unsafe extern "C" fn(*mut c_void) -> *mut c_void),
    Native(unsafe extern "C" fn(*mut c_void)),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nothing of the C library's here.
    Free,
    /// Running, or about to: one of these made it, or it's a thread that asked who it was.
    Running,
    /// Finished, with its value, for whoever joins it.
    Finished,
}

pub struct Record {
    pub generation: u32,
    pub state: State,
    /// Made by pthread_create or hermes_thread_create, rather than found running, as main is.
    pub created: bool,
    pub detached: bool,
    /// Its handle, until it's joined or detached.
    pub handle: Option<DynThread>,
    pub entry: Option<Entry>,
    pub arg: usize,
    pub value: usize,
    /// The POSIX policy it was given, which the kernel's one scheduler doesn't tell apart, for asking.
    pub policy: c_int,
    #[cfg(CONFIG_POSIX_THREADS)]
    pub keys: [usize; crate::posix::pthread::KEYS],
}

impl Record {
    const fn new() -> Self {
        Self {
            generation: 0,
            state: State::Free,
            created: false,
            detached: false,
            handle: None,
            entry: None,
            arg: 0,
            value: 0,
            policy: SCHED_RR,
            #[cfg(CONFIG_POSIX_THREADS)]
            keys: [0; crate::posix::pthread::KEYS],
        }
    }
}

pub static TABLE: KCell<[Record; SLOTS]> = KCell::new([const { Record::new() }; SLOTS]);

/// Given once a new thread's record is filled in, which is what it waits for to start.
static STARTED: [Semaphore; SLOTS] = [const { Semaphore::new(0, 1) }; SLOTS];

pub fn handle_of(index: usize, generation: u32) -> u32 {
    generation << INDEX_BITS | (index as u32 + 1)
}

/// The slot a handle says, if its thread's still the one there.
pub fn index_of(handle: u32, records: &[Record; SLOTS]) -> Option<usize> {
    let index = (handle & ((1 << INDEX_BITS) - 1)).checked_sub(1)? as usize;
    let record = records.get(index)?;
    (record.state != State::Free && handle_of(index, record.generation) == handle).then_some(index)
}

/// The calling thread's handle, giving it a record if it hasn't one, as main hasn't.
pub fn current_handle() -> u32 {
    let index = hermes::thread::current().index();
    let mut guard = KernelGuard::lock();
    let record = &mut TABLE.get(&mut guard.token)[index];
    if record.state != State::Running {
        record.generation = record.generation.wrapping_add(1) & ((1 << (32 - INDEX_BITS)) - 1);
        record.state = State::Running;
        record.created = false;
        record.detached = false;
        record.handle = None;
        record.value = 0;
        record.policy = SCHED_RR;
        #[cfg(CONFIG_POSIX_THREADS)]
        {
            record.keys = [0; crate::posix::pthread::KEYS];
        }
    }
    handle_of(index, record.generation)
}

/// A POSIX priority as the kernel's: POSIX counts up from 0 and the kernel down to 0, and the idle
/// thread's priority is the kernel's alone.
pub fn kernel_priority(posix: c_int) -> Option<Priority> {
    let most = hermes_config::NUM_PRIORITIES as c_int - 2;
    (0..=most).contains(&posix).then(|| (most - posix) as Priority)
}

pub fn posix_priority(kernel: Priority) -> c_int {
    hermes_config::NUM_PRIORITIES as c_int - 2 - c_int::from(kernel)
}

/// Starts `entry` on a new thread, as `pthread_create` and `hermes_thread_create` do, and gives its handle.
pub fn create(
    entry: Entry,
    arg: usize,
    stack: usize,
    priority: Priority,
    policy: c_int,
    detached: bool,
) -> Result<u32, c_int> {
    // Ahead of it starting, so that it can't start before its own record is there.
    let thread = dynamic::spawn(stack, priority, start).map_err(|error| match error {
        SpawnError::NoSlot => code::EAGAIN,
        SpawnError::NoMemory => code::EAGAIN,
        SpawnError::Invalid => code::EINVAL,
    })?;
    let index = thread.id().index();
    let mut thread = Some(thread);
    errno::reset(index);
    let handle = {
        let mut guard = KernelGuard::lock();
        let record = &mut TABLE.get(&mut guard.token)[index];
        record.generation = record.generation.wrapping_add(1) & ((1 << (32 - INDEX_BITS)) - 1);
        record.state = State::Running;
        record.created = true;
        record.detached = detached;
        record.entry = Some(entry);
        record.arg = arg;
        record.value = 0;
        record.policy = policy;
        #[cfg(CONFIG_POSIX_THREADS)]
        {
            record.keys = [0; crate::posix::pthread::KEYS];
        }
        if !detached {
            record.handle = thread.take();
        }
        handle_of(index, record.generation)
    };
    // A detached thread's handle goes now, outside the lock, so that the kernel frees its stack once it's done.
    drop(thread);
    STARTED[index].give();
    Ok(handle)
}

/// Every C thread starts here: it waits for its record, runs what that says, and finishes with what it
/// returned.
fn start() {
    let index = hermes::thread::current().index();
    STARTED[index]
        .take(Timeout::Forever)
        .expect("waiting forever can't fail");
    let (entry, arg) = {
        let mut guard = KernelGuard::lock();
        let record = &TABLE.get(&mut guard.token)[index];
        (record.entry.expect("a C thread with nothing to run"), record.arg)
    };
    let value = match entry {
        // SAFETY: the function C gave to run, with the argument it gave for it, as its type says.
        Entry::Posix(function) => (unsafe { function(arg as *mut c_void) }) as usize,
        Entry::Native(function) => {
            // SAFETY: as above.
            unsafe { function(arg as *mut c_void) };
            0
        }
    };
    finish(index, value);
}

/// What a C thread does as it ends, by returning or by `pthread_exit`: its keys' destructors run, and its
/// value is kept for whoever joins it. A detached thread's record is free at once, as nothing will join it.
pub fn finish(index: usize, value: usize) {
    #[cfg(CONFIG_POSIX_THREADS)]
    crate::posix::pthread::run_destructors(index);
    let mut guard = KernelGuard::lock();
    let record = &mut TABLE.get(&mut guard.token)[index];
    record.value = value;
    record.state = if record.detached { State::Free } else { State::Finished };
}

/// Waits for `handle`'s thread to finish, for up to `timeout`, and gives its value. EDEADLK for the caller
/// itself, ESRCH for no such thread, EINVAL for one that's detached or another thread is joining.
pub fn join(handle: u32, timeout: Option<u64>) -> Result<usize, c_int> {
    let me = hermes::thread::current().index();
    let (index, thread) = {
        let mut guard = KernelGuard::lock();
        let records = TABLE.get(&mut guard.token);
        let index = index_of(handle, records).ok_or(code::ESRCH)?;
        if index == me {
            return Err(code::EDEADLK);
        }
        let record = &mut records[index];
        if record.detached || !record.created {
            return Err(code::EINVAL);
        }
        (index, record.handle.take().ok_or(code::EINVAL)?)
    };
    let end = match timeout {
        None => thread.join(),
        Some(ms) => match thread.join_timeout(ms) {
            Ok(end) => end,
            Err(thread) => {
                let mut guard = KernelGuard::lock();
                TABLE.get(&mut guard.token)[index].handle = Some(thread);
                return Err(code::EAGAIN);
            }
        },
    };
    let _ = end;
    let mut guard = KernelGuard::lock();
    let record = &mut TABLE.get(&mut guard.token)[index];
    record.state = State::Free;
    Ok(record.value)
}

/// Lets `handle`'s thread go, to be tidied away once it's finished, as nobody will join it.
pub fn detach(handle: u32) -> Result<(), c_int> {
    let thread = {
        let mut guard = KernelGuard::lock();
        let records = TABLE.get(&mut guard.token);
        let index = index_of(handle, records).ok_or(code::ESRCH)?;
        let record = &mut records[index];
        if record.detached {
            return Err(code::EINVAL);
        }
        record.detached = true;
        if record.state == State::Finished {
            record.state = State::Free;
        }
        record.handle.take()
    };
    // Dropped outside the lock: that's what tells the kernel nobody will join it.
    drop(thread);
    Ok(())
}

/// The kernel thread a handle is, if it's still running.
pub fn thread_of(handle: u32) -> Option<ThreadId> {
    let mut guard = KernelGuard::lock();
    let records = TABLE.get(&mut guard.token);
    index_of(handle, records).map(|index| ThreadId(index as u16))
}

/// The POSIX policy a handle's thread was given, and to give it another.
pub fn policy(handle: u32, set: Option<c_int>) -> Option<c_int> {
    let mut guard = KernelGuard::lock();
    let records = TABLE.get(&mut guard.token);
    let index = index_of(handle, records)?;
    if let Some(policy) = set {
        records[index].policy = policy;
    }
    Some(records[index].policy)
}

/// Whether any thread C made is still running, which `pthread_exit` on main waits for.
pub fn any_running() -> bool {
    let me = hermes::thread::current().index();
    let mut guard = KernelGuard::lock();
    TABLE
        .get(&mut guard.token)
        .iter()
        .enumerate()
        .any(|(index, record)| index != me && record.created && record.state == State::Running)
}

/// How many threads C made are still running, but for the caller: for a harness that runs one program after
/// another, as `tests/c/opts_runner.c` does, to wait for one's threads to end before the next starts.
#[unsafe(no_mangle)]
extern "C" fn __hermes_c_threads_running() -> usize {
    let me = hermes::thread::current().index();
    let mut guard = KernelGuard::lock();
    TABLE
        .get(&mut guard.token)
        .iter()
        .enumerate()
        .filter(|(index, record)| *index != me && record.created && record.state == State::Running)
        .count()
}

/// # Safety
/// `out` is somewhere C can write a handle, and `entry` is a function of hermes.h's type.
#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_thread_create(
    out: *mut u32,
    entry: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    stack_size: usize,
    priority: c_int,
) -> c_int {
    let Some(entry) = entry else {
        return -code::EINVAL;
    };
    if out.is_null() || !(0..hermes_config::NUM_PRIORITIES as c_int - 1).contains(&priority) {
        return -code::EINVAL;
    }
    match create(
        Entry::Native(entry),
        arg as usize,
        stack_size,
        priority as Priority,
        SCHED_RR,
        false,
    ) {
        Ok(handle) => {
            // SAFETY: as the caller says.
            unsafe { out.write(handle) };
            0
        }
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
extern "C" fn hermes_thread_join(thread: u32, timeout: i32) -> c_int {
    let timeout = match timeout {
        timeout if timeout < 0 => None,
        timeout => Some(timeout as u64),
    };
    match join(thread, timeout) {
        Ok(_) => 0,
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
extern "C" fn hermes_thread_detach(thread: u32) -> c_int {
    match detach(thread) {
        Ok(()) => 0,
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
extern "C" fn hermes_thread_self() -> u32 {
    current_handle()
}

/// Ends the calling thread, which a C library function made, from wherever it is in its calls.
#[unsafe(no_mangle)]
extern "C" fn hermes_thread_exit() -> ! {
    let index = hermes::thread::current().index();
    finish(index, 0);
    hermes::thread::exit(0)
}

#[unsafe(no_mangle)]
extern "C" fn hermes_sched_lock() {
    hermes::thread::sched_lock();
}

#[unsafe(no_mangle)]
extern "C" fn hermes_sched_unlock() {
    hermes::thread::sched_unlock();
}

#[unsafe(no_mangle)]
extern "C" fn hermes_thread_priority_get(thread: u32) -> c_int {
    match thread_of(thread).and_then(|id| hermes::thread::info(id.index())) {
        Some(info) => c_int::from(info.priority),
        None => -code::ESRCH,
    }
}

#[unsafe(no_mangle)]
extern "C" fn hermes_thread_priority_set(thread: u32, priority: c_int) -> c_int {
    if !(0..hermes_config::NUM_PRIORITIES as c_int - 1).contains(&priority) {
        return -code::EINVAL;
    }
    match thread_of(thread) {
        Some(id) => {
            hermes::thread::set_priority_of(id, priority as Priority);
            0
        }
        None => -code::ESRCH,
    }
}
