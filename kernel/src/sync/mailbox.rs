//! Messages between threads with no queue in the middle: Zephyr's `k_mbox`. A sender waits until a
//! receiver has taken its message, and either can say whom it wants to hear from or talk to. The bytes
//! go straight from one's buffer to the other's, with interrupts on, however long they are.
//!
//! ```ignore
//! static MAILBOX: Mailbox<4> = Mailbox::new();
//!
//! let sent = MAILBOX.send(INFO, b"hello", Some(receiver), Timeout::Forever)?;
//! let mut buffer = [0; 16];
//! let got = MAILBOX.recv(None, &mut buffer, REPLY, Timeout::Forever)?;
//! ```
//!
//! Both sides of an exchange are off their lists while the copy goes on, with their clocks stopped: a
//! timeout is for finding someone to talk to, as in Zephyr, not for the talking. The one doing the copy
//! is whichever arrived second. That needs both to stay alive, which is why this isn't offered to user
//! mode, where `Thread::kill` could stop either.
//!
//! The async messages, up to `A` at a time, are in the mailbox itself, and their data has to be `'static`
//! since the sender's moved on. Whether a blocked sender or a waiting async message goes next is by
//! priority, and on a tie the blocked sender does, where Zephyr has them all on one list in order.

use crate::lock::{KCell, KernelGuard};
use crate::sync::{Semaphore, WaitError};
use crate::thread::{self, WaitData, WaitList};
use crate::time::Timeout;
use hermes_kcore::{Priority, ThreadId};

/// What a sender learns about the receiver.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Delivered {
    /// How many bytes of the message it took.
    pub size: usize,
    /// What the receiver gave as its `info`.
    pub info: u32,
    pub receiver: ThreadId,
}

/// What a receiver learns about a message.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Envelope {
    /// How long the message is, whatever fits where it's going.
    pub size: usize,
    /// What the sender gave as its `info`.
    pub info: u32,
    pub sender: ThreadId,
}

/// A received message: how many bytes of it were copied, and the envelope.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Received {
    pub copied: usize,
    pub envelope: Envelope,
}

/// All the mailbox's places for async messages are taken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MailboxFull;

/// A sender blocked in `send`, on its stack.
struct SendWait {
    data: *const u8,
    size: usize,
    info: u32,
    target: Option<ThreadId>,
    delivered: Option<Delivered>,
}

/// Where the data of a message being taken is, and who has to be told when it's done.
#[derive(Clone, Copy)]
enum Origin {
    Blocked { thread: ThreadId, wait: *mut SendWait },
    Async { done: Option<&'static Semaphore> },
}

#[derive(Clone, Copy)]
struct Taken {
    data: *const u8,
    envelope: Envelope,
    origin: Origin,
}

/// A receiver blocked in `recv`, on its stack. Without a buffer, it's asking only for the envelope.
struct RecvWait {
    buffer: *mut u8,
    capacity: usize,
    info: u32,
    source: Option<ThreadId>,
    deferred: bool,
    taken: Option<Taken>,
    copied: usize,
}

#[derive(Clone, Copy)]
struct AsyncMessage {
    data: &'static [u8],
    info: u32,
    target: Option<ThreadId>,
    sender: ThreadId,
    priority: Priority,
    /// Lower is older, as equals go in the order they came.
    order: u32,
    done: Option<&'static Semaphore>,
}

struct Waiting<const A: usize> {
    messages: [Option<AsyncMessage>; A],
    next_order: u32,
}

/// A place for threads to exchange messages, with room for `A` that nobody's waiting to hear about.
pub struct Mailbox<const A: usize> {
    senders: KCell<WaitList>,
    receivers: KCell<WaitList>,
    waiting: KCell<Waiting<A>>,
}

fn suits(target: Option<ThreadId>, receiver: ThreadId, source: Option<ThreadId>, sender: ThreadId) -> bool {
    target.is_none_or(|t| t == receiver) && source.is_none_or(|s| s == sender)
}

/// Copies what fits.
///
/// # Safety
/// The two have to be valid for what they say, and not overlap: each one's the buffer of a thread being
/// held, or of the caller.
unsafe fn copy(data: *const u8, size: usize, buffer: *mut u8, capacity: usize) -> usize {
    let count = size.min(capacity);
    if count > 0 {
        // SAFETY: as the caller says.
        unsafe { core::ptr::copy_nonoverlapping(data, buffer, count) };
    }
    count
}

impl<const A: usize> Mailbox<A> {
    pub const fn new() -> Self {
        Self {
            senders: KCell::new(WaitList::new()),
            receivers: KCell::new(WaitList::new()),
            waiting: KCell::new(Waiting {
                messages: [None; A],
                next_order: 0,
            }),
        }
    }

