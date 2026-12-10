//! Two or more link layers on `air`'s simulated channels.

use super::*;
use crate::bluetooth::air::{Fate, Sim, Station};
use crate::bluetooth::chsel;
use std::boxed::Box;
use std::vec;
use std::vec::Vec;

const PERIPHERAL: Address = Address::new([1, 2, 3, 4, 5, 0xc1], true);
const CENTRAL: Address = Address::new([9, 8, 7, 6, 5, 0xc2], true);

fn ll(address: Address, seed: u32, csa2: bool) -> Box<dyn Station> {
    Box::new(LinkLayer::new(Config {
        address,
        seed,
        csa2,
        aes: Some(hermes_crypto::aes::encrypt_block),
        max_conn: MAX_CONN,
    }))
}

fn pair(csa2: (bool, bool)) -> Sim {
    Sim::new(vec![ll(PERIPHERAL, 7, csa2.0), ll(CENTRAL, 11, csa2.1)])
}

fn events(sim: &mut Sim, node: usize) -> Vec<LlEvent> {
    let mut out = Vec::new();
    while let Some(e) = sim.ll(node).take_event() {
        out.push(e);
    }
    out
}

const ADV: AdvParams = AdvParams {
    interval_us: 50_000,
    kind: AdvType::AdvInd,
    channels: 7,
};
const SCAN: ScanParams = ScanParams {
    active: true,
    interval_us: 30_000,
    window_us: 30_000,
};
const PARAMS: ConnParams = ConnParams {
    interval: 24,
    latency: 0,
    timeout: 100,
};

fn advertise(sim: &mut Sim, kind: AdvType) {
    let now = sim.now;
    let p = sim.ll(0);
    p.set_adv_params(AdvParams { kind, ..ADV }).unwrap();
    p.set_adv_data(&[2, 1, 6, 3, 3, 0x0d, 0x18]).unwrap();
    p.set_scan_rsp_data(&[5, 9, b'H', b'R', b'M', b'1']).unwrap();
    p.set_advertising(true, now).unwrap();
}

/// Advertising, then a connection from the central, both ends told.
fn connect(sim: &mut Sim) {
    advertise(sim, AdvType::AdvInd);
    let now = sim.now;
    sim.ll(1).create_connection(PERIPHERAL, SCAN, PARAMS, now).unwrap();
    let until = sim.now.add(2_000_000);
    assert!(sim.run_until(until, |s| s.ll(0).connection(HANDLE).is_some()
        && s.ll(1).connection(HANDLE).is_some()));
    assert!(matches!(
        events(sim, 0)[..],
        [LlEvent::Connected {
            role: Role::Slave,
            peer: CENTRAL,
            ..
        }]
    ));
    assert!(matches!(
        events(sim, 1)[..],
        [LlEvent::Connected {
            role: Role::Master,
            peer: PERIPHERAL,
            ..
        }]
    ));
}

fn data_of(sim: &mut Sim, node: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(p) = sim.ll(node).take_rx() {
        out.push(p.payload().to_vec());
    }
    out
}

#[test]
fn an_active_scanner_hears_the_advertisement_and_its_scan_response() {
    let mut sim = pair((true, true));
    advertise(&mut sim, AdvType::AdvInd);
    sim.ll(1).set_scan_params(SCAN).unwrap();
    let now = sim.now;
    sim.ll(1).set_scanning(true, true, now).unwrap();
    sim.run_for(500_000);
    let reports: Vec<_> = events(&mut sim, 1)
        .into_iter()
        .filter_map(|e| match e {
            LlEvent::AdvReport {
                kind, address, data, ..
            } => Some((kind, address, data.as_slice().to_vec())),
            _ => None,
        })
        .collect();
    assert_eq!(
        reports,
        vec![
            (0x00, PERIPHERAL, vec![2, 1, 6, 3, 3, 0x0d, 0x18]),
            (0x04, PERIPHERAL, vec![5, 9, b'H', b'R', b'M', b'1'])
        ],
        "each once, as duplicates are filtered"
    );
    // Only one SCAN_REQ: what's answered isn't asked again.
    let requests = sim.sent.iter().filter(|s| s.from == 1 && s.pdu[0] & 0xf == 3).count();
    assert_eq!(requests, 1);
    // Every advertising event is on all three channels, 37 first.
    let channels: Vec<u8> = sim
        .sent
        .iter()
        .filter(|s| s.from == 0 && s.pdu[0] & 0xf == 0)
        .map(|s| s.channel)
        .take(6)
        .collect();
    assert_eq!(channels, vec![37, 38, 39, 37, 38, 39]);
}

#[test]
fn a_non_connectable_advertiser_never_listens() {
    let mut sim = pair((true, true));
    advertise(&mut sim, AdvType::AdvNonconnInd);
    sim.ll(1).set_scan_params(SCAN).unwrap();
    let now = sim.now;
    sim.ll(1).set_scanning(true, false, now).unwrap();
    sim.run_for(300_000);
    let reports = events(&mut sim, 1);
    assert!(!reports.is_empty());
    assert!(
        reports
            .iter()
            .all(|e| matches!(e, LlEvent::AdvReport { kind: 0x03, .. }))
    );
    assert!(
        sim.sent.iter().all(|s| s.from == 0),
        "a scanner doesn't ask what can't answer"
    );
}

#[test]
fn a_connection_carries_data_both_ways() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    for i in 0..5u8 {
        sim.ll(0).send(HANDLE, Llid::Start, &[i; 20]).unwrap();
        sim.ll(1).send(HANDLE, Llid::Start, &[0x80 | i; 3]).unwrap();
    }
    sim.run_for(500_000);
    assert_eq!(data_of(&mut sim, 1), (0..5u8).map(|i| vec![i; 20]).collect::<Vec<_>>());
    assert_eq!(
        data_of(&mut sim, 0),
        (0..5u8).map(|i| vec![0x80 | i; 3]).collect::<Vec<_>>()
    );
    let completed = |e: &[LlEvent]| {
        e.iter()
            .map(|e| {
                if let LlEvent::Completed { count, .. } = e {
                    *count
                } else {
                    0
                }
            })
            .sum::<u8>()
    };
    assert_eq!(completed(&events(&mut sim, 0)), 5);
    assert_eq!(completed(&events(&mut sim, 1)), 5);
    // Several PDUs went in one event, by MD: five each way took fewer than five events.
    let info = sim.ll(1).connection(HANDLE).unwrap();
    assert!(info.counter > 10, "still going");
}

