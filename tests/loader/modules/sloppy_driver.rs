//! A driver that forgets to disconnect, so the kernel mustn't let its code go.
#![no_std]
#![no_main]

use hermes_driver as driver;

extern "C" fn on_irq(_arg: usize) -> u32 {
    0
}

fn init() -> usize {
    match driver::irq_connect_shared(driver::soft_line(), 1, on_irq, 0) {
        Ok(_) => 0,
        Err(_) => 1,
    }
}

fn exit() {}

driver::driver!(name = "sloppy_driver", init = init, exit = exit);
