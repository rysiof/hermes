//! Chapter 9 and the control pipe, against the virtual host.

use super::*;
use crate::usb::{Pipes, UsbError};
use crate::usbd::EndpointSpec;
use crate::usbd::host::{DirectHost, VirtualHost};

/// A loopback with two settings, the second of which has its bulk pair: what comes in goes back out.
struct Loopback {
    alternate: u8,
    held: Option<([u8; 64], usize)>,
    cleared: usize,
    configured: bool,
}

impl Loopback {
    const fn new() -> Self {
        Self {
            alternate: 0,
            held: None,
            cleared: 0,
            configured: false,
        }
    }
}

const LOOP_ENDPOINTS: [EndpointSpec; 2] = [EndpointSpec::bulk(false), EndpointSpec::bulk(true)];

impl Class for Loopback {
    fn interfaces(&self) -> u8 {
        1
    }
    fn endpoints(&self) -> &[EndpointSpec] {
        &LOOP_ENDPOINTS
    }
    fn descriptors(&self, out: &mut Writer<'_>) {
        out.interface(0, 0, 0, (0xff, 0, 0), out.string(0));
        out.interface(0, 1, 2, (0xff, 0, 0), out.string(0));
        out.endpoint(0);
        out.endpoint(1);
    }
    fn alternates(&self, _interface: u8) -> u8 {
        2
    }
    fn configured(&mut self, on: bool) {
        self.configured = on;
        self.alternate = 0;
    }
    fn set_alternate(&mut self, _interface: u8, alternate: u8) {
        self.alternate = alternate;
    }
    fn control(&mut self, setup: &Setup, data: &[u8], reply: &mut [u8]) -> Result<usize, Stall> {
        // A vendor request that gives back wValue bytes of a count, or takes what it's given.
        if setup.request_type & 0x60 != VENDOR {
            return Err(Stall);
        }
        if setup.is_in() {
            let length = usize::from(setup.value);
            for (at, byte) in reply[..length].iter_mut().enumerate() {
                *byte = at as u8;
            }
            Ok(length)
        } else {
            assert_eq!(data.len(), usize::from(setup.length));
            Ok(0)
        }
    }
    fn in_packet(&mut self, _endpoint: usize, buffer: &mut [u8]) -> In {
        if self.alternate == 0 {
            return In::Stall;
        }
        match self.held.take() {
            Some((bytes, length)) => {
                buffer[..length].copy_from_slice(&bytes[..length]);
                In::Packet(length)
            }
            None => In::Nak,
        }
    }
    fn out_packet(&mut self, _endpoint: usize, data: &[u8]) -> Out {
        if self.held.is_some() {
            return Out::Nak;
        }
        let mut bytes = [0; 64];
        bytes[..data.len()].copy_from_slice(data);
        self.held = Some((bytes, data.len()));
        Out::Ack
    }
    fn halt_cleared(&mut self, _endpoint: usize) {
        self.cleared += 1;
    }
    fn string(&self, index: u8) -> Option<&str> {
        (index == 0).then_some("loop")
    }
}

struct Bench {
    device: Device,
    class: Loopback,
    toggles: [u16; 2],
}

impl Bench {
    fn new(identity: Identity, speed: Speed) -> Self {
        let mut class = Loopback::new();
        let device = Device::new(identity, speed, &mut [&mut class]).unwrap();
        Self {
            device,
            class,
            toggles: [0; 2],
        }
    }

    fn host<R>(&mut self, f: impl FnOnce(&mut DirectHost<'_, '_, fn()>) -> R) -> R {
        let mut classes: [&mut dyn Class; 1] = [&mut self.class];
        let mut host = VirtualHost::new(&mut self.device, &mut classes, (|| {}) as fn(), 2).with_toggles(self.toggles);
        let result = f(&mut host);
        self.toggles = host.toggles();
        result
    }

    fn configured() -> Self {
        let mut bench = Self::new(Identity::zephyr(2, "Loop"), Speed::High);
        bench
            .host(|host| {
                host.attach(9)?;
                host.configure(1)
            })
            .unwrap();
        bench
    }

