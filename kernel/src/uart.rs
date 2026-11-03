//! Serial ports by their interrupts, after Zephyr's `uart_irq_*`, and with `CONFIG_UART_ASYNC_API`
//! asynchronously, after its `uart_tx`, `uart_rx_enable` and the rest.
//!
//! A [`Port`] is one UART with its interrupt lines, used one way at a time: [`Port::irq_driven`] hands
//! the handler to the caller, who fills and empties the FIFOs from it; [`Port::set_callback`] keeps it,
//! and moves bytes between the UART and the caller's buffers, saying what's happened by [`UartEvent`]s.
//! What that decides is `hermes_kcore::uart`, tested on the host.
//!
//! ```ignore
//! static mut BUFFERS: [[u8; 64]; 2] = [[0; 64]; 2];
//!
//! fn on_event(event: UartEvent) {
//!     match event {
//!         UartEvent::RxReady(bytes) => handle(bytes),
//!         UartEvent::RxBufRequest => { let _ = hermes::uart::CONSOLE.rx_buf_rsp(next_buffer()); }
//!         UartEvent::RxBufReleased(buffer) => give_back(buffer),
//!         _ => {}
//!     }
//! }
//!
//! let port = &hermes::uart::CONSOLE;
//! port.set_callback(on_event)?;
//! port.rx_enable(first_buffer(), IdleTimeout::Micros(1000))?;
//! port.tx(b"hello\n")?;
//! ```
//!
//! **The console's port.** [`CONSOLE`] is the chosen console's UART. The console's own output still
//! goes to it a byte at a time, by polling, and comes out mixed in with anything sent here, so don't
//! print while sending. `CONFIG_CONSOLE_INPUT` and this can't both have its receive interrupt, so
//! Kconfig only offers one. Another UART is a `Port` made by [`crate::uart_port!`], for a driver with
//! [`UartIrq`].
//!
//! **Where events come from.** The handler, mostly, and the idle timer's expiry. A buffer full and the
//! next one not given yet stops receiving, as there's nowhere to put a byte: the rest stay in the UART,
//! whose own flow control, or QEMU's, holds back whatever comes after. So answering
//! [`UartEvent::RxBufRequest`] from the callback itself, as it comes, is what keeps a stream going.

use crate::lock::{KCell, KernelGuard};
use core::sync::atomic::{AtomicU8, Ordering};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
pub use hermes_drivers::serial::{ConsoleDevice, RxStop, UartIrq};
#[cfg(CONFIG_UART_ASYNC_API)]
pub use hermes_kcore::uart::{IdleTimeout, UartError};

const FREE: u8 = 0;
const IRQ_DRIVEN: u8 = 1;
#[cfg(CONFIG_UART_ASYNC_API)]
const ASYNC: u8 = 2;
/// Its lines are connected, which is once and for ever.
const CONNECTED: u8 = 1 << 7;

/// What [`Port::irq_driven`] makes a port's handler.
pub type IrqCallback<U> = fn(&IrqUart<U>);

/// A UART with its interrupt lines, made by [`crate::uart_port!`].
pub struct Port<U: 'static> {
    uart: &'static U,
    rx_line: (u32, u8),
    /// Where the transmitter has a line of its own.
    tx_line: Option<(u32, u8)>,
    handler: fn(),
    mode: AtomicU8,
    irq_callback: KCell<Option<IrqCallback<U>>>,
    #[cfg(CONFIG_UART_ASYNC_API)]
    driven: KCell<asynchronous::State>,
    #[cfg(CONFIG_UART_ASYNC_API)]
    idle: &'static crate::sync::Timer,
}

/// What a callback of [`Port::irq_driven`] has to work with, and the caller too.
pub struct IrqUart<U: 'static> {
    uart: &'static U,
}

impl<U: UartIrq> IrqUart<U> {
    /// Puts as much of `data` in the transmit FIFO as there's room for, saying how much.
    pub fn fifo_fill(&self, data: &[u8]) -> usize {
        self.uart.fifo_fill(data)
    }

    /// Takes what's arrived, as far as `buf` goes.
    pub fn fifo_read(&self, buf: &mut [u8]) -> (usize, Option<RxStop>) {
        self.uart.fifo_read(buf)
    }

    /// The transmitter interrupts while there's room. Its first may need a byte filled to set it off.
    pub fn tx_irq(&self, enable: bool) {
        self.uart.tx_irq(enable);
    }

    pub fn rx_irq(&self, enable: bool) {
        self.uart.rx_irq(enable);
    }
}

