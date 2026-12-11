//! CDC ECM against the virtual host: what Linux's `cdc_ether` asks for and sends, packet by packet.

use super::*;
use crate::usb::desc::{CONFIGURATION, STRING};
use crate::usb::request_type::{CLASS, DEVICE, INTERFACE as TO_INTERFACE};
use crate::usb::{Pipes, UsbError};
use crate::usbd::host::{DirectHost, VirtualHost};
use crate::usbd::{Device, Identity};

type Ecm = CdcEcm<2, 2>;

const HOST_MAC: [u8; 6] = [0x02, 0x48, 0x45, 0x52, 0x00, 0x01];
const NOTIFY_EP: u8 = 0x81;
const IN_EP: u8 = 0x82;
const OUT_EP: u8 = 0x01;

struct Bench {
    device: Device,
    ecm: Ecm,
    toggles: [u16; 2],
}

impl Bench {
    fn new(speed: Speed) -> Self {
        let mut ecm = Ecm::new(HOST_MAC);
        let device = Device::new(Identity::zephyr(2, "ECM"), speed, &mut [&mut ecm]).unwrap();
        let mut bench = Self {
            device,
            ecm,
            toggles: [0; 2],
        };
        bench.host(|host| host.attach(3)).unwrap();
        bench
    }

    fn host<R>(&mut self, f: impl FnOnce(&mut DirectHost<'_, '_, fn()>) -> R) -> R {
        let mut classes: [&mut dyn Class; 1] = [&mut self.ecm];
        let mut host = VirtualHost::new(&mut self.device, &mut classes, (|| {}) as fn(), 3).with_toggles(self.toggles);
        let result = f(&mut host);
        self.toggles = host.toggles();
        result
    }

    /// Configured, with the data interface in setting 1, as `cdc_ether` leaves it.
    fn started(speed: Speed) -> Self {
        let mut bench = Self::new(speed);
        bench.host(|host| {
            host.configure(1).unwrap();
            set_interface(host, 1, 1).unwrap();
        });
        bench
    }

    fn notification(&mut self) -> Result<([u8; 16], usize), UsbError> {
        self.host(|host| {
            let mut buffer = [0u8; 16];
            let length = host.bulk_in(NOTIFY_EP, &mut buffer)?;
            Ok((buffer, length))
        })
    }
}

fn set_interface(host: &mut impl Pipes, interface: u16, alternate: u16) -> Result<(), UsbError> {
    host.control_out(Setup::new(TO_INTERFACE, 11, alternate, interface, 0), &[])
}

