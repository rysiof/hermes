//! RTIO: I/O as queues of requests and of their results, after Zephyr's `subsys/rtio`, with every
//! decision here and none of the waiting.
//!
//! A request is an [`Sqe`]: an operation on an iodev, such as a read, a write or a transceive, or one
//! the executor does itself, a callback, a delay or nothing. Requests are prepared, then submitted
//! together. Each produces one [`Cqe`] when it's finished, unless it asked not to, saying how it went.
//! Between the two, [`Rtio`] is the executor: it says what's to start next, as [`Start`]s, and is told
//! when each has finished, by [`Rtio::complete`].
//!
//! - **Chains.** A request marked [`Flags::CHAINED`] holds back the one after it until it's done, and
//!   if it fails, or is cancelled, everything behind it in the chain is finished as
//!   [`RtioError::Canceled`] without being started.
//! - **Transactions.** Requests joined by [`Flags::TRANSACTION`] go to their iodev as one unit, such as
//!   the messages of one I2C transfer, or what's done with a chip held selected. Each still gets a
//!   result. If the unit fails, the first gets the error and the rest `Canceled`.
//! - **Iodevs.** Each one is given one unit at a time, from each context: the most urgent of those
//!   ready by [`Sqe::priority`], and in the order they were submitted among equals.
//! - **Pooled reads.** [`Op::ReadPool`] doesn't come with a buffer. It's given a run of the context's
//!   pool when it starts, which the [`Cqe`] then holds until it's [`Rtio::release`]d.
//! - **Multishot.** A pooled read marked [`Flags::MULTISHOT`] starts again each time it finishes, with a
//!   new buffer, until it fails or is cancelled. That's how a sensor streams: see below.
//! - **Cancelling** is by [`Handle`], which knows its slot's generation, so a handle to something that's
//!   finished and whose slot was reused refers to nothing. What hasn't started never will; what has is
//!   told, through [`Rtio::is_canceled`], and may finish early.
//!
//! **Buffers move.** An operation owns what it reads into and writes from, of the kernel's types in
//! [`Payload`], and its completion hands them back. While an iodev works on it, it holds them, through
//! [`Rtio::take_op`] and [`Rtio::restore_op`].
//!
//! **For a sensor or anything else that streams.** An iodev of a sensor's FIFO takes [`Start::Iodev`]
//! with a multishot pooled read at its head. It asks [`Rtio::pool_grant`] where to put what it reads,
//! says how much it filled with [`Rtio::set_filled`] and finishes with [`Rtio::complete`], from an
//! interrupt if it likes. The executor queues the next round itself. A reader takes [`Cqe`]s, each
//! with a [`PoolBuf`] to decode and release. When the pool runs out, the read fails with
//! [`RtioError::NoMemory`] and stops, as Zephyr's does, rather than dropping data unseen.

pub mod pool;

pub use pool::{Pool, PoolBuf};

/// What an operation's buffers and callbacks are. The kernel's are `'static` slices and plain
/// functions; tests use owned buffers.
pub trait Payload {
    /// What a write sends from.
    type Tx;
    /// What a read fills.
    type Rx;
    /// What a callback operation calls.
    type Callback: Copy;
}

/// Why an operation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RtioError {
    /// It was cancelled, or something before it in its chain or transaction failed.
    Canceled,
    /// A pooled read found too little of the pool free.
    NoMemory,
    /// The iodev can't do that operation, or the request made no sense.
    Invalid,
    /// The iodev said it took too long.
    Timeout,
    /// What the device said went wrong, in the iodev's own numbering.
    Io(i32),
}

/// What finished well says how many bytes it moved, or 0 if that's not something it does.
pub type RtioResult = Result<usize, RtioError>;

/// An iodev, as its context numbers it: less than 32.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub struct IodevId(pub u8);

/// Up to seven bytes that go in the request itself, for a register address or a command.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tiny {
    bytes: [u8; Tiny::CAPACITY],
    len: u8,
}

