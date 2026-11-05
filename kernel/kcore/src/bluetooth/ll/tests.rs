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
    Box::new(LinkLayer::new(Config { address, seed, csa2 }))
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
    assert!(sim.run_until(until, |s| s.ll(0).connection().is_some()
        && s.ll(1).connection().is_some()));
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
        sim.ll(0).send(Llid::Start, &[i; 20]).unwrap();
        sim.ll(1).send(Llid::Start, &[0x80 | i; 3]).unwrap();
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
                if let LlEvent::Completed { count } = e {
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
    let info = sim.ll(1).connection().unwrap();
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
        while sim.ll(1).send(Llid::Start, &payload).is_err() {
            assert!(sim.ll(1).connection().is_some(), "the connection was lost at {}", i);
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
    assert!(sim.ll(0).connection().is_some(), "a third lost isn't a lost connection");
    assert!(sim.ll(0).crc_errors > 0);
}

#[test]
fn a_full_receiver_doesnt_acknowledge_so_nothing_is_dropped() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let mut sent = 0u8;
    // The peripheral's host takes nothing for a while: the central's PDUs wait, unacknowledged.
    while sent < 20 {
        if sim.ll(1).send(Llid::Start, &[sent]).is_ok() {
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
    assert!(sim.run_until(until, |s| s.ll(0).connection().is_none()));
    let took = sim.now.since(silent);
    // The timeout's 1 s, counted from the last packet heard.
    assert!((950_000..1_100_000).contains(&took), "{} us", took);
    assert_eq!(
        events(&mut sim, 0).last(),
        Some(&LlEvent::Disconnected {
            reason: error::CONNECTION_TIMEOUT
        })
    );
    sim.run_for(1_100_000);
    assert_eq!(
        events(&mut sim, 1).last(),
        Some(&LlEvent::Disconnected {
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
    assert!(sim.run_until(until, |s| s.ll(1).connection().is_some()));
    sim.nodes[1].deaf = true;
    sim.run_for(500_000);
    let e = events(&mut sim, 0);
    assert_eq!(
        e.last(),
        Some(&LlEvent::Disconnected {
            reason: error::FAILED_TO_BE_ESTABLISHED
        })
    );
    assert_eq!(
        events(&mut sim, 1).last(),
        Some(&LlEvent::Disconnected {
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
    assert!(sim.ll(0).connection().unwrap().csa2);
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
        assert!(!sim.ll(0).connection().unwrap().csa2);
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
    sim.ll(1).update_connection(new).unwrap();
    assert_eq!(
        sim.ll(1).update_connection(new),
        Err(error::DIFFERENT_TRANSACTION_COLLISION)
    );
    sim.run_for(600_000);
    assert_eq!(events(&mut sim, 1), vec![LlEvent::ConnUpdated { params: new }]);
    assert_eq!(events(&mut sim, 0), vec![LlEvent::ConnUpdated { params: new }]);
    assert_eq!(sim.ll(0).connection().unwrap().params, new);
    // And it goes on, 50 ms apart now.
    sim.sent.clear();
    sim.ll(0).send(Llid::Start, b"after").unwrap();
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
    assert_eq!(sim.ll(0).connection().unwrap().channel_map, low);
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
    sim.ll(1).disconnect(error::REMOTE_USER_TERMINATED).unwrap();
    sim.run_for(200_000);
    assert_eq!(
        events(&mut sim, 1).last(),
        Some(&LlEvent::Disconnected {
            reason: error::LOCAL_HOST_TERMINATED
        })
    );
    assert_eq!(
        events(&mut sim, 0).last(),
        Some(&LlEvent::Disconnected {
            reason: error::REMOTE_USER_TERMINATED
        })
    );
    assert!(sim.ll(0).connection().is_none() && sim.ll(1).connection().is_none());
}

#[test]
fn control_procedures_are_answered() {
    let mut sim = pair((true, true));
    connect(&mut sim);
    let mut feature_req = vec![op::FEATURE_REQ];
    feature_req.extend_from_slice(&0u64.to_le_bytes());
    sim.ll(1).queue_control(&feature_req);
    sim.ll(1)
        .queue_control(&[op::VERSION_IND, 0x0b, 0xf1, 0x05, 0xff, 0xff]);
    sim.ll(1)
        .queue_control(&[op::LENGTH_REQ, 251, 0, 0x48, 0x08, 251, 0, 0x48, 0x08]);
    sim.ll(1).queue_control(&[op::PING_REQ]);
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
    let counter = sim.ll(1).connection().unwrap().counter;
    let mut update = vec![op::CONNECTION_UPDATE_IND, 1, 0, 0, 40, 0, 0, 0, 200, 0];
    update.extend_from_slice(&counter.wrapping_sub(3).to_le_bytes());
    sim.ll(1).queue_control(&update);
    sim.run_for(100_000);
    assert_eq!(
        events(&mut sim, 0).last(),
        Some(&LlEvent::Disconnected {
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
    assert_eq!(l.disconnect(0x13), Err(error::UNKNOWN_CONNECTION));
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
    assert!(sim.ll(0).connection().is_none() && sim.ll(1).connection().is_none());
    assert!(!sim.sent.iter().any(|s| s.pdu[0] & 0xf == 5), "no CONNECT_IND");
}