fn ipv4_frame(total: usize) -> [u8; 1600] {
    let mut frame = [0u8; 1600];
    frame[..6].copy_from_slice(&[0x02, 0, 0, 0, 0, 2]);
    frame[6..12].copy_from_slice(&HOST_MAC);
    frame[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    frame[14] = 0x45;
    frame[16..18].copy_from_slice(&((total - 14) as u16).to_be_bytes());
    for (at, byte) in frame[34..total].iter_mut().enumerate() {
        *byte = (at % 251) as u8 + 1;
    }
    frame
}

#[test]
fn the_descriptors_are_what_cdc_ether_looks_for() {
    let mut bench = Bench::new(Speed::High);
    bench.host(|host| {
        let mut config = [0u8; 255];
        let length = host
            .control_in(Setup::get_descriptor(CONFIGURATION, 0, 0, 255), &mut config)
            .unwrap();
        let config = &config[..length];
        // The association, the communication interface, its header, union and Ethernet descriptors, the
        // notification endpoint, then the data interface's two settings, the second with the bulk pair.
        let mut at = 9;
        let mut seen = [0u8; 16];
        let mut count = 0;
        while at < config.len() {
            seen[count] = config[at + 1];
            count += 1;
            if config[at + 1] == CS_INTERFACE && config[at + 2] == ETHERNET_NETWORKING {
                let index = config[at + 3];
                let mut text = [0u8; 64];
                let got = host
                    .control_in(Setup::get_descriptor(STRING, index, 0x0409, 64), &mut text)
                    .unwrap();
                assert_eq!(got, 2 + 24);
                let digits: [u8; 12] = core::array::from_fn(|i| text[2 + 2 * i]);
                assert_eq!(&digits, b"024845520001");
                assert_eq!(u16::from_le_bytes([config[at + 8], config[at + 9]]), 1514);
            }
            if config[at + 1] == 4 {
                // Interface: number, setting, endpoints, class.
                let entry = (
                    config[at + 2],
                    config[at + 3],
                    config[at + 4],
                    config[at + 5],
                    config[at + 6],
                );
                assert!(
                    [(0, 0, 1, 2, 6), (1, 0, 0, 10, 0), (1, 1, 2, 10, 0)].contains(&entry),
                    "{entry:?}"
                );
            }
            at += usize::from(config[at]);
        }
        assert_eq!(&seen[..count], &[11, 4, 0x24, 0x24, 0x24, 5, 4, 4, 5, 5]);
    });
}

#[test]
fn nothing_moves_until_the_host_chooses_setting_one() {
    let mut bench = Bench::new(Speed::High);
    bench.host(|host| host.configure(1)).unwrap();
    assert!(!bench.ecm.is_up());
    assert!(!bench.ecm.send(&[1; 60]));
    bench.host(|host| set_interface(host, 1, 1)).unwrap();
    assert!(bench.ecm.is_up());
    // Setting 2 isn't there.
    assert_eq!(bench.host(|host| set_interface(host, 1, 2)), Err(UsbError::Stall));
    bench.host(|host| set_interface(host, 1, 0)).unwrap();
    assert!(!bench.ecm.is_up());
}

#[test]
fn the_host_hears_the_speed_and_then_the_connection() {
    let mut bench = Bench::started(Speed::High);
    let (speed, length) = bench.notification().unwrap();
    assert_eq!(length, 16);
    assert_eq!(&speed[..8], &[0xa1, CONNECTION_SPEED_CHANGE, 0, 0, 0, 0, 8, 0]);
    assert_eq!(u32::from_le_bytes(speed[8..12].try_into().unwrap()), 480_000_000);
    assert_eq!(u32::from_le_bytes(speed[12..16].try_into().unwrap()), 480_000_000);
    let (connection, length) = bench.notification().unwrap();
    assert_eq!(&connection[..length], &[0xa1, NETWORK_CONNECTION, 1, 0, 0, 0, 0, 0]);
    // Then nothing, until the link goes down.
    assert_eq!(bench.notification(), Err(UsbError::Timeout));
    bench.ecm.set_carrier(false);
    let (down, length) = bench.notification().unwrap();
    assert_eq!(&down[..length], &[0xa1, NETWORK_CONNECTION, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn frames_go_both_ways_ending_at_a_short_packet() {
    let mut bench = Bench::started(Speed::High);
    let frame = ipv4_frame(1514);
    bench.host(|host| host.bulk_out(OUT_EP, &frame[..1514])).unwrap();
    let mut out = [0u8; 1600];
    assert_eq!(bench.ecm.receive(&mut out), Some(1514));
    assert_eq!(&out[..1514], &frame[..1514]);
    assert_eq!(bench.ecm.receive(&mut out), None);

    assert!(bench.ecm.send(&frame[..100]));
    let mut buffer = [0u8; 2048];
    assert_eq!(bench.host(|host| host.bulk_in(IN_EP, &mut buffer)), Ok(100));
    assert_eq!(&buffer[..100], &frame[..100]);
    assert_eq!(bench.ecm.counts().sent, 1);
}

#[test]
fn a_frame_of_whole_packets_ends_with_a_zero_length_one() {
    let mut bench = Bench::started(Speed::High);
    let frame = ipv4_frame(1024);
    assert!(bench.ecm.send(&frame[..1024]));
    assert!(bench.ecm.send(&frame[..60]));
    let mut buffer = [0u8; 2048];
    // Without its zero-length packet the host would take the next frame as the rest of this one.
    assert_eq!(bench.host(|host| host.bulk_in(IN_EP, &mut buffer)), Ok(1024));
    assert_eq!(bench.host(|host| host.bulk_in(IN_EP, &mut buffer)), Ok(60));
}

#[test]
fn linux_s_byte_after_whole_packets_is_taken_off() {
    let mut bench = Bench::started(Speed::High);
    // 1024 bytes, two whole packets, with Linux's byte of 0 after them.
    let frame = ipv4_frame(1024);
    bench.host(|host| host.bulk_out(OUT_EP, &frame[..1025])).unwrap();
    let mut out = [0u8; 1600];
    assert_eq!(bench.ecm.receive(&mut out), Some(1024));
    assert_eq!(bench.ecm.counts().padding_removed, 1);
    // A frame whose last byte is a 0 of its own, as its header says, keeps it.
    let mut frame = ipv4_frame(513);
    frame[512] = 0;
    bench.host(|host| host.bulk_out(OUT_EP, &frame[..513])).unwrap();
    assert_eq!(bench.ecm.receive(&mut out), Some(513));
    assert_eq!(bench.ecm.counts().padding_removed, 1);
}

#[test]
fn a_frame_too_long_is_dropped_whole_and_the_next_one_comes_through() {
    let mut bench = Bench::started(Speed::High);
    let long = [0x55u8; 2000];
    bench.host(|host| host.bulk_out(OUT_EP, &long)).unwrap();
    let frame = ipv4_frame(200);
    bench.host(|host| host.bulk_out(OUT_EP, &frame[..200])).unwrap();
    let mut out = [0u8; 1600];
    assert_eq!(bench.ecm.receive(&mut out), Some(200));
    assert_eq!(&out[..200], &frame[..200]);
    assert_eq!(bench.ecm.counts().dropped, 1);
}

#[test]
fn a_full_queue_holds_the_host_back_rather_than_losing_frames() {
    let mut bench = Bench::started(Speed::High);
    let frame = ipv4_frame(100);
    bench.host(|host| host.bulk_out(OUT_EP, &frame[..100])).unwrap();
    bench.host(|host| host.bulk_out(OUT_EP, &frame[..100])).unwrap();
    // Two frames waiting: the third is NAKed until one's read.
    assert_eq!(
        bench.host(|host| host.bulk_out(OUT_EP, &frame[..100])),
        Err(UsbError::Timeout)
    );
    let mut out = [0u8; 1600];
    assert_eq!(bench.ecm.receive(&mut out), Some(100));
    bench.host(|host| host.bulk_out(OUT_EP, &frame[..100])).unwrap();
    assert_eq!(bench.ecm.counts().dropped, 0);
}

#[test]
fn the_packet_filter_is_taken_and_other_requests_refused() {
    let mut bench = Bench::started(Speed::Full);
    bench
        .host(|host| {
            host.control_out(
                Setup::new(CLASS | TO_INTERFACE, SET_ETHERNET_PACKET_FILTER, 0x0e, 0, 0),
                &[],
            )
        })
        .unwrap();
    assert_eq!(bench.ecm.packet_filter(), 0x0e);
    // With data it isn't one: wLength has to be 0.
    assert_eq!(
        bench.host(|host| host.control_out(
            Setup::new(CLASS | TO_INTERFACE, SET_ETHERNET_PACKET_FILTER, 0x0f, 0, 2),
            &[0, 0]
        )),
        Err(UsbError::Stall)
    );
    assert_eq!(bench.ecm.packet_filter(), 0x0e);
    // To the data interface, or to the device, it's refused.
    assert_eq!(
        bench.host(|host| host.control_out(
            Setup::new(CLASS | TO_INTERFACE, SET_ETHERNET_PACKET_FILTER, 1, 1, 0),
            &[]
        )),
        Err(UsbError::Stall)
    );
    assert_eq!(
        bench.host(|host| host.control_out(Setup::new(CLASS | DEVICE, SET_ETHERNET_PACKET_FILTER, 1, 0, 0), &[])),
        Err(UsbError::Stall)
    );
    let mut reply = [0u8; 4];
    assert_eq!(
        bench.host(|host| host.control_in(
            Setup::new(0x80 | CLASS | TO_INTERFACE, GET_ETHERNET_STATISTIC, 1, 0, 4),
            &mut reply
        )),
        Err(UsbError::Stall)
    );
}

#[test]
fn at_full_speed_packets_are_64_bytes() {
    let mut bench = Bench::started(Speed::Full);
    let frame = ipv4_frame(128);
    bench.host(|host| host.bulk_out(OUT_EP, &frame[..129])).unwrap();
    let mut out = [0u8; 1600];
    assert_eq!(bench.ecm.receive(&mut out), Some(128));
}

#[test]
fn setting_one_again_starts_afresh() {
    let mut bench = Bench::started(Speed::High);
    let frame = ipv4_frame(600);
    // Half a frame, then the host resets the link.
    bench
        .host(|host| host.out_packet(OUT_EP, &frame[..512], false))
        .unwrap();
    assert!(bench.ecm.send(&frame[..60]));
    bench.host(|host| {
        set_interface(host, 1, 0).unwrap();
        set_interface(host, 1, 1).unwrap();
        host.restart(OUT_EP);
        host.restart(IN_EP);
    });
    bench.host(|host| host.bulk_out(OUT_EP, &frame[..100])).unwrap();
    let mut out = [0u8; 1600];
    assert_eq!(bench.ecm.receive(&mut out), Some(100));
    let mut buffer = [0u8; 2048];
    assert_eq!(
        bench.host(|host| host.bulk_in(IN_EP, &mut buffer)),
        Err(UsbError::Timeout)
    );
}