    fn set_interface(&mut self, alternate: u16) -> Result<(), UsbError> {
        self.host(|host| host.control_out(Setup::new(1, SET_INTERFACE, alternate, 0, 0), &[]))
    }
}

fn get(kind: u8, index: u8, language: u16, length: u16) -> Setup {
    Setup::get_descriptor(kind, index, language, length)
}

#[test]
fn an_address_takes_effect_after_its_status_stage() {
    let mut bench = Bench::new(Identity::zephyr(2, "Loop"), Speed::High);
    let mut classes: [&mut dyn Class; 1] = [&mut bench.class];
    bench.device.reset(&mut classes);
    bench
        .device
        .setup(&mut classes, Setup::new(0, SET_ADDRESS, 7, 0, 0).to_bytes());
    // Still 0 until the status stage, so that the status stage itself goes to address 0.
    assert_eq!(bench.device.address(), 0);
    let mut packet = [0u8; 64];
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(0));
    assert_eq!((bench.device.address(), bench.device.state()), (7, State::Address));
    // Never above 127.
    bench
        .device
        .setup(&mut classes, Setup::new(0, SET_ADDRESS, 128, 0, 0).to_bytes());
    assert_eq!(bench.device.control_in(&mut packet), In::Stall);
    bench
        .device
        .setup(&mut classes, Setup::new(0, SET_ADDRESS, 0, 0, 0).to_bytes());
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(0));
    assert_eq!(bench.device.state(), State::Default);
    // Not once configured.
    let mut bench = Bench::configured();
    assert_eq!(
        bench.host(|host| host.control_out(Setup::new(0, SET_ADDRESS, 3, 0, 0), &[])),
        Err(UsbError::Stall)
    );
}

#[test]
fn configurations_are_chosen_and_taken_away() {
    let mut bench = Bench::new(Identity::zephyr(2, "Loop"), Speed::High);
    // In the default state there's nothing to choose.
    assert_eq!(
        bench.host(|host| host.control_out(Setup::set_configuration(1), &[])),
        Err(UsbError::Stall)
    );
    bench.host(|host| host.attach(3)).unwrap();
    assert_eq!(bench.host(|host| host.configure(2)), Err(UsbError::Stall));
    bench.host(|host| host.configure(1)).unwrap();
    assert!(bench.class.configured && bench.device.is_configured());
    let mut value = [0u8; 1];
    let get_configuration = Setup::new(0x80, GET_CONFIGURATION, 0, 0, 1);
    assert_eq!(bench.host(|host| host.control_in(get_configuration, &mut value)), Ok(1));
    assert_eq!(value, [1]);
    bench.host(|host| host.configure(0)).unwrap();
    assert!(!bench.class.configured);
    assert_eq!(bench.device.state(), State::Address);
    assert_eq!(bench.host(|host| host.control_in(get_configuration, &mut value)), Ok(1));
    assert_eq!(value, [0]);
    // A reset takes it away too.
    bench.host(|host| host.configure(1)).unwrap();
    bench.host(|host| host.attach(4)).unwrap();
    assert!(!bench.class.configured);
}