impl Tiny {
    pub const CAPACITY: usize = 7;

    pub fn new(data: &[u8]) -> Option<Self> {
        if data.len() > Self::CAPACITY {
            return None;
        }
        let mut bytes = [0; Self::CAPACITY];
        bytes[..data.len()].copy_from_slice(data);
        Some(Self {
            bytes,
            len: data.len() as u8,
        })
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// What a request does, after Zephyr's `RTIO_OP_*`.
pub enum Op<P: Payload> {
    /// Nothing. With no iodev it finishes at once; with one, the iodev sees it.
    Nop,
    Read(P::Rx),
    /// A read into the context's pool, of at most `max` bytes and at least `min`.
    ReadPool {
        min: usize,
        max: usize,
    },
    Write(P::Tx),
    TinyWrite(Tiny),
    /// Both at once, as SPI does.
    Transceive {
        tx: P::Tx,
        rx: P::Rx,
    },
    /// Called by whoever runs the executor, with how what came before it went.
    Callback {
        call: P::Callback,
        arg: usize,
    },
    /// Finishes after this many ticks.
    Delay {
        ticks: u64,
    },
}

impl<P: Payload> Op<P> {
    fn is_executor_only(&self) -> bool {
        matches!(self, Op::Callback { .. } | Op::Delay { .. })
    }
}

/// A request's flags, after Zephyr's `RTIO_SQE_*`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Flags(u8);

impl Flags {
    /// The next request waits for this one, and fails if it does.
    pub const CHAINED: Flags = Flags(1 << 0);
    /// The next request is in the same unit as this one.
    pub const TRANSACTION: Flags = Flags(1 << 1);
    /// Starts again when it finishes, until it fails or is cancelled. Pooled reads only.
    pub const MULTISHOT: Flags = Flags(1 << 2);
    /// Produces no completion, however it ends.
    pub const NO_RESPONSE: Flags = Flags(1 << 3);

    pub const fn empty() -> Self {
        Flags(0)
    }

    pub const fn contains(self, other: Flags) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn union(self, other: Flags) -> Self {
        Flags(self.0 | other.0)
    }
}

/// How urgent a request is, from 0 to 255, as Zephyr's `RTIO_PRIO_*`.
pub const PRIO_LOW: u8 = 0;
pub const PRIO_NORM: u8 = 127;
pub const PRIO_HIGH: u8 = 255;

/// A submission queue entry.
pub struct Sqe<P: Payload> {
    pub op: Op<P>,
    /// `None` for what the executor does itself.
    pub iodev: Option<IodevId>,
    pub priority: u8,
    pub flags: Flags,
    /// Handed back in the completion, for the caller to know which it is.
    pub userdata: usize,
}

impl<P: Payload> Sqe<P> {
    pub fn new(iodev: Option<IodevId>, op: Op<P>) -> Self {
        Self {
            op,
            iodev,
            priority: PRIO_NORM,
            flags: Flags::empty(),
            userdata: 0,
        }
    }

    pub fn nop() -> Self {
        Self::new(None, Op::Nop)
    }

    pub fn read(iodev: IodevId, buf: P::Rx) -> Self {
        Self::new(Some(iodev), Op::Read(buf))
    }

    pub fn read_pool(iodev: IodevId, min: usize, max: usize) -> Self {
        Self::new(Some(iodev), Op::ReadPool { min, max })
    }

    /// A pooled read that goes on until cancelled.
    pub fn read_multishot(iodev: IodevId, min: usize, max: usize) -> Self {
        Self::read_pool(iodev, min, max).with_flags(Flags::MULTISHOT)
    }

    pub fn write(iodev: IodevId, buf: P::Tx) -> Self {
        Self::new(Some(iodev), Op::Write(buf))
    }

    /// `None` if there's more than [`Tiny::CAPACITY`].
    pub fn tiny_write(iodev: IodevId, data: &[u8]) -> Option<Self> {
        Some(Self::new(Some(iodev), Op::TinyWrite(Tiny::new(data)?)))
    }

    pub fn transceive(iodev: IodevId, tx: P::Tx, rx: P::Rx) -> Self {
        Self::new(Some(iodev), Op::Transceive { tx, rx })
    }

    pub fn callback(call: P::Callback, arg: usize) -> Self {
        Self::new(None, Op::Callback { call, arg })
    }

    pub fn delay(ticks: u64) -> Self {
        Self::new(None, Op::Delay { ticks })
    }

    pub fn with_flags(mut self, flags: Flags) -> Self {
        self.flags = self.flags.union(flags);
        self
    }

    pub fn chained(self) -> Self {
        self.with_flags(Flags::CHAINED)
    }

    pub fn transaction(self) -> Self {
        self.with_flags(Flags::TRANSACTION)
    }

    pub fn no_response(self) -> Self {
        self.with_flags(Flags::NO_RESPONSE)
    }

    pub fn priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    pub fn userdata(mut self, userdata: usize) -> Self {
        self.userdata = userdata;
        self
    }
}

/// What a completion gives back.
pub enum CqeBuf<P: Payload> {
    None,
    Tx(P::Tx),
    Rx(P::Rx),
    Both { tx: P::Tx, rx: P::Rx },
    /// A pooled read's, to be [`Rtio::release`]d.
    Pool(PoolBuf),
}

/// A completion queue entry.
pub struct Cqe<P: Payload> {
    pub result: RtioResult,
    pub userdata: usize,
    pub buf: CqeBuf<P>,
}

/// One request, by its slot and that slot's use of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Handle {
    index: u16,
    generation: u16,
}

/// What the executor wants started.
pub enum Start<P: Payload> {
    /// A unit for an iodev, from its first request, with the rest by [`Rtio::txn_next`]. It's finished
    /// by [`Rtio::complete`] with this handle.
    Iodev { iodev: IodevId, head: Handle },
    /// A function to call, with how the request before it in its chain went, and then to complete.
    Callback {
        handle: Handle,
        call: P::Callback,
        arg: usize,
        last: RtioResult,
    },
    /// A request to complete once this many ticks have gone.
    Delay { handle: Handle, ticks: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Prepared, and not yet submitted.
    Prepared,
    /// Submitted, behind something earlier in its chain.
    Waiting,
    Ready,
    Running,
}

struct Slot<P: Payload> {
    /// `None` while an iodev has it.
    op: Option<Op<P>>,
    iodev: Option<IodevId>,
    priority: u8,
    flags: Flags,
    userdata: usize,
    state: State,
    canceled: bool,
    /// The first of its unit, which is itself for most.
    head: u16,
    /// The next in its unit.
    txn_next: Option<u16>,
    /// On a unit's first: the first of the next unit in its chain.
    chain_next: Option<u16>,
    /// On a unit's first: when it became ready, for first come first served among equals.
    ready_at: u32,
    /// On a unit's first: how the unit before it in its chain went, for a callback.
    last: RtioResult,
    /// A pooled read's, once it's started.
    grant: Option<PoolBuf>,
}

/// What [`Rtio`] has counted.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RtioStats {
    pub submitted: u32,
    pub completed: u32,
    /// Completions that found the queue full, and were dropped, with their buffers given back.
    pub overflowed: u32,
}

/// A context: `N` requests at once, `C` completions waiting, and a pool tracked in `W` words.
pub struct Rtio<P: Payload, const N: usize, const C: usize, const W: usize = 0> {
    slots: [Option<Slot<P>>; N],
    generations: [u16; N],
    /// Prepared and not submitted, in order.
    prepared: [u16; N],
    prepared_len: usize,
    /// Iodevs with a unit from this context, by bit.
    busy: u32,
    ready_count: u32,
    cq: [Option<Cqe<P>>; C],
    cq_head: usize,
    cq_len: usize,
    pool: Option<Pool<W>>,
    stats: RtioStats,
}

impl<P: Payload, const N: usize, const C: usize, const W: usize> Default for Rtio<P, N, C, W> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: Payload, const N: usize, const C: usize, const W: usize> Rtio<P, N, C, W> {
    /// With no pool, so pooled reads are refused.
    pub const fn new() -> Self {
        assert!(N <= u16::MAX as usize, "slots are numbered by u16");
        Self {
            slots: [const { None }; N],
            generations: [0; N],
            prepared: [0; N],
            prepared_len: 0,
            busy: 0,
            ready_count: 0,
            cq: [const { None }; C],
            cq_head: 0,
            cq_len: 0,
            pool: None,
            stats: RtioStats {
                submitted: 0,
                completed: 0,
                overflowed: 0,
            },
        }
    }

