//! A USB device for another machine: CDC ACM on usbredir's controller, whose bus is the board's second UART.
//! What comes from the host goes back in capitals; a line `BREAK?` is answered with how many breaks the host
//! has sent, and `LINE?` with its line coding as the host set it.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec::Vec;
use hermes::println;
use hermes::usbd::{self, Identity, Speed};

fn entry() {
    usbd::enable(Identity::zephyr(0x0001, "Hermes CDC ACM"), Speed::High).unwrap();
    println!("usbd: enabled");
    while !usbd::wait_configured(1_000) {}
    println!("usbd: configured at address {:?}", usbd::address());
    let port = usbd::cdc_acm::port();
    let mut line = Vec::new();
    let mut buffer = [0u8; 512];
    loop {
        let length = port.read(&mut buffer, 1_000);
        for &byte in &buffer[..length] {
            line.push(byte);
            if byte != b'\n' {
                continue;
            }
            let answer = match line.as_slice() {
                b"BREAK?\n" => format!("BREAKS {}\n", port.breaks()).into_bytes(),
                b"LINE?\n" => {
                    let coding = port.line_coding();
                    let answer = format!(
                        "LINE {} {}{}{}\n",
                        coding.baud, coding.data_bits, coding.parity, coding.stop_bits
                    );
                    println!("usbd: {}", answer.trim_end());
                    answer.into_bytes()
                }
                _ => line.iter().map(u8::to_ascii_uppercase).collect(),
            };
            let mut sent = 0;
            while sent < answer.len() {
                sent += port.write(&answer[sent..], 1_000);
            }
            line.clear();
        }
    }
}

hermes::main!(entry);
