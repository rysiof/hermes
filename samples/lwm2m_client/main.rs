//! An LwM2M device: it registers with a management server, keeps a temperature reading changing for the
//! server to read and observe, takes what the server writes, and de-registers when the server executes
//! Reboot. The Security, Server and Device objects are OMA's, the temperature IPSO's 3303.
//!
//! The server is Eclipse Leshan on the host, reached through QEMU's user network at 10.0.2.2. Its port changes
//! each run, so the low two bytes of this machine's MAC address say it: that's the test bench's arrangement.
//! An application would use 5683, or have it from bootstrap.
//!
//!     bazel run //samples/lwm2m_client:lwm2m_client_qemu_riscv64
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::lwm2m::{Client, Device, Event, Objects, REBOOT, Temperature};
use hermes::time::{self, Timeout};
use hermes::{ExitCode, println};

const DEVICE: Device = Device {
    manufacturer: "Hermes",
    model: "LwM2M sample",
    serial: "0001",
    firmware: "1.0",
    device_type: "sensor node",
    hardware_version: "1",
    software_version: "1",
};

fn entry() {
    println!("Hermes LwM2M client sample");
    let interface = hermes::net::attach("eth0").unwrap();
    interface.start_dhcp().unwrap();
    let config = interface.wait_for_ipv4(Timeout::from_millis(60_000)).unwrap();
    println!("address {} from DHCP", config.address);
    let mac = interface.mac();
    let server = SocketAddr::new(
        IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2)),
        u16::from_be_bytes([mac[4], mac[5]]),
    );

    let objects = Objects::new(
        b"coap://10.0.2.2",
        30,
        DEVICE,
        Some(Temperature::new(21.0, -40.0, 85.0)),
    );
    let mut client = Client::new(server, "hermes-node", objects).unwrap();
    client.start();
    let mut reading = 0u32;
    let mut next = time::uptime_millis();
    loop {
        if time::uptime_millis() >= next {
            next += 1000;
            reading += 1;
            client.set_temperature(21.0 + f64::from(reading % 6) * 0.25);
        }
        match client.step(Timeout::from_millis(200)).unwrap() {
            Some(Event::Registered) => println!("LwM2M: registered with {}", server),
            Some(Event::Updated) => println!("LwM2M: updated, lifetime {}", client.objects().lifetime),
            Some(Event::RegistrationFailed) => panic!("registration failed"),
            Some(Event::ObserveStarted(path)) => println!(
                "LwM2M: observed {}/{}/{}",
                path.object,
                path.instance.unwrap_or(0),
                path.resource.unwrap_or(0)
            ),
            Some(Event::Executed(path)) if path == REBOOT => break,
            _ => {}
        }
    }
    println!("LwM2M: reboot asked for");
    client.deregister(Timeout::from_millis(30_000)).unwrap();
    println!("LwM2M: de-registered");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