    /// With a pool of `blocks` blocks of `block_size` bytes each.
    pub const fn with_pool(block_size: usize, blocks: usize) -> Self {
        let mut rtio = Self::new();
        rtio.pool = Some(Pool::new(block_size, blocks));
        rtio
    }

    pub fn pool(&self) -> Option<&Pool<W>> {
        self.pool.as_ref()
    }

    pub fn stats(&self) -> RtioStats {
        self.stats
    }

    /// Requests in any state, which is slots in use.
    pub fn in_use(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }

    /// Completions waiting to be consumed.
    pub fn cq_len(&self) -> usize {
        self.cq_len
    }

    fn handle_of(&self, index: u16) -> Handle {
        Handle {
            index,
            generation: self.generations[usize::from(index)],
        }
    }

    fn live(&self, handle: Handle) -> Option<&Slot<P>> {
        let index = usize::from(handle.index);
        if index >= N || self.generations[index] != handle.generation {
            return None;
        }
        self.slots[index].as_ref()
    }

    fn slot(&mut self, index: u16) -> &mut Slot<P> {
        self.slots[usize::from(index)]
            .as_mut()
            .expect("a link to a slot that's in use")
    }

    fn free(&mut self, index: u16) -> Slot<P> {
        let slot = self.slots[usize::from(index)].take().expect("freeing a slot in use");
        let generation = &mut self.generations[usize::from(index)];
        *generation = generation.wrapping_add(1);
        slot
    }

