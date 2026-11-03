//! An iodev over an asynchronous UART, which needs no thread: it's started from wherever the executor
//! runs, and finishes from the UART's handler.
//!
//! A write is one `tx`, finished when it's all gone into the UART. A read, into a buffer or the pool, is
//! one `rx_enable` into it alone, finished when it's full, or with what's come when the line's been
//! quiet for the iodev's timeout, if it has one. What arrives between reads waits in the UART.
//!
//! A context gives an iodev one unit at a time, so a read waiting for input would hold back a write
//! from the same context. [`UartIodev::rx`] and [`UartIodev::tx`] are the two directions as iodevs of
//! their own, for reading and writing at once; the port itself does either, one at a time.

use super::{Context, Handle, Iodev, Op, RtioError};
use crate::lock::{KCell, KernelGuard};
use crate::uart::{IdleTimeout, Port, RxStop, UartEvent, UartIrq};

const EBUSY: i32 = 16;

#[derive(Clone, Copy)]
struct Running {
    ctx: &'static dyn Context,
    head: Handle,
}

struct State {
    tx: Option<Running>,
    rx: Option<Running>,
    /// What the read in progress has had said of it.
    received: usize,
    /// Why it stopped, if it stopped by itself.
    stopped: Option<RxStop>,
    pooled: bool,
    claimed: bool,
}

/// Made by [`crate::rtio_uart_iodev!`].
pub struct UartIodev<U: 'static> {
    port: &'static Port<U>,
    timeout: Option<u32>,
    callback: fn(UartEvent),
    state: KCell<State>,
    reader: Direction<U>,
    writer: Direction<U>,
}

/// One direction of a [`UartIodev`], as an iodev of its own.
pub struct Direction<U: 'static> {
    iodev: &'static UartIodev<U>,
}

impl<U: UartIrq + Sync> Iodev for Direction<U> {
    fn submit(&'static self, ctx: &'static dyn Context, head: Handle) {
        self.iodev.submit(ctx, head);
    }

    fn cancel(&'static self, ctx: &'static dyn Context, head: Handle) {
        self.iodev.cancel(ctx, head);
    }
}

impl<U: UartIrq + Sync> UartIodev<U> {
    #[doc(hidden)]
    pub const fn new(
        port: &'static Port<U>,
        timeout_us: Option<u32>,
        callback: fn(UartEvent),
        me: &'static UartIodev<U>,
    ) -> Self {
        Self {
            port,
            timeout: timeout_us,
            callback,
            reader: Direction { iodev: me },
            writer: Direction { iodev: me },
            state: KCell::new(State {
                tx: None,
                rx: None,
                received: 0,
                stopped: None,
                pooled: false,
                claimed: false,
            }),
        }
    }

