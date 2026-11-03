//! Version 2 of the key-value service.
#![no_std]
#![no_main]

mod kv;
mod protocol;

fn main() {
    kv::serve(2);
}

hermes_user::service!(name = "kv_v2", stack = 8192, priority = 10, main);
