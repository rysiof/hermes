//! RTIO: queues of I/O requests and of their completions, after Zephyr's `subsys/rtio`.
//!
//! ```ignore
//! hermes::rtio_define!(R, sqes = 8, cqes = 8, pool = 16 * 32);
//! static SENSOR: hermes::rtio::I2cIodev = hermes::rtio::I2cIodev::new("i2c0", 0x48);
//! static mut VALUE: [u8; 2] = [0; 2];
//!
//! R.prepare(Sqe::tiny_write(&SENSOR, &[0x00]).unwrap().transaction())?;
//! R.prepare(Sqe::read(&SENSOR, value).userdata(1))?;
//! R.submit(2, Timeout::Forever)?;
//! while let Some(cqe) = R.consume() { /* cqe.result, cqe.userdata, cqe.buf */ }
//! ```
//!
//! All the rules, of chains, transactions, priorities, pooled and multishot reads and cancelling, are
//! `hermes_kcore::rtio`'s, tested on the host. What's here holds a context's state behind the kernel
//! lock, starts what it says to start, waits for completions, and owns the memory of a pool.
//!
//! **Iodevs.** An [`Iodev`] is given a unit to start by `submit`, which mustn't block, and finishes it
//! by [`Context::complete`], then or later, from a thread or a handler. Those here: [`I2cIodev`] and
//! [`SpiIodev`], which with `CONFIG_RTIO_WORKQ` run each unit on the RTIO worker thread, as the drivers
//! under them block; and with `CONFIG_UART_ASYNC_API` [`crate::rtio_uart_iodev!`], which doesn't, as the
//! asynchronous UART tells it from its handler.
//!
//! **For streaming, as sensors do.** A driver of a sensor's FIFO can be an `Iodev` that takes a
//! multishot pooled read, `Sqe::read_multishot(&IODEV, min, max)`: in `submit`, it asks
//! [`Context::pool_buf`] for where to put what it reads, starts the hardware, and from the interrupt
//! that says it's done, calls [`Context::set_filled`] and [`Context::complete`]. The executor starts
//! the next round itself, with a new buffer. The reader takes each [`Cqe`] with
//! [`Rtio::consume_block`], whose [`CqeBuf::Pool`] derefs to the bytes and gives them back to the pool
//! when it's dropped. `Rtio::cancel` with the handle `prepare` gave stops the stream. Running out of
//! pool fails the read with [`RtioError::NoMemory`] and ends it, as in Zephyr: a reader that falls
//! behind sees that, rather than data quietly dropped.
//!
//! **Where code runs.** Starting and completing go through one loop per context, run by whoever
//! submitted or completed something, which may be a handler: so an iodev's `submit` and a callback
//! operation can run in a handler. A callback operation's function mustn't block either.

#[cfg(CONFIG_UART_ASYNC_API)]
mod uart;
#[cfg(CONFIG_RTIO_WORKQ)]
mod workq;

#[cfg(CONFIG_UART_ASYNC_API)]
pub use uart::{Direction, UartIodev};
#[cfg(CONFIG_RTIO_WORKQ)]
pub use workq::{BlockingIodev, I2cIodev, SpiIodev};

use crate::lock::{KCell, KernelGuard};
use crate::sync::{Futex, FutexError, WaitError};
use crate::time::Timeout;
use core::cell::UnsafeCell;
use core::sync::atomic::Ordering;
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::rtio as core_rtio;
pub use hermes_kcore::rtio::{Flags, Handle, IodevId, PRIO_HIGH, PRIO_LOW, PRIO_NORM, RtioError, RtioResult, Tiny};

/// The kernel's buffers: what's written from is borrowed for ever, and what's read into is lent for ever,
/// and handed back in the completion.
pub struct Buffers;

impl core_rtio::Payload for Buffers {
    type Tx = &'static [u8];
    type Rx = &'static mut [u8];
    /// Called with how what came before it in its chain went, and the request's argument.
    type Callback = fn(RtioResult, usize);
}

/// An operation, as an iodev sees it.
pub type Op = core_rtio::Op<Buffers>;

/// Something requests can be sent to, as Zephyr's `rtio_iodev`.
pub trait Iodev: Sync {
    /// Starts the unit of requests whose first is `head`, the rest by [`Context::txn_next`]. This
    /// mustn't block, as it can be called from a handler: it finishes the unit with
    /// [`Context::complete`], now or later.
    fn submit(&'static self, ctx: &'static dyn Context, head: Handle);