#[test]
fn descriptors_as_asked_for() {
    let mut bench = Bench::configured();
    let mut bytes = [0u8; 255];
    assert_eq!(
        bench.host(|host| host.control_in(get(DEVICE, 0, 0, 18), &mut bytes)),
        Ok(18)
    );
    assert_eq!(&bytes[..8], &[18, 1, 0x01, 0x02, 0, 0, 0, 64]);
    assert_eq!(&bytes[8..12], &[0xe3, 0x2f, 2, 0]);
    assert_eq!(&bytes[14..18], &[1, 2, 3, 1]);
    // The configuration's first 9 bytes say how long it all is.
    assert_eq!(
        bench.host(|host| host.control_in(get(CONFIGURATION, 0, 0, 9), &mut bytes)),
        Ok(9)
    );
    let total = u16::from_le_bytes([bytes[2], bytes[3]]);
    assert_eq!((total, bytes[4], bytes[5], bytes[7], bytes[8]), (41, 1, 1, 0xe0, 50));
    assert_eq!(
        bench.host(|host| host.control_in(get(CONFIGURATION, 0, 0, 255), &mut bytes)),
        Ok(41)
    );
    assert_eq!(&bytes[34..41], &[7, 5, 0x81, 2, 0, 2, 0]);
    // The class's string comes after the device's three.
    assert_eq!(bytes[18..27], [9, 4, 0, 1, 2, 0xff, 0, 0, 4]);
    // At the other speed, full, the bulk endpoints are 64 bytes.
    let other = get(OTHER_SPEED_CONFIGURATION, 0, 0, 255);
    assert_eq!(bench.host(|host| host.control_in(other, &mut bytes)), Ok(41));
    assert_eq!(
        (bytes[1], &bytes[34..41]),
        (OTHER_SPEED_CONFIGURATION, &[7, 5, 0x81, 2, 64, 0, 0][..])
    );
    assert_eq!(
        bench.host(|host| host.control_in(get(DEVICE_QUALIFIER, 0, 0, 10), &mut bytes)),
        Ok(10)
    );
    assert_eq!(&bytes[..10], &[10, 6, 0x01, 0x02, 0, 0, 0, 64, 1, 0]);
    assert_eq!(
        bench.host(|host| host.control_in(get(BOS, 0, 0, 255), &mut bytes)),
        Ok(12)
    );
    assert_eq!(&bytes[..12], &[5, 15, 12, 0, 1, 7, 16, 2, 0, 0, 0, 0]);
    assert_eq!(
        bench.host(|host| host.control_in(get(CONFIGURATION, 1, 0, 9), &mut bytes)),
        Err(UsbError::Stall)
    );
    assert_eq!(
        bench.host(|host| host.control_in(get(STRING, 4, LANGUAGE, 255), &mut bytes)),
        Ok(10)
    );
    assert_eq!(&bytes[..10], &[10, 3, b'l', 0, b'o', 0, b'o', 0, b'p', 0]);
    assert_eq!(
        bench.host(|host| host.control_in(get(STRING, 5, LANGUAGE, 255), &mut bytes)),
        Err(UsbError::Stall)
    );
    assert_eq!(
        bench.host(|host| host.control_in(get(STRING, 1, 0x0407, 255), &mut bytes)),
        Err(UsbError::Stall)
    );
    assert_eq!(
        bench.host(|host| host.control_in(get(STRING, 0, 0, 255), &mut bytes)),
        Ok(4)
    );
    assert_eq!(&bytes[..4], &[4, 3, 0x09, 0x04]);
    // Shorter than asked: what's there.
    assert_eq!(
        bench.host(|host| host.control_in(get(DEVICE, 0, 0, 8), &mut bytes)),
        Ok(8)
    );
}

#[test]
fn a_device_that_cannot_go_at_high_speed_has_no_qualifier() {
    let identity = Identity {
        high_speed: false,
        bos: false,
        ..Identity::zephyr(2, "Loop")
    };
    let mut bench = Bench::new(identity, Speed::Full);
    bench.host(|host| host.attach(1)).unwrap();
    let mut bytes = [0u8; 64];
    assert_eq!(
        bench.host(|host| host.control_in(get(DEVICE_QUALIFIER, 0, 0, 10), &mut bytes)),
        Err(UsbError::Stall)
    );
    let other = get(OTHER_SPEED_CONFIGURATION, 0, 0, 9);
    assert_eq!(
        bench.host(|host| host.control_in(other, &mut bytes)),
        Err(UsbError::Stall)
    );
    assert_eq!(
        bench.host(|host| host.control_in(get(BOS, 0, 0, 5), &mut bytes)),
        Err(UsbError::Stall)
    );
    bench
        .host(|host| host.control_in(get(DEVICE, 0, 0, 18), &mut bytes))
        .unwrap();
    assert_eq!(&bytes[2..4], &[0x00, 0x02]);
}

