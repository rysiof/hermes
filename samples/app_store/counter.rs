//! An app that counts visits in the key-value service, a few milliseconds apart, while the service
//! is replaced under it. It loses none of them. It keeps going until it's seen the newer version, so
//! that the sample always shows that, however fast the board.
#![no_std]
#![no_main]

mod client;
mod protocol;

use protocol::Request;

const VISITS: u32 = 20;

fn main() {
    let mut kv = client::Kv::new();
    let mut version = kv.value(Request::Version).unwrap();
    hermes_user::uprintln!(
        "[counter] counting at least {} visits, with kv version {}",
        VISITS,
        version
    );
    let mut counted = 0;
    while counted < VISITS || version < 2 {
        kv.value(Request::Add("visits", 1)).unwrap();
        counted += 1;
        let now = kv.value(Request::Version).unwrap();
        if now != version {
            hermes_user::uprintln!("[counter] kv is version {} now", now);
            version = now;
        }
        hermes_user::sleep(5);
    }
    let total = kv.value(Request::Get("visits")).unwrap();
    hermes_user::uprintln!("[counter] counted {} visits, and kv says {}", counted, total);
}

hermes_user::app!(name = "counter", stack = 8192, priority = 12, main);
