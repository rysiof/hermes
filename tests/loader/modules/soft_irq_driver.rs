//! A driver: it owns memory in the kernel, serves one source on the shared soft line, and offers
//! a service reporting how many interrupts it has seen.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes_driver as driver;

static COUNT: AtomicU32 = AtomicU32::new(0);
static CONNECTION: AtomicUsize = AtomicUsize::new(0);
static REGISTRATION: AtomicUsize = AtomicUsize::new(0);
static BLOCK: AtomicUsize = AtomicUsize::new(0);

extern "C" fn on_irq(_arg: usize) -> u32 {
    COUNT.fetch_add(1, SeqCst);
    1
}

extern "C" fn on_call(_arg: usize, _request: *const u8, _request_len: usize, reply: *mut u8, capacity: usize) -> usize {
    if capacity < 4 {
        return driver::Error::TooBig.to_wire();
    }
    let value = COUNT.load(SeqCst).to_le_bytes();
    // SAFETY: the kernel checked the buffer for the caller, and it holds at least 4 bytes.
    unsafe { core::ptr::copy_nonoverlapping(value.as_ptr(), reply, 4) };
    4
}

fn init() -> usize {
    driver::print("soft_irq_driver: hello from the kernel\n");
    let connection = match driver::irq_connect_shared(driver::soft_line(), 1, on_irq, 0) {
        Ok(connection) => connection,
        Err(_) => return 1,
    };
    let registration = match driver::service_register("soft_irq_count", on_call, 0) {
        Ok(registration) => registration,
        Err(_) => return 2,
    };
    // SAFETY: both are plain data, kept for `exit`.
    unsafe {
        CONNECTION.store(
            core::mem::transmute::<driver::IrqConnection, i64>(connection) as usize,
            SeqCst,
        );
        REGISTRATION.store(
            core::mem::transmute::<driver::ServiceRegistration, i64>(registration) as usize,
            SeqCst,
        );
    }
    driver::raise_soft();
    0
}

fn exit() {
    // SAFETY: stored by `init`.
    unsafe {
        driver::irq_disconnect(core::mem::transmute::<i64, driver::IrqConnection>(
            CONNECTION.load(SeqCst) as i64,
        ));
        driver::service_unregister(core::mem::transmute::<i64, driver::ServiceRegistration>(
            REGISTRATION.load(SeqCst) as i64,
        ));
    }
    let _ = BLOCK.load(SeqCst);
    driver::print("soft_irq_driver: goodbye\n");
}

driver::driver!(name = "soft_irq_driver", init = init, exit = exit);