#[test]
fn a_short_answer_that_fills_its_packets_ends_with_an_empty_one() {
    let mut bench = Bench::configured();
    let mut classes: [&mut dyn Class; 1] = [&mut bench.class];
    let mut packet = [0u8; 64];
    // 64 bytes of 100 asked for: a full packet, then a zero-length one to say that's all.
    bench
        .device
        .setup(&mut classes, Setup::new(0xc1, 1, 64, 0, 100).to_bytes());
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(64));
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(0));
    assert_eq!(bench.device.control_out(&mut classes, &[]), Out::Ack);
    // 128 of 200: two full packets, then an empty one.
    bench
        .device
        .setup(&mut classes, Setup::new(0xc1, 1, 128, 0, 200).to_bytes());
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(64));
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(64));
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(0));
    assert_eq!(bench.device.control_out(&mut classes, &[]), Out::Ack);
    // Exactly what was asked for needs nothing after.
    bench
        .device
        .setup(&mut classes, Setup::new(0xc1, 1, 64, 0, 64).to_bytes());
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(64));
    assert_eq!(bench.device.control_in(&mut packet), In::Stall);
    bench
        .device
        .setup(&mut classes, Setup::new(0xc1, 1, 64, 0, 64).to_bytes());
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(64));
    assert_eq!(bench.device.control_out(&mut classes, &[]), Out::Ack);
    // More than asked for is cut to it: 70 of 130 in two packets, the second short.
    bench
        .device
        .setup(&mut classes, Setup::new(0xc1, 1, 130, 0, 70).to_bytes());
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(64));
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(6));
    assert_eq!(bench.device.control_out(&mut classes, &[]), Out::Ack);
    // The host may end the data stage early by going on to the status stage.
    bench
        .device
        .setup(&mut classes, Setup::new(0xc1, 1, 130, 0, 130).to_bytes());
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(64));
    assert_eq!(bench.device.control_out(&mut classes, &[]), Out::Ack);
    // And the transfer over the virtual host, by its own reading of where it ends.
    let mut bytes = [0u8; 200];
    let setup = Setup::new(0xc1, 1, 128, 0, 200);
    assert_eq!(bench.host(|host| host.control_in(setup, &mut bytes)), Ok(128));
}

#[test]
fn out_data_is_checked_against_its_length() {
    let mut bench = Bench::configured();
    let mut classes: [&mut dyn Class; 1] = [&mut bench.class];
    let mut packet = [0u8; 64];
    bench
        .device
        .setup(&mut classes, Setup::new(0x41, 2, 0, 0, 70).to_bytes());
    assert_eq!(bench.device.control_out(&mut classes, &[1; 64]), Out::Ack);
    // 64 more is more than the 6 left.
    assert_eq!(bench.device.control_out(&mut classes, &[1; 64]), Out::Stall);
    assert_eq!(bench.device.control_in(&mut packet), In::Stall);
    // The next SETUP starts again.
    bench
        .device
        .setup(&mut classes, Setup::new(0x41, 2, 0, 0, 70).to_bytes());
    assert_eq!(bench.device.control_out(&mut classes, &[1; 64]), Out::Ack);
    assert_eq!(bench.device.control_out(&mut classes, &[1; 6]), Out::Ack);
    assert_eq!(bench.device.control_in(&mut packet), In::Packet(0));
    // A request the class doesn't know is refused in its status stage.
    bench
        .device
        .setup(&mut classes, Setup::new(0x21, 2, 0, 0, 3).to_bytes());
    assert_eq!(bench.device.control_out(&mut classes, &[1; 3]), Out::Ack);
    assert_eq!(bench.device.control_in(&mut packet), In::Stall);
    // More than the control pipe can hold is refused at once.
    bench
        .device
        .setup(&mut classes, Setup::new(0x41, 2, 0, 0, 1000).to_bytes());
    assert_eq!(bench.device.control_out(&mut classes, &[1; 64]), Out::Stall);
}

