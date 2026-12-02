//! Two whole stacks, a host and a controller each, on `air`'s simulated channels: a heart-rate sensor as a
//! peripheral and a central that finds it, discovers its GATT and subscribes.

use super::*;
use crate::bluetooth::Instant;
use crate::bluetooth::air::{Fate, Sim, Station};
use crate::bluetooth::controller::Controller;
use crate::bluetooth::gap::{self, ad};
use crate::bluetooth::gatt::{Characteristic, INDICATE, NOTIFY, READ, WRITE};
use crate::bluetooth::ll::{Config, LinkLayer};
use crate::bluetooth::{Rng, Uuid};
use std::boxed::Box;
use std::vec;
use std::vec::Vec;

pub(crate) struct Node {
    pub controller: Controller,
    pub host: Host,
    pub events: Vec<HostEvent>,
}

impl Node {
    fn pump(&mut self, now: Instant) {
        loop {
            let mut moved = false;
            while let Some((kind, packet)) = self.host.to_controller() {
                self.controller.from_host(kind, packet.as_slice(), now);
                moved = true;
            }
            while let Some((kind, packet)) = self.controller.to_host() {
                self.host.from_controller(kind, packet.as_slice());
                moved = true;
            }
            if !moved {
                break;
            }
        }
        while let Some(e) = self.host.take_event() {
            self.events.push(e);
        }
    }
}

impl Station for Node {
    fn ll(&mut self) -> &mut LinkLayer {
        &mut self.controller.ll
    }

    fn after(&mut self, now: Instant) {
        self.pump(now);
    }

    fn any(&mut self) -> &mut dyn core::any::Any {
        self
    }
}

const HRS: Uuid = Uuid::U16(0x180d);
const MEASUREMENT: Uuid = Uuid::U16(0x2a37);
const LOCATION: Uuid = Uuid::U16(0x2a38);
const CONTROL_POINT: Uuid = Uuid::U16(0x2a39);
const ALERT: Uuid = Uuid::U128([0xa5; 16]);

static HEART: [Characteristic; 3] = [
    Characteristic {
        uuid: MEASUREMENT,
        properties: NOTIFY,
        initial: &[0, 60],
        max_len: 0,
    },
    Characteristic {
        uuid: LOCATION,
        properties: READ,
        initial: &[1],
        max_len: 0,
    },
    Characteristic {
        uuid: CONTROL_POINT,
        properties: WRITE,
        initial: &[],
        max_len: 1,
    },
];
static ALERTS: [Characteristic; 1] = [Characteristic {
    uuid: ALERT,
    properties: READ | INDICATE,
    initial: &[0],
    max_len: 0,
}];
static DB: [Service; 2] = [
    Service {
        uuid: HRS,
        characteristics: &HEART,
    },
    Service {
        uuid: Uuid::U16(0x1811),
        characteristics: &ALERTS,
    },
];
static NONE: [Service; 0] = [];

const PERIPHERAL: Address = Address::new([1, 2, 3, 4, 5, 0xc1], true);
const CENTRAL: Address = Address::new([9, 8, 7, 6, 5, 0xc2], true);

fn random(out: &mut [u8]) {
    for (i, b) in out.iter_mut().enumerate() {
        *b = i as u8 ^ 0x5a;
    }
}

fn node(address: Address, services: &'static [Service], seed: u32) -> Box<dyn Station> {
    Box::new(Node {
        controller: Controller::new(Config {
            address,
            seed,
            csa2: true,
            aes: Some(hermes_crypto::aes::encrypt_block),
            max_conn: 1,
        }),
        host: Host::new(HostConfig {
            address,
            services,
            smp: None,
            random,
            keys: smp::Local::default(),
            max_bonds: 1,
        }),
        events: Vec::new(),
    })
}

fn at(sim: &mut Sim, i: usize) -> &mut Node {
    sim.nodes[i].station.any().downcast_mut::<Node>().unwrap()
}

/// Lets each node's host and controller talk, as they would after an application's call, and the radios act on it.
fn settle(sim: &mut Sim) {
    let now = sim.now;
    for i in 0..sim.nodes.len() {
        at(sim, i).pump(now);
    }
    sim.kick();
}

