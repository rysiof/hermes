//! An OPC UA server for a heated tank: its temperature, setpoint, heater, mode and writes taken, under
//! Objects/Plant, at opc.tcp://192.0.2.2:4840, with SecurityPolicy None and anonymous sessions.
//!
//! On QEMU the client is asyncua's, on the host's side of a tap device: it browses, reads, writes, and
//! subscribes to the temperature as the tank warms and cools. The sample says what it sees the client do,
//! and ends when the client goes.
//!
//!     bazel test //samples/opcua_server:opcua_server_test_qemu_x86_64
#![no_std]
#![no_main]

use core::net::Ipv4Addr;
use hermes::net::Ipv4Config;
use hermes::opcua::{self, Config, Ended, Event, Stored};
use hermes::{ExitCode, println, time};

mod plant;

const ADDRESS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const PORT: u16 = 4840;

const CONFIG: Config = Config {
    endpoint_url: "opc.tcp://192.0.2.2:4840",
    application_name: "Hermes OPC UA server",
    product_uri: "urn:hermes",
    manufacturer: "Hermes",
    software_version: "0.0.0",
};

static PLANT: hermes::sync::Locked<Option<plant::Plant>> = hermes::sync::Locked::new(None);

fn celsius(value: Option<Stored>) -> f64 {
    match value {
        Some(Stored::Double(v)) => v,
        _ => f64::NAN,
    }
}

/// What the plant's variables hold, for saying so.
fn describe(plant: &plant::Plant) {
    opcua::with_space(|space, _| {
        let mode = match space.get(plant.mode) {
            Some(Stored::String(mode)) => mode,
            _ => opcua::Text::new("?").unwrap(),
        };
        let heater = matches!(space.get(plant.heater), Some(Stored::Boolean(true)));
        let writes = space.writes(plant.setpoint) + space.writes(plant.mode);
        println!(
            "temperature {:.1} C, setpoint {:.1} C, heater {}, mode {}, {} writes taken",
            celsius(space.get(plant.temperature)),
            celsius(space.get(plant.setpoint)),
            if heater { "on" } else { "off" },
            mode.as_str(),
            writes
        );
    });
}

/// Steps the plant every tenth of a second, and says what clients have done since, in the order they did it.
fn plant_thread() {
    loop {
        time::sleep(100);
        let guard = PLANT.lock(hermes::time::Timeout::Forever).unwrap();
        let Some(plant) = guard.as_ref() else { continue };
        opcua::with_space(|space, now| plant.step(space, now));
        show_events(plant);
    }
}

fn show_events(plant: &plant::Plant) {
    while let Some(event) = opcua::take_event() {
        match event {
            Event::SessionActivated => println!("a client's session is active"),
            Event::SessionClosed => println!("the session's closed"),
            Event::Subscribed { items, .. } => println!("subscribed to {} items", items),
            Event::Unsubscribed { .. } => println!("unsubscribed"),
            Event::Written(handle) => opcua::with_space(|space, _| match space.get(handle) {
                Some(Stored::Double(v)) if handle == plant.setpoint => println!("setpoint written: {:.1} C", v),
                Some(Stored::String(mode)) if handle == plant.mode => println!("mode written: {}", mode.as_str()),
                _ => println!("something else written"),
            }),
        }
    }
}

hermes::thread!(PLANT_THREAD, stack = 8192, priority = 8, plant_thread);

fn entry() {
    println!("Hermes OPC UA sample: a heated tank at {}", CONFIG.endpoint_url);
    let interface = hermes::net::attach("eth0").unwrap();
    interface
        .set_ipv4(Some(Ipv4Config {
            address: ADDRESS,
            prefix: 24,
            gateway: None,
            dns: None,
        }))
        .unwrap();
    let mut built = None;
    opcua::init(CONFIG, plant::NAMESPACE_URI, plant::APPLICATION_URI, |space| {
        built = Some(plant::build(space));
    });
    *PLANT.lock(hermes::time::Timeout::Forever).unwrap() = built;
    PLANT_THREAD.start();
    println!("listening");
    opcua::serve(PORT, |ended| {
        // What the client did before it went, first.
        show_events(PLANT.lock(hermes::time::Timeout::Forever).unwrap().as_ref().unwrap());
        match ended {
            Ended::Closed => println!("client gone: it closed the connection"),
            Ended::Socket(error) => println!("client gone: {:?}", error),
        }
        false
    })
    .unwrap();
    let guard = PLANT.lock(hermes::time::Timeout::Forever).unwrap();
    show_events(guard.as_ref().unwrap());
    describe(guard.as_ref().unwrap());
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
