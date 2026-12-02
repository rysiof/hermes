//! A heart-rate sensor, as Zephyr's `samples/bluetooth/peripheral_hr`: it advertises the Heart Rate, Battery and
//! Device Information services, takes a central's connection, and once the central subscribes to its heart rate
//! measurement, notifies one a second. Partway through it asks the central for a longer connection interval, by
//! L2CAP, as Zephyr's host does by itself; at the end it waits for the central to go, or goes itself.
//!
//!     bazel run //samples/bluetooth/peripheral_hr:peripheral_hr_nrf52840dk
//!
//! With no central, as `bazel run` has none, it gives up after a while. Its test has Zephyr's own `central_hr` as
//! the central, in another machine on Renode's BLE medium, and Hermes's `central_hr` in another.
#![no_std]
#![no_main]

use hermes::bluetooth::{
    self, Characteristic, ConnParams, Event, NOTIFY, READ, ServerEvent, Service, Uuid, WRITE, gap, server,
};
use hermes::{ExitCode, println};

const HRS: Uuid = Uuid::U16(0x180d);
const HEART_RATE_MEASUREMENT: Uuid = Uuid::U16(0x2a37);
const BODY_SENSOR_LOCATION: Uuid = Uuid::U16(0x2a38);
const HEART_RATE_CONTROL_POINT: Uuid = Uuid::U16(0x2a39);
const BAS: Uuid = Uuid::U16(0x180f);
const DIS: Uuid = Uuid::U16(0x180a);

const NAME: &[u8] = b"Hermes Heart Rate";
/// The Generic Heart Rate Sensor, Assigned Numbers 2.6.3.
const APPEARANCE: [u8; 2] = 0x0340u16.to_le_bytes();

static GAP: [Characteristic; 2] = [
    Characteristic {
        uuid: Uuid::U16(0x2a00),
        properties: READ,
        initial: NAME,
        max_len: 0,
    },
    Characteristic {
        uuid: Uuid::U16(0x2a01),
        properties: READ,
        initial: &APPEARANCE,
        max_len: 0,
    },
];
static HEART_RATE: [Characteristic; 3] = [
    // Flags of 0, a heart rate of 8 bits; the value's what's notified.
    Characteristic {
        uuid: HEART_RATE_MEASUREMENT,
        properties: NOTIFY,
        initial: &[0, 0],
        max_len: 0,
    },
    // On the chest.
    Characteristic {
        uuid: BODY_SENSOR_LOCATION,
        properties: READ,
        initial: &[1],
        max_len: 0,
    },
    // Writing 1 resets the energy expended, which this sensor doesn't count.
    Characteristic {
        uuid: HEART_RATE_CONTROL_POINT,
        properties: WRITE,
        initial: &[],
        max_len: 1,
    },
];
static BATTERY: [Characteristic; 1] = [Characteristic {
    uuid: Uuid::U16(0x2a19),
    properties: READ | NOTIFY,
    initial: &[100],
    max_len: 0,
}];
static INFORMATION: [Characteristic; 1] = [Characteristic {
    uuid: Uuid::U16(0x2a29),
    properties: READ,
    initial: b"Hermes",
    max_len: 0,
}];
static SERVICES: [Service; 4] = [
    Service {
        uuid: Uuid::U16(0x1800),
        characteristics: &GAP,
    },
    Service {
        uuid: HRS,
        characteristics: &HEART_RATE,
    },
    Service {
        uuid: BAS,
        characteristics: &BATTERY,
    },
    Service {
        uuid: DIS,
        characteristics: &INFORMATION,
    },
];

/// How many heart rates to notify before saying goodbye.
const BEATS: u8 = 8;
/// After how many to ask the central for a longer interval.
const ASK_AFTER: u8 = 3;
const SLOWER: ConnParams = ConnParams {
    interval: 56,
    latency: 0,
    timeout: 400,
};

