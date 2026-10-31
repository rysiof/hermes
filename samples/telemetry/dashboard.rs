//! Asks the telemetry service for everything, a page at a time, and prints it.
#![no_std]
#![no_main]

use hermes_user::telemetry::{END, Kind, parse_reply, read_request};
use hermes_user::uprintln;

fn main() {
    let service = loop {
        match hermes_user::service_lookup("telemetry") {
            Ok(service) => break service,
            Err(_) => hermes_user::sleep(10),
        }
    };
    // Let the sensor get going first.
    hermes_user::sleep(500);
    let (mut cursor, mut reply) = (0, [0u8; 128]);
    uprintln!("dashboard:");
    loop {
        let Ok(len) = hermes_user::ipc_call(service, &read_request(cursor), &mut reply) else {
            uprintln!("  the service refused");
            return;
        };
        let Ok(page) = parse_reply(&reply[..len]) else {
            uprintln!("  a reply that can't be read");
            return;
        };
        for entry in page.entries().flatten() {
            let kind = if entry.kind == Kind::Counter {
                "counter"
            } else {
                "gauge"
            };
            uprintln!("  {}: {} ({})", entry.name, entry.value, kind);
        }
        if page.next == END {
            return;
        }
        cursor = page.next;
    }
}

hermes_user::app!(name = "dashboard", stack = 8192, priority = 20, main);
