//! An app: finds the logger, however long it takes to come up, and has it log a few lines.
#![no_std]
#![no_main]

fn main() {
    let logger = loop {
        match hermes_user::service_lookup("logger") {
            Ok(logger) => break logger,
            Err(_) => hermes_user::sleep(1),
        }
    };
    for line in ["hello", "from another", "memory domain"] {
        let mut number = [0u8; 4];
        hermes_user::ipc_call(logger, line.as_bytes(), &mut number).unwrap();
    }
}

hermes_user::app!(name = "greeter", stack = 8192, priority = 12, main);