#[test]
fn sequence_numbers_carry_data_through_loss_and_bad_crcs_exactly_once() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let mut rng = Rng::new(99);
    sim.fate = Box::new(move |_, _, pdu| {
        // Only data channel packets: the advertising is done.
        if pdu.len() > 40 {
            return Fate::Deliver;
        }
        match rng.below(10) {
            0 | 1 => Fate::Lose,
            2 => Fate::Corrupt,
            _ => Fate::Deliver,
        }
    });
    let mut expected = Vec::new();
    let mut got = Vec::new();
    for i in 0..40u8 {
        let payload = [i, i.wrapping_mul(3), 7];
        let mut tries = 0;
        while sim.ll(1).send(HANDLE, Llid::Start, &payload).is_err() {
            assert!(
                sim.ll(1).connection(HANDLE).is_some(),
                "the connection was lost at {}",
                i
            );
            tries += 1;
            assert!(tries < 100, "nothing acknowledged for 3 s");
            sim.run_for(30_000);
            got.extend(data_of(&mut sim, 0));
        }
        expected.push(payload.to_vec());
    }
    sim.run_for(2_000_000);
    got.extend(data_of(&mut sim, 0));
    assert_eq!(got, expected);
    assert!(
        sim.ll(0).connection(HANDLE).is_some(),
        "a third lost isn't a lost connection"
    );
    assert!(sim.ll(0).crc_errors > 0);
}

#[test]
fn a_full_receiver_doesnt_acknowledge_so_nothing_is_dropped() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let mut sent = 0u8;
    // The peripheral's host takes nothing for a while: the central's PDUs wait, unacknowledged.
    while sent < 20 {
        if sim.ll(1).send(HANDLE, Llid::Start, &[sent]).is_ok() {
            sent += 1;
        } else {
            sim.run_for(30_000);
        }
        if sent == 12 {
            break;
        }
    }
    sim.run_for(300_000);
    let mut got = data_of(&mut sim, 0);
    assert_eq!(
        got.len(),
        8,
        "eight waited in the receiver's queue, the rest in the sender's"
    );
    sim.run_for(300_000);
    got.extend(data_of(&mut sim, 0));
    assert_eq!(got, (0..12u8).map(|i| vec![i]).collect::<Vec<_>>());
}

#[test]
fn the_supervision_timeout_ends_a_connection_that_falls_silent() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    sim.run_for(200_000);
    let silent = sim.now;
    sim.nodes[1].deaf = true;
    let until = sim.now.add(3_000_000);
    assert!(sim.run_until(until, |s| s.ll(0).connection(HANDLE).is_none()));
    let took = sim.now.since(silent);
    // The timeout's 1 s, counted from the last packet heard.
    assert!((950_000..1_100_000).contains(&took), "{} us", took);
    assert_eq!(
        events(&mut sim, 0).last(),
        Some(&LlEvent::Disconnected {
            handle: HANDLE,
            reason: error::CONNECTION_TIMEOUT
        })
    );
    sim.run_for(1_100_000);
    assert_eq!(
        events(&mut sim, 1).last(),
        Some(&LlEvent::Disconnected {
            handle: HANDLE,
            reason: error::CONNECTION_TIMEOUT
        })
    );
}

#[test]
fn a_connection_never_heard_from_fails_after_six_events() {
    let mut sim = pair((true, true));
    advertise(&mut sim, AdvType::AdvInd);
    let now = sim.now;
    sim.ll(1).create_connection(PERIPHERAL, SCAN, PARAMS, now).unwrap();
    // The master goes quiet once it's sent CONNECT_IND.
    let until = sim.now.add(2_000_000);
    assert!(sim.run_until(until, |s| s.ll(1).connection(HANDLE).is_some()));
    sim.nodes[1].deaf = true;
    sim.run_for(500_000);
    let e = events(&mut sim, 0);
    assert_eq!(
        e.last(),
        Some(&LlEvent::Disconnected {
            handle: HANDLE,
            reason: error::FAILED_TO_BE_ESTABLISHED
        })
    );
    assert_eq!(
        events(&mut sim, 1).last(),
        Some(&LlEvent::Disconnected {
            handle: HANDLE,
            reason: error::FAILED_TO_BE_ESTABLISHED
        })
    );
}

/// The data channel each event of node `from`'s connection used, by the event's first packet.
fn first_channels(sim: &Sim, from: usize, aa: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut last_at: Option<Instant> = None;
    for s in sim.sent.iter().filter(|s| s.from == from && s.access_address == aa) {
        if last_at.is_none_or(|t| s.at.since(t) > 5_000) {
            out.push(s.channel);
        }
        last_at = Some(s.at);
    }
    out
}

fn access_address_of(sim: &Sim) -> u32 {
    sim.sent
        .iter()
        .find(|s| s.access_address != pdu::ADV_ACCESS_ADDRESS)
        .unwrap()
        .access_address
}

fn connect_ind(sim: &Sim) -> ConnectParams {
    let s = sim.sent.iter().find(|s| s.pdu[0] & 0xf == 5).unwrap();
    match AdvPdu::parse(&s.pdu) {
        Some(AdvPdu::ConnectInd { ll, .. }) => ll,
        _ => unreachable!(),
    }
}

#[test]
fn events_hop_by_csa2_when_both_ends_have_it() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    sim.run_for(30 * 30_000);
    let aa = access_address_of(&sim);
    let map = ChannelMap(connect_ind(&sim).channel_map);
    let id = chsel::channel_identifier(aa);
    let seen = first_channels(&sim, 1, aa);
    let expected: Vec<u8> = (0..seen.len() as u16).map(|n| chsel::csa2(n, id, &map)).collect();
    assert!(seen.len() >= 25);
    assert_eq!(seen, expected);
    assert!(sim.ll(0).connection(HANDLE).unwrap().csa2);
}

#[test]
fn events_hop_by_csa1_if_either_end_lacks_csa2() {
    for csa2 in [(false, true), (true, false)] {
        let mut sim = pair(csa2);
        connect(&mut sim);
        sim.run_for(30 * 30_000);
        let aa = access_address_of(&sim);
        let ll = connect_ind(&sim);
        let map = ChannelMap(ll.channel_map);
        let seen = first_channels(&sim, 1, aa);
        let mut last = 0;
        let expected: Vec<u8> = (0..seen.len()).map(|_| chsel::csa1(&mut last, ll.hop, &map)).collect();
        assert_eq!(seen, expected, "{:?}", csa2);
        assert!(!sim.ll(0).connection(HANDLE).unwrap().csa2);
    }
}