    /// Takes a slot for `sqe`, to go with the next [`Rtio::submit`]. `NoMemory` if they're all in use.
    pub fn prepare(&mut self, sqe: Sqe<P>) -> Result<Handle, RtioError> {
        let index = self.slots.iter().position(Option::is_none).ok_or(RtioError::NoMemory)? as u16;
        self.slots[usize::from(index)] = Some(Slot {
            op: Some(sqe.op),
            iodev: sqe.iodev,
            priority: sqe.priority,
            flags: sqe.flags,
            userdata: sqe.userdata,
            state: State::Prepared,
            canceled: false,
            head: index,
            txn_next: None,
            chain_next: None,
            ready_at: 0,
            last: Ok(0),
            grant: None,
        });
        self.prepared[self.prepared_len] = index;
        self.prepared_len += 1;
        Ok(self.handle_of(index))
    }

    /// Forgets everything prepared and not submitted, as Zephyr's `rtio_sqe_drop_all`, giving back
    /// how many there were.
    pub fn drop_prepared(&mut self) -> usize {
        let count = self.prepared_len;
        for at in 0..count {
            self.free(self.prepared[at]);
        }
        self.prepared_len = 0;
        count
    }

    /// Whether what's prepared makes sense, as the units and chains it'll form.
    fn check_prepared(&self) -> Result<(), RtioError> {
        let mut unit_iodev: Option<Option<IodevId>> = None;
        for at in 0..self.prepared_len {
            let slot = self.slots[usize::from(self.prepared[at])].as_ref().expect("prepared");
            let op = slot.op.as_ref().expect("not yet started");
            let flags = slot.flags;
            let last = at + 1 == self.prepared_len;
            let joins_next = flags.contains(Flags::TRANSACTION);
            let in_unit = unit_iodev.is_some() || joins_next;
            if (joins_next || flags.contains(Flags::CHAINED)) && last {
                return Err(RtioError::Invalid);
            }
            if joins_next && flags.contains(Flags::CHAINED) {
                return Err(RtioError::Invalid);
            }
            if op.is_executor_only() && (slot.iodev.is_some() || in_unit) {
                return Err(RtioError::Invalid);
            }
            if let Some(iodev) = slot.iodev
                && iodev.0 >= 32
            {
                return Err(RtioError::Invalid);
            }
            if let Op::ReadPool { min, max } = *op
                && (self.pool.is_none() || max == 0 || min > max)
            {
                return Err(RtioError::Invalid);
            }
            if flags.contains(Flags::MULTISHOT)
                && (!matches!(op, Op::ReadPool { .. })
                    || flags.contains(Flags::CHAINED)
                    || in_unit)
            {
                return Err(RtioError::Invalid);
            }
            if in_unit {
                if slot.iodev.is_none() || unit_iodev.is_some_and(|iodev| iodev != slot.iodev) {
                    return Err(RtioError::Invalid);
                }
                unit_iodev = if joins_next { Some(slot.iodev) } else { None };
            }
        }
        Ok(())
    }