    /// The most urgent receiver waiting that this message suits, taken off its list and held.
    fn claim_receiver(
        &'static self,
        guard: &mut KernelGuard,
        target: Option<ThreadId>,
        sender: ThreadId,
    ) -> Option<(ThreadId, *mut RecvWait)> {
        let list = self.receivers.get(&mut guard.token) as *mut WaitList;
        let k = thread::kernel(guard);
        // SAFETY: from a live KCell, with the lock held.
        let mut cursor = k.first_waiter(unsafe { &*list });
        while let Some(receiver) = cursor {
            let wait = k.wait_data(receiver).ptr as *mut RecvWait;
            // SAFETY: a thread on this list left this, and stays blocked while it's on it.
            if suits(target, receiver, unsafe { (*wait).source }, sender) {
                // SAFETY: as above.
                k.hold_waiter(unsafe { &mut *list }, receiver);
                return Some((receiver, wait));
            }
            cursor = k.next_waiter(receiver);
        }
        None
    }

    /// Finds the next message for a receiver, as most urgent first. A blocked sender it takes is held.
    fn claim_message(&'static self, guard: &mut KernelGuard, me: ThreadId, source: Option<ThreadId>) -> Option<Taken> {
        let list = self.senders.get(&mut guard.token) as *mut WaitList;
        let k = thread::kernel(guard);
        // SAFETY: from a live KCell, with the lock held.
        let mut cursor = k.first_waiter(unsafe { &*list });
        let mut blocked = None;
        while let Some(sender) = cursor {
            let wait = k.wait_data(sender).ptr as *mut SendWait;
            // SAFETY: a thread on this list left this, and stays blocked while it's on it.
            if suits(unsafe { (*wait).target }, me, source, sender) {
                blocked = Some((sender, wait, k.priority_of(sender)));
                break;
            }
            cursor = k.next_waiter(sender);
        }
        let waiting = self.waiting.get(&mut guard.token);
        let best = waiting
            .messages
            .iter()
            .enumerate()
            .filter_map(|(index, m)| m.map(|m| (index, m)))
            .filter(|(_, m)| suits(m.target, me, source, m.sender))
            .min_by_key(|(_, m)| (m.priority, m.order));
        if let Some((index, message)) = best
            && blocked.is_none_or(|(_, _, priority)| message.priority < priority)
        {
            waiting.messages[index] = None;
            return Some(Taken {
                data: message.data.as_ptr(),
                envelope: Envelope {
                    size: message.data.len(),
                    info: message.info,
                    sender: message.sender,
                },
                origin: Origin::Async { done: message.done },
            });
        }
        let (sender, wait, _) = blocked?;
        let k = thread::kernel(guard);
        // SAFETY: as above.
        k.hold_waiter(unsafe { &mut *list }, sender);
        // SAFETY: as above.
        let (data, size, info) = unsafe { ((*wait).data, (*wait).size, (*wait).info) };
        Some(Taken {
            data,
            envelope: Envelope { size, info, sender },
            origin: Origin::Blocked { thread: sender, wait },
        })
    }

    /// Says a message has been dealt with, and lets its sender go.
    fn finish(origin: Origin, copied: usize, reply: u32, receiver: ThreadId) {
        match origin {
            Origin::Blocked { thread: sender, wait } => {
                let mut guard = KernelGuard::lock();
                // SAFETY: the sender's held, so its stack's still there and it isn't looking.
                unsafe {
                    (*wait).delivered = Some(Delivered {
                        size: copied,
                        info: reply,
                        receiver,
                    })
                };
                thread::kernel(&mut guard).release_held(sender);
                thread::reschedule_unless_isr();
            }
            Origin::Async { done } => {
                if let Some(done) = done {
                    done.give();
                }
            }
        }
    }

