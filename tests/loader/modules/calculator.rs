//! A service in user mode: requests are two u32s, and the reply is their sum and product.
#![no_std]
#![no_main]

fn main() {
    let service = hermes_user::service_register("calculator").unwrap();
    let mut buffer = [0u8; 64];
    loop {
        let received = match hermes_user::ipc_receive(service, &mut buffer) {
            Ok(received) => received,
            Err(_) => continue,
        };
        if received.request_len == 8 {
            let a = u32::from_le_bytes(buffer[0..4].try_into().unwrap());
            let b = u32::from_le_bytes(buffer[4..8].try_into().unwrap());
            let mut reply = [0u8; 8];
            reply[0..4].copy_from_slice(&(a + b).to_le_bytes());
            reply[4..8].copy_from_slice(&(a * b).to_le_bytes());
            let _ = hermes_user::ipc_reply(received.token, &reply);
        } else {
            let _ = hermes_user::ipc_reply(received.token, b"bad");
        }
    }
}

hermes_user::service!(name = "calculator", stack = 8192, priority = 10, main);