    /// Hands everything prepared to the executor, as Zephyr's `rtio_submit` without the waiting,
    /// which is the kernel's, and says how many requests that was. If they don't make sense together,
    /// `Invalid`, and nothing's submitted: they're still prepared, to be dropped.
    pub fn submit(&mut self) -> Result<usize, RtioError> {
        self.check_prepared()?;
        let count = self.prepared_len;
        // The unit being built, by its first, and the last of it so far; and the unit before it in its
        // chain, by its first.
        let mut head: Option<u16> = None;
        let mut tail: u16 = 0;
        let mut chained_from: Option<u16> = None;
        for at in 0..count {
            let index = self.prepared[at];
            match head {
                Some(first) => {
                    self.slot(tail).txn_next = Some(index);
                    self.slot(index).head = first;
                }
                None => {
                    head = Some(index);
                    if let Some(before) = chained_from {
                        self.slot(before).chain_next = Some(index);
                    }
                }
            }
            tail = index;
            let flags = self.slot(index).flags;
            if !flags.contains(Flags::TRANSACTION) {
                let first = head.take().expect("a unit being built");
                let state = if chained_from.is_some() {
                    State::Waiting
                } else {
                    State::Ready
                };
                self.set_unit_state(first, state);
                if state == State::Ready {
                    self.mark_ready(first);
                }
                chained_from = flags.contains(Flags::CHAINED).then_some(first);
            }
        }
        self.prepared_len = 0;
        self.stats.submitted = self.stats.submitted.wrapping_add(count as u32);
        Ok(count)
    }

    fn set_unit_state(&mut self, head: u16, state: State) {
        let mut at = Some(head);
        while let Some(index) = at {
            let slot = self.slot(index);
            slot.state = state;
            at = slot.txn_next;
        }
    }

    fn mark_ready(&mut self, head: u16) {
        self.ready_count = self.ready_count.wrapping_add(1);
        let order = self.ready_count;
        let slot = self.slot(head);
        slot.state = State::Ready;
        slot.ready_at = order;
    }

    fn unit_canceled(&self, head: u16) -> bool {
        let mut at = Some(head);
        while let Some(index) = at {
            let slot = self.slots[usize::from(index)].as_ref().expect("in a unit");
            if slot.canceled {
                return true;
            }
            at = slot.txn_next;
        }
        false
    }