#[test]
fn a_connection_update_takes_effect_at_its_instant_on_both_ends() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    sim.run_for(100_000);
    let new = ConnParams {
        interval: 40,
        latency: 0,
        timeout: 200,
    };
    sim.ll(1).update_connection(HANDLE, new).unwrap();
    assert_eq!(
        sim.ll(1).update_connection(HANDLE, new),
        Err(error::DIFFERENT_TRANSACTION_COLLISION)
    );
    sim.run_for(600_000);
    assert_eq!(
        events(&mut sim, 1),
        vec![LlEvent::ConnUpdated {
            handle: HANDLE,
            params: new
        }]
    );
    assert_eq!(
        events(&mut sim, 0),
        vec![LlEvent::ConnUpdated {
            handle: HANDLE,
            params: new
        }]
    );
    assert_eq!(sim.ll(0).connection(HANDLE).unwrap().params, new);
    // And it goes on, 50 ms apart now.
    sim.sent.clear();
    sim.ll(0).send(HANDLE, Llid::Start, b"after").unwrap();
    sim.run_for(500_000);
    assert_eq!(data_of(&mut sim, 1), vec![b"after".to_vec()]);
    let aa = access_address_of(&sim);
    let starts: Vec<Instant> = sim
        .sent
        .iter()
        .filter(|s| s.from == 1 && s.access_address == aa)
        .map(|s| s.at)
        .collect();
    let gaps: Vec<i32> = starts
        .windows(2)
        .map(|w| w[1].since(w[0]))
        .filter(|&g| g > 5_000)
        .collect();
    assert!(!gaps.is_empty() && gaps.iter().all(|&g| g == 50_000), "{:?}", gaps);
}

#[test]
fn a_channel_map_update_moves_every_event_onto_the_new_channels() {
    let mut sim = pair((false, false));
    connect(&mut sim);
    sim.run_for(100_000);
    let low = ChannelMap([0x0f, 0, 0, 0, 0]);
    sim.ll(1).set_host_channel_map(low).unwrap();
    sim.run_for(400_000);
    assert_eq!(sim.ll(0).connection(HANDLE).unwrap().channel_map, low);
    sim.sent.clear();
    sim.run_for(500_000);
    let aa = access_address_of(&sim);
    assert!(
        sim.sent
            .iter()
            .filter(|s| s.access_address == aa)
            .all(|s| s.channel < 4)
    );
    assert!(sim.sent.len() > 10);
}

#[test]
fn terminating_ends_both_ends_with_their_reasons() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    sim.ll(1).disconnect(HANDLE, error::REMOTE_USER_TERMINATED).unwrap();
    sim.run_for(200_000);
    assert_eq!(
        events(&mut sim, 1).last(),
        Some(&LlEvent::Disconnected {
            handle: HANDLE,
            reason: error::LOCAL_HOST_TERMINATED
        })
    );
    assert_eq!(
        events(&mut sim, 0).last(),
        Some(&LlEvent::Disconnected {
            handle: HANDLE,
            reason: error::REMOTE_USER_TERMINATED
        })
    );
    assert!(sim.ll(0).connection(HANDLE).is_none() && sim.ll(1).connection(HANDLE).is_none());
}

#[test]
fn control_procedures_are_answered() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let mut feature_req = vec![op::FEATURE_REQ];
    feature_req.extend_from_slice(&0u64.to_le_bytes());
    sim.ll(1).queue_control(HANDLE, &feature_req);
    sim.ll(1)
        .queue_control(HANDLE, &[op::VERSION_IND, 0x0b, 0xf1, 0x05, 0xff, 0xff]);
    sim.ll(1)
        .queue_control(HANDLE, &[op::LENGTH_REQ, 251, 0, 0x48, 0x08, 251, 0, 0x48, 0x08]);
    sim.ll(1).queue_control(HANDLE, &[op::PING_REQ]);
    sim.run_for(300_000);
    let answers: Vec<Vec<u8>> = sim
        .sent
        .iter()
        .filter(|s| s.from == 0 && s.pdu.len() > 2 && s.pdu[0] & 3 == 3)
        .map(|s| s.pdu[2..].to_vec())
        .collect();
    let mut features = vec![op::FEATURE_RSP];
    features.extend_from_slice(&sim.ll(0).features().to_le_bytes());
    assert!(answers.contains(&features), "{:?}", answers);
    assert!(answers.contains(&vec![op::VERSION_IND, 0x09, 0xff, 0xff, 0x01, 0x00]));
    assert!(
        answers.contains(&vec![op::UNKNOWN_RSP, op::LENGTH_REQ]),
        "no Data Length Extension here"
    );
    assert!(answers.contains(&vec![op::PING_RSP]));
    assert_eq!(answers.len(), 4, "each answered once: {:?}", answers);
}

#[test]
fn an_update_for_an_instant_already_gone_drops_the_connection() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    sim.run_for(300_000);
    let counter = sim.ll(1).connection(HANDLE).unwrap().counter;
    let mut update = vec![op::CONNECTION_UPDATE_IND, 1, 0, 0, 40, 0, 0, 0, 200, 0];
    update.extend_from_slice(&counter.wrapping_sub(3).to_le_bytes());
    sim.ll(1).queue_control(HANDLE, &update);
    sim.run_for(100_000);
    assert_eq!(
        events(&mut sim, 0).last(),
        Some(&LlEvent::Disconnected {
            handle: HANDLE,
            reason: error::INSTANT_PASSED
        })
    );
}

#[test]
fn the_receivers_rule_against_what_came_before_it_listened() {
    let on = Instant(1000);
    assert!(could_have_heard(on, on.add(40)));
    assert!(!could_have_heard(on, on.add(39)));
    assert!(!could_have_heard(on, on), "what Renode hands over at START");
}

#[test]
fn access_addresses_follow_the_rules() {
    assert!(!valid_access_address(pdu::ADV_ACCESS_ADDRESS));
    assert!(
        !valid_access_address(pdu::ADV_ACCESS_ADDRESS ^ 0x100),
        "one bit from the advertising one"
    );
    assert!(!valid_access_address(0x5555_5555), "all four bytes the same");
    assert!(!valid_access_address(0x5050_0f81), "seven zeros in a row");
    assert!(valid_access_address(0x5065_a1b2));
    let mut l = LinkLayer::new(Config {
        address: CENTRAL,
        seed: 3,
        csa2: true,
        aes: Some(hermes_crypto::aes::encrypt_block),
        max_conn: MAX_CONN,
    });
    for _ in 0..100 {
        assert!(valid_access_address(l.access_address()));
    }
}

#[test]
fn instants_wrap() {
    assert!(!instant_passed(10, 4));
    assert!(instant_passed(4, 10));
    assert!(instant_passed(7, 7));
    assert!(!instant_passed(2, 0xfffe), "across the counter's wrap");
}

