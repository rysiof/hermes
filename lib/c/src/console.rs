//! The console, the log, and the end of the image, for C.

use core::ffi::{c_char, c_int};
use hermes::ExitCode;

hermes::log_module!(c, Debug);

/// The bytes C gives, as text, a whole message at once. What isn't UTF-8 goes out as it is, a byte at a
/// time, as a terminal would see it from a C program: the console's print takes `str`.
pub fn write(bytes: &[u8]) {
    match core::str::from_utf8(bytes) {
        Ok(text) => hermes::print!("{}", text),
        Err(_) => {
            struct Raw<'a>(&'a [u8]);
            impl core::fmt::Display for Raw<'_> {
                fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                    for &byte in self.0 {
                        core::fmt::Write::write_char(f, char::from(byte))?;
                    }
                    Ok(())
                }
            }
            hermes::print!("{}", Raw(bytes));
        }
    }
}

/// # Safety
/// `data` is `length` bytes C can read.
#[unsafe(no_mangle)]
unsafe extern "C" fn __hermes_console_write(data: *const c_char, length: usize) {
    if data.is_null() || length == 0 {
        return;
    }
    // SAFETY: the caller's word: `length` readable bytes at `data`.
    write(unsafe { core::slice::from_raw_parts(data.cast::<u8>(), length) });
}

/// # Safety
/// As for `__hermes_console_write`.
#[unsafe(no_mangle)]
unsafe extern "C" fn __hermes_log_write(level: c_int, data: *const c_char, length: usize) {
    let bytes = if data.is_null() {
        &[][..]
    } else {
        // SAFETY: as the caller says.
        unsafe { core::slice::from_raw_parts(data.cast::<u8>(), length) }
    };
    let text = core::str::from_utf8(bytes).unwrap_or("<not UTF-8>");
    let text = text.strip_suffix('\n').unwrap_or(text);
    match level {
        1 => hermes::log_error!("{}", text),
        2 => hermes::log_warn!("{}", text),
        3 => hermes::log_info!("{}", text),
        _ => hermes::log_debug!("{}", text),
    }
    #[cfg(not(CONFIG_LOG))]
    hermes::println!(
        "<{}> c: {}",
        match level {
            1 => "err",
            2 => "wrn",
            3 => "inf",
            _ => "dbg",
        },
        text
    );
}

/// Ends the image: 0 as success, anything else as failure, once what's printed has gone out.
#[unsafe(no_mangle)]
extern "C" fn __hermes_exit(status: c_int) -> ! {
    hermes::exit(if status == 0 {
        ExitCode::Success
    } else {
        ExitCode::Failure
    })
}

#[unsafe(no_mangle)]
extern "C" fn hermes_exit(status: c_int) -> ! {
    // SAFETY: the C library's exit, which runs atexit's functions and then this module's.
    unsafe { exit(status) }
}

unsafe extern "C" {
    fn exit(status: c_int) -> !;
}