/// Runs until node `i` has had an event that `want` takes, returning it, and leaves the events after it.
fn wait(sim: &mut Sim, i: usize, us: u32, want: impl Fn(&HostEvent) -> bool) -> HostEvent {
    settle(sim);
    let until = sim.now.add(us);
    let found = |s: &mut Sim| at(s, i).events.iter().position(&want);
    let ok = sim.run_until(until, |s| found(s).is_some()) || found(sim).is_some();
    assert!(
        ok,
        "node {} never had what was wanted; it had {:?}",
        i,
        at(sim, i).events
    );
    let n = at(sim, i);
    let index = n.events.iter().position(&want).unwrap();
    let e = n.events[index];
    n.events.drain(..=index);
    e
}

fn done(sim: &mut Sim) -> Result<(), u8> {
    match wait(sim, 1, 3_000_000, |e| matches!(e, HostEvent::ClientDone { .. })) {
        HostEvent::ClientDone { result } => result,
        _ => unreachable!(),
    }
}

fn ready_pair() -> Sim {
    let mut sim = Sim::new(vec![node(PERIPHERAL, &DB, 3), node(CENTRAL, &NONE, 5)]);
    wait(&mut sim, 0, 100_000, |e| *e == HostEvent::Ready);
    wait(&mut sim, 1, 100_000, |e| *e == HostEvent::Ready);
    sim
}

const PARAMS: ConnParams = ConnParams {
    interval: 24,
    latency: 0,
    timeout: 400,
};

/// The central finds the peripheral by its advertised service, and connects.
fn connect(sim: &mut Sim) {
    let mut data = gap::AdData::new();
    gap::push(&mut data, ad::FLAGS, &[ad::GENERAL_DISCOVERABLE]);
    gap::push(&mut data, ad::UUID16_ALL, &[0x0d, 0x18]);
    let mut name = gap::AdData::new();
    gap::push(&mut name, ad::NAME_COMPLETE, b"Hermes HR");
    at(sim, 0).host.advertise(100, true, data.as_slice(), name.as_slice());
    at(sim, 1).host.scan(true, 60, 30, true);
    let report = wait(sim, 1, 2_000_000, |e| {
        matches!(e, HostEvent::AdvReport { kind: 0x04, .. })
    });
    let HostEvent::AdvReport { address, data, .. } = report else {
        unreachable!()
    };
    assert_eq!(gap::name(data.as_slice()), Some(&b"Hermes HR"[..]));
    let adv = at(sim, 1)
        .events
        .drain(..)
        .find(|e| matches!(e, HostEvent::AdvReport { kind: 0x00, .. }));
    let _ = adv;
    assert_eq!(address, PERIPHERAL);
    at(sim, 1).host.stop_scan();
    at(sim, 1).host.connect(address, PARAMS);
    assert!(matches!(
        wait(sim, 1, 2_000_000, |e| matches!(e, HostEvent::Connected { .. })),
        HostEvent::Connected { role: Role::Master, .. }
    ));
    assert_eq!(
        wait(sim, 0, 100_000, |e| matches!(e, HostEvent::Connected { .. })),
        HostEvent::Connected {
            conn: 1,
            role: Role::Slave,
            peer: CENTRAL,
            params: PARAMS
        }
    );
}

/// Discovery of the heart-rate service, its measurement's CCCD, and a subscription to it: the value handle and
/// the CCCD's.
fn subscribe(sim: &mut Sim) -> (u16, u16) {
    assert!(at(sim, 1).host.discover_service(1, HRS));
    assert_eq!(done(sim), Ok(()));
    let services: Vec<Found> = at(sim, 1).host.found().collect();
    let [Found::Service { start, end }] = services[..] else {
        panic!("{:?}", services)
    };
    assert!(at(sim, 1).host.discover_characteristics(1, start, end));
    assert_eq!(done(sim), Ok(()));
    let found: Vec<Found> = at(sim, 1).host.found().collect();
    assert_eq!(found.len(), 3, "{:?}", found);
    let (value, properties) = find_characteristic(found.iter().copied(), MEASUREMENT).unwrap();
    assert_eq!(properties & SUBSCRIBABLE, NOTIFY);
    assert!(at(sim, 1).host.discover_descriptors(1, value + 1, end));
    assert_eq!(done(sim), Ok(()));
    let cccd = cccd_of(at(sim, 1).host.found(), value).unwrap();
    assert!(at(sim, 1).host.write(1, cccd, &[1, 0]));
    assert_eq!(done(sim), Ok(()));
    assert_eq!(
        wait(sim, 0, 100_000, |e| matches!(e, HostEvent::Server(_))),
        HostEvent::Server(ServerEvent::Subscribed {
            handle: value,
            notify: true,
            indicate: false
        })
    );
    (value, cccd)
}