#[test]
fn bad_parameters_are_refused() {
    let mut l = LinkLayer::new(Config {
        address: CENTRAL,
        seed: 3,
        csa2: true,
        aes: Some(hermes_crypto::aes::encrypt_block),
        max_conn: MAX_CONN,
    });
    assert_eq!(
        l.set_adv_params(AdvParams { channels: 0, ..ADV }),
        Err(error::INVALID_PARAMETERS)
    );
    assert_eq!(l.set_adv_data(&[0; 32]), Err(error::INVALID_PARAMETERS));
    let bad = ConnParams {
        interval: 24,
        latency: 0,
        timeout: 5,
    };
    assert_eq!(
        l.create_connection(PERIPHERAL, SCAN, bad, Instant(0)),
        Err(error::INVALID_PARAMETERS)
    );
    assert_eq!(l.disconnect(HANDLE, 0x13), Err(error::UNKNOWN_CONNECTION));
    l.set_advertising(true, Instant(0)).unwrap();
    assert_eq!(l.set_scanning(true, false, Instant(0)), Err(error::COMMAND_DISALLOWED));
}

#[test]
fn the_channel_map_changes_at_its_instant_and_not_an_event_before() {
    let mut sim = pair((false, false));
    connect(&mut sim);
    sim.run_for(100_000);
    let low = ChannelMap([0x0f, 0, 0, 0, 0]);
    sim.ll(1).set_host_channel_map(low).unwrap();
    sim.run_for(600_000);
    let aa = access_address_of(&sim);
    let ll = connect_ind(&sim);
    // The instant, from the LL_CHANNEL_MAP_IND as it went on air.
    let ind = sim
        .sent
        .iter()
        .find(|s| {
            s.from == 1 && s.access_address == aa && s.pdu[0] & 3 == 3 && s.pdu.get(2) == Some(&op::CHANNEL_MAP_IND)
        })
        .expect("an LL_CHANNEL_MAP_IND");
    let instant = u16::from_le_bytes([ind.pdu[8], ind.pdu[9]]);
    let seen = first_channels(&sim, 1, aa);
    assert!(seen.len() > usize::from(instant) + 5);
    let mut last = 0;
    let all = ChannelMap(ll.channel_map);
    let expected: Vec<u8> = (0..seen.len())
        .map(|n| chsel::csa1(&mut last, ll.hop, if n < usize::from(instant) { &all } else { &low }))
        .collect();
    assert_eq!(seen, expected, "the instant is event {}", instant);
}

#[test]
fn a_scannable_advertiser_answers_scans_but_takes_no_connection() {
    let mut sim = pair((true, true));
    advertise(&mut sim, AdvType::AdvScanInd);
    sim.ll(1).set_scan_params(SCAN).unwrap();
    let now = sim.now;
    sim.ll(1).set_scanning(true, true, now).unwrap();
    sim.run_for(300_000);
    let kinds: Vec<u8> = events(&mut sim, 1)
        .into_iter()
        .filter_map(|e| {
            if let LlEvent::AdvReport { kind, .. } = e {
                Some(kind)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        kinds,
        vec![0x02, 0x04],
        "ADV_SCAN_IND's report, then its scan response's"
    );
    // An initiator only connects to what's connectable.
    sim.ll(1).set_scanning(false, false, now).unwrap();
    let now = sim.now;
    sim.ll(1).create_connection(PERIPHERAL, SCAN, PARAMS, now).unwrap();
    sim.run_for(500_000);
    assert!(sim.ll(0).connection(HANDLE).is_none() && sim.ll(1).connection(HANDLE).is_none());
    assert!(!sim.sent.iter().any(|s| s.pdu[0] & 0xf == 5), "no CONNECT_IND");
}

// Encryption, Vol 6 Part B 5.1.3 and Part E: §7.67.

const LTK: [u8; 16] = [
    0x4c, 0x68, 0x38, 0x41, 0x39, 0xf5, 0x74, 0xd8, 0x36, 0xbc, 0xf3, 0x4e, 0x9d, 0xfb, 0x01, 0xbf,
];
const RAND: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
const EDIV: u16 = 0x2474;

/// The central asks to encrypt with `master_ltk`, and the peripheral's host answers with `slave_ltk`: returns each
/// end's events after.
fn encrypt(sim: &mut Sim, master_ltk: [u8; 16], slave_ltk: Option<[u8; 16]>) -> (Vec<LlEvent>, Vec<LlEvent>) {
    sim.ll(1).start_encryption(HANDLE, RAND, EDIV, master_ltk).unwrap();
    let until = sim.now.add(1_000_000);
    assert!(sim.run_until(until, |s| s.ll(0).has_news()));
    let asked = events(sim, 0);
    assert_eq!(
        asked,
        vec![LlEvent::LtkRequest {
            handle: HANDLE,
            rand: RAND,
            ediv: EDIV
        }]
    );
    sim.ll(0).ltk_reply(HANDLE, slave_ltk).unwrap();
    sim.run_for(500_000);
    (events(sim, 0), events(sim, 1))
}

const STARTED: LlEvent = LlEvent::EncryptionChanged {
    handle: HANDLE,
    status: 0,
    enabled: true,
    refreshed: false,
};

/// What went on air, as a reader of it with the LTK sees it: its own session, from the LL_ENC_REQ and LL_ENC_RSP it
/// saw, and each end's counter its own count of what's new from that end, the same SN again being a
/// retransmission, and the next of `ltks` for each LL_ENC_RSP. Each non-empty data PDU, as (sender, LLID, payload), decrypted from when each end encrypts:
/// the master from the slave's LL_START_ENC_REQ, the slave from the master's next PDU. Panics on a MIC that's wrong.
fn decrypt_air(sim: &Sim, aa: u32, ltks: &[[u8; 16]]) -> Vec<(usize, u8, Vec<u8>)> {
    let mut session = None;
    let mut keys = ltks.iter();
    let (mut skd_m, mut iv_m) = ([0u8; 8], [0u8; 4]);
    let mut out = Vec::new();
    let mut on = [false; 2];
    let mut counters = [0u64; 2];
    let mut last_sn = [None; 2];
    for s in sim.sent.iter().filter(|s| s.access_address == aa) {
        let (first, len) = (s.pdu[0], usize::from(s.pdu[1]));
        let payload = &s.pdu[2..2 + len];
        let sender = s.from;
        let sn = first >> 3 & 1;
        let new = last_sn[sender] != Some(sn);
        last_sn[sender] = Some(sn);
        if len == 0 || !new {
            continue;
        }
        if on[sender] {
            let mut plain = payload[..len - 4].to_vec();
            let ok = session.as_ref().is_some_and(|s: &Session| {
                s.open(counters[sender], sender == 1, first, &mut plain, &payload[len - 4..])
            });
            assert!(
                ok,
                "{} sent a PDU whose MIC is wrong, counter {}",
                sender, counters[sender]
            );
            counters[sender] += 1;
            if sender == 1 {
                on[0] = true;
            }
            // The slave's LL_PAUSE_ENC_RSP, encrypted: the rest of the pause is in the clear.
            if sender == 0 && first & 3 == 3 && plain == [op::PAUSE_ENC_RSP] {
                on = [false, false];
            }
            out.push((sender, first & 3, plain));
            continue;
        }
        if first & 3 == 3 {
            match payload[0] {
                op::ENC_REQ => {
                    skd_m.copy_from_slice(&payload[11..19]);
                    iv_m.copy_from_slice(&payload[19..23]);
                }
                op::ENC_RSP => {
                    let skd_s: [u8; 8] = payload[1..9].try_into().unwrap();
                    let iv_s: [u8; 4] = payload[9..13].try_into().unwrap();
                    session = Some(Session::new(
                        hermes_crypto::aes::encrypt_block,
                        keys.next().expect("an LTK for each LL_ENC_RSP"),
                        &skd_m,
                        &skd_s,
                        &iv_m,
                        &iv_s,
                    ));
                    counters = [0, 0];
                }
                // The slave's, in the clear: from here the master's are encrypted.
                op::START_ENC_REQ => on[1] = true,
                _ => {}
            }
        }
        out.push((sender, first & 3, payload.to_vec()));
    }
    out
}

#[test]
fn encryption_starts_and_everything_after_is_encrypted_both_ways() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let aa = connect_ind(&sim).access_address;
    let (slave, master) = encrypt(&mut sim, LTK, Some(LTK));
    assert_eq!(slave, vec![STARTED]);
    assert_eq!(master, vec![STARTED]);
    assert!(sim.ll(0).connection(HANDLE).unwrap().encrypted && sim.ll(1).connection(HANDLE).unwrap().encrypted);
    for i in 0..5u8 {
        sim.ll(0).send(HANDLE, Llid::Start, &[i; 27]).unwrap();
        sim.ll(1).send(HANDLE, Llid::Start, &[0x80 | i; 3]).unwrap();
    }
    sim.run_for(500_000);
    assert_eq!(data_of(&mut sim, 1), (0..5u8).map(|i| vec![i; 27]).collect::<Vec<_>>());
    assert_eq!(
        data_of(&mut sim, 0),
        (0..5u8).map(|i| vec![0x80 | i; 3]).collect::<Vec<_>>()
    );
    // The procedure in the clear, then the two LL_START_ENC_RSPs and the data, encrypted.
    let air = decrypt_air(&sim, aa, &[LTK]);
    let control: Vec<(usize, u8)> = air.iter().filter(|p| p.1 == 3).map(|p| (p.0, p.2[0])).collect();
    assert_eq!(
        control,
        vec![
            (1, op::ENC_REQ),
            (0, op::ENC_RSP),
            (0, op::START_ENC_REQ),
            (1, op::START_ENC_RSP),
            (0, op::START_ENC_RSP)
        ]
    );
    let data: Vec<&(usize, u8, Vec<u8>)> = air.iter().filter(|p| p.1 == 2).collect();
    assert_eq!(data.len(), 10);
    assert!(data.iter().all(|p| p.2 == vec![p.2[0]; p.2.len()]));
}

#[test]
fn encrypted_data_survives_loss_and_retransmission() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let aa = connect_ind(&sim).access_address;
    let mut rng = Rng::new(5);
    sim.fate = Box::new(move |_, _, pdu| {
        if pdu.len() > 40 {
            return Fate::Deliver;
        }
        match rng.below(10) {
            0 | 1 => Fate::Lose,
            2 => Fate::Corrupt,
            _ => Fate::Deliver,
        }
    });
    sim.ll(1).start_encryption(HANDLE, RAND, EDIV, LTK).unwrap();
    let until = sim.now.add(3_000_000);
    assert!(sim.run_until(until, |s| s.ll(0).has_news()));
    events(&mut sim, 0);
    sim.ll(0).ltk_reply(HANDLE, Some(LTK)).unwrap();
    let until = sim.now.add(3_000_000);
    assert!(sim.run_until(until, |s| {
        s.ll(1).connection(HANDLE).is_some_and(|c| c.encrypted)
            && s.ll(0).connection(HANDLE).is_some_and(|c| c.encrypted)
    }));
    let mut expected = Vec::new();
    let mut got = Vec::new();
    for i in 0..30u8 {
        let payload = [i; 9];
        let mut tries = 0;
        while sim.ll(1).send(HANDLE, Llid::Start, &payload).is_err() {
            assert!(
                sim.ll(1).connection(HANDLE).is_some(),
                "the connection was lost at {}",
                i
            );
            tries += 1;
            assert!(tries < 100, "nothing acknowledged for 3 s");
            sim.run_for(30_000);
            got.extend(data_of(&mut sim, 0));
        }
        expected.push(payload.to_vec());
    }
    sim.run_for(2_000_000);
    got.extend(data_of(&mut sim, 0));
    assert_eq!(got, expected);
    assert!(sim.ll(0).connection(HANDLE).is_some());
    // Each retransmission went as it first did, under the counter it first had.
    let decrypted = decrypt_air(&sim, aa, &[LTK]);
    assert_eq!(decrypted.iter().filter(|p| p.1 == 2).count(), 30);
}

