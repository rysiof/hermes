//! A message bus, after Zephyr's zbus: typed channels declared statically, with observers told of
//! each message.
//!
//! ```ignore
//! hermes::zbus_chan!(pub ACCEL: Accel = Accel::ZERO,
//!     validator = in_range,
//!     observers = [&ON_ACCEL, &FILTER, &LOGGER],
//!     runtime = 1);
//! static ON_ACCEL: Listener<Accel> = Listener::new(|_, accel| LAST.store(accel.x));  // the publisher runs this
//! static FILTER: Subscriber<4> = Subscriber::new();                                  // a thread is told which
//! static LOGGER: MsgSubscriber<Accel, 8> = MsgSubscriber::new();                     // a thread gets its own copy
//!
//! ACCEL.publish(&Accel { x: 1 }, Timeout::from_millis(10))?;
//! let latest = ACCEL.read(Timeout::Forever)?;
//! ```
//!
//! A channel has one lock, held while its message is copied and for the whole of telling its
//! observers. It's a mutex, so a thread waiting for it lends its priority to whoever has it, which
//! does the job of Zephyr's priority boost, without having to be set up per channel.
//!
//! An interrupt handler can't wait or own a mutex. It can't be interrupted by a thread either, so
//! for it the channel is free if no thread holds the lock, and otherwise it's told it's busy. So a
//! handler's timeout always counts as `NoWait`, as in Zephyr.

use crate::lock::{KCell, KernelGuard};
use crate::sync::{MsgQueue, Mutex, MutexError, WaitError};
use crate::time::Timeout;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_drivers::timer::{SysTimer, Timer};
use hermes_kcore::zbus::{self, Outcome, RuntimeSet, SlotError, Walk};

/// Why something didn't happen on a channel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ZbusError {
    /// The validator refused the message, so nothing changed.
    Invalid,
    /// `NoWait`, or an interrupt handler, and someone else has the channel.
    Busy,
    /// The channel stayed locked for the whole timeout.
    TimedOut,
    /// This thread already has the channel: it's a listener on it, or holds a claim.
    Reentrant,
    /// The message is published, and this many observers had no room for it.
    Missed(u32),
    /// The observer is already on the channel.
    AlreadyThere,
    /// The channel has no room for more observers added while running.
    NoRoom,
    /// The observer isn't one that can be removed from this channel.
    NotThere,
}

/// What's known of a channel by those that don't know its type.
pub struct ChannelInfo {
    name: &'static str,
}

/// Which channel a subscriber is being told about.
#[derive(Clone, Copy)]
pub struct ChannelRef(&'static ChannelInfo);

impl ChannelRef {
    pub fn name(self) -> &'static str {
        self.0.name
    }
}

impl PartialEq for ChannelRef {
    fn eq(&self, other: &Self) -> bool {
        core::ptr::eq(self.0, other.0)
    }
}

impl Eq for ChannelRef {}

impl core::fmt::Debug for ChannelRef {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.0.name)
    }
}

/// Anything a channel of `T` can tell about a message. The three kinds Zephyr has are below, and a
/// plain [`MsgQueue`] will do as well, which is how a user thread gets a channel's messages: the
/// queue can be granted to its domain, whereas a channel's own observers run in the kernel.
pub trait Observe<T: 'static>: Sync {
    /// Passes on a message. Only a thread's publish can have a timeout other than `NoWait`.
    fn notify(&'static self, channel: ChannelRef, message: &T, timeout: Timeout) -> Result<(), WaitError>;

    /// False if it's been switched off, for all channels.
    fn is_enabled(&self) -> bool {
        true
    }
}

/// Runs its function in the publisher's context, whether that's a thread or an interrupt handler,
/// with the channel locked. So it mustn't block, and gets the message as an argument, as reading
/// the channel would be [`ZbusError::Reentrant`].
pub struct Listener<T: 'static> {
    callback: fn(ChannelRef, &T),
    enabled: AtomicBool,
}

impl<T: 'static> Listener<T> {
    pub const fn new(callback: fn(ChannelRef, &T)) -> Self {
        Self {
            callback,
            enabled: AtomicBool::new(true),
        }
    }

    /// Switches it on or off for all its channels.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }
}