fn notifications(sim: &mut Sim, value: u16, count: u8) {
    for beat in 0..count {
        assert!(at(sim, 0).host.notify(value, &[0, 60 + beat]));
        let e = wait(sim, 1, 1_000_000, |e| matches!(e, HostEvent::Notification { .. }));
        let HostEvent::Notification { handle, data, .. } = e else {
            unreachable!()
        };
        assert_eq!((handle, data.as_slice()), (value, &[0, 60 + beat][..]));
    }
}

#[test]
fn a_central_finds_a_heart_rate_sensor_discovers_and_subscribes() {
    let mut sim = ready_pair();
    connect(&mut sim);
    assert!(at(&mut sim, 1).host.exchange_mtu(1));
    assert_eq!(done(&mut sim), Ok(()));
    assert_eq!(at(&mut sim, 1).host.connection(1).unwrap().2, att::MAX_MTU);
    assert_eq!(
        wait(&mut sim, 0, 100_000, |e| matches!(
            e,
            HostEvent::MtuExchanged { conn: 1, .. }
        )),
        HostEvent::MtuExchanged { conn: 1, mtu: 65 }
    );
    let (value, _) = subscribe(&mut sim);
    notifications(&mut sim, value, 5);

    // The body sensor's location, read, and the control point written.
    let found: Vec<Found> = at(&mut sim, 1).host.found().collect();
    let _ = found;
    let location = at(&mut sim, 0).host.server.handle_of(HRS, LOCATION).unwrap();
    assert!(at(&mut sim, 1).host.read(1, location));
    assert_eq!(done(&mut sim), Ok(()));
    assert_eq!(at(&mut sim, 1).host.read_value(), &[1]);
    let control = at(&mut sim, 0).host.server.handle_of(HRS, CONTROL_POINT).unwrap();
    assert!(at(&mut sim, 1).host.write(1, control, &[1]));
    assert_eq!(done(&mut sim), Ok(()));
    assert_eq!(
        wait(&mut sim, 0, 100_000, |e| matches!(e, HostEvent::Server(_))),
        HostEvent::Server(ServerEvent::Written { handle: control })
    );
    assert!(at(&mut sim, 1).host.write(1, control, &[1, 2]));
    assert_eq!(done(&mut sim), Err(err::INVALID_ATTRIBUTE_VALUE_LENGTH));
    assert!(at(&mut sim, 1).host.read(1, value));
    assert_eq!(done(&mut sim), Err(err::READ_NOT_PERMITTED));

    // Notifications longer than a data PDU, in two of them, now the MTU's 65.
    let long: Vec<u8> = (0..32).collect();
    assert!(at(&mut sim, 0).host.notify(value, &long));
    let HostEvent::Notification { data, .. } =
        wait(&mut sim, 1, 1_000_000, |e| matches!(e, HostEvent::Notification { .. }))
    else {
        unreachable!()
    };
    assert_eq!(data.as_slice(), &long[..]);

    // An indication, confirmed.
    let alert = at(&mut sim, 0).host.server.handle_of(Uuid::U16(0x1811), ALERT).unwrap();
    assert!(!at(&mut sim, 0).host.indicate(alert, &[9]), "not subscribed");
    assert!(at(&mut sim, 1).host.write(1, alert + 1, &[2, 0]));
    assert_eq!(done(&mut sim), Ok(()));
    assert!(at(&mut sim, 0).host.indicate(alert, &[9]));
    assert!(!at(&mut sim, 0).host.indicate(alert, &[10]), "one at a time");
    let e = wait(&mut sim, 1, 1_000_000, |e| matches!(e, HostEvent::Indication { .. }));
    assert!(matches!(e, HostEvent::Indication { handle, .. } if handle == alert));
    wait(&mut sim, 0, 1_000_000, |e| {
        *e == HostEvent::Server(ServerEvent::Confirmed)
    });
    assert!(at(&mut sim, 0).host.indicate(alert, &[10]));

    // The peripheral asks for other parameters by L2CAP; the central takes them and its controller moves to them.
    let slower = ConnParams {
        interval: 40,
        latency: 0,
        timeout: 400,
    };
    at(&mut sim, 0).host.update_connection(1, slower);
    assert_eq!(
        wait(&mut sim, 1, 1_000_000, |e| matches!(
            e,
            HostEvent::ConnParamsRequested { .. }
        )),
        HostEvent::ConnParamsRequested {
            conn: 1,
            params: slower,
            accepted: true
        }
    );
    assert_eq!(
        wait(&mut sim, 0, 1_000_000, |e| matches!(
            e,
            HostEvent::ConnParamsUpdated { conn: 1, .. }
        )),
        HostEvent::ConnParamsUpdated {
            conn: 1,
            params: slower
        }
    );
    assert_eq!(
        wait(&mut sim, 1, 1_000_000, |e| matches!(
            e,
            HostEvent::ConnParamsUpdated { conn: 1, .. }
        )),
        HostEvent::ConnParamsUpdated {
            conn: 1,
            params: slower
        }
    );
    notifications(&mut sim, value, 2);

    // Fewer channels, and still going.
    at(&mut sim, 1)
        .host
        .set_channel_map(ChannelMap([0x00, 0xff, 0x00, 0x00, 0x00]));
    sim.run_for(600_000);
    assert_eq!(
        sim.ll(0).connection(1).unwrap().channel_map,
        ChannelMap([0x00, 0xff, 0x00, 0x00, 0x00])
    );
    notifications(&mut sim, value, 2);

    at(&mut sim, 1).host.disconnect(1, 0x13);
    assert_eq!(
        wait(&mut sim, 0, 1_000_000, |e| matches!(e, HostEvent::Disconnected { .. })),
        HostEvent::Disconnected { conn: 1, reason: 0x13 }
    );
    assert_eq!(
        wait(&mut sim, 1, 1_000_000, |e| matches!(e, HostEvent::Disconnected { .. })),
        HostEvent::Disconnected { conn: 1, reason: 0x16 }
    );
    assert!(!at(&mut sim, 0).host.notify(value, &[0, 1]), "no one to notify");
}