fn entry() {
    let me = bluetooth::enable(&SERVICES).expect("Bluetooth enabled");
    println!("Bluetooth initialized: {}", me);

    let mut data = gap::AdData::new();
    gap::push(&mut data, gap::ad::FLAGS, &[gap::ad::GENERAL_DISCOVERABLE]);
    gap::push(&mut data, gap::ad::UUID16_ALL, &[0x0d, 0x18, 0x0f, 0x18, 0x0a, 0x18]);
    let mut response = gap::AdData::new();
    gap::push(&mut response, gap::ad::NAME_COMPLETE, NAME);
    bluetooth::advertise(100, true, data.as_slice(), response.as_slice()).expect("advertising");
    println!("Advertising successfully started");

    let Some(Event::Connected { conn, peer, params, .. }) =
        bluetooth::wait_for(60_000, |e| matches!(e, Event::Connected { .. }))
    else {
        println!("No central came");
        hermes::exit(ExitCode::Failure);
    };
    println!("Connected: {}, interval {} x 1.25 ms", peer, params.interval);

    let measurement = server::handle_of(HRS, HEART_RATE_MEASUREMENT).unwrap();
    let control = server::handle_of(HRS, HEART_RATE_CONTROL_POINT).unwrap();
    let subscribed = bluetooth::wait_for(
        30_000,
        |e| matches!(e, Event::Server(ServerEvent::Subscribed { handle, notify: true, .. }) if *handle == measurement),
    );
    if subscribed.is_none() {
        println!("The central never subscribed");
        hermes::exit(ExitCode::Failure);
    }
    println!("HRS notifications enabled");

    let mut rate = 90u8;
    for beat in 1..=BEATS {
        // A beat a second, and whatever else the central does meanwhile.
        let deadline = hermes::time::uptime_millis() + 1000;
        while let Some(e) = bluetooth::next_event(deadline.saturating_sub(hermes::time::uptime_millis())) {
            match e {
                Event::Server(ServerEvent::Written { handle }) if handle == control => {
                    println!("Control point written: energy expended reset");
                }
                Event::ConnParamsRequested { accepted, .. } => {
                    println!(
                        "The central {} the longer interval",
                        if accepted { "accepted" } else { "refused" }
                    );
                }
                Event::ConnParamsUpdated { params, .. } => {
                    println!("Connection interval now {} x 1.25 ms", params.interval)
                }
                Event::MtuExchanged { mtu, .. } => println!("ATT MTU now {}", mtu),
                Event::Disconnected { reason, .. } => {
                    println!("Disconnected (reason 0x{:02x}) after {} beats", reason, beat - 1);
                    finish();
                }
                _ => {}
            }
        }
        rate = if rate >= 160 { 90 } else { rate + 1 };
        let sent = server::notify(measurement, &[0, rate]).unwrap_or(false);
        println!("Heart rate {} bpm{}", rate, if sent { ", notified" } else { "" });
        if beat == ASK_AFTER {
            match bluetooth::update_connection(conn, SLOWER) {
                Ok(()) => println!("Asked for an interval of {} x 1.25 ms", SLOWER.interval),
                Err(e) => println!("Couldn't ask for another interval: {:?}", e),
            }
        }
    }
    // Zephyr's central_hr stays as long as it's let; Hermes's goes once it's had enough beats. Either way, it ends.
    match bluetooth::wait_for(3_000, |e| matches!(e, Event::Disconnected { .. })) {
        Some(Event::Disconnected { reason, .. }) => println!("Disconnected (reason 0x{:02x})", reason),
        _ => {
            bluetooth::disconnect(conn, 0x13).expect("disconnect");
            if let Some(Event::Disconnected { reason, .. }) =
                bluetooth::wait_for(3_000, |e| matches!(e, Event::Disconnected { .. }))
            {
                println!("Disconnected (reason 0x{:02x}), as asked", reason);
            }
        }
    }
    finish();
}

fn finish() -> ! {
    let s = bluetooth::radio_stats();
    println!(
        "radio: {} sent, {} heard, {} listens timed out, {} late, {} stale",
        s.transmitted, s.received, s.timeouts, s.late, s.stale
    );
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
