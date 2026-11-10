//! A Hermes CDC ACM device in another machine, `tests/usbd:acm_device`, plugged into this machine's
//! `qemu-xhci` by QEMU's `usb-redir` and the usbredir protocol between: found and driven by the host stack
//! of §7.44, as a serial port. The device answers each line in capitals.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use hermes::usb::{self, Class, ClassKind, Speed, UsbSerial};
use hermes_drivers::serial::Uart;

const WAIT_MS: u64 = 10_000;

fn port() -> &'static UsbSerial {
    // The device's machine starts after this one, and its image has to boot before it's plugged in.
    usb::wait_for(ClassKind::Serial, 0, 30_000).unwrap();
    usb::serial(0).unwrap()
}

/// Everything up to and with the next newline.
fn line(port: &UsbSerial) -> Vec<u8> {
    let mut line = Vec::new();
    let deadline = hermes::time::uptime_millis() + WAIT_MS;
    while hermes::time::uptime_millis() < deadline {
        let mut chunk = [0u8; 1];
        let length = port.read(&mut chunk, 100).unwrap();
        line.extend_from_slice(&chunk[..length]);
        if line.ends_with(b"\n") {
            return line;
        }
    }
    panic!("no line came, only {:?}", core::str::from_utf8(&line));
}

hermes::ktest! {
    fn it_is_found_as_a_cdc_acm_port_at_high_speed() {
        port();
        let mut found = 0;
        usb::for_each_device(|device| {
            found += 1;
            assert!(matches!(device.class, Class::CdcAcm { max_packet: 512, .. }), "{:?}", device.class);
            assert_eq!((device.info.device.vendor, device.info.device.product), (0x2fe3, 0x0001));
            assert_eq!((device.info.device.class, device.info.device.usb), (0xef, 0x0201));
            assert_eq!(device.info.manufacturer.as_str(), "Hermes");
            assert_eq!(device.info.product.as_str(), "Hermes CDC ACM");
            assert_eq!(device.info.serial.as_str(), "0123456789ABCDEF");
            assert_eq!(device.speed, Speed::High);
            assert!(device.driven);
        })
        .unwrap();
        assert_eq!(found, 1);
    }

    fn the_line_coding_the_host_set_is_the_devices() {
        let port = port();
        port.write(b"LINE?\n").unwrap();
        assert_eq!(line(port), b"LINE 115200 801\n");
    }

    fn a_line_goes_to_the_device_and_comes_back_in_capitals() {
        let port = port();
        port.write(b"hello from the host\n").unwrap();
        assert_eq!(line(port), b"HELLO FROM THE HOST\n");
    }

    fn a_long_line_comes_back_whole_across_many_packets() {
        let port = port();
        // Several of the 512 bytes of a high speed packet, and more than the device's rings hold.
        let sent: Vec<u8> = (0..3000).map(|i| b'a' + (i % 26) as u8).chain(*b"\n").collect();
        port.write(&sent).unwrap();
        let expected: Vec<u8> = sent.iter().map(u8::to_ascii_uppercase).collect();
        let mut got = Vec::new();
        let deadline = hermes::time::uptime_millis() + WAIT_MS;
        while !got.ends_with(b"\n") && hermes::time::uptime_millis() < deadline {
            let mut chunk = [0u8; 600];
            let length = port.read(&mut chunk, 100).unwrap();
            got.extend_from_slice(&chunk[..length]);
        }
        assert_eq!(got.len(), expected.len());
        assert_eq!(got, expected);
    }

    fn it_is_a_uart_a_byte_at_a_time() {
        let port = port();
        for byte in b"by the byte\n" {
            port.putc(*byte);
        }
        let mut got = Vec::new();
        let deadline = hermes::time::uptime_millis() + WAIT_MS;
        while !got.ends_with(b"\n") && hermes::time::uptime_millis() < deadline {
            match port.poll_in() {
                Some(byte) => got.push(byte),
                None => hermes::thread::sleep(1),
            }
        }
        assert_eq!(got, b"BY THE BYTE\n");
    }
}

hermes::ktest_main!("usbd_redir_acm");