/// Why a port couldn't be had.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PortError {
    /// Something else is using it, in the other way or this one.
    InUse,
    /// Its interrupt line is someone else's.
    LineTaken,
}

impl<U: UartIrq + Sync> Port<U> {
    #[doc(hidden)]
    pub const fn new(
        uart: &'static U,
        rx_line: (u32, u8),
        tx_line: Option<(u32, u8)>,
        handler: fn(),
        #[cfg(CONFIG_UART_ASYNC_API)] idle: &'static crate::sync::Timer,
    ) -> Self {
        Self {
            uart,
            rx_line,
            tx_line,
            handler,
            mode: AtomicU8::new(FREE),
            irq_callback: KCell::new(None),
            #[cfg(CONFIG_UART_ASYNC_API)]
            driven: KCell::new(asynchronous::State::new()),
            #[cfg(CONFIG_UART_ASYNC_API)]
            idle,
        }
    }

    /// Takes the port for one way of using it, connecting its lines the first time.
    fn claim(&'static self, mode: u8) -> Result<(), PortError> {
        let previous = self.mode.load(Ordering::Acquire);
        if previous & !CONNECTED != FREE {
            return Err(PortError::InUse);
        }
        if previous & CONNECTED == 0 {
            self.uart.irq_init();
            crate::irq::connect(self.rx_line.0, self.rx_line.1, self.handler).map_err(|_| PortError::LineTaken)?;
            if let Some((line, priority)) = self.tx_line {
                crate::irq::connect(line, priority, self.handler).map_err(|_| PortError::LineTaken)?;
            }
        }
        self.mode
            .compare_exchange(previous, mode | CONNECTED, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| PortError::InUse)
    }

    /// Lets it go, with both interrupts off.
    pub fn release(&'static self) {
        self.uart.tx_irq(false);
        self.uart.rx_irq(false);
        let mut guard = KernelGuard::lock();
        *self.irq_callback.get(&mut guard.token) = None;
        #[cfg(CONFIG_UART_ASYNC_API)]
        {
            *self.driven.get(&mut guard.token) = asynchronous::State::new();
        }
        self.mode.fetch_and(CONNECTED, Ordering::AcqRel);
    }

    /// Hands its interrupts to `callback`, which is then its handler, as Zephyr's
    /// `uart_irq_callback_set`. Both interrupts start off.
    pub fn irq_driven(&'static self, callback: fn(&IrqUart<U>)) -> Result<IrqUart<U>, PortError> {
        {
            let mut guard = KernelGuard::lock();
            *self.irq_callback.get(&mut guard.token) = Some(callback);
        }
        self.claim(IRQ_DRIVEN)?;
        Ok(IrqUart { uart: self.uart })
    }

    #[doc(hidden)]
    pub fn on_interrupt(&'static self) {
        match self.mode.load(Ordering::Acquire) & !CONNECTED {
            IRQ_DRIVEN => {
                let callback = {
                    let mut guard = KernelGuard::lock();
                    *self.irq_callback.get(&mut guard.token)
                };
                if let Some(callback) = callback {
                    callback(&IrqUart { uart: self.uart });
                }
            }
            #[cfg(CONFIG_UART_ASYNC_API)]
            ASYNC => self.async_interrupt(),
            // Nobody's: it shouldn't be interrupting.
            _ => {
                self.uart.tx_irq(false);
                self.uart.rx_irq(false);
            }
        }
    }
}