#[test]
fn a_host_with_no_key_is_refused() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let (slave, master) = encrypt(&mut sim, LTK, None);
    assert_eq!(slave, vec![]);
    assert_eq!(
        master,
        vec![LlEvent::EncryptionChanged {
            handle: HANDLE,
            status: error::PIN_OR_KEY_MISSING,
            enabled: false,
            refreshed: false
        }]
    );
    // Data goes again, in the clear.
    sim.ll(1).send(HANDLE, Llid::Start, b"clear").unwrap();
    sim.run_for(200_000);
    assert_eq!(data_of(&mut sim, 0), vec![b"clear".to_vec()]);
}

#[test]
fn different_keys_end_in_a_mic_failure() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let mut other = LTK;
    other[0] ^= 1;
    let (slave, _) = encrypt(&mut sim, LTK, Some(other));
    assert_eq!(
        slave,
        vec![LlEvent::Disconnected {
            handle: HANDLE,
            reason: error::MIC_FAILURE
        }]
    );
    assert!(sim.ll(0).connection(HANDLE).is_none());
}

#[test]
fn data_is_held_while_encryption_starts() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let aa = connect_ind(&sim).access_address;
    sim.ll(1).start_encryption(HANDLE, RAND, EDIV, LTK).unwrap();
    // Asked for after LL_ENC_REQ: it waits for encryption, and goes encrypted.
    sim.ll(1).send(HANDLE, Llid::Start, b"later").unwrap();
    let until = sim.now.add(1_000_000);
    assert!(sim.run_until(until, |s| s.ll(0).has_news()));
    // The slave's host takes its time, and its own data waits too.
    sim.ll(0).send(HANDLE, Llid::Start, b"slave").unwrap();
    sim.run_for(100_000);
    assert!(data_of(&mut sim, 0).is_empty() && data_of(&mut sim, 1).is_empty());
    events(&mut sim, 0);
    sim.ll(0).ltk_reply(HANDLE, Some(LTK)).unwrap();
    sim.run_for(300_000);
    assert_eq!(data_of(&mut sim, 0), vec![b"later".to_vec()]);
    assert_eq!(data_of(&mut sim, 1), vec![b"slave".to_vec()]);
    let air = decrypt_air(&sim, aa, &[LTK]);
    let order: Vec<(usize, u8)> = air.iter().map(|p| (p.0, p.1)).collect();
    let last_control = order.iter().rposition(|p| p.1 == 3).unwrap();
    let first_data = order.iter().position(|p| p.1 == 2).unwrap();
    assert!(first_data > last_control, "{:?}", order);
}