#[test]
fn the_same_through_a_lossy_air() {
    let mut sim = ready_pair();
    let mut rng = Rng::new(42);
    sim.fate = Box::new(move |_, _, _| match rng.below(20) {
        0..=2 => Fate::Lose,
        3 => Fate::Corrupt,
        _ => Fate::Deliver,
    });
    connect(&mut sim);
    let (value, _) = subscribe(&mut sim);
    notifications(&mut sim, value, 20);
}

#[test]
fn the_controller_and_host_agree_on_credits() {
    let mut sim = ready_pair();
    connect(&mut sim);
    let (value, _) = subscribe(&mut sim);
    // More notifications at once than the controller has buffers for: the host holds them back, and none are lost.
    for beat in 0..12u8 {
        assert!(at(&mut sim, 0).host.notify(value, &[0, beat]));
    }
    settle(&mut sim);
    sim.run_for(1_000_000);
    let got: Vec<u8> = at(&mut sim, 1)
        .events
        .iter()
        .filter_map(|e| {
            if let HostEvent::Notification { data, .. } = e {
                Some(data.as_slice()[1])
            } else {
                None
            }
        })
        .collect();
    assert_eq!(got, (0..12).collect::<Vec<u8>>());
}

#[test]
fn a_peripheral_never_takes_an_update_request_and_sig_rejects_what_it_doesnt_know() {
    let mut sim = ready_pair();
    connect(&mut sim);
    // The central sends an update request, which only a central may take: the peripheral rejects it.
    let s = l2cap::signal(
        sig::CONNECTION_PARAMETER_UPDATE_REQUEST,
        9,
        &[40, 0, 40, 0, 0, 0, 0x90, 1],
    );
    at(&mut sim, 1).host.send(CID_SIGNALING, s.as_slice());
    let s = l2cap::signal(0x77, 10, &[]);
    at(&mut sim, 1).host.send(CID_SIGNALING, s.as_slice());
    settle(&mut sim);
    sim.run_for(300_000);
    assert!(
        !at(&mut sim, 0)
            .events
            .iter()
            .any(|e| matches!(e, HostEvent::ConnParamsRequested { .. }))
    );
    assert_eq!(sim.ll(0).connection(1).unwrap().params, PARAMS);
    // And an invalid request to a central is answered, and rejected.
    let bad = ConnParams {
        interval: 3,
        latency: 0,
        timeout: 400,
    };
    at(&mut sim, 0).host.update_connection(1, bad);
    assert_eq!(
        wait(&mut sim, 1, 1_000_000, |e| matches!(
            e,
            HostEvent::ConnParamsRequested { .. }
        )),
        HostEvent::ConnParamsRequested {
            conn: 1,
            params: bad,
            accepted: false
        }
    );
    assert_eq!(
        wait(&mut sim, 0, 1_000_000, |e| matches!(
            e,
            HostEvent::ConnParamsRequested { .. }
        )),
        HostEvent::ConnParamsRequested {
            conn: 1,
            params: PARAMS,
            accepted: false
        }
    );
}