#[test]
fn halts_are_set_seen_and_cleared() {
    let mut bench = Bench::configured();
    bench.set_interface(1).unwrap();
    let mut status = [0u8; 2];
    let get_status = Setup::new(0x82, GET_STATUS, 0, 0x81, 2);
    let halt = Setup::new(2, SET_FEATURE, ENDPOINT_HALT, 0x81, 0);
    bench.host(|host| host.control_out(halt, &[])).unwrap();
    assert_eq!(bench.host(|host| host.control_in(get_status, &mut status)), Ok(2));
    assert_eq!(status, [1, 0]);
    let mut buffer = [0u8; 64];
    assert_eq!(bench.host(|host| host.bulk_in(0x81, &mut buffer)), Err(UsbError::Stall));
    // The OUT endpoint of the same number is another endpoint, not halted.
    bench.host(|host| host.bulk_out(0x01, b"ping")).unwrap();
    bench.host(|host| host.clear_halt(0x81)).unwrap();
    assert_eq!(bench.class.cleared, 1);
    assert_eq!(bench.host(|host| host.bulk_in(0x81, &mut buffer)), Ok(4));
    assert_eq!(bench.host(|host| host.control_in(get_status, &mut status)), Ok(2));
    assert_eq!(status, [0, 0]);
    // EP0 is never halted, and an endpoint that isn't there has no status.
    let ep0 = Setup::new(0x82, GET_STATUS, 0, 0x80, 2);
    assert_eq!(bench.host(|host| host.control_in(ep0, &mut status)), Ok(2));
    assert_eq!(status, [0, 0]);
    let missing = Setup::new(0x82, GET_STATUS, 0, 0x85, 2);
    assert_eq!(
        bench.host(|host| host.control_in(missing, &mut status)),
        Err(UsbError::Stall)
    );
    // A class halting its own endpoint: alternate 0 has none, so its IN stalls, and stays stalled.
    bench.set_interface(0).unwrap();
    assert_eq!(bench.host(|host| host.bulk_in(0x81, &mut buffer)), Err(UsbError::Stall));
    assert!(bench.device.is_halted(0x81));
    // SET_INTERFACE starts them again.
    bench.set_interface(1).unwrap();
    assert!(!bench.device.is_halted(0x81));
}

#[test]
fn clearing_a_halt_starts_its_toggle_again() {
    let mut bench = Bench::configured();
    bench.set_interface(1).unwrap();
    let mut buffer = [0u8; 64];
    // One packet each way leaves both toggles at DATA1.
    bench.host(|host| host.bulk_out(0x01, b"one")).unwrap();
    bench.host(|host| host.bulk_in(0x81, &mut buffer)).unwrap();
    assert!(bench.device.data1(0x01) && bench.device.data1(0x81));
    bench.host(|host| host.clear_halt(0x01)).unwrap();
    bench.host(|host| host.clear_halt(0x81)).unwrap();
    assert!(!bench.device.data1(0x01) && !bench.device.data1(0x81));
    // And both sides agree, so the next packets go.
    bench.host(|host| host.bulk_out(0x01, b"two")).unwrap();
    assert_eq!(bench.host(|host| host.bulk_in(0x81, &mut buffer)), Ok(3));
    // A host whose idea of the toggle is wrong has the packet taken as one it sent before.
    bench
        .host(|host| {
            host.restart(0x01);
            host.bulk_out(0x01, b"lost")
        })
        .unwrap();
    assert_eq!(bench.class.held, None);
}

#[test]
fn alternate_settings() {
    let mut bench = Bench::configured();
    let mut value = [0u8; 1];
    let get_interface = Setup::new(0x81, GET_INTERFACE, 0, 0, 1);
    assert_eq!(bench.host(|host| host.control_in(get_interface, &mut value)), Ok(1));
    assert_eq!(value, [0]);
    bench.set_interface(1).unwrap();
    assert_eq!(bench.class.alternate, 1);
    assert_eq!(bench.host(|host| host.control_in(get_interface, &mut value)), Ok(1));
    assert_eq!(value, [1]);
    // There are two settings and one interface.
    assert_eq!(bench.set_interface(2), Err(UsbError::Stall));
    let other = Setup::new(1, SET_INTERFACE, 0, 1, 0);
    assert_eq!(bench.host(|host| host.control_out(other, &[])), Err(UsbError::Stall));
    // SET_CONFIGURATION puts every interface back to its first setting.
    bench.host(|host| host.configure(1)).unwrap();
    assert_eq!(bench.host(|host| host.control_in(get_interface, &mut value)), Ok(1));
    assert_eq!(value, [0]);
    // Before a configuration there are no interfaces.
    bench.host(|host| host.configure(0)).unwrap();
    assert_eq!(
        bench.host(|host| host.control_in(get_interface, &mut value)),
        Err(UsbError::Stall)
    );
}