impl<T: 'static> Observe<T> for Listener<T> {
    fn notify(&'static self, channel: ChannelRef, message: &T, _timeout: Timeout) -> Result<(), WaitError> {
        (self.callback)(channel, message);
        Ok(())
    }

    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }
}

/// A thread's queue of channels that have something new. It reads them itself, so by then there
/// may be something newer still, and it sees that instead. `N` is how many can be waiting.
pub struct Subscriber<const N: usize> {
    queue: MsgQueue<ChannelRef, N>,
    enabled: AtomicBool,
}

impl<const N: usize> Subscriber<N> {
    pub const fn new() -> Self {
        Self {
            queue: MsgQueue::new(),
            enabled: AtomicBool::new(true),
        }
    }

    /// Waits for a channel to have something new, and says which.
    pub fn wait(&'static self, timeout: Timeout) -> Result<ChannelRef, WaitError> {
        self.queue.get(timeout)
    }

    /// Switches it on or off for all its channels.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }
}

impl<const N: usize> Default for Subscriber<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: 'static, const N: usize> Observe<T> for Subscriber<N> {
    fn notify(&'static self, channel: ChannelRef, _message: &T, timeout: Timeout) -> Result<(), WaitError> {
        self.queue.put(channel, timeout)
    }

    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }
}

/// A thread's queue of its own copies, each as the message was when published, however late it
/// gets to them. Zephyr clones these from a pool of buffers shared by everyone, which one slow
/// subscriber can drain. These each have room of their own, for `N`, so nothing's allocated.
///
/// `M` is what's kept. One channel's type will do, or an enum with a `From` for each of the
/// channels it observes.
pub struct MsgSubscriber<M, const N: usize> {
    queue: MsgQueue<(ChannelRef, M), N>,
    enabled: AtomicBool,
}

impl<M: Copy + Send + 'static, const N: usize> MsgSubscriber<M, N> {
    pub const fn new() -> Self {
        Self {
            queue: MsgQueue::new(),
            enabled: AtomicBool::new(true),
        }
    }

    /// Waits for the oldest copy still to be read.
    pub fn wait(&'static self, timeout: Timeout) -> Result<(ChannelRef, M), WaitError> {
        self.queue.get(timeout)
    }

    /// Switches it on or off for all its channels.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }
}

impl<M: Copy + Send + 'static, const N: usize> Default for MsgSubscriber<M, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + 'static, M: From<T> + Copy + Send + 'static, const N: usize> Observe<T> for MsgSubscriber<M, N> {
    fn notify(&'static self, channel: ChannelRef, message: &T, timeout: Timeout) -> Result<(), WaitError> {
        self.queue.put((channel, M::from(*message)), timeout)
    }

    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }
}

impl<T: Copy + Send + 'static, const N: usize> Observe<T> for MsgQueue<T, N> {
    fn notify(&'static self, _channel: ChannelRef, message: &T, timeout: Timeout) -> Result<(), WaitError> {
        self.put(*message, timeout)
    }
}

/// One timeout, shared by the several waits of a publish.
#[derive(Clone, Copy)]
struct Deadline {
    timeout: Timeout,
    at: Option<u64>,
}

impl Deadline {
    fn new(timeout: Timeout) -> Self {
        let timeout = if crate::irq::in_isr() { Timeout::NoWait } else { timeout };
        let at = match timeout {
            Timeout::Ticks(ticks) => Some(crate::time::now().saturating_add(ticks)),
            _ => None,
        };
        Self { timeout, at }
    }

    fn left(&self) -> Timeout {
        match (self.timeout, zbus::remaining(self.at, self.now())) {
            (Timeout::Ticks(_), Some(0)) => Timeout::NoWait,
            (Timeout::Ticks(_), Some(ticks)) => Timeout::Ticks(ticks),
            (timeout, _) => timeout,
        }
    }

    fn now(&self) -> u64 {
        let _guard = KernelGuard::lock();
        SysTimer::now()
    }
}

