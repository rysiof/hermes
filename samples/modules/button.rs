//! A driver for a button that isn't there, wired to the line software can raise. It might share
//! that line with others, so it says whether the interrupt was its own, as it always is here.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes_driver as driver;

static PRESSES: AtomicU32 = AtomicU32::new(0);

extern "C" fn on_press(_arg: usize) -> u32 {
    PRESSES.fetch_add(1, SeqCst);
    1
}

extern "C" fn on_call(_arg: usize, _request: *const u8, _len: usize, reply: *mut u8, capacity: usize) -> usize {
    if capacity < 4 {
        return driver::Error::TooBig.to_wire();
    }
    let presses = PRESSES.load(SeqCst).to_le_bytes();
    // SAFETY: the kernel checked the caller's buffer, which has room as just checked.
    unsafe { core::ptr::copy_nonoverlapping(presses.as_ptr(), reply, 4) };
    4
}

fn init() -> usize {
    driver::print("[button] driver loaded\n");
    let connected = driver::irq_connect_shared(driver::soft_line(), 1, on_press, 0);
    let registered = driver::service_register("button", on_call, 0);
    if connected.is_ok() && registered.is_ok() { 0 } else { 1 }
}

// This sample never unloads it.
fn exit() {}

driver::driver!(name = "button", init = init, exit = exit);
