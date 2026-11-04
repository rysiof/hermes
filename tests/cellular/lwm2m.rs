//! The LwM2M client against Eclipse Leshan, through QEMU's slirp: Leshan's demo server on the host, its CoAP
//! port in the low two bytes of this machine's MAC address, and `tools/modem_peer/lwm2m_checks.py` driving it
//! by Leshan's REST API. This end registers, keeps its temperature changing, answers whatever Leshan asks, and
//! de-registers when Leshan executes Reboot. What Leshan saw is judged by the runner after.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::lwm2m::{Client, Device, Event, Objects, REBOOT, State, Temperature};
use hermes::time::{self, Timeout};

const LONG: Timeout = Timeout::from_millis(60_000);
const HOST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);

const DEVICE: Device = Device {
    manufacturer: "Hermes",
    model: "qemu",
    serial: "0001",
    firmware: "1.0",
    device_type: "test",
    hardware_version: "1",
    software_version: "1",
};

hermes::ktest! {
    fn managed_by_leshan_until_it_reboots_this() {
        let interface = hermes::net::attach("eth0").unwrap();
        interface.start_dhcp().unwrap();
        interface.wait_for_ipv4(LONG).unwrap();
        let mac = interface.mac();
        let server = SocketAddr::new(IpAddr::V4(HOST), u16::from_be_bytes([mac[4], mac[5]]));
        let objects = Objects::new(b"coap://10.0.2.2", 30, DEVICE, Some(Temperature::new(21.5, -40.0, 85.0)));
        let mut client = Client::new(server, "hermes-lwm2m", objects).unwrap();
        client.start();
        let started = time::uptime_millis();
        let mut reading = 0u32;
        let mut next_reading = started;
        loop {
            assert!(time::uptime_millis() - started < 380_000, "Leshan never executed Reboot");
            if time::uptime_millis() >= next_reading {
                reading += 1;
                next_reading += 1000;
                client.set_temperature(20.0 + f64::from(reading % 7) * 0.5);
            }
            match client.step(Timeout::from_millis(200)).unwrap() {
                Some(Event::Registered) => hermes::println!("lwm2m: registered"),
                Some(Event::Updated) => hermes::println!("lwm2m: updated, lifetime {}", client.objects().lifetime),
                Some(Event::RegistrationFailed) => panic!("registration failed"),
                Some(Event::Executed(path)) if path == REBOOT => break,
                Some(event) => hermes::println!("lwm2m: {:?}", event),
                None => {}
            }
        }
        client.deregister(LONG).unwrap();
        assert_eq!(client.state(), State::Deregistered);
        let t = client.objects().temperature.unwrap();
        assert_eq!(t.application.as_bytes(), b"greenhouse");
        assert_eq!(client.objects().lifetime, 45);
    }
}

hermes::ktest_main!("cellular_lwm2m");