#[test]
fn pausing_starts_again_with_a_new_key() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let aa = connect_ind(&sim).access_address;
    encrypt(&mut sim, LTK, Some(LTK));
    let mut second = LTK;
    second[15] = 0x55;
    let (slave, master) = encrypt(&mut sim, second, Some(second));
    let refreshed = LlEvent::EncryptionChanged {
        handle: HANDLE,
        status: 0,
        enabled: true,
        refreshed: true,
    };
    assert_eq!((slave, master), (vec![refreshed], vec![refreshed]));
    sim.ll(1).send(HANDLE, Llid::Start, b"new key").unwrap();
    sim.run_for(200_000);
    assert_eq!(data_of(&mut sim, 0), vec![b"new key".to_vec()]);
    // On air: LL_PAUSE_ENC_REQ and the slave's LL_PAUSE_ENC_RSP under the first key, the master's in the clear,
    // then LL_ENC_REQ in the clear, and the rest under the second key.
    let pdus: Vec<(usize, Vec<u8>)> = sim
        .sent
        .iter()
        .filter(|s| s.access_address == aa && s.pdu[1] > 0)
        .map(|s| (s.from, s.pdu[2..2 + usize::from(s.pdu[1])].to_vec()))
        .collect();
    let clear_pause = pdus
        .iter()
        .position(|p| p.0 == 1 && p.1 == [op::PAUSE_ENC_RSP])
        .unwrap();
    assert_eq!(
        pdus[clear_pause - 1].1.len(),
        5,
        "the slave's LL_PAUSE_ENC_RSP, encrypted"
    );
    let next_master = pdus[clear_pause + 1..]
        .iter()
        .find(|p| p.0 == 1 && p.1 != [op::PAUSE_ENC_RSP])
        .unwrap();
    assert_eq!(next_master.1[0], op::ENC_REQ, "then LL_ENC_REQ, in the clear");
    let air = decrypt_air(&sim, aa, &[LTK, second]);
    assert_eq!(air.last().map(|p| p.2.clone()), Some(b"new key".to_vec()));
}

/// Encrypted, then a forger changes what the central sends next with data in it: the peripheral ends the
/// connection with a MIC failure, and takes nothing.
fn forged(change: impl FnMut(&mut Vec<u8>) + 'static) {
    let mut sim = pair((true, true));
    connect(&mut sim);
    encrypt(&mut sim, LTK, Some(LTK));
    sim.ll(1).send(HANDLE, Llid::Start, b"first").unwrap();
    sim.run_for(100_000);
    assert_eq!(data_of(&mut sim, 0), vec![b"first".to_vec()]);
    let mut change = change;
    sim.tamper = Some(Box::new(move |from, _, pdu| {
        if from == 1 && pdu[1] > 0 {
            change(pdu);
        }
    }));
    sim.ll(1).send(HANDLE, Llid::Start, b"second").unwrap();
    sim.run_for(100_000);
    assert!(data_of(&mut sim, 0).is_empty());
    assert_eq!(
        events(&mut sim, 0),
        vec![LlEvent::Disconnected {
            handle: HANDLE,
            reason: error::MIC_FAILURE
        }]
    );
}

#[test]
fn a_wrong_mic_ends_the_connection() {
    forged(|pdu| {
        let last = pdu.len() - 1;
        pdu[last] ^= 0x01;
    });
}

#[test]
fn a_replayed_pdu_ends_the_connection() {
    // What the central sent before, "first" under the counter it had then, sent again as if it were new: its MIC is
    // right for that counter, and wrong for the one now.
    let mut sim = pair((true, true));
    connect(&mut sim);
    encrypt(&mut sim, LTK, Some(LTK));
    let replay = std::rc::Rc::new(std::cell::RefCell::new(None::<Vec<u8>>));
    let seen = replay.clone();
    sim.tamper = Some(Box::new(move |from, _, pdu| {
        if from != 1 || pdu[1] == 0 {
            return;
        }
        let mut r = seen.borrow_mut();
        match &*r {
            None => *r = Some(pdu.clone()),
            Some(old) => {
                // Its SN and NESN as now, so that it's taken as new: only the payload and MIC are old.
                let mut p = old.clone();
                p[0] = (p[0] & !0x0c) | (pdu[0] & 0x0c);
                *pdu = p;
            }
        }
    }));
    sim.ll(1).send(HANDLE, Llid::Start, b"first").unwrap();
    sim.run_for(100_000);
    assert_eq!(data_of(&mut sim, 0), vec![b"first".to_vec()]);
    sim.ll(1).send(HANDLE, Llid::Start, b"other").unwrap();
    sim.run_for(100_000);
    assert!(data_of(&mut sim, 0).is_empty(), "the replay isn't taken");
    assert_eq!(
        events(&mut sim, 0),
        vec![LlEvent::Disconnected {
            handle: HANDLE,
            reason: error::MIC_FAILURE
        }]
    );
}

#[test]
fn a_pdu_in_the_clear_after_encryption_ends_the_connection() {
    forged(|pdu| {
        // The same data, unencrypted, as a peer that never started would send it.
        let header = pdu[0];
        *pdu = vec![header, 6, b's', b'e', b'c', b'o', b'n', b'd'];
    });
}

#[test]
fn a_short_pdu_after_encryption_ends_the_connection() {
    forged(|pdu| {
        let header = pdu[0];
        *pdu = vec![header, 3, 1, 2, 3];
    });
}

#[test]
fn without_aes_encryption_is_unknown() {
    let mut sim = Sim::new(vec![
        Box::new(LinkLayer::new(Config {
            address: PERIPHERAL,
            seed: 7,
            csa2: true,
            aes: None,
            max_conn: MAX_CONN,
        })),
        ll(CENTRAL, 11, true),
    ]);
    connect(&mut sim);
    assert_eq!(sim.ll(0).features() & pdu::feature::LE_ENCRYPTION, 0);
    sim.ll(1).start_encryption(HANDLE, RAND, EDIV, LTK).unwrap();
    sim.run_for(200_000);
    assert_eq!(
        events(&mut sim, 1),
        vec![LlEvent::EncryptionChanged {
            handle: HANDLE,
            status: error::UNSUPPORTED_REMOTE_FEATURE,
            enabled: false,
            refreshed: false
        }]
    );
    assert!(events(&mut sim, 0).is_empty());
}