/// What an asynchronous port has to say, from its handler or idle timer, or from the call that caused it.
#[cfg(CONFIG_UART_ASYNC_API)]
#[derive(Debug)]
pub enum UartEvent<'a> {
    /// All of a [`Port::tx`] has gone into the UART.
    TxDone(&'static [u8]),
    /// [`Port::tx_abort`] stopped it, with this many gone.
    TxAborted { buf: &'static [u8], sent: usize },
    /// Bytes that have arrived, in the buffer being filled. They stay there.
    RxReady(&'a [u8]),
    /// The next buffer, please, by [`Port::rx_buf_rsp`].
    RxBufRequest,
    /// A buffer that's finished with.
    RxBufReleased(&'static mut [u8]),
    /// Receiving's stopped, with every buffer handed back.
    RxDisabled,
    /// Receiving stopped because of this, and `RxDisabled` follows.
    RxStopped(RxStop),
}

#[cfg(CONFIG_UART_ASYNC_API)]
mod asynchronous {
    use super::*;
    use hermes_kcore::uart::{AsyncRx, AsyncTx, Events, RxEvent, Timer, TxEvent};

    /// A `&'static mut [u8]` taken apart, as the receiver keeps writing to the end of a buffer whose
    /// start has been lent to a callback as a shared slice.
    pub struct RawBuf {
        ptr: *mut u8,
        len: usize,
    }

    // SAFETY: it's a `&'static mut [u8]`, which is `Send`, in pieces.
    unsafe impl Send for RawBuf {}

    impl RawBuf {
        fn new(buf: &'static mut [u8]) -> Self {
            Self {
                ptr: buf.as_mut_ptr(),
                len: buf.len(),
            }
        }

        /// The buffer again, once nothing else has any of it.
        fn into_inner(self) -> &'static mut [u8] {
            // SAFETY: from a `&'static mut [u8]` that this has had ever since, and any slice lent from
            // it was for the length of a callback that's returned.
            unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
        }

        /// What's been said to have arrived.
        fn filled(&self, offset: usize, len: usize) -> &'static [u8] {
            assert!(offset + len <= self.len);
            // SAFETY: the receiver never writes before where it's said it's got to, so this part is
            // left alone until the buffer's handed back, after the callback has had this.
            unsafe { core::slice::from_raw_parts(self.ptr.add(offset), len) }
        }
    }

    impl AsMut<[u8]> for RawBuf {
        fn as_mut(&mut self) -> &mut [u8] {
            // SAFETY: only the receiver, with the kernel lock, writes through this, and only past what
            // it's said it has.
            unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
        }
    }

    pub struct State {
        pub callback: Option<fn(UartEvent)>,
        pub rx: AsyncRx<RawBuf>,
        pub tx: AsyncTx<&'static [u8]>,
    }

    impl State {
        pub const fn new() -> Self {
            Self {
                callback: None,
                rx: AsyncRx::new(),
                tx: AsyncTx::new(),
            }
        }
    }

    /// What's to be said, taken from the state while it's locked, with each `Ready` already turned
    /// into its bytes. A `Ready` is always about the buffer next handed back in the same events, or
    /// failing that the one still being filled: that's the order `AsyncRx` says things in.
    pub struct Said {
        items: [Option<Item>; 6],
        callback: Option<fn(UartEvent)>,
    }

    enum Item {
        Rx(RxEvent<RawBuf>),
        Ready(&'static [u8]),
        Tx(TxEvent<&'static [u8]>),
    }

    impl Said {
        pub fn new(state: &mut State) -> Self {
            Self {
                items: [const { None }; 6],
                callback: state.callback,
            }
        }

        pub fn rx(&mut self, state: &State, events: Events<RawBuf>) {
            let mut all: [Option<RxEvent<RawBuf>>; 5] = [const { None }; 5];
            for (slot, event) in all.iter_mut().zip(events) {
                *slot = Some(event);
            }
            for at in 0..all.len() {
                match all[at].take() {
                    Some(RxEvent::Ready { offset, len }) => {
                        let released = all[at + 1..].iter().find_map(|event| match event {
                            Some(RxEvent::Released(buf)) => Some(buf),
                            _ => None,
                        });
                        let buf = released.or(state.rx.filling()).expect("bytes said to be in a buffer");
                        self.push(Item::Ready(buf.filled(offset, len)));
                    }
                    Some(other) => self.push(Item::Rx(other)),
                    None => {}
                }
            }
        }

        pub fn tx(&mut self, event: Option<TxEvent<&'static [u8]>>) {
            if let Some(event) = event {
                self.push(Item::Tx(event));
            }
        }

        fn push(&mut self, item: Item) {
            let slot = self
                .items
                .iter_mut()
                .find(|s| s.is_none())
                .expect("room for what one call says");
            *slot = Some(item);
        }

        /// Tells the callback, which the caller does with the kernel lock still held, but with no
        /// borrow of the state, so that the callback can call the port.
        pub fn deliver(self) {
            let Some(callback) = self.callback else { return };
            for item in self.items.into_iter().flatten() {
                match item {
                    Item::Ready(bytes) => callback(UartEvent::RxReady(bytes)),
                    Item::Rx(RxEvent::BufRequest) => callback(UartEvent::RxBufRequest),
                    Item::Rx(RxEvent::Released(buf)) => callback(UartEvent::RxBufReleased(buf.into_inner())),
                    Item::Rx(RxEvent::Disabled) => callback(UartEvent::RxDisabled),
                    Item::Rx(RxEvent::Stopped(why)) => callback(UartEvent::RxStopped(why)),
                    Item::Rx(RxEvent::Ready { .. }) => unreachable!("turned into bytes"),
                    Item::Tx(TxEvent::Done(buf)) => callback(UartEvent::TxDone(buf)),
                    Item::Tx(TxEvent::Aborted { buf, sent }) => callback(UartEvent::TxAborted { buf, sent }),
                }
            }
        }
    }

    impl<U: UartIrq + Sync> Port<U> {
        /// The state, for as long as `guard` is borrowed: never across a callback, which may want it.
        fn state<'a>(&'static self, guard: &'a mut KernelGuard) -> &'a mut State {
            self.driven.get(&mut guard.token)
        }

        /// Takes the port for asynchronous use, with `callback` told what happens, as Zephyr's
        /// `uart_callback_set`.
        ///
        /// It's called from the handler, from the idle timer's expiry, and from calls here that have
        /// something to say at once, always with the kernel lock held, as a timer's expiry is. That's
        /// what keeps what it's told in order, wherever it comes from. So it mustn't block, and should
        /// be short; it can call the port.
        pub fn set_callback(&'static self, callback: fn(UartEvent)) -> Result<(), PortError> {
            {
                let mut guard = KernelGuard::lock();
                self.state(&mut guard).callback = Some(callback);
            }
            if self.mode.load(Ordering::Acquire) & !CONNECTED == ASYNC {
                return Ok(());
            }
            self.claim(ASYNC)
        }

        fn check_async(&'static self) -> Result<(), UartError> {
            if self.mode.load(Ordering::Acquire) & !CONNECTED == ASYNC {
                Ok(())
            } else {
                Err(UartError::NotEnabled)
            }
        }

        /// Starts sending `buf`, as Zephyr's `uart_tx`. [`UartEvent::TxDone`] says when it's all gone
        /// into the UART, which may be before this returns.
        pub fn tx(&'static self, buf: &'static [u8]) -> Result<(), UartError> {
            self.check_async()?;
            let mut guard = KernelGuard::lock();
            let said = {
                let state = self.state(&mut guard);
                state.tx.start(buf).map_err(|(error, _)| error)?;
                // The first interrupt may need setting off by a byte, so the first are put in here,
                // with the interrupt on already, as a CMSDK's only says so if it's on as a byte goes.
                // It can't be taken until the lock's let go.
                self.uart.tx_irq(true);
                let done = state.tx.fill(|data| self.uart.fifo_fill(data));
                if done.is_some() {
                    self.uart.tx_irq(false);
                }
                let mut said = Said::new(state);
                said.tx(done);
                said
            };
            said.deliver();
            drop(guard);
            Ok(())
        }

        /// Stops sending, as Zephyr's `uart_tx_abort`: [`UartEvent::TxAborted`] says how far it got.
        pub fn tx_abort(&'static self) -> Result<(), UartError> {
            self.check_async()?;
            let mut guard = KernelGuard::lock();
            let said = {
                self.uart.tx_irq(false);
                let state = self.state(&mut guard);
                let aborted = state.tx.abort().ok_or(UartError::NotEnabled)?;
                let mut said = Said::new(state);
                said.tx(Some(aborted));
                said
            };
            said.deliver();
            drop(guard);
            Ok(())
        }

        /// Starts receiving into `buf`, as Zephyr's `uart_rx_enable`, saying what's come after
        /// `timeout` of quiet. What's waiting in the UART comes in first.
        pub fn rx_enable(
            &'static self,
            buf: &'static mut [u8],
            timeout: IdleTimeout,
        ) -> Result<(), (UartError, &'static mut [u8])> {
            if let Err(error) = self.check_async() {
                return Err((error, buf));
            }
            let mut guard = KernelGuard::lock();
            let said = {
                let state = self.state(&mut guard);
                let mut events = Events::new();
                state
                    .rx
                    .enable(RawBuf::new(buf), timeout, &mut events)
                    .map_err(|(error, buf)| (error, buf.into_inner()))?;
                let mut said = Said::new(state);
                said.rx(state, events);
                said
            };
            said.deliver();
            self.uart.rx_irq(true);
            // An interrupt latched only as bytes arrive, as a CMSDK's is, wouldn't say what came while it
            // was off: so look now.
            self.receive(&mut guard);
            Ok(())
        }

        /// The next buffer, as Zephyr's `uart_rx_buf_rsp`, in answer to [`UartEvent::RxBufRequest`].
        pub fn rx_buf_rsp(&'static self, buf: &'static mut [u8]) -> Result<(), (UartError, &'static mut [u8])> {
            let mut guard = KernelGuard::lock();
            self.state(&mut guard)
                .rx
                .provide(RawBuf::new(buf))
                .map_err(|(error, buf)| (error, buf.into_inner()))
        }

        /// Stops receiving, as Zephyr's `uart_rx_disable`, with what's arrived said and every buffer
        /// handed back. What's still in the UART stays there.
        pub fn rx_disable(&'static self) -> Result<(), UartError> {
            let mut guard = KernelGuard::lock();
            let said = {
                let state = self.state(&mut guard);
                let mut events = Events::new();
                state.rx.disable(&mut events)?;
                self.uart.rx_irq(false);
                self.idle.stop();
                let mut said = Said::new(state);
                said.rx(state, events);
                said
            };
            said.deliver();
            drop(guard);
            Ok(())
        }

        pub(super) fn async_interrupt(&'static self) {
            let mut guard = KernelGuard::lock();
            let said = {
                let state = self.state(&mut guard);
                let mut said = Said::new(state);
                if state.tx.is_busy() {
                    let done = state.tx.fill(|data| self.uart.fifo_fill(data));
                    if done.is_some() {
                        self.uart.tx_irq(false);
                    }
                    said.tx(done);
                } else {
                    self.uart.tx_irq(false);
                }
                said
            };
            said.deliver();
            self.receive(&mut guard);
        }

        /// Takes bytes from the UART for as long as there are some and somewhere to put them, saying
        /// what that does as it does it, so that a callback can give the next buffer in time.
        fn receive(&'static self, guard: &mut KernelGuard) {
            loop {
                let (said, timer, finished) = {
                    let state = self.state(guard);
                    let mut events = Events::new();
                    let mut finished = false;
                    while state.rx.wants_bytes() && events.is_empty() {
                        let mut byte = [0];
                        let (count, error) = self.uart.fifo_read(&mut byte);
                        if count == 1 {
                            state.rx.receive(byte[0], &mut events);
                        }
                        if let Some(why) = error {
                            state.rx.error(why, &mut events);
                        }
                        if count == 0 && error.is_none() {
                            break;
                        }
                    }
                    let mut timer = Timer::Leave;
                    if events.is_empty() {
                        timer = state.rx.end_of_burst(&mut events);
                        finished = true;
                    }
                    if !state.rx.wants_bytes() {
                        // Nowhere to put them, so they stay where they are, and stop interrupting.
                        self.uart.rx_irq(false);
                        timer = Timer::Stop;
                        finished = true;
                    }
                    let mut said = Said::new(state);
                    said.rx(state, events);
                    (said, timer, finished)
                };
                match timer {
                    Timer::Leave => {}
                    Timer::Stop => self.idle.stop(),
                    Timer::Restart(us) => {
                        // The kernel's timers count milliseconds, so this is at least one, rounded up.
                        let ms = u64::from(us).div_ceil(1000).max(1);
                        // That only fails with every timer slot in the kernel taken by others, in which
                        // case nothing's said until a buffer's full.
                        let _ = self.idle.start(ms, 0);
                    }
                }
                said.deliver();
                if finished {
                    return;
                }
            }
        }

        #[doc(hidden)]
        pub fn on_idle(&'static self) {
            let mut guard = KernelGuard::lock();
            let said = {
                let state = self.state(&mut guard);
                let mut events = Events::new();
                state.rx.idle(&mut events);
                let mut said = Said::new(state);
                said.rx(state, events);
                said
            };
            said.deliver();
        }
    }
}

/// Makes a [`Port`] of a UART: `uart_port!(pub NAME, Type, &UART, (line, priority), tx_line)`, with
/// `tx_line` an `Option<(u32, u8)>` for a transmitter on a line of its own.
#[macro_export]
macro_rules! uart_port {
    ($vis:vis $name:ident, $ty:ty, $uart:expr, $rx_line:expr, $tx_line:expr) => {
        $vis static $name: $crate::uart::Port<$ty> = {
            fn handler() {
                $name.on_interrupt();
            }
            #[cfg(CONFIG_UART_ASYNC_API)]
            fn idle() {
                $name.on_idle();
            }
            #[cfg(CONFIG_UART_ASYNC_API)]
            static IDLE: $crate::sync::Timer = $crate::sync::Timer::new(Some(idle));
            $crate::uart::Port::new(
                $uart,
                $rx_line,
                $tx_line,
                handler,
                #[cfg(CONFIG_UART_ASYNC_API)]
                &IDLE,
            )
        };
    };
}

uart_port!(
    pub CONSOLE,
    hermes_drivers::serial::ConsoleDevice,
    &hermes_drivers::serial::CONSOLE,
    (hermes_dt::chosen::console::IRQ, hermes_dt::chosen::console::IRQ_PRIORITY),
    hermes_drivers::serial::CONSOLE_TX_IRQ
);