    /// Sends a message, and comes back when a receiver has it. A thread only hears from a `target` if
    /// it's asked for one, and a `target` of `None` is whoever's first.
    pub fn send(
        &'static self,
        info: u32,
        data: &[u8],
        target: Option<ThreadId>,
        timeout: Timeout,
    ) -> Result<Delivered, WaitError> {
        let mut guard = KernelGuard::lock();
        let me = thread::kernel(&mut guard).current();
        let mut wait = SendWait {
            data: data.as_ptr(),
            size: data.len(),
            info,
            target,
            delivered: None,
        };
        let Some((receiver, recv)) = self.claim_receiver(&mut guard, target, me) else {
            let data = WaitData {
                ptr: &raw mut wait as usize,
                ..WaitData::NONE
            };
            thread::wait_with(guard, &self.senders, timeout, data)?;
            // SAFETY: whoever ended the wait wrote this by its address.
            let delivered = unsafe { (&raw const wait.delivered).read_volatile() };
            return Ok(delivered.expect("a sender let go with nothing said"));
        };
        let envelope = Envelope {
            size: data.len(),
            info,
            sender: me,
        };
        // SAFETY: the receiver's held, so this is still there and it isn't looking.
        let recv_info = unsafe { (*recv).info };
        // SAFETY: as above.
        if unsafe { (*recv).deferred } {
            // Its copy comes later, and this thread has to stay here until then.
            // SAFETY: as above.
            unsafe {
                (*recv).taken = Some(Taken {
                    data: data.as_ptr(),
                    envelope,
                    origin: Origin::Blocked {
                        thread: me,
                        wait: &raw mut wait,
                    },
                })
            };
            thread::kernel(&mut guard).release_held(receiver);
            thread::block_held(&mut guard);
            drop(guard);
            // SAFETY: as above.
            let delivered = unsafe { (&raw const wait.delivered).read_volatile() };
            return Ok(delivered.expect("a sender let go with nothing said"));
        }
        drop(guard);
        // SAFETY: `data` is this caller's, and the receiver's held, with its buffer.
        let copied = unsafe { copy(data.as_ptr(), data.len(), (*recv).buffer, (*recv).capacity) };
        let mut guard = KernelGuard::lock();
        // SAFETY: as above.
        unsafe {
            (*recv).copied = copied;
            (*recv).taken = Some(Taken {
                data: data.as_ptr(),
                envelope,
                origin: Origin::Async { done: None },
            });
        }
        thread::kernel(&mut guard).release_held(receiver);
        thread::reschedule_unless_isr();
        drop(guard);
        Ok(Delivered {
            size: copied,
            info: recv_info,
            receiver,
        })
    }

    /// Sends a message and doesn't wait. `done` is given when a receiver has finished with it, which is when
    /// the data needn't stay as it is any more, though being `'static` it stays there regardless.
    pub fn send_async(
        &'static self,
        info: u32,
        data: &'static [u8],
        target: Option<ThreadId>,
        done: Option<&'static Semaphore>,
    ) -> Result<(), MailboxFull> {
        let mut guard = KernelGuard::lock();
        let k = thread::kernel(&mut guard);
        let me = k.current();
        let priority = k.priority_of(me);
        if let Some((receiver, recv)) = self.claim_receiver(&mut guard, target, me) {
            let envelope = Envelope {
                size: data.len(),
                info,
                sender: me,
            };
            // SAFETY: the receiver's held, so this is still there and it isn't looking.
            if unsafe { (*recv).deferred } {
                // SAFETY: as above.
                unsafe {
                    (*recv).taken = Some(Taken {
                        data: data.as_ptr(),
                        envelope,
                        origin: Origin::Async { done },
                    })
                };
            } else {
                drop(guard);
                // SAFETY: `data` is static, and the receiver's held, with its buffer.
                let copied = unsafe { copy(data.as_ptr(), data.len(), (*recv).buffer, (*recv).capacity) };
                guard = KernelGuard::lock();
                // SAFETY: as above.
                unsafe {
                    (*recv).copied = copied;
                    (*recv).taken = Some(Taken {
                        data: data.as_ptr(),
                        envelope,
                        origin: Origin::Async { done: None },
                    });
                }
                if let Some(done) = done {
                    done.give();
                }
            }
            thread::kernel(&mut guard).release_held(receiver);
            thread::reschedule_unless_isr();
            return Ok(());
        }
        let waiting = self.waiting.get(&mut guard.token);
        let order = waiting.next_order;
        let slot = waiting.messages.iter_mut().find(|m| m.is_none()).ok_or(MailboxFull)?;
        *slot = Some(AsyncMessage {
            data,
            info,
            target,
            sender: me,
            priority,
            order,
            done,
        });
        waiting.next_order = order.wrapping_add(1);
        Ok(())
    }

