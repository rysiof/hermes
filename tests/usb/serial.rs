//! QEMU's `usb-serial`, an FTDI FT232, whose line is a socket to `tools/qemu_runner/serial_peer.py` on the
//! host, which answers each line with `HOST: ` and the line in capitals, and is checked after the run for
//! what it was sent.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use hermes::usb::{self, Class, ClassKind, Speed, UsbSerial};
use hermes_drivers::serial::Uart;

const WAIT_MS: u64 = 5_000;

fn port() -> &'static UsbSerial {
    usb::wait_for(ClassKind::Serial, 0, 10_000).unwrap();
    usb::serial(0).unwrap()
}

/// Everything up to and with the next newline.
fn line(port: &UsbSerial) -> Vec<u8> {
    let mut line = Vec::new();
    let deadline = hermes::time::uptime_millis() + WAIT_MS;
    while hermes::time::uptime_millis() < deadline {
        let mut chunk = [0u8; 100];
        let length = port.read(&mut chunk[..1], 100).unwrap();
        line.extend_from_slice(&chunk[..length]);
        if line.ends_with(b"\n") {
            return line;
        }
    }
    panic!("no line came, only {:?}", core::str::from_utf8(&line));
}

fn reply(sent: &[u8]) -> Vec<u8> {
    let mut expected = b"HOST: ".to_vec();
    expected.extend(sent.iter().map(u8::to_ascii_uppercase));
    expected
}

hermes::ktest! {
    fn it_is_an_ftdi() {
        port();
        let mut found = 0;
        usb::for_each_device(|device| {
            found += 1;
            assert!(matches!(device.class, Class::Ftdi { .. }));
            assert_eq!((device.info.device.vendor, device.info.device.product), (0x0403, 0x6001));
            assert_eq!(device.speed, Speed::Full);
            assert!(device.driven);
        })
        .unwrap();
        assert_eq!(found, 1);
    }

    fn a_line_goes_to_the_host_and_its_answer_comes_back() {
        let port = port();
        port.write(b"hello from hermes\n").unwrap();
        assert_eq!(line(port), reply(b"hello from hermes\n"));
    }

    fn a_long_line_comes_back_whole_across_many_packets() {
        let port = port();
        // Many times the 64 bytes of a packet, each of which has its own two bytes of status.
        let sent: Vec<u8> = (0..2000).map(|i| b'a' + (i % 26) as u8).chain([b'\n']).collect();
        port.write(&sent).unwrap();
        assert_eq!(line(port), reply(&sent));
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
        assert_eq!(got, reply(b"by the byte\n"));
    }

    fn nothing_comes_when_nothing_was_sent() {
        let port = port();
        let mut buffer = [0u8; 16];
        assert_eq!(port.read(&mut buffer, 200), Ok(0));
        assert_eq!(port.poll_in(), None);
    }
}

hermes::ktest_main!("usb_serial");
