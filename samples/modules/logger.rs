//! A service: numbers each line it's sent, prints it, and replies with the number.
#![no_std]
#![no_main]

fn main() {
    let service = hermes_user::service_register("logger").unwrap();
    let mut line = [0u8; 80];
    let mut number = 0u32;
    loop {
        let Ok(received) = hermes_user::ipc_receive(service, &mut line) else {
            continue;
        };
        number += 1;
        let text = core::str::from_utf8(&line[..received.request_len]).unwrap_or("?");
        hermes_user::uprintln!("[logger] {}: {}", number, text);
        let _ = hermes_user::ipc_reply(received.token, &number.to_le_bytes());
    }
}

hermes_user::service!(name = "logger", stack = 8192, priority = 10, main);