    /// Gets a message into `buffer`, waiting up to `timeout` for one to come from `source`, or anyone with
    /// `None`. What doesn't fit is lost, and the envelope says how long it was. `info` goes to the sender.
    pub fn recv(
        &'static self,
        source: Option<ThreadId>,
        buffer: &mut [u8],
        info: u32,
        timeout: Timeout,
    ) -> Result<Received, WaitError> {
        let mut guard = KernelGuard::lock();
        let me = thread::kernel(&mut guard).current();
        if let Some(taken) = self.claim_message(&mut guard, me, source) {
            drop(guard);
            // SAFETY: the data's the sender's, and it's held, or it's static. The buffer's this caller's.
            let copied = unsafe { copy(taken.data, taken.envelope.size, buffer.as_mut_ptr(), buffer.len()) };
            Self::finish(taken.origin, copied, info, me);
            return Ok(Received {
                copied,
                envelope: taken.envelope,
            });
        }
        let mut wait = RecvWait {
            buffer: buffer.as_mut_ptr(),
            capacity: buffer.len(),
            info,
            source,
            deferred: false,
            taken: None,
            copied: 0,
        };
        let data = WaitData {
            ptr: &raw mut wait as usize,
            ..WaitData::NONE
        };
        thread::wait_with(guard, &self.receivers, timeout, data)?;
        // SAFETY: whoever ended the wait wrote this by its address.
        let taken = unsafe { (&raw const wait.taken).read_volatile() }.expect("a receiver let go with nothing");
        // SAFETY: as above.
        let copied = unsafe { (&raw const wait.copied).read_volatile() };
        Ok(Received {
            copied,
            envelope: taken.envelope,
        })
    }

    /// Gets a message's envelope only, so as to find out how long it is first, as `k_mbox_get` with no
    /// buffer. A sender that's waiting goes on waiting until the [`Pending`] is read or dropped.
    pub fn recv_deferred(
        &'static self,
        source: Option<ThreadId>,
        info: u32,
        timeout: Timeout,
    ) -> Result<Pending, WaitError> {
        let mut guard = KernelGuard::lock();
        let me = thread::kernel(&mut guard).current();
        if let Some(taken) = self.claim_message(&mut guard, me, source) {
            return Ok(Pending {
                taken,
                reply: info,
                receiver: me,
            });
        }
        let mut wait = RecvWait {
            buffer: core::ptr::null_mut(),
            capacity: 0,
            info,
            source,
            deferred: true,
            taken: None,
            copied: 0,
        };
        let data = WaitData {
            ptr: &raw mut wait as usize,
            ..WaitData::NONE
        };
        thread::wait_with(guard, &self.receivers, timeout, data)?;
        // SAFETY: whoever ended the wait wrote this by its address.
        let taken = unsafe { (&raw const wait.taken).read_volatile() }.expect("a receiver let go with nothing");
        Ok(Pending {
            taken,
            reply: info,
            receiver: me,
        })
    }

    /// How many async messages nobody's taken yet.
    pub fn async_waiting(&'static self) -> usize {
        let mut guard = KernelGuard::lock();
        self.waiting.get(&mut guard.token).messages.iter().flatten().count()
    }
}

impl<const A: usize> Default for Mailbox<A> {
    fn default() -> Self {
        Self::new()
    }
}

/// A message that's been received but not read. Its sender's still waiting, if it's the waiting kind, so
/// don't hold on to this. Dropping it throws the message away, and the sender is told 0 bytes went.
pub struct Pending {
    taken: Taken,
    reply: u32,
    receiver: ThreadId,
}

impl Pending {
    pub fn envelope(&self) -> Envelope {
        self.taken.envelope
    }

    /// Reads what fits into `buffer`, which ends the exchange, and says how much that was.
    pub fn read(self, buffer: &mut [u8]) -> usize {
        // SAFETY: the data's the sender's, and it's held, or it's static. The buffer's this caller's.
        let copied = unsafe {
            copy(
                self.taken.data,
                self.taken.envelope.size,
                buffer.as_mut_ptr(),
                buffer.len(),
            )
        };
        let this = core::mem::ManuallyDrop::new(self);
        Mailbox::<0>::finish(this.taken.origin, copied, this.reply, this.receiver);
        copied
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        Mailbox::<0>::finish(self.taken.origin, 0, self.reply, self.receiver);
    }
}