// Several connections at once: §7.67.

const SECOND: Address = Address::new([4, 4, 4, 4, 4, 0xc4], true);

fn ll_max(address: Address, seed: u32, max_conn: usize) -> Box<dyn Station> {
    Box::new(LinkLayer::new(Config {
        address,
        seed,
        csa2: true,
        aes: Some(hermes_crypto::aes::encrypt_block),
        max_conn,
    }))
}

/// Node `adv` advertises, and node `init` connects to it: the handle each has for it.
fn connect_nodes(sim: &mut Sim, adv: usize, init: usize, params: ConnParams) -> (u16, u16) {
    let now = sim.now;
    let address = sim.ll(adv).address();
    {
        let p = sim.ll(adv);
        p.set_adv_params(ADV).unwrap();
        p.set_adv_data(&[2, 1, 6]).unwrap();
        p.set_advertising(true, now).unwrap();
    }
    sim.ll(init).create_connection(address, SCAN, params, now).unwrap();
    let mut handles = (None, None);
    let until = sim.now.add(3_000_000);
    let done = sim.run_until(until, |s| {
        for (node, slot) in [(adv, 0), (init, 1)] {
            while let Some(e) = s.ll(node).take_event() {
                if let LlEvent::Connected { handle, .. } = e {
                    if slot == 0 {
                        handles.0 = Some(handle);
                    } else {
                        handles.1 = Some(handle);
                    }
                }
            }
        }
        handles.0.is_some() && handles.1.is_some()
    });
    assert!(done, "never connected {} to {}", init, adv);
    (handles.0.unwrap(), handles.1.unwrap())
}

/// No two packets at once that node 1, which holds two connections, sends or should hear: those of every connection,
/// all of which are its, and whatever it sends to advertisers. One radio can't, and an event that would have is put
/// off or skipped.
fn nothing_overlaps(sim: &Sim) {
    let mut on_air: Vec<(u32, u32, u32)> = sim
        .sent
        .iter()
        .filter(|s| s.access_address != pdu::ADV_ACCESS_ADDRESS || s.from == 1)
        .map(|s| (s.at.0, s.at.0 + airtime(s.pdu.len() - 2), s.access_address))
        .collect();
    on_air.sort();
    for w in on_air.windows(2) {
        assert!(
            w[1].0 >= w[0].1,
            "{:x} at {} overlaps {:x} ending at {}",
            w[1].2,
            w[1].0,
            w[0].2,
            w[0].1
        );
    }
}

/// Each of `pairs`, (sender, its handle, receiver, its handle), carries `n` PDUs; returns what each receiver had.
fn exchange(sim: &mut Sim, pairs: &[(usize, u16, usize, u16)], n: u8) {
    for i in 0..n {
        for &(from, handle, _, _) in pairs {
            let mut tries = 0;
            while sim.ll(from).send(handle, Llid::Start, &[from as u8, i]).is_err() {
                tries += 1;
                assert!(tries < 100, "{} can't send on {}", from, handle);
                sim.run_for(30_000);
                for &(_, _, to, _) in pairs {
                    sim.ll(to).take_rx();
                }
            }
        }
        sim.run_for(30_000);
    }
}

#[test]
fn a_central_holds_two_peripherals_and_both_carry_data() {
    let mut sim = Sim::new(vec![
        ll_max(PERIPHERAL, 7, 1),
        ll_max(CENTRAL, 11, 2),
        ll_max(SECOND, 13, 1),
    ]);
    let (p1, c1) = connect_nodes(&mut sim, 0, 1, PARAMS);
    let (p2, c2) = connect_nodes(&mut sim, 2, 1, PARAMS);
    assert_ne!(c1, c2);
    assert_eq!(sim.ll(1).handles().count(), 2);
    // Their anchors apart, as the central chose the second's.
    let (a, b) = (sim.ll(1).conns[0].unwrap().anchor, sim.ll(1).conns[1].unwrap().anchor);
    let phase = b.since(a).rem_euclid(30_000);
    assert!(
        (10_000..=20_000).contains(&phase),
        "anchors {} µs apart in an interval",
        phase
    );
    let mut got = [Vec::new(), Vec::new(), Vec::new()];
    for round in 0..20u8 {
        for (from, handle) in [(1, c1), (1, c2), (0, p1), (2, p2)] {
            sim.ll(from)
                .send(handle, Llid::Start, &[from as u8, handle as u8, round])
                .unwrap();
        }
        sim.run_for(60_000);
        for (node, store) in got.iter_mut().enumerate() {
            while let Some(p) = sim.ll(node).take_rx() {
                store.push((p.handle, p.payload().to_vec()));
            }
        }
    }
    sim.run_for(200_000);
    for (node, store) in got.iter_mut().enumerate() {
        while let Some(p) = sim.ll(node).take_rx() {
            store.push((p.handle, p.payload().to_vec()));
        }
    }
    let rounds = |from: u8, handle: u16, on: u16| {
        (0..20u8)
            .map(move |r| (on, vec![from, handle as u8, r]))
            .collect::<Vec<_>>()
    };
    assert_eq!(got[0], rounds(1, c1, p1));
    assert_eq!(got[2], rounds(1, c2, p2));
    let mut central = got[1].clone();
    central.sort();
    let mut want = [rounds(0, p1, c1), rounds(2, p2, c2)].concat();
    want.sort();
    assert_eq!(central, want);
    nothing_overlaps(&sim);
    for node in [0, 2] {
        assert!(sim.ll(node).handles().count() == 1, "node {} lost its connection", node);
    }
}

#[test]
fn a_peripheral_is_a_central_too() {
    // Node 1 is node 0's peripheral and node 2's central at once; node 0's interval isn't node 2's.
    let mut sim = Sim::new(vec![
        ll_max(CENTRAL, 11, 1),
        ll_max(PERIPHERAL, 7, 2),
        ll_max(SECOND, 13, 1),
    ]);
    let slower = ConnParams {
        interval: 40,
        latency: 0,
        timeout: 200,
    };
    let (as_slave, c) = connect_nodes(&mut sim, 1, 0, slower);
    let (p, as_master) = connect_nodes(&mut sim, 2, 1, PARAMS);
    let l = sim.ll(1);
    let roles: Vec<Role> = l.handles().map(|h| l.connection(h).unwrap().role).collect();
    assert_eq!(roles, vec![Role::Slave, Role::Master]);
    exchange(
        &mut sim,
        &[
            (0, c, 1, as_slave),
            (1, as_slave, 0, c),
            (1, as_master, 2, p),
            (2, p, 1, as_master),
        ],
        30,
    );
    sim.run_for(2_000_000);
    nothing_overlaps(&sim);
    for node in 0..3 {
        assert!(sim.ll(node).handles().count() >= 1, "node {} lost a connection", node);
    }
    assert_eq!(sim.ll(1).handles().count(), 2);
}

