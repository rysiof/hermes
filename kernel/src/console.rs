//! The chosen console: formatted output, and with `CONFIG_CONSOLE_INPUT`, what's typed at it.

use core::fmt::{self, Write};
use hermes_drivers::serial::{CONSOLE, Uart};

struct Console {
    /// The last byte written, as the shell needs to know if that ended a line.
    #[cfg(CONFIG_SHELL)]
    last: Option<u8>,
}

impl Console {
    const fn new() -> Self {
        Self {
            #[cfg(CONFIG_SHELL)]
            last: None,
        }
    }

    fn put(&mut self, byte: u8) {
        #[cfg(CONFIG_SEMIHOST_CONSOLE)]
        crate::semihost::poll_out(byte);
        #[cfg(not(CONFIG_SEMIHOST_CONSOLE))]
        CONSOLE.putc(byte);
        #[cfg(CONFIG_SHELL)]
        {
            self.last = Some(byte);
        }
    }
}

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            self.put(byte);
        }
        Ok(())
    }
}

/// Everything printed goes through here, with whole messages kept together, whichever thread or
/// handler prints them, and out of the way of a prompt if there's one on the screen.
fn with_masked<R>(body: impl FnOnce(&mut Console) -> R) -> R {
    #[cfg(CONFIG_SHELL)]
    let mut guard = crate::lock::KernelGuard::lock();
    #[cfg(not(CONFIG_SHELL))]
    let _guard = crate::lock::KernelGuard::lock();
    #[cfg(CONFIG_SHELL)]
    crate::shell::before_output(&mut guard.token);
    let mut console = Console::new();
    let result = body(&mut console);
    #[cfg(CONFIG_SHELL)]
    crate::shell::after_output(&mut guard.token, console.last);
    result
}

#[doc(hidden)]
/// Everything printed so far reaches the port's far side, for just before the machine stops.
pub fn drain() {
    CONSOLE.drain();
}

pub fn _print(args: fmt::Arguments) {
    // The console cannot fail.
    with_masked(|console| {
        let _ = console.write_fmt(args);
    });
}

/// Writes bytes as they are, from somewhere that can't be asked to format them.
#[cfg(CONFIG_USERSPACE)]
pub(crate) fn write_raw(mut next: impl FnMut() -> Option<u8>) {
    with_masked(|console| {
        while let Some(byte) = next() {
            console.put(byte);
        }
    });
}

/// Lets `body` write to the console, with nothing else getting in. The log's console backend
/// goes through here, and so can't split anyone's line, nor have its own split.
#[cfg(CONFIG_LOG_BACKEND_CONSOLE)]
pub(crate) fn with_console(body: impl FnOnce(&mut dyn Write)) {
    with_masked(|console| body(console));
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => { $crate::console::_print(core::format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => {
        $crate::console::_print(core::format_args!("{}\n", core::format_args!($($arg)*)))
    };
}

/// What arrives at the console. Bytes are taken by the receive interrupt into a ring buffer, for
/// whoever reads them. Those that arrive with the buffer full are dropped and counted.
#[cfg(CONFIG_CONSOLE_INPUT)]
pub mod input {
    use crate::irq;
    use crate::lock::{KCell, KernelGuard};
    use crate::sync::{Semaphore, WaitError};
    use crate::time::Timeout;
    use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
    #[cfg(not(target_has_atomic = "ptr"))]
    use hermes_arch_api::atomic::*;
    use hermes_drivers::serial::{CONSOLE, Uart};
    use hermes_dt::chosen::console as node;
    use hermes_kcore::sync::ring::Ring;

    const SIZE: usize = hermes_config::CONSOLE_INPUT_BUFFER_SIZE as usize;

    static RING: KCell<Ring<u8, SIZE>> = KCell::new(Ring::new(0));
    /// Says there may be something in the ring, so at most one unit is ever needed.
    static AVAILABLE: Semaphore = Semaphore::new(0, 1);
    static INTERRUPTS: AtomicU32 = AtomicU32::new(0);
    static RECEIVED: AtomicU32 = AtomicU32::new(0);
    static DROPPED: AtomicU32 = AtomicU32::new(0);

    /// What has come in since boot.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Stats {
        /// Receive interrupts taken. Zero with bytes received would mean the interrupt never came.
        pub interrupts: u32,
        /// Bytes taken from the port.
        pub received: u32,
        /// Those of them that found the buffer full.
        pub dropped: u32,
    }

    pub fn stats() -> Stats {
        Stats {
            interrupts: INTERRUPTS.load(Relaxed),
            received: RECEIVED.load(Relaxed),
            dropped: DROPPED.load(Relaxed),
        }
    }

    fn on_receive() {
        INTERRUPTS.fetch_add(1, Relaxed);
        let mut guard = KernelGuard::lock();
        let ring = RING.get(&mut guard.token);
        // Emptying the port is what stops the interrupt, room or not.
        while let Some(byte) = CONSOLE.poll_in() {
            RECEIVED.fetch_add(1, Relaxed);
            if ring.push(byte).is_err() {
                DROPPED.fetch_add(1, Relaxed);
            }
        }
        drop(guard);
        AVAILABLE.give();
    }

    /// With interrupts still masked. Bytes that came before this are in the UART if it could keep
    /// them, and they raise the interrupt as soon as that's allowed.
    pub(crate) fn init() {
        irq::connect(node::IRQ, node::IRQ_PRIORITY, on_receive).expect("the console's interrupt line is in use");
        CONSOLE.rx_interrupt(true);
    }

    /// The next byte, if there's one already.
    pub fn try_read() -> Option<u8> {
        let mut guard = KernelGuard::lock();
        RING.get(&mut guard.token).pop()
    }

    /// Waits up to `timeout` for the next byte. With more than one reader, each byte goes to one.
    pub fn read(timeout: Timeout) -> Result<u8, WaitError> {
        loop {
            if let Some(byte) = try_read() {
                return Ok(byte);
            }
            AVAILABLE.take(timeout)?;
        }
    }
}
