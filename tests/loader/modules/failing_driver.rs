//! A driver whose hardware isn't there.
#![no_std]
#![no_main]

use hermes_driver as driver;

fn init() -> usize {
    42
}

fn exit() {}

driver::driver!(name = "failing_driver", init = init, exit = exit);
