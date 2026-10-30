//! A panic in a module ends the module, with a code saying so.
#![no_std]
#![no_main]

fn main() {
    panic!("on purpose");
}

hermes_user::app!(name = "guest_panics", stack = 8192, priority = 12, main);
