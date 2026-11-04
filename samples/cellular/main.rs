//! A cellular IoT node: a modem on the board's second UART brought up with AT commands, its line split by
//! CMUX, a data call dialled and PPP over it, and then an LwM2M client that registers with a management
//! server across all of that and reports a temperature until the server executes Reboot.
//!
//! The modem is `tools/modem_peer/modem.py`, our own simulator of 3GPP TS 27.007 and 27.010, with our own PPP
//! peer behind its data call, which passes UDP to its port 5683 on to Eclipse Leshan on the host. So the
//! server is real, and reached at the far end of the PPP link, 10.64.0.1, as a network would route it.
//!
//!     bazel run //samples/cellular:cellular_qemu_cortex_m3
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::modem::cellular::{self, Config, Info};
use hermes::net::lwm2m::{Client, Device, Event, Objects, REBOOT, Temperature};
use hermes::time::{self, Timeout};
use hermes::{ExitCode, println};

const SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 64, 0, 1)), 5683);

const DEVICE: Device = Device {
    manufacturer: "Hermes",
    model: "cellular sample",
    serial: "0001",
    firmware: "1.0",
    device_type: "sensor node",
    hardware_version: "1",
    software_version: "1",
};

fn entry() {
    println!("Hermes cellular sample");
    let config = Config {
        user: b"hermes",
        password: b"secret",
        ..Config::default()
    };
    let modem = cellular::bring_up(&config).unwrap();
    let info = modem.info;
    println!(
        "modem: {} {}, IMEI {}",
        Info::text(info.manufacturer.as_bytes()),
        Info::text(info.model.as_bytes()),
        Info::text(info.imei.as_bytes())
    );
    println!("registered on the network, RSSI {}", info.rssi);
    println!("PPP up: {} via {}", modem.link.local, modem.link.peer);

    let objects = Objects::new(
        b"coap://10.64.0.1",
        30,
        DEVICE,
        Some(Temperature::new(21.0, -40.0, 85.0)),
    );
    let mut client = Client::new(SERVER, "hermes-cellular", objects).unwrap();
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
            Some(Event::Registered) => println!("LwM2M: registered"),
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
    cellular::shut_down().unwrap();
    println!("modem shut down");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