    /// The ready unit to go next: one that's been cancelled, whatever its iodev's doing, or the most
    /// urgent whose iodev is free, first come first served.
    fn pick(&self) -> Option<u16> {
        let mut best: Option<(bool, u8, u32, u16)> = None;
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(slot) = slot else { continue };
            if slot.state != State::Ready || usize::from(slot.head) != index {
                continue;
            }
            let index = index as u16;
            let canceled = self.unit_canceled(index);
            let free = slot.iodev.is_none_or(|iodev| self.busy & (1 << iodev.0) == 0);
            if !canceled && !free {
                continue;
            }
            // Cancelled first, then the most urgent, then the earliest.
            let key = (canceled, slot.priority, u32::MAX - slot.ready_at, index);
            let better = match best {
                None => true,
                Some((c, p, r, _)) => (key.0, key.1, key.2) > (c, p, r),
            };
            if better {
                best = Some(key);
            }
        }
        best.map(|(_, _, _, index)| index)
    }

    /// What's to be started next, if anything is. Whatever needs no one else, such as a `Nop` with no
    /// iodev, or something cancelled, finishes on the way.
    pub fn next_start(&mut self) -> Option<Start<P>> {
        loop {
            let head = self.pick()?;
            self.set_unit_state(head, State::Running);
            if self.unit_canceled(head) {
                self.finish(head, Err(RtioError::Canceled));
                continue;
            }
            let handle = self.handle_of(head);
            let slot = self.slot(head);
            let last = slot.last;
            match (slot.iodev, slot.op.as_ref().expect("not yet started")) {
                (None, Op::Nop) => {
                    self.finish(head, Ok(0));
                    continue;
                }
                (None, &Op::Callback { call, arg }) => {
                    return Some(Start::Callback {
                        handle,
                        call,
                        arg,
                        last,
                    });
                }
                (None, &Op::Delay { ticks }) => return Some(Start::Delay { handle, ticks }),
                (None, _) => {
                    self.finish(head, Err(RtioError::Invalid));
                    continue;
                }
                (Some(iodev), _) => {
                    if !self.grant_unit(head) {
                        self.finish(head, Err(RtioError::NoMemory));
                        continue;
                    }
                    self.busy |= 1 << iodev.0;
                    return Some(Start::Iodev { iodev, head: handle });
                }
            }
        }
    }

    /// Gives each pooled read in a unit its memory, or none of them any.
    fn grant_unit(&mut self, head: u16) -> bool {
        let mut at = Some(head);
        while let Some(index) = at {
            let slot = self.slots[usize::from(index)].as_mut().expect("in a unit");
            at = slot.txn_next;
            if let Some(Op::ReadPool { min, max }) = slot.op {
                let pool = self.pool.as_mut().expect("checked at submission");
                match pool.grant(min, max) {
                    Some(grant) => slot.grant = Some(grant),
                    None => {
                        self.release_unit_grants(head);
                        return false;
                    }
                }
            }
        }
        true
    }

    fn release_unit_grants(&mut self, head: u16) {
        let mut at = Some(head);
        while let Some(index) = at {
            let slot = self.slots[usize::from(index)].as_mut().expect("in a unit");
            at = slot.txn_next;
            if let Some(grant) = slot.grant.take() {
                self.pool.as_mut().expect("it has one").release(grant);
            }
        }
    }

    fn running(&self, handle: Handle) -> Option<&Slot<P>> {
        self.live(handle).filter(|slot| slot.state == State::Running)
    }

    /// The next request of a started unit.
    pub fn txn_next(&self, handle: Handle) -> Option<Handle> {
        let next = self.running(handle)?.txn_next?;
        Some(self.handle_of(next))
    }

