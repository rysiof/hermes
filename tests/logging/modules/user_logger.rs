//! A module logs as anything in user mode does, and the kernel checks it as it does anyone.
#![no_std]
#![no_main]

use hermes_user::{Error, LogLevel};

fn main() {
    let mut failures = 0;
    let mut check = |ok: bool| {
        if !ok {
            failures += 1;
        }
    };
    check(hermes_user::ulog_info!("user_logger", "from a module: {}", 42) == Ok(true));
    // A module's memory is its own, and nobody else's is reachable from here.
    // SAFETY: never actually read, as the kernel refuses it.
    let wild = unsafe { core::slice::from_raw_parts((usize::MAX - 0xfff) as *const u8, 8) };
    check(hermes_user::log(LogLevel::Info, "user_logger", wild) == Err(Error::BadAddress));
    check(hermes_user::log(LogLevel::Info, "", b"x") == Err(Error::Invalid));
    hermes_user::exit(failures);
}

hermes_user::app!(name = "user_logger", stack = 8192, priority = 12, main);
