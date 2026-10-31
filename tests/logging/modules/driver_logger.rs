//! A driver, which has a function for logging as it can't make system calls.
#![no_std]
#![no_main]

use hermes_driver as driver;

fn init() -> usize {
    driver::log(driver::LogLevel::Info, "driver_logger", "from a driver\n");
    0
}

fn exit() {}

driver::driver!(name = "driver_logger", init = init, exit = exit);
