//! Message queues, and the plain queues and stacks that share their insides.
//!
//! A thread that has to wait leaves the address of its message or its buffer, and whoever comes
//! along deals with it directly, so a message goes to exactly the thread whose turn it is, and
//! nobody that was waiting finds it gone when it gets to run. Addresses are of kernel stacks, as a
//! blocked thread's buffer stays valid until it's off the list, which no way of ending a wait can
//! skip, and they're reachable with whichever domain's map is in force.

use crate::lock::{KCell, KernelGuard};
use crate::sync::WaitError;
use crate::time::Timeout;
use core::mem::MaybeUninit;
use hermes_kcore::sync::ring::Ring;

/// A ring of messages. `LIFO` takes the newest first.
struct Channel<T, const N: usize, const LIFO: bool> {
    ring: KCell<Ring<MaybeUninit<T>, N>>,
    #[cfg(CONFIG_MULTITHREADING)]
    readers: KCell<crate::thread::WaitList>,
    #[cfg(CONFIG_MULTITHREADING)]
    writers: KCell<crate::thread::WaitList>,
}

impl<T: Copy + Send, const N: usize, const LIFO: bool> Channel<T, N, LIFO> {
    const fn new() -> Self {
        assert!(N > 0, "a queue needs room for a message");
        Self {
            ring: KCell::new(Ring::new(MaybeUninit::uninit())),
            #[cfg(CONFIG_MULTITHREADING)]
            readers: KCell::new(crate::thread::WaitList::new()),
            #[cfg(CONFIG_MULTITHREADING)]
            writers: KCell::new(crate::thread::WaitList::new()),
        }
    }

    /// Sends a message if anything can take it now, to a waiting reader or into the ring.
    fn try_put(&'static self, guard: &mut KernelGuard, message: T) -> Result<(), T> {
        #[cfg(CONFIG_MULTITHREADING)]
        {
            use crate::thread::{self, WaitList};
            let readers = self.readers.get(&mut guard.token) as *mut WaitList;
            let k = thread::kernel(guard);
            // SAFETY: from a live KCell, with the lock held.
            if let Some(reader) = k.first_waiter(unsafe { &*readers }) {
                // SAFETY: a waiting reader left this for a `T`, which it owns and doesn't touch
                // until it's off the list, and the lock is still held.
                unsafe { (k.wait_data(reader).ptr as *mut T).write(message) };
                // SAFETY: as above.
                k.wake_waiter(unsafe { &mut *readers }, reader);
                thread::reschedule_unless_isr();
                return Ok(());
            }
        }
        let pushed = self
            .ring
            .get(&mut guard.token)
            .push(MaybeUninit::new(message))
            .map_err(|message| {
                // SAFETY: it was made just above, from a `T`.
                unsafe { message.assume_init() }
            });
        // The only way into an empty ring with a poller waiting. A writer waiting for room can't let
        // a message in behind this one's back, since it means the ring was full, and the first message
        // into it took all the registrations.
        #[cfg(CONFIG_POLL)]
        if pushed.is_ok() {
            crate::poll::notify(guard, self.poll_key(), 1);
        }
        pushed
    }

    #[cfg(CONFIG_POLL)]
    fn poll_key(&'static self) -> usize {
        core::ptr::from_ref(self) as usize
    }

    #[cfg(CONFIG_POLL)]
    fn has_data(&'static self, token: &mut crate::lock::Token) -> bool {
        !self.ring.get(token).is_empty()
    }

    /// Takes a message if there's one, letting a waiting writer's message into the room it leaves.
    fn try_get(&'static self, guard: &mut KernelGuard) -> Option<T> {
        let ring = self.ring.get(&mut guard.token);
        let message = if LIFO { ring.pop_back() } else { ring.pop() }?;
        self.admit_writers(guard);
        // SAFETY: only a `T` is ever pushed.
        Some(unsafe { message.assume_init() })
    }

