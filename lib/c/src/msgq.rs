//! Message queues of any size of message, on the heap: hermes.h's, in order, and POSIX's, by priority and
//! then in order. A queue is a kernel mutex over its messages, and a condition variable each way.

use crate::errno::code;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::c_int;
use hermes::sync::{CondVar, Locked, LockedGuard, WaitError};
use hermes::time::Timeout;

pub struct Messages {
    size: usize,
    capacity: usize,
    /// Highest priority first, oldest first within one: (priority, length, bytes).
    queue: Vec<(u32, usize, Box<[u8]>)>,
}

pub struct Queue {
    messages: Locked<Messages>,
    not_empty: CondVar,
    not_full: CondVar,
}

impl Queue {
    /// A queue for `capacity` messages of up to `size` bytes, which lives until [`Queue::free`].
    pub fn new(size: usize, capacity: usize) -> Option<&'static Queue> {
        if size == 0 || capacity == 0 {
            return None;
        }
        let mut queue = Vec::new();
        queue.try_reserve_exact(capacity).ok()?;
        Some(Box::leak(Box::new(Queue {
            messages: Locked::new(Messages { size, capacity, queue }),
            not_empty: CondVar::new(),
            not_full: CondVar::new(),
        })))
    }

    /// # Safety
    /// Nothing uses it, waits on it or will.
    pub unsafe fn free(queue: &'static Queue) {
        // SAFETY: it came from `Box::leak` in `new`, and as the caller says, nothing has it.
        drop(unsafe { Box::from_raw(core::ptr::from_ref(queue).cast_mut()) });
    }

    pub fn message_size(&'static self) -> usize {
        self.lock().size
    }

    pub fn capacity(&'static self) -> usize {
        self.lock().capacity
    }

    pub fn len(&'static self) -> usize {
        self.lock().queue.len()
    }

    fn lock(&'static self) -> LockedGuard<Messages> {
        self.messages
            .lock(Timeout::Forever)
            .expect("waiting forever can't fail")
    }

    /// Waits on `condvar` with `guard`, as a POSIX error.
    fn wait(condvar: &'static CondVar, guard: &mut LockedGuard<Messages>, timeout: Timeout) -> Result<(), c_int> {
        condvar.wait_locked(guard, timeout).map_err(|error| match error {
            WaitError::WouldBlock => code::EAGAIN,
            WaitError::TimedOut => code::ETIMEDOUT,
        })
    }

    /// Puts `message` in at `priority`, waiting up to `timeout` for room: EAGAIN with none, ETIMEDOUT
    /// for none in time, EMSGSIZE for a message that's too big.
    pub fn send(&'static self, message: &[u8], priority: u32, timeout: Timeout) -> Result<(), c_int> {
        let mut guard = self.lock();
        if message.len() > guard.size {
            return Err(code::EMSGSIZE);
        }
        while guard.queue.len() == guard.capacity {
            if timeout == Timeout::NoWait {
                return Err(code::EAGAIN);
            }
            Self::wait(&self.not_full, &mut guard, timeout)?;
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(message.len()).map_err(|_| code::ENOMEM)?;
        bytes.extend_from_slice(message);
        let at = guard
            .queue
            .iter()
            .position(|(p, _, _)| *p < priority)
            .unwrap_or(guard.queue.len());
        guard
            .queue
            .insert(at, (priority, message.len(), bytes.into_boxed_slice()));
        drop(guard);
        self.not_empty.notify_one();
        Ok(())
    }

    /// Takes the first message into `out`, and says its length and priority: EMSGSIZE if `out` can't hold
    /// any message the queue can, EAGAIN with none there, ETIMEDOUT for none in time.
    pub fn receive(&'static self, out: &mut [u8], timeout: Timeout) -> Result<(usize, u32), c_int> {
        let mut guard = self.lock();
        if out.len() < guard.size {
            return Err(code::EMSGSIZE);
        }
        while guard.queue.is_empty() {
            if timeout == Timeout::NoWait {
                return Err(code::EAGAIN);
            }
            Self::wait(&self.not_empty, &mut guard, timeout)?;
        }
        let (priority, length, bytes) = guard.queue.remove(0);
        drop(guard);
        out[..length].copy_from_slice(&bytes[..length]);
        self.not_full.notify_one();
        Ok((length, priority))
    }
}

/// hermes.h's handle, a pointer to the queue.
fn native(queue: *mut Queue) -> Option<&'static Queue> {
    // SAFETY: hermes.h's handles are what `hermes_msgq_create` gave, which live until destroyed.
    (!queue.is_null()).then(|| unsafe { &*queue })
}

fn native_error(error: c_int) -> c_int {
    match error {
        code::ETIMEDOUT => -code::EAGAIN,
        error => -error,
    }
}

/// # Safety
/// `out` is somewhere C can write a pointer.
#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_msgq_create(out: *mut *mut Queue, msg_size: usize, max_msgs: usize) -> c_int {
    if out.is_null() || msg_size == 0 || max_msgs == 0 {
        return -code::EINVAL;
    }
    match Queue::new(msg_size, max_msgs) {
        Some(queue) => {
            // SAFETY: as the caller says.
            unsafe { out.write(core::ptr::from_ref(queue).cast_mut()) };
            0
        }
        None => -code::ENOMEM,
    }
}

/// # Safety
/// `queue` is one `hermes_msgq_create` made, which nothing uses or waits on any more.
#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_msgq_destroy(queue: *mut Queue) -> c_int {
    match native(queue) {
        Some(queue) => {
            // SAFETY: as the caller says.
            unsafe { Queue::free(queue) };
            0
        }
        None => -code::EINVAL,
    }
}

/// # Safety
/// `queue` is one `hermes_msgq_create` made, and `message` is as many bytes as its messages have.
#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_msgq_put(queue: *mut Queue, message: *const u8, timeout: i32) -> c_int {
    let Some(queue) = native(queue) else {
        return -code::EINVAL;
    };
    if message.is_null() {
        return -code::EINVAL;
    }
    // SAFETY: as the caller says.
    let message = unsafe { core::slice::from_raw_parts(message, queue.message_size()) };
    match queue.send(message, 0, crate::sync::timeout_ms(timeout)) {
        Ok(()) => 0,
        Err(error) => native_error(error),
    }
}

/// # Safety
/// As for `hermes_msgq_put`, with `message` somewhere C can write one.
#[unsafe(no_mangle)]
unsafe extern "C" fn hermes_msgq_get(queue: *mut Queue, message: *mut u8, timeout: i32) -> c_int {
    let Some(queue) = native(queue) else {
        return -code::EINVAL;
    };
    if message.is_null() {
        return -code::EINVAL;
    }
    // SAFETY: as the caller says.
    let out = unsafe { core::slice::from_raw_parts_mut(message, queue.message_size()) };
    match queue.receive(out, crate::sync::timeout_ms(timeout)) {
        Ok(_) => 0,
        Err(code::EAGAIN | code::ETIMEDOUT) => -code::ENOMSG,
        Err(error) => -error,
    }
}

#[unsafe(no_mangle)]
extern "C" fn hermes_msgq_count(queue: *mut Queue) -> usize {
    native(queue).map_or(0, Queue::len)
}
