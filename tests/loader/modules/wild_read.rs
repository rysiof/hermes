//! Reads what isn't its to read, until it's stopped.
#![no_std]
#![no_main]

fn main() {
    hermes_user::uprintln!("about to read something off limits");
    // The kernel's image starts at the load address's end of memory or below; none of it past
    // the shared code is this module's. A page of addresses going down from this code, and
    // then the start of the image, is sure to hit something that faults.
    let mut at = main as *const () as usize & !0xfff;
    loop {
        at = at.wrapping_sub(0x1000);
        // SAFETY: not at all, deliberately.
        let _ = unsafe { (at as *const u8).read_volatile() };
    }
}

hermes_user::app!(name = "wild_read", stack = 8192, priority = 12, main);
