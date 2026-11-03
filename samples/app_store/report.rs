//! An app that prints everything in the key-value service, and which version is keeping it.
#![no_std]
#![no_main]

mod client;
mod protocol;

use protocol::{MAX_REPLY, Request};

fn main() {
    let mut kv = client::Kv::new();
    let version = kv.value(Request::Version).unwrap();
    let mut reply = [0; MAX_REPLY];
    let len = kv.call(Request::Dump, &mut reply);
    // In order of name, as the service keeps them in the order they came.
    let mut entries = [("", 0); protocol::MAX_ENTRIES];
    let mut count = 0;
    for (slot, entry) in entries.iter_mut().zip(protocol::decode_dump(&reply[..len])) {
        *slot = entry;
        count += 1;
    }
    entries[..count].sort_unstable();
    hermes_user::uprintln!("[report] kv version {} holds:", version);
    for (key, value) in &entries[..count] {
        hermes_user::uprintln!("[report]   {} = {}", key, value);
    }
}

hermes_user::app!(name = "report", stack = 8192, priority = 12, main);
