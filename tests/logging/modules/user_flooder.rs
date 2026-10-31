//! Spends all its allowance. It exits with 1 if it didn't start out with a full one, which a new
//! domain should, whatever the last one to have its number did.
#![no_std]
#![no_main]

use hermes_user::LogLevel;

const BURST: usize = 20;

fn main() {
    let mut taken = 0;
    for _ in 0..BURST {
        if hermes_user::log(LogLevel::Debug, "user_flooder", b"flood") == Ok(true) {
            taken += 1;
        }
    }
    hermes_user::exit(usize::from(taken != BURST));
}

hermes_user::app!(name = "user_flooder", stack = 8192, priority = 12, main);
