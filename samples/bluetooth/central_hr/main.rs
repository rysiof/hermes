//! A central for heart-rate sensors, as Zephyr's `samples/bluetooth/central_hr`: it scans for an advertiser with the
//! Heart Rate service, connects, finds the measurement and its CCCD by GATT discovery, subscribes, and prints each
//! heart rate it's notified of. Along the way it moves the connection to fewer channels, takes the sensor's request
//! for other parameters, asks for others of its own, and after eight beats, disconnects.
//!
//!     bazel run //samples/bluetooth/central_hr:central_hr_nrf52840dk
//!
//! With no sensor, as `bazel run` has none, it gives up after a while. Its tests have Zephyr's own `peripheral_hr`
//! as the sensor, in another machine on Renode's BLE medium, and Hermes's `peripheral_hr`.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, ChannelMap, ConnParams, Event, Found, Uuid, client, find_characteristic, gap};
use hermes::{ExitCode, println};

const HRS: Uuid = Uuid::U16(0x180d);
const HEART_RATE_MEASUREMENT: Uuid = Uuid::U16(0x2a37);
const BODY_SENSOR_LOCATION: Uuid = Uuid::U16(0x2a38);
const HEART_RATE_CONTROL_POINT: Uuid = Uuid::U16(0x2a39);
const CCCD: Uuid = Uuid::U16(0x2902);

/// 30 ms, and a supervision timeout of 4 s.
const PARAMS: ConnParams = ConnParams {
    interval: 24,
    latency: 0,
    timeout: 400,
};
/// What it asks for of its own, once the sensor's had what it asked for.
const SLOWER: ConnParams = ConnParams {
    interval: 64,
    latency: 0,
    timeout: 400,
};
/// Data channels 0 to 7 and 16 to 23.
const FEWER: ChannelMap = ChannelMap([0xff, 0x00, 0xff, 0x00, 0x00]);
const BEATS: u32 = 8;

fn fail(why: &str) -> ! {
    println!("{}", why);
    hermes::exit(ExitCode::Failure);
}