#[test]
fn without_smp_a_pairing_request_is_refused() {
    let mut sim = ready_pair();
    connect(&mut sim);
    at(&mut sim, 1)
        .host
        .send(CID_SMP, &[smp::code::PAIRING_REQUEST, 3, 0, 1, 16, 0, 0]);
    settle(&mut sim);
    sim.run_for(200_000);
    let answer = sim
        .sent
        .iter()
        .rev()
        .find(|s| s.from == 0 && s.pdu.len() > 6 && s.pdu[4] == 6)
        .map(|s| s.pdu[6..].to_vec());
    assert_eq!(
        answer,
        Some(vec![smp::code::PAIRING_FAILED, smp::reason::PAIRING_NOT_SUPPORTED])
    );
}

const CRYPTO: smp::Crypto = smp::Crypto {
    cmac: hermes_crypto::cmac::aes_cmac,
    public_key: hermes_crypto::p256::ecdh_public_key,
    dh: hermes_crypto::p256::ecdh,
};

fn random_other(out: &mut [u8]) {
    for (i, b) in out.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(7) ^ 0xa3;
    }
}

fn pairing_pair() -> Sim {
    let stations: Vec<Box<dyn Station>> = vec![
        Box::new(Node {
            controller: Controller::new(Config {
                address: PERIPHERAL,
                seed: 3,
                csa2: true,
                aes: Some(hermes_crypto::aes::encrypt_block),
                max_conn: 1,
            }),
            host: Host::new(HostConfig {
                address: PERIPHERAL,
                services: &DB,
                smp: Some(CRYPTO),
                random,
                keys: smp::Local {
                    bondable: true,
                    irk: [0x11; 16],
                    identity: PERIPHERAL,
                },
                max_bonds: 2,
            }),
            events: Vec::new(),
        }),
        Box::new(Node {
            controller: Controller::new(Config {
                address: CENTRAL,
                seed: 5,
                csa2: true,
                aes: Some(hermes_crypto::aes::encrypt_block),
                max_conn: 1,
            }),
            host: Host::new(HostConfig {
                address: CENTRAL,
                services: &NONE,
                smp: Some(CRYPTO),
                random: random_other,
                keys: smp::Local {
                    bondable: true,
                    irk: [0x22; 16],
                    identity: CENTRAL,
                },
                max_bonds: 2,
            }),
            events: Vec::new(),
        }),
    ];
    let mut sim = Sim::new(stations);
    wait(&mut sim, 0, 100_000, |e| *e == HostEvent::Ready);
    wait(&mut sim, 1, 100_000, |e| *e == HostEvent::Ready);
    sim
}

#[test]
fn pairing_over_the_air_agrees_on_a_key_from_either_end() {
    for central_asks in [true, false] {
        let mut sim = pairing_pair();
        connect(&mut sim);
        assert!(at(&mut sim, if central_asks { 1 } else { 0 }).host.pair(1));
        for node in [0, 1] {
            assert_eq!(
                wait(&mut sim, node, 3_000_000, |e| matches!(
                    e,
                    HostEvent::Paired { conn: 1, .. }
                )),
                HostEvent::Paired {
                    conn: 1,
                    result: Ok(())
                }
            );
        }
        let (a, b) = (at(&mut sim, 0).host.ltk(1), at(&mut sim, 1).host.ltk(1));
        assert!(a.is_some());
        assert_eq!(a, b, "the same LTK at both ends");
    }
}

