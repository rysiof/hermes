//! Bonds kept in settings, `BT_SETTINGS`, across a reset: a heart-rate sensor pairs with Zephyr's central_hr and
//! bonds, and its bond goes into settings, on flash simulated in retained RAM. Then it resets, warm, and its new boot's
//! host loads the bond; when the central comes back and is asked to secure the link, it encrypts from its own bond,
//! and this end's controller is given the key from the one loaded, with no pairing. See docs/DESIGN.md §7.67.
#![no_std]
#![no_main]

use hermes::bluetooth::{self, Characteristic, Event, NOTIFY, Service, Uuid, gap};
use hermes::boot::{self, BootReason};
use hermes::{ExitCode, ResetKind, println, settings, test};

static HEART_RATE: [Characteristic; 1] = [Characteristic {
    uuid: Uuid::U16(0x2a37),
    properties: NOTIFY,
    initial: &[0, 70],
    max_len: 0,
}];
static SERVICES: [Service; 1] = [Service {
    uuid: Uuid::U16(0x180d),
    characteristics: &HEART_RATE,
}];
const CASES: usize = 2;

fn connected() -> (bluetooth::Conn, bluetooth::Address) {
    let mut data = gap::AdData::new();
    gap::push(&mut data, gap::ad::FLAGS, &[gap::ad::GENERAL_DISCOVERABLE]);
    gap::push(&mut data, gap::ad::UUID16_ALL, &[0x0d, 0x18]);
    bluetooth::advertise(50, true, data.as_slice(), &[]).unwrap();
    match bluetooth::wait_for(20_000, |e| matches!(e, Event::Connected { .. })) {
        Some(Event::Connected { conn, peer, .. }) => (conn, peer),
        other => panic!("no central: {:?}", other),
    }
}

/// The key, for the air check to decrypt what went on air with, on both boots.
fn print_ltk(ltk: &[u8; 16]) {
    let mut hex = [0u8; 32];
    for (i, b) in ltk.iter().enumerate() {
        hex[2 * i] = b"0123456789abcdef"[usize::from(b >> 4)];
        hex[2 * i + 1] = b"0123456789abcdef"[usize::from(b & 15)];
    }
    println!("air-check ltk: {}", core::str::from_utf8(&hex).unwrap());
}

fn disconnect(conn: bluetooth::Conn) {
    bluetooth::disconnect(conn, 0x13).unwrap();
    let e = bluetooth::wait_for(5_000, |e| matches!(e, Event::Disconnected { .. }));
    assert!(matches!(e, Some(Event::Disconnected { .. })), "{:?}", e);
}

fn first_boot() {
    test::begin("bond_settings", CASES);
    test::case("pairs_and_keeps_the_bond_in_settings", || {
        bluetooth::enable(&SERVICES).unwrap();
        let (conn, peer) = connected();
        bluetooth::pair(conn).unwrap();
        let e = bluetooth::wait_for(20_000, |e| matches!(e, Event::Bonded { .. }));
        let Some(Event::Bonded { bond, .. }) = e else {
            panic!("not bonded: {:?}", e);
        };
        assert_eq!(bond.peer, peer);
        assert!(bluetooth::is_encrypted(conn));
        print_ltk(&bond.ltk);
        let mut stored = [0u8; 39];
        let n = settings::read_one("bt/bond/0", &mut stored).unwrap();
        assert_eq!(bluetooth::Bond::from_bytes(&stored[..n]), Some(bond));
        assert_eq!(settings::read_one("bt/irk", &mut [0; 16]), Ok(16));
        // Time for the identity this end gave to reach the central, which it has to have to keep the bond: ending
        // the link at once would send LL_TERMINATE_IND ahead of it.
        hermes::time::sleep(1_000);
        disconnect(conn);
    });
    boot::sys_reboot(ResetKind::Warm);
}

fn second_boot() {
    test::resume();
    test::case("encrypts_again_from_the_bond_it_loaded", || {
        bluetooth::enable(&SERVICES).unwrap();
        let (conn, peer) = connected();
        assert!(bluetooth::bond(peer).is_some(), "the bond, loaded");
        bluetooth::pair(conn).unwrap();
        let e = bluetooth::wait_for(10_000, |e| matches!(e, Event::Paired { .. } | Event::Encrypted { .. }));
        assert_eq!(e, Some(Event::Encrypted { conn, result: Ok(()) }));
        // The central subscribes again, encrypted.
        hermes::time::sleep(1_500);
        disconnect(conn);
    });
    test::finish(CASES);
    hermes::exit(ExitCode::Success)
}

fn entry() {
    println!("boot: {:?} {}", boot::reason(), boot::warm_boots());
    settings::use_nvs("sim_storage").unwrap();
    match (boot::reason(), boot::warm_boots()) {
        (BootReason::PowerOn, 0) => first_boot(),
        (BootReason::SoftwareWarm, 1) => second_boot(),
        (reason, boots) => panic!("unexpected boot: {:?}, {} warm", reason, boots),
    }
}

hermes::main!(entry);
