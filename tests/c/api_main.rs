//! The Rust half of `api.c`'s image: it starts C's `main`, and moves the simulated GPIO port's inputs when
//! C asks, as only the far side of a wire can. An image with both Rust and C in it, as one being ported a
//! file at a time would be.
#![no_std]
#![no_main]

extern crate hermes_c;

use core::ffi::c_int;
use hermes_drivers::gpio::sim::sim_gpio0::PORT as SIM;

#[unsafe(no_mangle)]
extern "C" fn test_gpio_drive(pin: u32, high: bool) -> c_int {
    match u8::try_from(pin).ok().map(|pin| SIM.drive(pin, high)) {
        Some(Ok(())) => 0,
        _ => -1,
    }
}

fn entry() {
    hermes_c::run_main(&[c"api"]);
}

hermes::main!(entry);