// Encryption and bonding: §7.67.

fn disconnect(sim: &mut Sim) {
    at(sim, 1).host.disconnect(1, 0x13);
    for node in [0, 1] {
        wait(sim, node, 2_000_000, |e| matches!(e, HostEvent::Disconnected { .. }));
    }
}

#[test]
fn pairing_encrypts_distributes_identities_and_bonds_from_either_end() {
    for central_asks in [true, false] {
        let mut sim = pairing_pair();
        connect(&mut sim);
        assert!(at(&mut sim, if central_asks { 1 } else { 0 }).host.pair(1));
        for node in [0, 1] {
            assert_eq!(
                wait(&mut sim, node, 3_000_000, |e| matches!(
                    e,
                    HostEvent::Paired { conn: 1, .. }
                )),
                HostEvent::Paired {
                    conn: 1,
                    result: Ok(())
                }
            );
            assert_eq!(
                wait(&mut sim, node, 1_000_000, |e| matches!(
                    e,
                    HostEvent::Encrypted { conn: 1, .. }
                )),
                HostEvent::Encrypted {
                    conn: 1,
                    result: Ok(())
                }
            );
        }
        let ltk = at(&mut sim, 0).host.ltk(1).unwrap();
        // Each has the other's identity, and the key.
        for (node, peer, irk) in [(0, CENTRAL, [0x22; 16]), (1, PERIPHERAL, [0x11; 16])] {
            let bonded = wait(&mut sim, node, 1_000_000, |e| {
                matches!(e, HostEvent::Bonded { conn: 1, .. })
            });
            let expected = Bond {
                peer,
                ltk,
                peer_irk: Some(irk),
            };
            assert_eq!(
                bonded,
                HostEvent::Bonded {
                    conn: 1,
                    bond: expected
                }
            );
            assert_eq!(at(&mut sim, node).host.bond(peer), Some(expected));
        }
        // Data goes on, encrypted.
        let (value, cccd) = subscribe(&mut sim);
        let _ = cccd;
        notifications(&mut sim, value, 3);
    }
}

#[test]
fn a_bond_encrypts_the_next_connection_without_pairing() {
    for central_asks in [true, false] {
        let mut sim = pairing_pair();
        connect(&mut sim);
        at(&mut sim, 1).host.pair(1);
        for node in [0, 1] {
            wait(&mut sim, node, 3_000_000, |e| {
                matches!(e, HostEvent::Bonded { conn: 1, .. })
            });
        }
        disconnect(&mut sim);
        at(&mut sim, 0).events.clear();
        at(&mut sim, 1).events.clear();
        connect(&mut sim);
        // A central encrypts with what it has; a peripheral's Security Request has its central do so.
        assert!(at(&mut sim, if central_asks { 1 } else { 0 }).host.pair(1));
        for node in [0, 1] {
            assert_eq!(
                wait(&mut sim, node, 2_000_000, |e| matches!(
                    e,
                    HostEvent::Encrypted { conn: 1, .. }
                )),
                HostEvent::Encrypted {
                    conn: 1,
                    result: Ok(())
                }
            );
            assert!(
                !at(&mut sim, node)
                    .events
                    .iter()
                    .any(|e| matches!(e, HostEvent::Paired { conn: 1, .. })),
                "no pairing the second time"
            );
            assert!(at(&mut sim, node).host.is_encrypted(1));
        }
        // Not a pairing PDU on air the second time: only the link layer's procedure.
        let smp_since = sim
            .sent
            .iter()
            .rev()
            .take_while(|s| s.pdu[0] & 0xf != 5)
            .filter(|s| s.pdu.len() > 6 && s.pdu[4] == 6 && s.pdu[0] & 3 == 2)
            .count();
        assert_eq!(smp_since, if central_asks { 0 } else { 1 }, "Security Request, at most");
    }
}

