//! An app with a bug that only shows the first time. The store restarts it, as its manifest asks,
//! and it gets it right the second time. It keeps count of its runs in the key-value service.
#![no_std]
#![no_main]

mod client;
mod protocol;

use protocol::Request;

fn main() {
    let run = client::Kv::new().value(Request::Add("flaky.runs", 1)).unwrap();
    hermes_user::uprintln!("[flaky] run {}", run);
    assert!(run > 1, "a bug that only shows the first time");
    hermes_user::uprintln!("[flaky] that went well");
}

hermes_user::app!(name = "flaky", stack = 8192, priority = 12, main);
