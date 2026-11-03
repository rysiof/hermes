//! Version 1 of the key-value service.
#![no_std]
#![no_main]

mod kv;
mod protocol;

fn main() {
    kv::serve(1);
}

hermes_user::service!(name = "kv_v1", stack = 8192, priority = 10, main);