#[test]
fn a_peripheral_that_lost_its_bond_refuses_the_key() {
    let mut sim = pairing_pair();
    connect(&mut sim);
    at(&mut sim, 1).host.pair(1);
    for node in [0, 1] {
        wait(&mut sim, node, 3_000_000, |e| {
            matches!(e, HostEvent::Bonded { conn: 1, .. })
        });
    }
    disconnect(&mut sim);
    // The peripheral forgets, as one reset without settings would, and bonds with someone else instead: its key
    // isn't this central's.
    let other = Bond {
        peer: Address::new([7, 7, 7, 7, 7, 0xc7], true),
        ..at(&mut sim, 0).host.bond(CENTRAL).unwrap()
    };
    at(&mut sim, 0).host.bonds = Queue::new();
    at(&mut sim, 0).host.add_bond(other);
    connect(&mut sim);
    at(&mut sim, 1).host.pair(1);
    assert_eq!(
        wait(&mut sim, 1, 2_000_000, |e| matches!(
            e,
            HostEvent::Encrypted { conn: 1, .. }
        )),
        HostEvent::Encrypted {
            conn: 1,
            result: Err(crate::bluetooth::ll::error::PIN_OR_KEY_MISSING)
        }
    );
    assert!(!at(&mut sim, 1).host.is_encrypted(1));
}

#[test]
fn bonds_keep_the_newest_and_round_trip_as_bytes() {
    let mut sim = pairing_pair();
    let host = &mut at(&mut sim, 0).host;
    let bond = |n: u8, irk: bool| Bond {
        peer: Address::new([n, 1, 2, 3, 4, 0xc5], true),
        ltk: [n; 16],
        peer_irk: irk.then_some([n ^ 0xff; 16]),
    };
    for n in 1..=3 {
        host.add_bond(bond(n, n == 2));
    }
    // Two may be kept: the oldest went.
    assert_eq!(host.bonds().collect::<Vec<_>>(), vec![bond(2, true), bond(3, false)]);
    // A peer bonded again replaces its bond.
    host.add_bond(bond(2, false));
    assert_eq!(host.bonds().collect::<Vec<_>>(), vec![bond(3, false), bond(2, false)]);
    for b in [bond(7, true), bond(8, false)] {
        let mut bytes = [0u8; 39];
        let n = b.to_bytes(&mut bytes);
        assert_eq!(Bond::from_bytes(&bytes[..n]), Some(b));
    }
    assert_eq!(Bond::from_bytes(&[0; 22]), None);
}

#[test]
fn a_key_asked_for_by_a_rand_and_ediv_isnt_a_secure_connections_one() {
    let mut sim = pairing_pair();
    connect(&mut sim);
    at(&mut sim, 1).host.pair(1);
    for node in [0, 1] {
        wait(&mut sim, node, 3_000_000, |e| {
            matches!(e, HostEvent::Bonded { conn: 1, .. })
        });
    }
    disconnect(&mut sim);
    connect(&mut sim);
    // The central's link layer asked straight, with a Rand and EDIV, as legacy pairing's keys are found by.
    let ltk = at(&mut sim, 1).host.bond(PERIPHERAL).unwrap().ltk;
    at(&mut sim, 1)
        .controller
        .ll
        .start_encryption(1, [1; 8], 0x1234, ltk)
        .unwrap();
    sim.run_for(500_000);
    assert!(!at(&mut sim, 0).host.is_encrypted(1));
    assert!(at(&mut sim, 0).events.iter().all(|e| !matches!(
        e,
        HostEvent::Encrypted {
            conn: 1,
            result: Ok(())
        }
    )));
}

// Several connections: §7.67.

const SECOND: Address = Address::new([4, 4, 4, 4, 4, 0xc4], true);

fn node_max(address: Address, services: &'static [Service], seed: u32, max_conn: usize) -> Box<dyn Station> {
    Box::new(Node {
        controller: Controller::new(Config {
            address,
            seed,
            csa2: true,
            aes: Some(hermes_crypto::aes::encrypt_block),
            max_conn,
        }),
        host: Host::new(HostConfig {
            address,
            services,
            smp: None,
            random,
            keys: smp::Local::default(),
            max_bonds: 1,
        }),
        events: Vec::new(),
    })
}