    /// Lends a started request's operation, buffers and all, to whoever's doing it.
    /// A pooled read has no buffers to lend, so it keeps its own, for its next round if it's multishot.
    pub fn take_op(&mut self, handle: Handle) -> Option<Op<P>> {
        self.running(handle)?;
        let slot = self.slot(handle.index);
        if let Some(Op::ReadPool { min, max }) = slot.op {
            return Some(Op::ReadPool { min, max });
        }
        slot.op.take()
    }

    /// Gives an operation back, for its buffers to go in its completion. One not given back has none.
    pub fn restore_op(&mut self, handle: Handle, op: Op<P>) {
        if self.running(handle).is_some() {
            self.slot(handle.index).op = Some(op);
        }
    }

    /// Where a started pooled read is to put what it reads: an offset into the pool's memory, and a length.
    pub fn pool_grant(&self, handle: Handle) -> Option<(usize, usize)> {
        let grant = self.running(handle)?.grant.as_ref()?;
        Some(self.pool.as_ref()?.range(grant))
    }

    /// How much of a pooled read's memory it filled. Without this it's all of it.
    pub fn set_filled(&mut self, handle: Handle, len: usize) {
        if self.running(handle).is_some()
            && let Some(grant) = self.slot(handle.index).grant.as_mut()
        {
            grant.set_len(len);
        }
    }

    /// The iodev a request's unit is running on, and the unit's first, so that whoever cancels it can
    /// tell the iodev.
    pub fn running_on(&self, handle: Handle) -> Option<(IodevId, Handle)> {
        let slot = self.running(handle)?;
        let head = self.slots[usize::from(slot.head)].as_ref()?;
        Some((head.iodev?, self.handle_of(slot.head)))
    }

    /// Whether a request has been cancelled, for an iodev to stop early if it can.
    pub fn is_canceled(&self, handle: Handle) -> bool {
        self.live(handle).is_some_and(|slot| slot.canceled)
    }

    /// Asks for a request not to happen, or to stop. A unit is one thing, so cancelling any of it
    /// cancels it all; anything chained after it fails with it. `Invalid` if the handle's to
    /// something that's finished.
    pub fn cancel(&mut self, handle: Handle) -> Result<(), RtioError> {
        let head = self.live(handle).ok_or(RtioError::Invalid)?.head;
        self.slot(handle.index).canceled = true;
        self.slot(head).canceled = true;
        Ok(())
    }

    /// Says a started unit, callback or delay has finished, by the handle [`Start`] gave. `Invalid` if
    /// that's not something running.
    pub fn complete(&mut self, head: Handle, result: RtioResult) -> Result<(), RtioError> {
        let slot = self.running(head).ok_or(RtioError::Invalid)?;
        if slot.head != head.index {
            return Err(RtioError::Invalid);
        }
        if let Some(iodev) = slot.iodev {
            self.busy &= !(1 << iodev.0);
        }
        self.finish(head.index, result);
        Ok(())
    }

    fn push_cqe(&mut self, flags: Flags, cqe: Cqe<P>) {
        self.stats.completed = self.stats.completed.wrapping_add(1);
        if flags.contains(Flags::NO_RESPONSE) || self.cq_len == C {
            if !flags.contains(Flags::NO_RESPONSE) {
                self.stats.overflowed = self.stats.overflowed.wrapping_add(1);
            }
            if let CqeBuf::Pool(grant) = cqe.buf {
                self.pool.as_mut().expect("it has one").release(grant);
            }
            return;
        }
        self.cq[(self.cq_head + self.cq_len) % C] = Some(cqe);
        self.cq_len += 1;
    }

    /// The buffers a finished request gives back.
    fn buffers(&mut self, index: u16, ok: bool) -> CqeBuf<P> {
        let slot = self.slot(index);
        let grant = slot.grant.take();
        let buf = match slot.op.take() {
            Some(Op::Read(rx)) => CqeBuf::Rx(rx),
            Some(Op::Write(tx)) => CqeBuf::Tx(tx),
            Some(Op::Transceive { tx, rx }) => CqeBuf::Both { tx, rx },
            _ => CqeBuf::None,
        };
        match grant {
            Some(grant) if ok => CqeBuf::Pool(grant),
            Some(grant) => {
                self.pool.as_mut().expect("it has one").release(grant);
                buf
            }
            None => buf,
        }
    }