#[test]
fn remote_wakeup_only_once_the_host_enables_it() {
    let mut bench = Bench::configured();
    let mut status = [0u8; 2];
    let get_status = Setup::new(0x80, GET_STATUS, 0, 0, 2);
    assert_eq!(bench.host(|host| host.control_in(get_status, &mut status)), Ok(2));
    assert_eq!(status, [1, 0]);
    bench.device.suspend();
    assert!(!bench.device.remote_wakeup());
    let enable = Setup::new(0, SET_FEATURE, DEVICE_REMOTE_WAKEUP, 0, 0);
    bench.host(|host| host.control_out(enable, &[])).unwrap();
    assert_eq!(bench.host(|host| host.control_in(get_status, &mut status)), Ok(2));
    assert_eq!(status, [3, 0]);
    assert!(bench.device.remote_wakeup());
    // Once woken it isn't suspended, so there's nothing to wake.
    assert!(!bench.device.remote_wakeup());
    let disable = Setup::new(0, CLEAR_FEATURE, DEVICE_REMOTE_WAKEUP, 0, 0);
    bench.host(|host| host.control_out(disable, &[])).unwrap();
    bench.device.suspend();
    assert!(!bench.device.remote_wakeup());
    // A reset forgets it was enabled.
    bench.host(|host| host.control_out(enable, &[])).unwrap();
    bench.host(|host| host.attach(2)).unwrap();
    assert!(!bench.device.remote_wakeup_enabled());
    // A device that can't wake the host refuses to be told to.
    let identity = Identity {
        remote_wakeup: false,
        ..Identity::zephyr(2, "Loop")
    };
    let mut bench = Bench::new(identity, Speed::Full);
    bench.host(|host| host.attach(1)).unwrap();
    assert_eq!(bench.host(|host| host.control_out(enable, &[])), Err(UsbError::Stall));
}

#[test]
fn endpoints_are_not_there_until_configured() {
    let mut bench = Bench::new(Identity::zephyr(2, "Loop"), Speed::High);
    bench.host(|host| host.attach(2)).unwrap();
    let mut buffer = [0u8; 64];
    let mut classes: [&mut dyn Class; 1] = [&mut bench.class];
    assert_eq!(bench.device.in_packet(&mut classes, 0x81, &mut buffer), In::Stall);
    assert_eq!(bench.device.out_packet(&mut classes, 0x01, &[1], None), Out::Stall);
    // Babble: more than a packet is refused, and halts the endpoint.
    let mut bench = Bench::configured();
    bench.set_interface(1).unwrap();
    let mut classes: [&mut dyn Class; 1] = [&mut bench.class];
    assert_eq!(bench.device.out_packet(&mut classes, 0x01, &[1; 513], None), Out::Stall);
    assert!(bench.device.is_halted(0x01));
}

#[test]
fn classes_are_numbered_in_order_and_limited() {
    let mut classes = [
        Loopback::new(),
        Loopback::new(),
        Loopback::new(),
        Loopback::new(),
        Loopback::new(),
    ];
    let [a, b, c, d, e] = &mut classes;
    assert_eq!(
        Device::new(Identity::zephyr(2, "Loop"), Speed::High, &mut [a, b, c, d, e]).err(),
        Some(BindError::TooManyClasses)
    );
    let [a, b, c, d, _] = &mut classes;
    let device = Device::new(Identity::zephyr(2, "Loop"), Speed::High, &mut [a, b, c, d]).unwrap();
    // Each class has the next number each way.
    assert_eq!(
        (device.endpoint_address(3, 0), device.endpoint_address(3, 1)),
        (0x04, 0x84)
    );
    assert_eq!(device.first_interface(3), 3);
}