/// A typed channel, declared with [`zbus_chan!`](crate::zbus_chan). `R` is how many observers can be
/// added to it while running.
pub struct Channel<T: 'static, const R: usize = 0> {
    info: ChannelInfo,
    message: UnsafeCell<T>,
    validator: Option<fn(&T) -> bool>,
    observers: &'static [&'static dyn Observe<T>],
    runtime: KCell<RuntimeSet<&'static dyn Observe<T>, R>>,
    lock: Mutex,
    /// An interrupt handler has it. Nothing else can run but a handler above this one.
    in_handler: AtomicBool,
    masked: AtomicU32,
    published: AtomicU32,
}

// SAFETY: the message is only reached with the lock held, or from a handler that found it free and
// set `in_handler`, which no thread can see until that handler has finished. The rest are atomics,
// and a `KCell`, which is `Sync` given what's in it is `Send`: shared references to observers, which
// are `Sync`.
unsafe impl<T: Send + 'static, const R: usize> Sync for Channel<T, R> {}

/// Whoever has a channel, and how they got it.
struct Hold<T: 'static, const R: usize> {
    channel: &'static Channel<T, R>,
    in_handler: bool,
    // Threads own mutexes, so this can't be passed to another, as Zephyr's claim could be.
    _not_send: PhantomData<*mut ()>,
}

impl<T: 'static, const R: usize> Drop for Hold<T, R> {
    fn drop(&mut self) {
        if self.in_handler {
            self.channel.in_handler.store(false, Ordering::SeqCst);
        } else {
            self.channel.lock.unlock().expect("this thread has the channel");
        }
    }
}