    /// Ends a unit that's running: completions for each of it, and what that means for its chain.
    fn finish(&mut self, head: u16, result: RtioResult) {
        let slot = self.slot(head);
        let canceled = slot.canceled;
        if slot.flags.contains(Flags::MULTISHOT) {
            self.finish_multishot(head, result, canceled);
            return;
        }
        let chain_next = slot.chain_next;
        self.complete_unit(head, result);
        let Some(next) = chain_next else { return };
        if result.is_ok() && !canceled {
            self.slot(next).last = result;
            self.mark_ready(next);
        } else {
            self.fail_chain(next);
        }
    }

    /// One completion for each of a unit, freeing it. A failure goes to the first, and the rest are
    /// cancelled with it.
    fn complete_unit(&mut self, head: u16, result: RtioResult) {
        let mut at = Some(head);
        let mut result = result;
        while let Some(index) = at {
            let ok = result.is_ok();
            let buf = self.buffers(index, ok);
            let slot = self.free(index);
            at = slot.txn_next;
            self.push_cqe(
                slot.flags,
                Cqe {
                    result,
                    userdata: slot.userdata,
                    buf,
                },
            );
            if !ok {
                result = Err(RtioError::Canceled);
            }
        }
    }

    /// Everything from `head` to the end of its chain, which can never start now.
    fn fail_chain(&mut self, head: u16) {
        let mut at = Some(head);
        while let Some(unit) = at {
            at = self.slot(unit).chain_next;
            self.complete_unit(unit, Err(RtioError::Canceled));
        }
    }

    fn finish_multishot(&mut self, index: u16, result: RtioResult, canceled: bool) {
        let slot = self.slot(index);
        let flags = slot.flags;
        let userdata = slot.userdata;
        let grant = slot.grant.take();
        if canceled || result.is_err() {
            // As Zephyr does: stopping is said with the error that stopped it, or as cancelled.
            if let Some(grant) = grant {
                self.pool.as_mut().expect("it has one").release(grant);
            }
            self.free(index);
            let result = if result.is_ok() {
                Err(RtioError::Canceled)
            } else {
                result
            };
            self.push_cqe(
                flags,
                Cqe {
                    result,
                    userdata,
                    buf: CqeBuf::None,
                },
            );
            return;
        }
        let buf = grant.map_or(CqeBuf::None, CqeBuf::Pool);
        self.push_cqe(flags, Cqe { result, userdata, buf });
        // Round again, with a new buffer when it starts. Its generation stays, so that the handle
        // the caller has still cancels it.
        self.mark_ready(index);
    }

    /// The oldest completion.
    pub fn consume(&mut self) -> Option<Cqe<P>> {
        if self.cq_len == 0 {
            return None;
        }
        let cqe = self.cq[self.cq_head].take();
        self.cq_head = (self.cq_head + 1) % C;
        self.cq_len -= 1;
        cqe
    }

    /// Gives a pooled read's memory back to the pool.
    pub fn release(&mut self, buf: PoolBuf) {
        if let Some(pool) = self.pool.as_mut() {
            pool.release(buf);
        }
    }

    /// Where a pooled read's bytes are in the pool's memory: an offset, and how many.
    pub fn pool_range(&self, buf: &PoolBuf) -> Option<(usize, usize)> {
        Some(self.pool.as_ref()?.range(buf))
    }

    /// The capacity of a pooled read's run of blocks, which can be more than it holds.
    pub fn pool_capacity(&self, buf: &PoolBuf) -> usize {
        self.pool.as_ref().map_or(0, |pool| buf.capacity(pool.block_size()))
    }
}

#[cfg(test)]
mod tests;
