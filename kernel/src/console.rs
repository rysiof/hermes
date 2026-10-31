//! Formatted output on the chosen console.

use core::fmt::{self, Write};
use hermes_drivers::serial::{CONSOLE, Uart};

struct Console;

impl Write for Console {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            CONSOLE.putc(byte);
        }
        Ok(())
    }
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    // Whole messages stay together, whichever thread or handler prints them.
    let _guard = crate::lock::KernelGuard::lock();
    // The console cannot fail.
    let _ = Console.write_fmt(args);
}

/// Lets `body` write to the console, with nothing else getting in. The log's console backend
/// goes through here, and so can't split anyone's line, nor have its own split.
#[cfg(CONFIG_LOG_BACKEND_CONSOLE)]
pub(crate) fn with_console(body: impl FnOnce(&mut dyn Write)) {
    let _guard = crate::lock::KernelGuard::lock();
    body(&mut Console);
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