impl<T: Copy + Send + 'static, const R: usize> Channel<T, R> {
    /// A channel with this message until something's published. Use [`zbus_chan!`](crate::zbus_chan).
    pub const fn new(
        name: &'static str,
        initial: T,
        validator: Option<fn(&T) -> bool>,
        observers: &'static [&'static dyn Observe<T>],
    ) -> Self {
        assert!(
            observers.len() + R <= zbus::MAX_OBSERVERS,
            "a channel can have 32 observers"
        );
        Self {
            info: ChannelInfo { name },
            message: UnsafeCell::new(initial),
            validator,
            observers,
            runtime: KCell::new(RuntimeSet::new()),
            lock: Mutex::new(),
            in_handler: AtomicBool::new(false),
            masked: AtomicU32::new(0),
            published: AtomicU32::new(0),
        }
    }

    pub const fn name(&self) -> &'static str {
        self.info.name
    }

    /// How a subscriber would see this channel.
    pub fn id(&'static self) -> ChannelRef {
        ChannelRef(&self.info)
    }

    /// True if that's this channel.
    pub fn is(&'static self, channel: ChannelRef) -> bool {
        self.id() == channel
    }

    /// How many messages have gone through it since boot.
    pub fn published(&self) -> u32 {
        self.published.load(Ordering::Relaxed)
    }

    fn acquire(&'static self, deadline: &Deadline) -> Result<Hold<T, R>, ZbusError> {
        let in_handler = crate::irq::in_isr();
        if in_handler {
            let guard = KernelGuard::lock();
            if self.lock.is_held(guard) || self.in_handler.swap(true, Ordering::SeqCst) {
                return Err(ZbusError::Busy);
            }
        } else {
            self.lock.lock_once(deadline.left()).map_err(|error| match error {
                MutexError::Recursive => ZbusError::Reentrant,
                MutexError::Wait(WaitError::WouldBlock) => ZbusError::Busy,
                _ => ZbusError::TimedOut,
            })?;
        }
        Ok(Hold {
            channel: self,
            in_handler,
            _not_send: PhantomData,
        })
    }

    /// Makes `message` the channel's, and tells its observers, unless the validator says no. The
    /// timeout covers both getting the channel and any wait for room in an observer's queue, and
    /// an observer with no room by then misses it, which doesn't stop the others.
    pub fn publish(&'static self, message: &T, timeout: Timeout) -> Result<(), ZbusError> {
        if self.validator.is_some_and(|valid| !valid(message)) {
            return Err(ZbusError::Invalid);
        }
        let deadline = Deadline::new(timeout);
        let hold = self.acquire(&deadline)?;
        // SAFETY: `hold` gives this exclusive use of the message.
        unsafe { *self.message.get() = *message };
        self.tell_observers(&hold, &deadline)
    }

    /// Tells the observers again, of what's there now.
    pub fn notify(&'static self, timeout: Timeout) -> Result<(), ZbusError> {
        let deadline = Deadline::new(timeout);
        let hold = self.acquire(&deadline)?;
        self.tell_observers(&hold, &deadline)
    }

    /// A copy of the message.
    pub fn read(&'static self, timeout: Timeout) -> Result<T, ZbusError> {
        let _hold = self.acquire(&Deadline::new(timeout))?;
        // SAFETY: `_hold` gives this exclusive use of the message.
        Ok(unsafe { *self.message.get() })
    }

    /// The channel itself, kept from everyone until this is dropped. Nobody's told of what's done
    /// to the message, unless by [`Claim::notify`].
    pub fn claim(&'static self, timeout: Timeout) -> Result<Claim<T, R>, ZbusError> {
        Ok(Claim {
            hold: self.acquire(&Deadline::new(timeout))?,
        })
    }

    fn tell_observers(&'static self, hold: &Hold<T, R>, deadline: &Deadline) -> Result<(), ZbusError> {
        let _ = hold;
        self.published.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `hold` has it, so all the writers are kept away for as long as this is needed, and
        // observers only get a shared reference to it.
        let message = unsafe { &*self.message.get() };
        let total = self.observers.len() + R;
        let mut outcome = Outcome::new();
        for index in Walk::new(total, self.masked.load(Ordering::SeqCst)) {
            let Some(observer) = self.observer_at(index) else {
                continue;
            };
            if observer.is_enabled() {
                outcome.record(observer.notify(self.id(), message, deadline.left()).is_ok());
            }
        }
        match outcome.missed {
            0 => Ok(()),
            missed => Err(ZbusError::Missed(missed)),
        }
    }

    fn observer_at(&'static self, index: usize) -> Option<&'static dyn Observe<T>> {
        if let Some(observer) = self.observers.get(index) {
            return Some(*observer);
        }
        let mut guard = KernelGuard::lock();
        self.runtime.get(&mut guard.token).get(index - self.observers.len())
    }

    /// Adds an observer while running, to be told after all those there already. Not from an
    /// interrupt handler, since a publish may be walking the list, and this has to wait for it.
    pub fn add_observer(&'static self, observer: &'static dyn Observe<T>, timeout: Timeout) -> Result<(), ZbusError> {
        let _hold = self.acquire(&Deadline::new(timeout))?;
        if self.observers.iter().any(|known| same(*known, observer)) {
            return Err(ZbusError::AlreadyThere);
        }
        let mut guard = KernelGuard::lock();
        self.runtime
            .get(&mut guard.token)
            .add(observer, |known| same(*known, observer))
            .map_err(|error| match error {
                SlotError::Full => ZbusError::NoRoom,
                _ => ZbusError::AlreadyThere,
            })
    }

    /// Removes an observer added by [`Channel::add_observer`]. One in the declaration can only be
    /// masked.
    pub fn remove_observer(
        &'static self,
        observer: &'static dyn Observe<T>,
        timeout: Timeout,
    ) -> Result<(), ZbusError> {
        let _hold = self.acquire(&Deadline::new(timeout))?;
        let mut guard = KernelGuard::lock();
        self.runtime
            .get(&mut guard.token)
            .remove(|known| same(*known, observer))
            .map_err(|_| ZbusError::NotThere)
    }

    /// Stops or restarts telling one of the observers in the declaration, on this channel only.
    /// Returns false if that isn't one of them.
    pub fn set_masked(&'static self, observer: &'static dyn Observe<T>, masked: bool) -> bool {
        let Some(index) = self.observers.iter().position(|known| same(*known, observer)) else {
            return false;
        };
        if masked {
            self.masked.fetch_or(1 << index, Ordering::SeqCst);
        } else {
            self.masked.fetch_and(!(1 << index), Ordering::SeqCst);
        }
        true
    }
}

