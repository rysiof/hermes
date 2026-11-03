//! Queues of things that have their own memory: Zephyr's `k_fifo` and `k_lifo`. Nothing's copied and
//! there's no limit, as each item carries its own link, so a handler can always put without failing.
//!
//! For a bounded queue of values copied in and out, see [`crate::sync::MsgQueue`], [`crate::sync::Queue`]
//! and [`crate::sync::Stack`], which is `k_stack`. Here an item is owned by whoever has its reference, and
//! it leaves the owner by being put, so there's no reserved word to get wrong as in C.
//!
//! ```ignore
//! static SLOT: ItemCell<Packet> = ItemCell::new(Packet::EMPTY);
//! static INBOX: Fifo<Packet> = Fifo::new();
//!
//! let item = SLOT.take().unwrap();
//! item.value.fill(&bytes);
//! INBOX.put(item);
//! let item = INBOX.get(Timeout::Forever)?;
//! ```

use crate::lock::{KCell, KernelGuard};
use crate::sync::WaitError;
use crate::time::Timeout;
use core::cell::UnsafeCell;

/// Something that can be on one of these queues.
pub struct Item<T: 'static> {
    next: Option<&'static mut Item<T>>,
    pub value: T,
}

impl<T: 'static> Item<T> {
    pub const fn new(value: T) -> Self {
        Self { next: None, value }
    }
}

/// A static home for an item, which gives out the one reference to it once. `Box::leak` also makes one.
pub struct ItemCell<T: 'static> {
    item: UnsafeCell<Item<T>>,
    taken: KCell<bool>,
}

// SAFETY: `take` gives one reference once, so what's in here reaches one thread at a time.
unsafe impl<T: Send + 'static> Sync for ItemCell<T> {}

impl<T: 'static> ItemCell<T> {
    pub const fn new(value: T) -> Self {
        Self {
            item: UnsafeCell::new(Item::new(value)),
            taken: KCell::new(false),
        }
    }

    /// The item, the first time this is called.
    // The kernel's own flag is what makes it the only reference there'll be.
    #[allow(clippy::mut_from_ref)]
    pub fn take(&'static self) -> Option<&'static mut Item<T>> {
        let mut guard = KernelGuard::lock();
        let taken = self.taken.get(&mut guard.token);
        if core::mem::replace(taken, true) {
            return None;
        }
        // SAFETY: nobody else ever gets this, by the flag just set, and it's a static.
        Some(unsafe { &mut *self.item.get() })
    }
}

struct Items<T: 'static> {
    head: Option<&'static mut Item<T>>,
    /// The last item, which is reachable through `head`, and is only ever used to link another on.
    tail: *mut Item<T>,
}

// SAFETY: the items are `Send`, and the pointer's only used under the lock.
unsafe impl<T: Send + 'static> Send for Items<T> {}

/// Set in a waiter's `WaitData` when it's being told to give up, instead of being left an item.
#[cfg(CONFIG_MULTITHREADING)]
const CANCELLED: u32 = 1;

struct List<T: 'static, const LIFO: bool> {
    items: KCell<Items<T>>,
    #[cfg(CONFIG_MULTITHREADING)]
    readers: KCell<crate::thread::WaitList>,
}

