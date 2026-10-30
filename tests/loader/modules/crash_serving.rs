//! A service that dies while holding a caller's request, on the third call.
#![no_std]
#![no_main]

fn main() {
    let service = hermes_user::service_register("fragile").unwrap();
    let mut buffer = [0u8; 16];
    let mut calls = 0;
    loop {
        let received = hermes_user::ipc_receive(service, &mut buffer).unwrap();
        calls += 1;
        if calls == 3 {
            panic!("on purpose");
        }
        hermes_user::ipc_reply(received.token, b"ok").unwrap();
    }
}

hermes_user::service!(name = "fragile", stack = 8192, priority = 10, main);