/// Node `adv` advertises and node `init` connects to it: each one's handle for the connection.
fn link(sim: &mut Sim, adv: usize, init: usize) -> (u16, u16) {
    let address = at(sim, adv).host.address();
    at(sim, adv).host.advertise(100, true, &[2, 1, 6], &[]);
    at(sim, init).host.connect(address, PARAMS);
    let connected = |e: &HostEvent| matches!(e, HostEvent::Connected { .. });
    let HostEvent::Connected { conn: i, .. } = wait(sim, init, 3_000_000, connected) else {
        unreachable!()
    };
    let HostEvent::Connected { conn: a, .. } = wait(sim, adv, 200_000, connected) else {
        unreachable!()
    };
    (a, i)
}

/// The heart-rate measurement's value handle and its CCCD in `DB`'s layout: the service, the characteristic's
/// declaration, its value and its CCCD.
const MEASUREMENT_VALUE: u16 = 3;
const MEASUREMENT_CCCD: u16 = 4;

fn subscribe_to(sim: &mut Sim, node: usize, conn: u16) {
    assert!(at(sim, node).host.write(conn, MEASUREMENT_CCCD, &[1, 0]));
    assert_eq!(
        wait(sim, node, 1_000_000, |e| matches!(e, HostEvent::ClientDone { .. })),
        HostEvent::ClientDone { result: Ok(()) }
    );
}

#[test]
fn a_central_is_notified_by_two_sensors_each_on_its_own_connection() {
    let mut sim = Sim::new(vec![
        node_max(PERIPHERAL, &DB, 3, 1),
        node_max(CENTRAL, &NONE, 5, 2),
        node_max(SECOND, &DB, 9, 1),
    ]);
    for n in 0..3 {
        wait(&mut sim, n, 100_000, |e| *e == HostEvent::Ready);
    }
    let (_, first) = link(&mut sim, 0, 1);
    let (_, second) = link(&mut sim, 2, 1);
    assert_ne!(first, second);
    assert_eq!(at(&mut sim, 1).host.connections().count(), 2);
    subscribe_to(&mut sim, 1, first);
    subscribe_to(&mut sim, 1, second);
    for beat in 0..5u8 {
        assert!(at(&mut sim, 0).host.notify(MEASUREMENT_VALUE, &[0, 60 + beat]));
        assert!(at(&mut sim, 2).host.notify(MEASUREMENT_VALUE, &[0, 90 + beat]));
        for _ in 0..2 {
            let e = wait(&mut sim, 1, 500_000, |e| matches!(e, HostEvent::Notification { .. }));
            let HostEvent::Notification { conn, data, .. } = e else {
                unreachable!()
            };
            let from_first = conn == first;
            assert_eq!(
                data.as_slice(),
                [0, if from_first { 60 } else { 90 } + beat],
                "on {}",
                conn
            );
        }
    }
}

#[test]
fn a_sensor_with_two_centrals_keeps_each_ones_subscription() {
    let mut sim = Sim::new(vec![
        node_max(PERIPHERAL, &DB, 3, 2),
        node_max(CENTRAL, &NONE, 5, 1),
        node_max(SECOND, &NONE, 9, 1),
    ]);
    for n in 0..3 {
        wait(&mut sim, n, 100_000, |e| *e == HostEvent::Ready);
    }
    let (_, c1) = link(&mut sim, 0, 1);
    let (_, c2) = link(&mut sim, 0, 2);
    // Only the first central subscribes: the second hears nothing, and reads its CCCD as never written.
    subscribe_to(&mut sim, 1, c1);
    assert!(at(&mut sim, 0).host.notify(MEASUREMENT_VALUE, &[0, 77]));
    let e = wait(&mut sim, 1, 500_000, |e| matches!(e, HostEvent::Notification { .. }));
    assert!(matches!(e, HostEvent::Notification { .. }));
    sim.run_for(300_000);
    assert!(
        at(&mut sim, 2)
            .events
            .iter()
            .all(|e| !matches!(e, HostEvent::Notification { .. }))
    );
    assert!(at(&mut sim, 2).host.read(c2, MEASUREMENT_CCCD));
    assert_eq!(
        wait(&mut sim, 2, 1_000_000, |e| matches!(e, HostEvent::ClientDone { .. })),
        HostEvent::ClientDone { result: Ok(()) }
    );
    assert_eq!(at(&mut sim, 2).host.read_value(), [0, 0]);
}