    /// Reading, as an iodev that a context can keep busy without holding back [`UartIodev::tx`].
    pub fn rx(&'static self) -> &'static Direction<U> {
        &self.reader
    }

    /// Writing, as an iodev apart from [`UartIodev::rx`].
    pub fn tx(&'static self) -> &'static Direction<U> {
        &self.writer
    }

    fn with<R>(&'static self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut guard = KernelGuard::lock();
        f(self.state.get(&mut guard.token))
    }

    fn start_tx(&'static self, ctx: &'static dyn Context, head: Handle, op: Op) {
        let Op::Write(buf) = op else {
            ctx.restore_op(head, op);
            ctx.complete(head, Err(RtioError::Invalid));
            return;
        };
        if self.with(|s| s.tx.replace(Running { ctx, head })).is_some() {
            // Put back what was there: this one's refused.
            ctx.restore_op(head, Op::Write(buf));
            ctx.complete(head, Err(RtioError::Io(-EBUSY)));
            return;
        }
        if self.port.tx(buf).is_err() {
            self.with(|s| s.tx = None);
            ctx.restore_op(head, Op::Write(buf));
            ctx.complete(head, Err(RtioError::Io(-EBUSY)));
        }
    }

    fn start_rx(&'static self, ctx: &'static dyn Context, head: Handle, op: Op) {
        let (buf, pooled) = match op {
            Op::Read(buf) => (buf, false),
            Op::ReadPool { .. } => match ctx.pool_buf(head) {
                Some(buf) => (buf, true),
                None => {
                    ctx.complete(head, Err(RtioError::NoMemory));
                    return;
                }
            },
            other => {
                ctx.restore_op(head, other);
                ctx.complete(head, Err(RtioError::Invalid));
                return;
            }
        };
        let busy = self.with(|s| {
            if s.rx.is_some() {
                return true;
            }
            s.rx = Some(Running { ctx, head });
            s.received = 0;
            s.stopped = None;
            s.pooled = pooled;
            false
        });
        let refused = if busy {
            Some(buf)
        } else {
            let timeout = self.timeout.map_or(IdleTimeout::Never, IdleTimeout::Micros);
            self.port.rx_enable(buf, timeout).err().map(|(_, buf)| buf)
        };
        if let Some(buf) = refused {
            if !busy {
                self.with(|s| s.rx = None);
            }
            if !pooled {
                ctx.restore_op(head, Op::Read(buf));
            }
            ctx.complete(head, Err(RtioError::Io(-EBUSY)));
        }
    }

    #[doc(hidden)]
    pub fn on_event(&'static self, event: UartEvent) {
        match event {
            UartEvent::TxDone(buf) | UartEvent::TxAborted { buf, .. } => {
                let aborted = matches!(event, UartEvent::TxAborted { .. });
                let Some(running) = self.with(|s| s.tx.take()) else {
                    return;
                };
                running.ctx.restore_op(running.head, Op::Write(buf));
                let result = if aborted {
                    Err(RtioError::Canceled)
                } else {
                    Ok(buf.len())
                };
                running.ctx.complete(running.head, result);
            }
            UartEvent::RxReady(bytes) => {
                self.with(|s| s.received += bytes.len());
                // Said by the idle timeout, as a full buffer says it and hands the buffer back at
                // once: so this read's over, with what it has.
                if self.timeout.is_some() {
                    let _ = self.port.rx_disable();
                }
            }
            // One buffer to each read: when it's full, that's the read done.
            UartEvent::RxBufRequest => {}
            UartEvent::RxBufReleased(buf) => {
                let (running, pooled) = self.with(|s| (s.rx, s.pooled));
                if let Some(running) = running
                    && !pooled
                {
                    running.ctx.restore_op(running.head, Op::Read(buf));
                }
            }
            UartEvent::RxStopped(why) => self.with(|s| s.stopped = Some(why)),
            UartEvent::RxDisabled => {
                let Some((running, received, stopped, pooled)) =
                    self.with(|s| s.rx.take().map(|r| (r, s.received, s.stopped, s.pooled)))
                else {
                    return;
                };
                if pooled {
                    running.ctx.set_filled(running.head, received);
                }
                let result = match stopped {
                    Some(why) => Err(RtioError::Io(why as i32 + 1)),
                    None => Ok(received),
                };
                running.ctx.complete(running.head, result);
            }
        }
    }
}

impl<U: UartIrq + Sync> Iodev for UartIodev<U> {
    fn submit(&'static self, ctx: &'static dyn Context, head: Handle) {
        let claim = !self.with(|s| core::mem::replace(&mut s.claimed, true));
        if claim && self.port.set_callback(self.callback).is_err() {
            self.with(|s| s.claimed = false);
            ctx.complete(head, Err(RtioError::Io(-EBUSY)));
            return;
        }
        if ctx.txn_next(head).is_some() {
            ctx.complete(head, Err(RtioError::Invalid));
            return;
        }
        let Some(op) = ctx.take_op(head) else {
            ctx.complete(head, Err(RtioError::Invalid));
            return;
        };
        match op {
            Op::Write(_) => self.start_tx(ctx, head, op),
            Op::Nop => {
                ctx.restore_op(head, op);
                ctx.complete(head, Ok(0));
            }
            _ => self.start_rx(ctx, head, op),
        }
    }

    /// A read stops with what it has, and a write where it's got to.
    fn cancel(&'static self, _ctx: &'static dyn Context, head: Handle) {
        let (reading, writing) = self.with(|s| {
            (
                s.rx.is_some_and(|r| r.head == head),
                s.tx.is_some_and(|r| r.head == head),
            )
        });
        if reading {
            let _ = self.port.rx_disable();
        }
        if writing {
            let _ = self.port.tx_abort();
        }
    }
}

/// Makes an iodev of an asynchronous UART's [`Port`], which it takes for itself:
/// `rtio_uart_iodev!(pub NAME, Type, &PORT, Some(idle_us))`, or `None` for reads that only finish
/// when they're full.
#[macro_export]
macro_rules! rtio_uart_iodev {
    ($vis:vis $name:ident, $ty:ty, $port:expr, $timeout:expr) => {
        $vis static $name: $crate::rtio::UartIodev<$ty> = {
            fn callback(event: $crate::uart::UartEvent) {
                $name.on_event(event);
            }
            $crate::rtio::UartIodev::new($port, $timeout, callback, &$name)
        };
    };
}