impl<T: Send + 'static, const LIFO: bool> List<T, LIFO> {
    const fn new() -> Self {
        Self {
            items: KCell::new(Items {
                head: None,
                tail: core::ptr::null_mut(),
            }),
            #[cfg(CONFIG_MULTITHREADING)]
            readers: KCell::new(crate::thread::WaitList::new()),
        }
    }

    /// Links an item on, with nobody waiting for it.
    fn link(&'static self, guard: &mut KernelGuard, item: &'static mut Item<T>) {
        let items = self.items.get(&mut guard.token);
        item.next = None;
        if LIFO {
            item.next = items.head.take();
            items.head = Some(item);
        } else {
            let tail: *mut Item<T> = item;
            if items.tail.is_null() {
                items.head = Some(item);
            } else {
                // SAFETY: not null means it's the last item on this list, kept alive by being static and
                // owned by the list, and the only other path to it, through `head`, isn't in use.
                unsafe { (*items.tail).next = Some(item) };
            }
            items.tail = tail;
        }
        #[cfg(CONFIG_POLL)]
        crate::poll::notify(guard, core::ptr::from_ref(self) as usize, 1);
    }

    fn unlink(&'static self, guard: &mut KernelGuard) -> Option<&'static mut Item<T>> {
        let items = self.items.get(&mut guard.token);
        let item = items.head.take()?;
        items.head = item.next.take();
        if items.head.is_none() {
            items.tail = core::ptr::null_mut();
        }
        Some(item)
    }

    #[cfg(CONFIG_MULTITHREADING)]
    fn put(&'static self, item: &'static mut Item<T>) {
        use crate::thread::{self, WaitList};
        let mut guard = KernelGuard::lock();
        let readers = self.readers.get(&mut guard.token) as *mut WaitList;
        let k = thread::kernel(&mut guard);
        // SAFETY: from a live KCell, with the lock held.
        if let Some(reader) = k.first_waiter(unsafe { &*readers }) {
            // SAFETY: a waiting reader left this for the item, which it doesn't look at until it's off the
            // list. It's on its kernel stack, or whatever stack it blocked on, which stays put.
            unsafe { (k.wait_data(reader).ptr as *mut Option<&'static mut Item<T>>).write(Some(item)) };
            // SAFETY: as for `first_waiter`.
            k.wake_waiter(unsafe { &mut *readers }, reader);
            thread::reschedule_unless_isr();
            return;
        }
        self.link(&mut guard, item);
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn put(&'static self, item: &'static mut Item<T>) {
        let mut guard = KernelGuard::lock();
        self.link(&mut guard, item);
    }

    // An item on the list belongs to the list, and taking it off gives it to whoever did.
    #[allow(clippy::mut_from_ref)]
    #[cfg(CONFIG_MULTITHREADING)]
    fn get(&'static self, timeout: Timeout) -> Result<&'static mut Item<T>, WaitError> {
        use crate::thread::{self, WaitData};
        let mut guard = KernelGuard::lock();
        if let Some(item) = self.unlink(&mut guard) {
            return Ok(item);
        }
        let mut slot: Option<&'static mut Item<T>> = None;
        let data = WaitData {
            ptr: &raw mut slot as usize,
            ..WaitData::NONE
        };
        let woken = thread::wait_with(guard, &self.readers, timeout, data)?;
        if woken.a == CANCELLED {
            return Err(WaitError::WouldBlock);
        }
        // SAFETY: nothing's touched this since `put` wrote it, which it did via the address, so it's
        // read the same way, as the compiler can't see any of that having happened.
        let filled = unsafe { (&raw const slot).read_volatile() };
        Ok(filled.expect("woken with nothing"))
    }

    #[cfg(not(CONFIG_MULTITHREADING))]
    fn get(&'static self, timeout: Timeout) -> Result<&'static mut Item<T>, WaitError> {
        crate::sync::poll(timeout, |guard| self.unlink(guard))
    }

    #[cfg(CONFIG_MULTITHREADING)]
    fn cancel_wait(&'static self) {
        use crate::thread::{self, WaitData, WaitList};
        let mut guard = KernelGuard::lock();
        let readers = self.readers.get(&mut guard.token) as *mut WaitList;
        let k = thread::kernel(&mut guard);
        // SAFETY: from a live KCell, with the lock held.
        if let Some(reader) = k.first_waiter(unsafe { &*readers }) {
            let data = k.wait_data(reader);
            k.set_wait_data(reader, WaitData { a: CANCELLED, ..data });
            // SAFETY: as above.
            k.wake_waiter(unsafe { &mut *readers }, reader);
            thread::reschedule_unless_isr();
        }
    }

    fn is_empty(&'static self) -> bool {
        let mut guard = KernelGuard::lock();
        self.items.get(&mut guard.token).head.is_none()
    }

    /// Takes as long as the list is, with interrupts masked.
    fn len(&'static self) -> usize {
        let mut guard = KernelGuard::lock();
        let mut count = 0;
        let mut cursor = self.items.get(&mut guard.token).head.as_deref();
        while let Some(item) = cursor {
            count += 1;
            cursor = item.next.as_deref();
        }
        count
    }

    /// Looks at what's next, with interrupts masked for as long as `f` takes.
    fn peek<R>(&'static self, f: impl FnOnce(&T) -> R) -> Option<R> {
        let mut guard = KernelGuard::lock();
        self.items
            .get(&mut guard.token)
            .head
            .as_deref()
            .map(|item| f(&item.value))
    }
}

macro_rules! list_type {
    ($(#[$doc:meta])* $name:ident, $lifo:literal) => {
        $(#[$doc])*
        pub struct $name<T: 'static>(List<T, $lifo>);

        impl<T: Send + 'static> $name<T> {
            pub const fn new() -> Self {
                Self(List::new())
            }

            /// Adds an item, or hands it to the most urgent thread waiting. Never fails or blocks, so it's
            /// fine in an interrupt handler.
            pub fn put(&'static self, item: &'static mut Item<T>) {
                self.0.put(item)
            }

            /// Takes the next item, waiting up to `timeout` for one. `WouldBlock` after waiting means
            /// someone called `cancel_wait`.
            pub fn get(&'static self, timeout: Timeout) -> Result<&'static mut Item<T>, WaitError> {
                self.0.get(timeout)
            }

            /// Makes the most urgent thread waiting give up, as `k_fifo_cancel_wait`.
            #[cfg(CONFIG_MULTITHREADING)]
            pub fn cancel_wait(&'static self) {
                self.0.cancel_wait()
            }

            pub fn is_empty(&'static self) -> bool {
                self.0.is_empty()
            }

            /// How many items are on it. This walks them all, with interrupts masked.
            pub fn len(&'static self) -> usize {
                self.0.len()
            }

            /// Looks at the next item without taking it, with interrupts masked for as long as `f` takes.
            pub fn peek<R>(&'static self, f: impl FnOnce(&T) -> R) -> Option<R> {
                self.0.peek(f)
            }
        }

        impl<T: Send + 'static> Default for $name<T> {
            fn default() -> Self {
                Self::new()
            }
        }

        #[cfg(CONFIG_POLL)]
        impl<T: Send + 'static> crate::poll::PollableQueue for $name<T> {
            fn poll_key(&'static self) -> usize {
                core::ptr::from_ref(&self.0) as usize
            }

            fn has_data(&'static self, token: &mut crate::lock::Token) -> bool {
                self.0.items.get(token).head.is_some()
            }
        }
    };
}

list_type!(
    /// Oldest first.
    Fifo,
    false
);
list_type!(
    /// Newest first.
    Lifo,
    true
);