fn entry() {
    static NONE: [bluetooth::Service; 0] = [];
    let me = bluetooth::enable(&NONE).expect("Bluetooth enabled");
    println!("Bluetooth initialized: {}", me);
    bluetooth::scan(true, 60, 30, true).expect("scanning");
    println!("Scanning successfully started");

    // The first connectable advertiser with the Heart Rate service.
    let sensor = loop {
        match bluetooth::next_event(30_000) {
            Some(Event::AdvReport {
                kind: 0x00,
                address,
                rssi,
                data,
            }) if gap::has_uuid16(data.as_slice(), 0x180d) => {
                println!(
                    "[DEVICE]: {}, AD evt type 0, AD data len {}, RSSI {}",
                    address, data.len, rssi
                );
                break address;
            }
            Some(_) => {}
            None => fail("No heart-rate sensor found"),
        }
    };
    bluetooth::stop_scan().expect("scan stopped");
    bluetooth::connect(sensor, PARAMS).expect("connecting");
    let conn = match bluetooth::wait_for(10_000, |e| {
        matches!(e, Event::Connected { .. } | Event::ConnectFailed { .. })
    }) {
        Some(Event::Connected { conn, peer, .. }) => {
            println!("Connected: {}", peer);
            conn
        }
        other => fail(if other.is_some() {
            "Connection failed"
        } else {
            "Connection never made"
        }),
    };

    let mtu = client::exchange_mtu(conn).expect("MTU exchanged");
    println!("ATT MTU {}", mtu);
    let (start, end) = client::discover_service(conn, HRS).expect("the Heart Rate service");
    println!("[SERVICE] Heart Rate at handles {} to {}", start, end);
    let characteristics = client::discover_characteristics(conn, start, end).expect("its characteristics");
    let Some((measurement, _)) = find_characteristic(characteristics.iter(), HEART_RATE_MEASUREMENT) else {
        fail("No heart rate measurement");
    };
    println!("[ATTRIBUTE] handle {}, heart rate measurement", measurement);
    let location = find_characteristic(characteristics.iter(), BODY_SENSOR_LOCATION);
    let control = find_characteristic(characteristics.iter(), HEART_RATE_CONTROL_POINT);
    // The measurement's descriptors are between its value and the next characteristic's declaration.
    let next = characteristics
        .iter()
        .filter_map(|f| match f {
            Found::Characteristic { declaration, .. } if declaration > measurement => Some(declaration - 1),
            _ => None,
        })
        .min()
        .unwrap_or(end);
    let descriptors = client::discover_descriptors(conn, measurement + 1, next).expect("its descriptors");
    let Some(cccd) = descriptors.iter().find_map(|f| match f {
        Found::Descriptor { handle, uuid } if uuid == CCCD => Some(handle),
        _ => None,
    }) else {
        fail("No CCCD");
    };
    println!("[ATTRIBUTE] handle {}, its CCCD", cccd);
    client::subscribe(conn, cccd, true, false).expect("subscribed");
    println!("[SUBSCRIBED]");
    if let Some((handle, _)) = location {
        let mut value = [0u8; 1];
        match client::read(conn, handle, &mut value) {
            Ok(1) => println!("Body sensor location: {}", value[0]),
            other => println!("Body sensor location unread: {:?}", other),
        }
    }
    if let Some((handle, _)) = control {
        match client::write(conn, handle, &[1]) {
            Ok(()) => println!("Control point written"),
            Err(e) => println!("Control point refused: {:?}", e),
        }
    }

    let mut beats = 0;
    let mut sensors_update_done = false;
    let mut own_update_done = false;
    let mut asked = false;
    while beats < BEATS || !own_update_done {
        let Some(e) = bluetooth::next_event(10_000) else {
            fail("Nothing for 10 s")
        };
        match e {
            Event::Notification { handle, data, .. } if handle == measurement && data.len >= 2 => {
                beats += 1;
                // Flags, then the heart rate in 8 bits, or 16 if the flags' bit 0 says so.
                let d = data.as_slice();
                let rate = if d[0] & 1 == 0 {
                    u16::from(d[1])
                } else {
                    u16::from_le_bytes([d[1], d.get(2).copied().unwrap_or(0)])
                };
                println!("[NOTIFICATION] heart rate {} bpm", rate);
                if beats == 2 {
                    bluetooth::set_channel_map(FEWER).expect("channel map");
                    println!("Moved to data channels 0 to 7 and 16 to 23");
                }
                if beats >= 4 && sensors_update_done && !asked {
                    bluetooth::update_connection(conn, SLOWER).expect("update");
                    asked = true;
                    println!("Asked for an interval of {} x 1.25 ms", SLOWER.interval);
                }
            }
            Event::ConnParamsRequested { params, accepted, .. } => println!(
                "The sensor asked for an interval of {} x 1.25 ms: {}",
                params.interval,
                if accepted { "accepted" } else { "refused" }
            ),
            Event::ConnParamsUpdated { params, .. } => {
                println!("Connection interval now {} x 1.25 ms", params.interval);
                if asked {
                    own_update_done = true;
                } else {
                    sensors_update_done = true;
                }
            }
            Event::Disconnected { reason, .. } => fail(if reason == 0x08 {
                "Disconnected: timed out"
            } else {
                "Disconnected"
            }),
            _ => {}
        }
    }
    bluetooth::disconnect(conn, 0x13).expect("disconnecting");
    match bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. })) {
        Some(Event::Disconnected { reason, .. }) => println!("Disconnected (reason 0x{:02x})", reason),
        _ => fail("Never disconnected"),
    }
    let s = bluetooth::radio_stats();
    println!(
        "radio: {} sent, {} heard, {} listens timed out, {} late, {} stale",
        s.transmitted, s.received, s.timeouts, s.late, s.stale
    );
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