/// Whether two observers are the same one. Only the addresses say, since each has its own static,
/// and a vtable can have more than one address.
fn same<T: 'static>(a: &'static dyn Observe<T>, b: &'static dyn Observe<T>) -> bool {
    core::ptr::addr_eq(a, b)
}

/// A channel's message, with the channel locked.
pub struct Claim<T: 'static, const R: usize = 0> {
    hold: Hold<T, R>,
}

impl<T: Copy + Send + 'static, const R: usize> Claim<T, R> {
    /// Tells the observers of the message as it now is, then lets go of the channel.
    pub fn notify(self, timeout: Timeout) -> Result<(), ZbusError> {
        self.hold.channel.tell_observers(&self.hold, &Deadline::new(timeout))
    }
}

impl<T: 'static, const R: usize> Deref for Claim<T, R> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the hold gives this exclusive use of the message, for as long as this borrow.
        unsafe { &*self.hold.channel.message.get() }
    }
}

impl<T: 'static, const R: usize> DerefMut for Claim<T, R> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as above.
        unsafe { &mut *self.hold.channel.message.get() }
    }
}

/// Declares a channel: a static, with its type, first message and anything else it needs.
///
/// ```ignore
/// hermes::zbus_chan!(pub NAME: Type = initial);
/// hermes::zbus_chan!(NAME: Type = initial, validator = check, observers = [&A, &B], runtime = 2);
/// ```
#[macro_export]
macro_rules! zbus_chan {
    (
        $vis:vis $name:ident : $ty:ty = $initial:expr
        $(, validator = $validator:expr)?
        $(, observers = [$($observer:expr),* $(,)?])?
        $(, runtime = $runtime:expr)?
        $(,)?
    ) => {
        $vis static $name: $crate::zbus::Channel<$ty, { 0 $(+ $runtime)? }> = {
            static OBSERVERS: &[&'static dyn $crate::zbus::Observe<$ty>] = &[$($($observer),*)?];
            #[allow(unused_mut, unused_assignments)]
            const VALIDATOR: Option<fn(&$ty) -> bool> = {
                let mut validator: Option<fn(&$ty) -> bool> = None;
                $(validator = Some($validator);)?
                validator
            };
            $crate::zbus::Channel::new(::core::stringify!($name), $initial, VALIDATOR, OBSERVERS)
        };
    };
}

#[cfg(CONFIG_USERSPACE)]
pub(crate) use user::UserChannel;

#[cfg(CONFIG_USERSPACE)]
mod user {
    use super::*;
    use crate::sync::Pod;
    use core::mem::MaybeUninit;
    use hermes_abi::Error;

    /// A channel of any type, as a domain holds it.
    pub(crate) trait UserChannel: Sync {
        fn message_size(&self) -> usize;
        fn publish_from_user(&'static self, addr: usize, timeout: Timeout) -> Result<(), Error>;
        fn read_to_user(&'static self, addr: usize, timeout: Timeout) -> Result<(), Error>;
    }

    fn to_abi(error: ZbusError) -> Error {
        match error {
            ZbusError::Invalid => Error::Invalid,
            ZbusError::Missed(_) => Error::NoResources,
            _ => Error::TimedOut,
        }
    }

    impl<T: Pod, const R: usize> UserChannel for Channel<T, R> {
        fn message_size(&self) -> usize {
            size_of::<T>()
        }

        fn publish_from_user(&'static self, addr: usize, timeout: Timeout) -> Result<(), Error> {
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
            // SAFETY: filled in above, and for this `T` any bytes will do. The validator and the
            // observers see this copy, so nothing can change it behind their backs.
            let message = unsafe { message.assume_init() };
            self.publish(&message, timeout).map_err(to_abi)
        }

        fn read_to_user(&'static self, addr: usize, timeout: Timeout) -> Result<(), Error> {
            let message = self.read(timeout).map_err(to_abi)?;
            // After any wait, as the region could have been taken away meanwhile. A read takes nothing
            // away from anyone, so a bad buffer costs nothing, and isn't looked for sooner.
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