    /// A unit it's running has been cancelled, which it may stop early for, by completing it then.
    /// Most can't, and finish as they would have.
    fn cancel(&'static self, _ctx: &'static dyn Context, _head: Handle) {}
}

/// What an iodev sees of the context a unit is from.
pub trait Context: Sync {
    /// Takes a started request's operation, buffers and all.
    fn take_op(&'static self, handle: Handle) -> Option<Op>;
    /// Gives it back, for its buffers to go in its completion. Not given back, it has none.
    fn restore_op(&'static self, handle: Handle, op: Op);
    /// The next request in the unit.
    fn txn_next(&'static self, handle: Handle) -> Option<Handle>;
    /// Where a started pooled read is to put what it reads. It's the iodev's until it completes the
    /// unit, and only the iodev's: the pool's memory is the context's, and its runs never overlap.
    #[allow(clippy::mut_from_ref)]
    fn pool_buf(&'static self, handle: Handle) -> Option<&'static mut [u8]>;
    /// How much of its pooled read's memory a request filled, if not all of it.
    fn set_filled(&'static self, handle: Handle, len: usize);
    /// Whether it's been asked to stop.
    fn is_canceled(&'static self, handle: Handle) -> bool;
    /// Finishes a unit, by the handle of its first.
    fn complete(&'static self, head: Handle, result: RtioResult);
}

/// A request, as Zephyr's `rtio_sqe`, with an iodev by reference.
pub struct Sqe {
    inner: core_rtio::Sqe<Buffers>,
    iodev: Option<&'static dyn Iodev>,
}

impl Sqe {
    fn on(iodev: &'static dyn Iodev, op: Op) -> Self {
        Self {
            inner: core_rtio::Sqe::new(Some(IodevId(0)), op),
            iodev: Some(iodev),
        }
    }

    fn executor(op: Op) -> Self {
        Self {
            inner: core_rtio::Sqe::new(None, op),
            iodev: None,
        }
    }

    /// Nothing, finished at once, for joining chains.
    pub fn nop() -> Self {
        Self::executor(Op::Nop)
    }

    pub fn read(iodev: &'static dyn Iodev, buf: &'static mut [u8]) -> Self {
        Self::on(iodev, Op::Read(buf))
    }

    /// A read into the context's pool, of up to `max` bytes, and at least `min` if that's all there is.
    pub fn read_pool(iodev: &'static dyn Iodev, min: usize, max: usize) -> Self {
        Self::on(iodev, Op::ReadPool { min, max })
    }

    /// A pooled read that starts again each time it finishes, until it's cancelled or fails.
    pub fn read_multishot(iodev: &'static dyn Iodev, min: usize, max: usize) -> Self {
        Self::read_pool(iodev, min, max).with_flags(Flags::MULTISHOT)
    }

    pub fn write(iodev: &'static dyn Iodev, buf: &'static [u8]) -> Self {
        Self::on(iodev, Op::Write(buf))
    }

    /// `None` with more than [`Tiny::CAPACITY`] bytes.
    pub fn tiny_write(iodev: &'static dyn Iodev, data: &[u8]) -> Option<Self> {
        Some(Self::on(iodev, Op::TinyWrite(Tiny::new(data)?)))
    }

    pub fn transceive(iodev: &'static dyn Iodev, tx: &'static [u8], rx: &'static mut [u8]) -> Self {
        Self::on(iodev, Op::Transceive { tx, rx })
    }

    /// Calls `call` when its turn comes, with how the request before it in its chain went.
    pub fn callback(call: fn(RtioResult, usize), arg: usize) -> Self {
        Self::executor(Op::Callback { call, arg })
    }

    /// Finishes after `ms` milliseconds, rounded up to ticks.
    pub fn delay(ms: u64) -> Self {
        Self::executor(Op::Delay {
            ticks: crate::time::millis_to_ticks(ms),
        })
    }

    pub fn with_flags(mut self, flags: Flags) -> Self {
        self.inner = self.inner.with_flags(flags);
        self
    }

    /// The next request waits for this one, and fails if it does.
    pub fn chained(self) -> Self {
        self.with_flags(Flags::CHAINED)
    }

    /// The next request goes to the iodev with this one, as one.
    pub fn transaction(self) -> Self {
        self.with_flags(Flags::TRANSACTION)
    }

    pub fn no_response(self) -> Self {
        self.with_flags(Flags::NO_RESPONSE)
    }

    pub fn priority(mut self, priority: u8) -> Self {
        self.inner = self.inner.priority(priority);
        self
    }

    pub fn userdata(mut self, userdata: usize) -> Self {
        self.inner = self.inner.userdata(userdata);
        self
    }
}

/// What a completion hands back.
pub enum CqeBuf<'a> {
    None,
    Tx(&'static [u8]),
    Rx(&'static mut [u8]),
    Both {
        tx: &'static [u8],
        rx: &'static mut [u8],
    },
    /// A pooled read's bytes, given back to the pool when this is dropped.
    Pool(PoolRead<'a>),
}

/// A completion, as Zephyr's `rtio_cqe`.
pub struct Cqe<'a> {
    pub result: RtioResult,
    pub userdata: usize,
    pub buf: CqeBuf<'a>,
}

/// What a pooled read brought, in a context's pool until this is dropped.
pub struct PoolRead<'a> {
    ctx: &'a dyn PoolOwner,
    buf: Option<core_rtio::PoolBuf>,
    bytes: &'a [u8],
}

impl core::ops::Deref for PoolRead<'_> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.bytes
    }
}

impl Drop for PoolRead<'_> {
    fn drop(&mut self) {
        if let Some(buf) = self.buf.take() {
            self.ctx.release(buf);
        }
    }
}

#[doc(hidden)]
pub trait PoolOwner: Sync {
    fn release(&self, buf: core_rtio::PoolBuf);
}

/// What one context keeps, besides the rules.
struct Shared<const N: usize> {
    iodevs: [Option<&'static dyn Iodev>; 32],
    /// Someone's running the pump.
    pumping: bool,
    /// Delays waiting, by the tick each is due.
    delays: [Option<(u64, Handle)>; N],
}

/// Memory for a pool: the context's to hand out in runs, which never overlap.
struct PoolMemory<const P: usize>(UnsafeCell<[u8; P]>);

// SAFETY: each byte is either in no grant, or in one, and only reached through that grant's slice.
unsafe impl<const P: usize> Sync for PoolMemory<P> {}

/// A context: `N` requests at once, `C` completions waiting, and a pool of `P` bytes tracked in `W`
/// words. Made by [`crate::rtio_define!`].
pub struct Rtio<const N: usize, const C: usize, const W: usize, const P: usize> {
    rules: KCell<core_rtio::Rtio<Buffers, N, C, W>>,
    shared: KCell<Shared<N>>,
    pool: PoolMemory<P>,
    /// Counts completions, for waiting on.
    produced: Futex,
    timer: &'static crate::sync::Timer,
}

impl<const N: usize, const C: usize, const W: usize, const P: usize> Rtio<N, C, W, P> {
    #[doc(hidden)]
    pub const fn new(block_size: usize, timer: &'static crate::sync::Timer) -> Self {
        let rules = if P == 0 {
            core_rtio::Rtio::new()
        } else {
            core_rtio::Rtio::with_pool(block_size, P / block_size)
        };
        Self {
            rules: KCell::new(rules),
            shared: KCell::new(Shared {
                iodevs: [None; 32],
                pumping: false,
                delays: [None; N],
            }),
            pool: PoolMemory(UnsafeCell::new([0; P])),
            produced: Futex::new(0),
            timer,
        }
    }

    fn rules<'a>(&'static self, guard: &'a mut KernelGuard) -> &'a mut core_rtio::Rtio<Buffers, N, C, W> {
        self.rules.get(&mut guard.token)
    }

    /// Adds a request, to go with the next [`Rtio::submit`], as `rtio_sqe_acquire` and the filling in
    /// of what it gives. The handle is what cancels it. `NoMemory` with every slot in use, or with 32
    /// different iodevs already in this context.
    pub fn prepare(&'static self, sqe: Sqe) -> Result<Handle, RtioError> {
        let mut guard = KernelGuard::lock();
        let mut inner = sqe.inner;
        if let Some(iodev) = sqe.iodev {
            let shared = self.shared.get(&mut guard.token);
            let known = shared
                .iodevs
                .iter()
                .position(|slot| slot.is_some_and(|known| core::ptr::addr_eq(known, iodev)));
            let index = match known {
                Some(index) => index,
                None => {
                    let free = shared
                        .iodevs
                        .iter()
                        .position(Option::is_none)
                        .ok_or(RtioError::NoMemory)?;
                    shared.iodevs[free] = Some(iodev);
                    free
                }
            };
            inner.iodev = Some(IodevId(index as u8));
        }
        self.rules(&mut guard).prepare(inner)
    }

    /// Forgets what's prepared and not submitted, saying how many.
    pub fn drop_prepared(&'static self) -> usize {
        let mut guard = KernelGuard::lock();
        self.rules(&mut guard).drop_prepared()
    }

    /// Starts everything prepared, as Zephyr's `rtio_submit`, then waits until at least `wait`
    /// completions are waiting to be consumed, or `timeout`. Says how many it submitted.
    pub fn submit(&'static self, wait: usize, timeout: Timeout) -> Result<usize, RtioError> {
        let count = {
            let mut guard = KernelGuard::lock();
            self.rules(&mut guard).submit()?
        };
        self.pump();
        self.wait_for(wait, timeout).map_err(|_| RtioError::Timeout)?;
        Ok(count)
    }

    /// Waits until at least `count` completions are waiting.
    pub fn wait_for(&'static self, count: usize, timeout: Timeout) -> Result<(), WaitError> {
        let deadline = match timeout {
            Timeout::Ticks(ticks) => Some(crate::time::now() + ticks),
            _ => None,
        };
        loop {
            let seen = self.produced.word().load(Ordering::SeqCst);
            if self.cq_len() >= count {
                return Ok(());
            }
            let left = match (timeout, deadline) {
                (Timeout::NoWait, _) => return Err(WaitError::WouldBlock),
                (_, Some(deadline)) => {
                    let now = crate::time::now();
                    if now >= deadline {
                        return Err(WaitError::TimedOut);
                    }
                    Timeout::Ticks(deadline - now)
                }
                _ => Timeout::Forever,
            };
            match self.produced.wait(seen, left) {
                Ok(()) | Err(FutexError::ValueChanged) => {}
                Err(FutexError::Wait(error)) => return Err(error),
            }
        }
    }

    /// Completions waiting.
    pub fn cq_len(&'static self) -> usize {
        let mut guard = KernelGuard::lock();
        self.rules(&mut guard).cq_len()
    }

    /// Requests in any state.
    pub fn in_use(&'static self) -> usize {
        let mut guard = KernelGuard::lock();
        self.rules(&mut guard).in_use()
    }

    pub fn stats(&'static self) -> core_rtio::RtioStats {
        let mut guard = KernelGuard::lock();
        self.rules(&mut guard).stats()
    }

    /// The pool's use: blocks out now, and the most there have been.
    pub fn pool_stats(&'static self) -> Option<hermes_kcore::mem_blocks::BlocksStats> {
        let mut guard = KernelGuard::lock();
        self.rules(&mut guard).pool().map(|pool| pool.stats())
    }

    /// The oldest completion, if there is one, as `rtio_cqe_consume`.
    pub fn consume(&'static self) -> Option<Cqe<'static>> {
        let cqe = {
            let mut guard = KernelGuard::lock();
            self.rules(&mut guard).consume()?
        };
        Some(self.wrap(cqe))
    }

    /// The oldest completion, waiting up to `timeout` for one, as `rtio_cqe_consume_block`.
    pub fn consume_block(&'static self, timeout: Timeout) -> Result<Cqe<'static>, WaitError> {
        loop {
            if let Some(cqe) = self.consume() {
                return Ok(cqe);
            }
            self.wait_for(1, timeout)?;
        }
    }

    fn wrap(&'static self, cqe: core_rtio::Cqe<Buffers>) -> Cqe<'static> {
        let buf = match cqe.buf {
            core_rtio::CqeBuf::None => CqeBuf::None,
            core_rtio::CqeBuf::Tx(tx) => CqeBuf::Tx(tx),
            core_rtio::CqeBuf::Rx(rx) => CqeBuf::Rx(rx),
            core_rtio::CqeBuf::Both { tx, rx } => CqeBuf::Both { tx, rx },
            core_rtio::CqeBuf::Pool(buf) => {
                let (offset, len) = {
                    let mut guard = KernelGuard::lock();
                    self.rules(&mut guard).pool_range(&buf).expect("a pool's grant")
                };
                // SAFETY: the grant is this one's until it's released, which is when this goes, and
                // whoever filled it has finished, as it completed.
                let bytes = unsafe { core::slice::from_raw_parts((self.pool.0.get() as *const u8).add(offset), len) };
                CqeBuf::Pool(PoolRead {
                    ctx: self,
                    buf: Some(buf),
                    bytes,
                })
            }
        };
        Cqe {
            result: cqe.result,
            userdata: cqe.userdata,
            buf,
        }
    }

    /// Asks for a request not to happen, or to stop, as `rtio_sqe_cancel`. What's in its chain after it
    /// fails with it. `Invalid` if it's finished.
    pub fn cancel(&'static self, handle: Handle) -> Result<(), RtioError> {
        let running = {
            let mut guard = KernelGuard::lock();
            self.rules(&mut guard).cancel(handle)?;
            let running = self.rules(&mut guard).running_on(handle);
            running.and_then(|(id, head)| Some((self.shared.get(&mut guard.token).iodevs[usize::from(id.0)]?, head)))
        };
        // What's going is told, in case it can stop.
        if let Some((iodev, head)) = running {
            iodev.cancel(self, head);
        }
        // What's not started is finished now, as cancelled.
        self.pump();
        Ok(())
    }

    fn signal(&'static self) {
        self.produced.word().fetch_add(1, Ordering::SeqCst);
        self.produced.wake(crate::sync::WAKE_ALL);
    }

    /// Starts whatever the rules say can be started, for as long as there's something. One caller at a
    /// time does it. Anyone who comes along meanwhile has changed the rules' state with the lock held,
    /// so the one pumping sees it at its next look, which is with the lock held too, and is also where it
    /// stops: nothing can come between finding nothing to start and no longer pumping.
    fn pump(&'static self) {
        {
            let mut guard = KernelGuard::lock();
            let shared = self.shared.get(&mut guard.token);
            if shared.pumping {
                return;
            }
            shared.pumping = true;
        }
        loop {
            let (start, iodev, finished_some) = {
                let mut guard = KernelGuard::lock();
                let before = self.rules(&mut guard).stats().completed;
                let start = self.rules(&mut guard).next_start();
                let after = self.rules(&mut guard).stats().completed;
                let iodev = match &start {
                    Some(core_rtio::Start::Iodev { iodev, .. }) => {
                        self.shared.get(&mut guard.token).iodevs[usize::from(iodev.0)]
                    }
                    _ => None,
                };
                if start.is_none() {
                    self.shared.get(&mut guard.token).pumping = false;
                }
                (start, iodev, before != after)
            };
            if finished_some {
                self.signal();
            }
            let Some(start) = start else { return };
            match start {
                core_rtio::Start::Iodev { head, .. } => {
                    iodev.expect("every iodev a request names is known").submit(self, head);
                }
                core_rtio::Start::Callback {
                    handle,
                    call,
                    arg,
                    last,
                } => {
                    call(last, arg);
                    self.finish(handle, Ok(0));
                }
                core_rtio::Start::Delay { handle, ticks } => self.start_delay(handle, ticks),
            }
        }
    }

    fn finish(&'static self, head: Handle, result: RtioResult) {
        let mut guard = KernelGuard::lock();
        // Only something started is completed, and only once: anything else is an iodev's mistake.
        let completed = self.rules(&mut guard).complete(head, result);
        drop(guard);
        debug_assert!(completed.is_ok(), "an iodev completed what it wasn't given");
        self.signal();
    }

    fn start_delay(&'static self, handle: Handle, ticks: u64) {
        let mut guard = KernelGuard::lock();
        let due = crate::time::now() + ticks;
        let shared = self.shared.get(&mut guard.token);
        let slot = shared
            .delays
            .iter_mut()
            .find(|slot| slot.is_none())
            .expect("a slot for each request");
        *slot = Some((due, handle));
        self.arm_delays(&mut guard);
    }

    /// Sets the timer for the earliest delay, if there is one.
    fn arm_delays(&'static self, guard: &mut KernelGuard) {
        let shared = self.shared.get(&mut guard.token);
        let Some(earliest) = shared.delays.iter().flatten().map(|(due, _)| *due).min() else {
            self.timer.stop();
            return;
        };
        let now = crate::time::now();
        let ms = crate::time::ticks_to_millis(earliest.saturating_sub(now)).max(1);
        // A timer keeps the slot it's had; the first start can only fail with every slot taken.
        self.timer
            .start(ms, 0)
            .expect("CONFIG_MAX_TIMERS has room for each RTIO context's timer");
    }

    #[doc(hidden)]
    pub fn on_timer(&'static self) {
        let now = crate::time::now();
        let mut due = [None; N];
        {
            let mut guard = KernelGuard::lock();
            let shared = self.shared.get(&mut guard.token);
            for (slot, out) in shared.delays.iter_mut().zip(due.iter_mut()) {
                if slot.is_some_and(|(at, _)| at <= now) {
                    *out = slot.take().map(|(_, handle)| handle);
                }
            }
            self.arm_delays(&mut guard);
        }
        for handle in due.into_iter().flatten() {
            self.finish(handle, Ok(0));
        }
        self.pump();
    }
}

impl<const N: usize, const C: usize, const W: usize, const P: usize> PoolOwner for Rtio<N, C, W, P> {
    fn release(&self, buf: core_rtio::PoolBuf) {
        let mut guard = KernelGuard::lock();
        self.rules.get(&mut guard.token).release(buf);
    }
}

impl<const N: usize, const C: usize, const W: usize, const P: usize> Context for Rtio<N, C, W, P> {
    fn take_op(&'static self, handle: Handle) -> Option<Op> {
        let mut guard = KernelGuard::lock();
        self.rules(&mut guard).take_op(handle)
    }

    fn restore_op(&'static self, handle: Handle, op: Op) {
        let mut guard = KernelGuard::lock();
        self.rules(&mut guard).restore_op(handle, op);
    }

    fn txn_next(&'static self, handle: Handle) -> Option<Handle> {
        let mut guard = KernelGuard::lock();
        self.rules(&mut guard).txn_next(handle)
    }

    fn pool_buf(&'static self, handle: Handle) -> Option<&'static mut [u8]> {
        let (offset, len) = {
            let mut guard = KernelGuard::lock();
            self.rules(&mut guard).pool_grant(handle)?
        };
        // SAFETY: the rules give each started pooled read blocks no one else has, until its completion
        // is consumed and dropped; the iodev's to stop using this before it completes.
        Some(unsafe { core::slice::from_raw_parts_mut((self.pool.0.get() as *mut u8).add(offset), len) })
    }

    fn set_filled(&'static self, handle: Handle, len: usize) {
        let mut guard = KernelGuard::lock();
        self.rules(&mut guard).set_filled(handle, len);
    }

    fn is_canceled(&'static self, handle: Handle) -> bool {
        let mut guard = KernelGuard::lock();
        self.rules(&mut guard).is_canceled(handle)
    }

    fn complete(&'static self, head: Handle, result: RtioResult) {
        self.finish(head, result);
        self.pump();
    }
}

/// Defines a context: `rtio_define!(pub NAME, sqes = 8, cqes = 8)`, or with a pool of so many blocks
/// of so many bytes, `rtio_define!(NAME, sqes = 8, cqes = 8, pool = 16 * 32)`.
#[macro_export]
macro_rules! rtio_define {
    ($vis:vis $name:ident, sqes = $sqes:expr, cqes = $cqes:expr) => {
        $crate::rtio_define!($vis $name, sqes = $sqes, cqes = $cqes, pool = 0 * 1);
    };
    ($vis:vis $name:ident, sqes = $sqes:expr, cqes = $cqes:expr, pool = $blocks:literal * $block_size:literal) => {
        $vis static $name: $crate::rtio::Rtio<
            { $sqes },
            { $cqes },
            { ($blocks as usize).div_ceil(32) },
            { $blocks * $block_size },
        > = {
            fn expired() {
                $name.on_timer();
            }
            static TIMER: $crate::sync::Timer = $crate::sync::Timer::new(Some(expired));
            $crate::rtio::Rtio::new($block_size, &TIMER)
        };
    };
}