    /// Moves what waiting writers hold into the ring while there's room.
    #[cfg(CONFIG_MULTITHREADING)]
    fn admit_writers(&'static self, guard: &mut KernelGuard) {
        use crate::thread::{self, WaitList};
        let writers = self.writers.get(&mut guard.token) as *mut WaitList;
        let mut woken = false;
        while !self.ring.get(&mut guard.token).is_full() {
            let k = thread::kernel(guard);
            // SAFETY: from a live KCell, with the lock held.
            let Some(writer) = k.first_waiter(unsafe { &*writers }) else {
                break;
            };
            // SAFETY: a waiting writer left this for its `T`, which stays put until it's off the
            // list, and the lock is held.
            let message = unsafe { (k.wait_data(writer).ptr as *const T).read() };
            // SAFETY: as above.
            k.wake_waiter(unsafe { &mut *writers }, writer);
            woken = true;
            let pushed = self.ring.get(&mut guard.token).push(MaybeUninit::new(message));
            debug_assert!(pushed.is_ok());
        }
        if woken {
            thread::reschedule_unless_isr();
        }
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn admit_writers(&'static self, _guard: &mut KernelGuard) {}

    #[cfg(CONFIG_MULTITHREADING)]
    fn put(&'static self, message: T, timeout: Timeout) -> Result<(), WaitError> {
        use crate::thread::{self, WaitData};
        let mut guard = KernelGuard::lock();
        let Err(message) = self.try_put(&mut guard, message) else {
            return Ok(());
        };
        let data = WaitData {
            ptr: &raw const message as usize,
            ..WaitData::NONE
        };
        thread::wait_with(guard, &self.writers, timeout, data).map(|_| ())
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn put(&'static self, message: T, timeout: Timeout) -> Result<(), WaitError> {
        crate::sync::poll(timeout, |guard| self.try_put(guard, message).ok())
    }

    #[cfg(CONFIG_MULTITHREADING)]
    fn get(&'static self, timeout: Timeout) -> Result<T, WaitError> {
        use crate::thread::{self, WaitData};
        let mut guard = KernelGuard::lock();
        if let Some(message) = self.try_get(&mut guard) {
            return Ok(message);
        }
        let mut slot = MaybeUninit::<T>::uninit();
        let data = WaitData {
            ptr: slot.as_mut_ptr() as usize,
            ..WaitData::NONE
        };
        thread::wait_with(guard, &self.readers, timeout, data)?;
        // SAFETY: the wait only succeeds after a writer has filled this in.
        Ok(unsafe { slot.assume_init() })
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn get(&'static self, timeout: Timeout) -> Result<T, WaitError> {
        crate::sync::poll(timeout, |guard| self.try_get(guard))
    }

    fn peek(&'static self) -> Option<T> {
        let mut guard = KernelGuard::lock();
        // SAFETY: only a `T` is ever pushed.
        self.ring
            .get(&mut guard.token)
            .peek()
            .map(|m| unsafe { m.assume_init() })
    }

    fn purge(&'static self) {
        let mut guard = KernelGuard::lock();
        self.ring.get(&mut guard.token).clear();
        self.admit_writers(&mut guard);
    }

    fn len(&'static self) -> usize {
        let mut guard = KernelGuard::lock();
        self.ring.get(&mut guard.token).len()
    }
}

/// A bounded queue of `N` messages, each a `T` copied in and copied out. Readers and writers
/// block when it's empty or full, the most urgent getting their turn first. Anything can use it
/// from an interrupt handler with `Timeout::NoWait`.
pub struct MsgQueue<T, const N: usize>(Channel<T, N, false>);

impl<T: Copy + Send, const N: usize> MsgQueue<T, N> {
    pub const fn new() -> Self {
        Self(Channel::new())
    }

    /// Adds a message, waiting up to `timeout` for room.
    pub fn put(&'static self, message: T, timeout: Timeout) -> Result<(), WaitError> {
        self.0.put(message, timeout)
    }

    /// Takes the oldest message, waiting up to `timeout` for one.
    pub fn get(&'static self, timeout: Timeout) -> Result<T, WaitError> {
        self.0.get(timeout)
    }

    /// The oldest message, left where it is.
    pub fn peek(&'static self) -> Option<T> {
        self.0.peek()
    }

    /// Throws away what's queued. Any writers waiting for room then get to add their messages,
    /// rather than being told theirs went too, as they were never in the queue.
    pub fn purge(&'static self) {
        self.0.purge();
    }

    pub fn len(&'static self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&'static self) -> bool {
        self.len() == 0
    }

    pub const fn capacity(&self) -> usize {
        N
    }
}

#[cfg(CONFIG_POLL)]
impl<T: Copy + Send, const N: usize> MsgQueue<T, N> {
    pub(crate) fn channel_key(&'static self) -> usize {
        self.0.poll_key()
    }

    pub(crate) fn channel_has_data(&'static self, token: &mut crate::lock::Token) -> bool {
        self.0.has_data(token)
    }
}

impl<T: Copy + Send, const N: usize> Default for MsgQueue<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

/// A bounded first-in first-out queue, in the place of Zephyr's `k_fifo`: `push` never waits, which
/// makes it a natural fit for handing things from an interrupt handler to a thread. Zephyr's links
/// items through themselves, with no limit; this copies, as Hermes objects hold no such pointers.
pub struct Queue<T, const N: usize>(Channel<T, N, false>);

impl<T: Copy + Send, const N: usize> Queue<T, N> {
    pub const fn new() -> Self {
        Self(Channel::new())
    }

    /// Adds an item, or gives it back if the queue is full. Safe from an interrupt handler.
    pub fn push(&'static self, item: T) -> Result<(), T> {
        let mut guard = KernelGuard::lock();
        self.0.try_put(&mut guard, item)
    }

    /// Takes the oldest item, waiting up to `timeout` for one.
    pub fn pop(&'static self, timeout: Timeout) -> Result<T, WaitError> {
        self.0.get(timeout)
    }

    pub fn len(&'static self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&'static self) -> bool {
        self.len() == 0
    }
}

#[cfg(CONFIG_POLL)]
impl<T: Copy + Send, const N: usize> Queue<T, N> {
    pub(crate) fn channel_key(&'static self) -> usize {
        self.0.poll_key()
    }

    pub(crate) fn channel_has_data(&'static self, token: &mut crate::lock::Token) -> bool {
        self.0.has_data(token)
    }
}

impl<T: Copy + Send, const N: usize> Default for Queue<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

/// A bounded last-in first-out stack, like Zephyr's `k_stack`, of anything that copies.
pub struct Stack<T, const N: usize>(Channel<T, N, true>);

impl<T: Copy + Send, const N: usize> Stack<T, N> {
    pub const fn new() -> Self {
        Self(Channel::new())
    }

    /// Adds an item, or gives it back if the stack is full. Safe from an interrupt handler.
    pub fn push(&'static self, item: T) -> Result<(), T> {
        let mut guard = KernelGuard::lock();
        self.0.try_put(&mut guard, item)
    }

    /// Takes the newest item, waiting up to `timeout` for one.
    pub fn pop(&'static self, timeout: Timeout) -> Result<T, WaitError> {
        self.0.get(timeout)
    }

    pub fn len(&'static self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&'static self) -> bool {
        self.len() == 0
    }
}

#[cfg(CONFIG_POLL)]
impl<T: Copy + Send, const N: usize> Stack<T, N> {
    pub(crate) fn channel_key(&'static self) -> usize {
        self.0.poll_key()
    }

    pub(crate) fn channel_has_data(&'static self, token: &mut crate::lock::Token) -> bool {
        self.0.has_data(token)
    }
}

impl<T: Copy + Send, const N: usize> Default for Stack<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(CONFIG_USERSPACE)]
pub use user::Pod;
#[cfg(CONFIG_USERSPACE)]
pub(crate) use user::UserQueue;

#[cfg(CONFIG_USERSPACE)]
mod user {
    use super::*;
    use hermes_abi::Error;

    /// A type for which any bytes are a valid value, with no padding. A queue of them can be shared
    /// with user mode, as whatever it sends is at worst nonsense, and what the kernel hands back
    /// shows nothing of its own.
    ///
    /// # Safety
    /// As above: every bit pattern has to be valid, and every byte has to be part of a field.
    pub unsafe trait Pod: Copy + Send + 'static {}

    macro_rules! pod {
        ($($t:ty),+) => { $(
            // SAFETY: an integer of any value, with no padding.
            unsafe impl Pod for $t {}
        )+ };
    }
    pod!(u8, u16, u32, u64, usize, i8, i16, i32, i64, isize);
    // SAFETY: elements follow each other with no gaps.
    unsafe impl<T: Pod, const N: usize> Pod for [T; N] {}

    /// A message queue of any type, as a domain holds it.
    pub(crate) trait UserQueue: Sync {
        fn message_size(&self) -> usize;
        fn put_from_user(&'static self, addr: usize, timeout: Timeout) -> Result<(), Error>;
        fn get_to_user(&'static self, addr: usize, timeout: Timeout) -> Result<(), Error>;
    }

    impl<T: Pod, const N: usize> UserQueue for MsgQueue<T, N> {
        fn message_size(&self) -> usize {
            size_of::<T>()
        }

        fn put_from_user(&'static self, addr: usize, timeout: Timeout) -> Result<(), Error> {
            let mut message = MaybeUninit::<T>::uninit();
            {
                let _pin = crate::syscall::pin_buffer(addr, size_of::<T>(), false)?;
                // Under one lock, so that the memory can't be taken away between the two.
                let _guard = KernelGuard::lock();
                crate::syscall::check_buffer(addr, size_of::<T>(), false)?;
                // SAFETY: readable by the caller, so mapped, and no references are formed, as
                // others of its threads may be writing to it.
                unsafe {
                    core::ptr::copy_nonoverlapping(addr as *const u8, message.as_mut_ptr().cast::<u8>(), size_of::<T>())
                };
            }
            // SAFETY: filled in above, and for this `T` any bytes will do.
            let message = unsafe { message.assume_init() };
            self.put(message, timeout).map_err(|_| Error::TimedOut)
        }

        fn get_to_user(&'static self, addr: usize, timeout: Timeout) -> Result<(), Error> {
            // Looked at before as well as after, so that a bad buffer loses no messages. After, it
            // can only have gone bad because the region was taken away while this was waiting.
            crate::syscall::check_buffer(addr, size_of::<T>(), true)?;
            let message = self.get(timeout).map_err(|_| Error::TimedOut)?;
            let pin = crate::syscall::pin_buffer(addr, size_of::<T>(), true)?;
            let guard = KernelGuard::lock();
            pin.on_this_cpu(&guard);
            crate::syscall::check_buffer(addr, size_of::<T>(), true)?;
            // SAFETY: just checked as writable by the caller, so mapped, and as above.
            unsafe {
                core::ptr::copy_nonoverlapping((&raw const message).cast::<u8>(), addr as *mut u8, size_of::<T>())
            };
            Ok(())
        }
    }
}
