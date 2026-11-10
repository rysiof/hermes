//! The device stack on Zephyr's virtual bus, `UDC_VIRTUAL` and `UHC_VIRTUAL`: a composite device of CDC ACM,
//! a HID keyboard and a mass storage disk, enumerated and used by the host side's own class drivers from
//! `hermes_kcore::usb` in the same image, while the device's application runs in a thread of its own.
//! Both ends are Hermes, so this shows they agree, on every board.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use hermes::usbd::{self, Identity, Speed, State};
use hermes_kcore::input::{EV_KEY, KEY_A};
use hermes_kcore::usb::desc::TransferKind;
use hermes_kcore::usb::enumerate::{self, Class, DeviceInfo};
use hermes_kcore::usb::hid::{BootKeyboard, start_boot_keyboard};
use hermes_kcore::usb::msc::Bot;
use hermes_kcore::usb::serial::{LineCoding, start_cdc_acm};
use hermes_kcore::usb::{Pipes, Setup};

const PATIENCE_MS: u64 = 5_000;

/// The device's application: what comes over CDC ACM goes back in capitals.
fn echo() {
    let port = usbd::cdc_acm::port();
    let mut buffer = [0u8; 256];
    loop {
        let length = port.read(&mut buffer, 1_000);
        buffer[..length].make_ascii_uppercase();
        let mut sent = 0;
        while sent < length {
            sent += port.write(&buffer[sent..length], 1_000);
        }
    }
}

hermes::thread!(ECHO, stack = 4096, priority = 10, echo);

fn enabled() {
    if usbd::state().is_none() {
        usbd::enable(Identity::zephyr(0x0007, "Hermes composite"), Speed::High).unwrap();
        ECHO.start();
    }
}

/// Plugged in, described and configured, as a host does.
fn configured() -> (usbd::virtual_bus::Host, DeviceInfo) {
    enabled();
    let mut host = usbd::virtual_bus::host(PATIENCE_MS);
    host.attach(3).unwrap();
    let info = enumerate::describe(&mut host).unwrap();
    host.configure(1).unwrap();
    (host, info)
}

fn find(info: &DeviceInfo, class: u8, kind: TransferKind, is_in: bool) -> (u8, u8) {
    let interface = info
        .configuration
        .interfaces()
        .iter()
        .find(|interface| interface.class == class)
        .unwrap();
    (interface.number, interface.find(kind, is_in).unwrap().address)
}

hermes::ktest! {
    fn the_host_finds_a_composite_device() {
        let (_, info) = configured();
        assert_eq!((info.device.vendor, info.device.product), (0x2fe3, 0x0007));
        assert_eq!((info.device.class, info.device.subclass, info.device.protocol), (0xef, 2, 1));
        assert_eq!(info.manufacturer.as_str(), "Hermes");
        assert_eq!(info.product.as_str(), "Hermes composite");
        let classes: Vec<u8> = info.configuration.interfaces().iter().map(|i| i.class).collect();
        assert_eq!(classes, [2, 0x0a, 3, 8]);
        // The first interface the host has a driver for is CDC ACM's.
        assert!(matches!(enumerate::classify(&info), Class::CdcAcm { bulk_in: 0x82, bulk_out: 0x01, .. }));
        assert_eq!(usbd::state(), Some(State::Configured));
        assert_eq!(usbd::address(), Some((3, 1)));
    }

    fn cdc_acm_lines_go_both_ways() {
        let (mut host, info) = configured();
        let Class::CdcAcm { control, bulk_in, bulk_out, .. } = enumerate::classify(&info) else {
            panic!("no CDC ACM");
        };
        let line = LineCoding { baud: 9600, data_bits: 8, parity: 0, stop_bits: 1 };
        start_cdc_acm(&mut host, control, line).unwrap();
        assert_eq!(usbd::cdc_acm::port().line_coding().baud, 9600);
        assert_eq!(usbd::cdc_acm::port().control_lines(), 3);
        // More than a packet each way, and more than the device's rings hold at once.
        let sent: Vec<u8> = (0..3000).map(|i| b'a' + (i % 26) as u8).collect();
        let mut got = Vec::new();
        let mut buffer = vec![0u8; 512];
        let mut so_far = 0;
        for chunk in sent.chunks(700) {
            host.bulk_out(bulk_out, chunk).unwrap();
            so_far += chunk.len();
            while got.len() < so_far {
                let length = host.bulk_in(bulk_in, &mut buffer).unwrap();
                got.extend_from_slice(&buffer[..length]);
            }
        }
        let upper: Vec<u8> = sent.iter().map(u8::to_ascii_uppercase).collect();
        assert_eq!(got.len(), upper.len());
        assert_eq!(got, upper);
    }

    fn a_boot_keyboard_reports_keys_and_takes_leds() {
        let (mut host, info) = configured();
        let (interface, endpoint) = find(&info, 3, TransferKind::Interrupt, true);
        start_boot_keyboard(&mut host, interface).unwrap();
        assert_eq!(usbd::hid::protocol(), usbd::hid::BOOT_PROTOCOL);
        assert!(usbd::hid::submit(usbd::hid::keys(0, Some(4)), 1_000));
        assert!(usbd::hid::submit(usbd::hid::keys(0, None), 1_000));
        let mut keyboard = BootKeyboard::new();
        let mut keys = Vec::new();
        for _ in 0..2 {
            let mut report = [0u8; 8];
            assert_eq!(host.bulk_in(endpoint, &mut report), Ok(8));
            keyboard.report(&report, |event| {
                if event.kind == EV_KEY {
                    keys.push((event.code, event.value));
                }
            });
        }
        assert_eq!(keys, [(KEY_A, 1), (KEY_A, 0)]);
        // Caps Lock, by SET_REPORT.
        let set_report = Setup::new(0x21, 0x09, 0x0200, u16::from(interface), 1);
        host.control_out(set_report, &[2]).unwrap();
        assert_eq!(usbd::hid::leds(), 2);
    }

    fn a_disk_is_written_and_read_by_the_host() {
        let (mut host, info) = configured();
        let (interface, bulk_in) = find(&info, 8, TransferKind::Bulk, true);
        let (_, bulk_out) = find(&info, 8, TransferKind::Bulk, false);
        let mut first = [0u8; 512];
        first[..13].copy_from_slice(b"from hermes\n\0");
        assert!(usbd::msc::write_block(0, &first));
        let mut bot = Bot::new(interface, bulk_in, bulk_out);
        let inquiry = bot.start(&mut host).unwrap();
        assert_eq!(&inquiry.vendor, b"Hermes  ");
        assert_eq!(bot.blocks, usbd::msc::BLOCKS as u64);
        let mut back = [0u8; 512];
        bot.read(&mut host, 0, &mut back).unwrap();
        assert_eq!(back, first);
        let data: Vec<u8> = (0..4 * 512).map(|i| (i * 7) as u8).collect();
        bot.write(&mut host, 2, &data).unwrap();
        for (index, expected) in data.chunks(512).enumerate() {
            let mut block = [0u8; 512];
            assert!(usbd::msc::read_block(2 + index, &mut block));
            assert_eq!(&block[..], expected);
        }
    }
}

hermes::ktest_main!("usbd_virtual");