#[test]
fn no_more_connections_than_room_for() {
    let mut sim = Sim::new(vec![
        ll_max(PERIPHERAL, 7, 1),
        ll_max(CENTRAL, 11, 1),
        ll_max(SECOND, 13, 1),
    ]);
    connect_nodes(&mut sim, 0, 1, PARAMS);
    let now = sim.now;
    assert_eq!(
        sim.ll(1).create_connection(SECOND, SCAN, PARAMS, now),
        Err(error::CONNECTION_LIMIT_EXCEEDED)
    );
    // Nor does a peripheral with no room advertise to be connected to, though it may advertise otherwise.
    sim.ll(0).set_adv_params(ADV).unwrap();
    assert_eq!(
        sim.ll(0).set_advertising(true, now),
        Err(error::CONNECTION_LIMIT_EXCEEDED)
    );
    sim.ll(0)
        .set_adv_params(AdvParams {
            kind: AdvType::AdvNonconnInd,
            ..ADV
        })
        .unwrap();
    assert_eq!(sim.ll(0).set_advertising(true, now), Ok(()));
    assert_eq!(sim.ll(1).send(2, Llid::Start, b"x"), Err(error::UNKNOWN_CONNECTION));
}

/// Three link layers: 0 scans and advertises beside it, as a mesh node does; 1 only scans; 2 only advertises.
fn mesh_trio() -> Sim {
    let mut sim = Sim::new(vec![
        ll(PERIPHERAL, 7, true),
        ll(CENTRAL, 11, true),
        ll(Address::new([5, 5, 5, 5, 5, 0xc5], true), 13, true),
    ]);
    let now = sim.now;
    let passive = ScanParams {
        active: false,
        interval_us: 10_000,
        window_us: 10_000,
    };
    // Node 0's windows a second long, so that nothing but its advertising wakes it within one.
    let long = ScanParams {
        interval_us: 1_000_000,
        window_us: 1_000_000,
        ..passive
    };
    for (i, params) in [(0, long), (1, passive)] {
        sim.ll(i).set_scan_params(params).unwrap();
        sim.ll(i).set_scanning(true, false, now).unwrap();
    }
    let nonconn = AdvParams {
        interval_us: 20_000,
        kind: AdvType::AdvNonconnInd,
        channels: 7,
    };
    sim.ll(0).set_adv_params(nonconn).unwrap();
    sim.ll(0).set_adv_data(&[3, 0x2a, 0xaa, 0xbb]).unwrap();
    sim.ll(2)
        .set_adv_params(AdvParams {
            interval_us: 50_000,
            ..nonconn
        })
        .unwrap();
    sim.ll(2).set_adv_data(&[3, 0x2a, 0xcc, 0xdd]).unwrap();
    sim.ll(2).set_advertising(true, now).unwrap();
    sim
}

/// Runs for `us`, taking events as they come, as the link layer's queue holds 16: how many reports each of nodes 0
/// and 1 had of the other two's data.
fn run_counting(sim: &mut Sim, us: u32) -> (usize, usize) {
    let mut heard = (0, 0);
    for _ in 0..us / 50_000 {
        sim.run_for(50_000);
        let count = |sim: &mut Sim, node: usize, data: &[u8]| {
            events(sim, node)
                .iter()
                .filter(|e| matches!(e, LlEvent::AdvReport { data: d, .. } if d.as_slice() == data))
                .count()
        };
        heard.0 += count(sim, 0, &[3, 0x2a, 0xcc, 0xdd]);
        heard.1 += count(sim, 1, &[3, 0x2a, 0xaa, 0xbb]);
    }
    heard
}

/// Node 0's advertising events since `from`: each one's channels in order.
fn events_sent(sim: &Sim, from: usize) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    for s in sim.sent.iter().skip(from).filter(|s| s.from == 0) {
        if s.channel == 37 || out.is_empty() {
            out.push(Vec::new());
        }
        out.last_mut().unwrap().push(s.channel);
    }
    out
}

#[test]
fn non_connectable_advertising_goes_on_beside_scanning() {
    let mut sim = mesh_trio();
    let now = sim.now;
    sim.ll(0).set_advertising(true, now).unwrap();
    assert!(sim.ll(0).is_advertising() && sim.ll(0).is_scanning());
    let (heard, was_heard) = run_counting(&mut sim, 1_000_000);
    // Every 20 ms and up to 10 more, each event on all three channels, 37 first.
    let sent = events_sent(&sim, 0);
    assert!((30..=50).contains(&sent.len()), "{} events", sent.len());
    assert!(sent.iter().all(|e| *e == vec![37, 38, 39]), "{sent:?}");
    // Heard by a scanner once an event, on the channel it's on, and hearing the advertiser between its own events:
    // 20 events a second, on the channel it's on unless it's sending.
    assert!(was_heard >= sent.len() - 2, "{was_heard} of {}", sent.len());
    assert!(heard >= 15, "{heard}");
    // Advertising off, scanning goes on.
    let now = sim.now;
    sim.ll(0).set_advertising(false, now).unwrap();
    let mark = sim.sent.len();
    let (heard, _) = run_counting(&mut sim, 300_000);
    assert!(events_sent(&sim, mark).is_empty());
    assert!(heard >= 3);
}

#[test]
fn scanning_stopped_or_started_leaves_non_connectable_advertising_going() {
    let mut sim = mesh_trio();
    let now = sim.now;
    sim.ll(0).set_advertising(true, now).unwrap();
    sim.run_for(100_000);
    let now = sim.now;
    sim.ll(0).set_scanning(false, false, now).unwrap();
    assert!(sim.ll(0).is_advertising() && !sim.ll(0).is_scanning());
    // What was heard before.
    let _ = events(&mut sim, 0);
    let mark = sim.sent.len();
    let (heard, _) = run_counting(&mut sim, 300_000);
    assert!(events_sent(&sim, mark).len() >= 10);
    assert_eq!(heard, 0);
    // And back.
    let now = sim.now;
    sim.ll(0).set_scanning(true, false, now).unwrap();
    assert!(sim.ll(0).is_advertising() && sim.ll(0).is_scanning());
    let mark = sim.sent.len();
    let (heard, _) = run_counting(&mut sim, 500_000);
    assert!(events_sent(&sim, mark).len() >= 15);
    assert!(heard >= 5);
}

#[test]
fn connectable_advertising_isnt_taken_while_scanning() {
    let mut sim = mesh_trio();
    let now = sim.now;
    sim.ll(0).set_adv_params(ADV).unwrap();
    assert_eq!(sim.ll(0).set_advertising(true, now), Err(error::COMMAND_DISALLOWED));
    assert!(!sim.ll(0).is_advertising());
}
