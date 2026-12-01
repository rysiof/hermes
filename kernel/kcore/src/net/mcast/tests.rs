//! Membership's timers and messages, against what RFC 3376 and RFC 3810 say a host does.

use super::*;
use std::vec;
use std::vec::Vec;

const SETTINGS: Settings = Settings {
    igmp: true,
    igmp_v3: true,
    igmp_robustness: 2,
    mld: true,
    mld_v1: true,
    mld_robustness: 2,
};
const G1: Ipv4Addr = Ipv4Addr::new(239, 1, 2, 3);
const G2: Ipv4Addr = Ipv4Addr::new(239, 1, 2, 4);
const H1: Ipv6Addr = Ipv6Addr::new(0xff15, 0, 0, 0, 0, 0, 0, 0x1234);
const ROUTER: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);

type Groups = Memberships<4>;

/// Everything due by `now`, as (destination, message).
fn drain(groups: &mut Groups, now: u64, settings: &Settings, extra: &[Ipv6Addr]) -> Vec<(IpAddr, Vec<u8>)> {
    let mut out = Vec::new();
    let mut buffer = [0u8; 1500];
    let mut random = 7u64;
    while let Some(message) = groups.next(now, random, settings, extra, &mut buffer) {
        out.push((message.dst, buffer[..message.length].to_vec()));
        random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
        assert!(out.len() < 64, "it never stops");
    }
    out
}

/// Runs the clock from `from` to `to` a millisecond at a time, and says what went when.
fn run(groups: &mut Groups, from: u64, to: u64, settings: &Settings) -> Vec<(u64, IpAddr, Vec<u8>)> {
    let mut sent = Vec::new();
    for now in from..=to {
        for (dst, message) in drain(groups, now, settings, &[]) {
            sent.push((now, dst, message));
        }
    }
    sent
}

/// (record type, groups) of an IGMPv3 report, which has to have a right checksum.
fn igmpv3_records(message: &[u8]) -> (u8, Vec<Ipv4Addr>) {
    assert_eq!(message[0], IGMPV3_REPORT);
    assert_eq!(checksum::of(message), 0, "IGMP checksum");
    let count = usize::from(u16::from_be_bytes([message[6], message[7]]));
    assert_eq!(message.len(), 8 + 8 * count);
    let mut kind = 0;
    let groups = (0..count)
        .map(|i| {
            let record = &message[8 + 8 * i..16 + 8 * i];
            assert_eq!(&record[1..4], &[0, 0, 0], "no aux data, no sources");
            kind = record[0];
            Ipv4Addr::new(record[4], record[5], record[6], record[7])
        })
        .collect();
    (kind, groups)
}

fn mldv2_records(message: &[u8]) -> (u8, Vec<Ipv6Addr>) {
    assert_eq!(message[0], MLDV2_REPORT);
    let count = usize::from(u16::from_be_bytes([message[6], message[7]]));
    assert_eq!(message.len(), 8 + 20 * count);
    let mut kind = 0;
    let groups = (0..count)
        .map(|i| {
            let record = &message[8 + 20 * i..28 + 20 * i];
            kind = record[0];
            Ipv6Addr::from(<[u8; 16]>::try_from(&record[4..20]).unwrap())
        })
        .collect();
    (kind, groups)
}

fn igmp_query(group: Ipv4Addr, code: u8, v3: bool) -> Vec<u8> {
    let mut message = vec![IGMP_QUERY, code, 0, 0];
    message.extend_from_slice(&group.octets());
    if v3 {
        message.extend_from_slice(&[2, 125, 0, 0]);
    }
    let sum = checksum::of(&message);
    message[2..4].copy_from_slice(&sum.to_be_bytes());
    message
}

fn mld_query(group: Ipv6Addr, code: u16, v2: bool) -> Vec<u8> {
    let mut message = vec![MLD_QUERY, 0, 0, 0];
    message.extend_from_slice(&code.to_be_bytes());
    message.extend_from_slice(&[0, 0]);
    message.extend_from_slice(&group.octets());
    if v2 {
        message.extend_from_slice(&[2, 125, 0, 0]);
    }
    message
}

#[test]
fn a_join_is_reported_robustness_times_within_the_unsolicited_interval_and_then_no_more() {
    let mut groups = Groups::new();
    assert_eq!(groups.join(IpAddr::V4(G1), 100, 2), Ok(true));
    assert!(groups.hears(IpAddr::V4(G1)));
    let sent = run(&mut groups, 100, 5000, &SETTINGS);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0].0, 100, "the first at once");
    assert!(
        sent[1].0 > 100 && sent[1].0 <= 1100,
        "the second within a second: {}",
        sent[1].0
    );
    for (_, dst, message) in &sent {
        assert_eq!(*dst, IpAddr::V4(IGMPV3_ROUTERS));
        assert_eq!(igmpv3_records(message), (CHANGE_TO_EXCLUDE, vec![G1]));
    }
    assert_eq!(groups.next_deadline(&SETTINGS), None);
}

#[test]
fn a_robustness_of_three_says_it_three_times() {
    let mut groups = Groups::new();
    groups.join(IpAddr::V4(G1), 0, 3).unwrap();
    assert_eq!(run(&mut groups, 0, 5000, &SETTINGS).len(), 3);
}

#[test]
fn a_leave_is_reported_and_frees_the_slot_once_told() {
    let mut groups = Groups::new();
    groups.join(IpAddr::V4(G1), 0, 2).unwrap();
    run(&mut groups, 0, 5000, &SETTINGS);
    assert_eq!(groups.leave(IpAddr::V4(G1), 6000, 2), Ok(true));
    assert!(!groups.hears(IpAddr::V4(G1)), "not heard from the moment it's left");
    let sent = run(&mut groups, 6000, 9000, &SETTINGS);
    assert_eq!(sent.len(), 2);
    for (_, _, message) in &sent {
        assert_eq!(igmpv3_records(message), (CHANGE_TO_INCLUDE, vec![G1]));
    }
    // All four slots are free again.
    for i in 0..4 {
        groups.join(IpAddr::V4(Ipv4Addr::new(239, 0, 0, i)), 9000, 2).unwrap();
    }
    assert_eq!(groups.join(IpAddr::V4(G2), 9000, 2), Err(GroupError::Full));
}

#[test]
fn users_are_counted_and_only_the_last_leave_tells() {
    let mut groups = Groups::new();
    assert_eq!(groups.join(IpAddr::V4(G1), 0, 2), Ok(true));
    assert_eq!(groups.join(IpAddr::V4(G1), 0, 2), Ok(false));
    run(&mut groups, 0, 3000, &SETTINGS);
    assert_eq!(groups.leave(IpAddr::V4(G1), 3000, 2), Ok(false));
    assert!(groups.hears(IpAddr::V4(G1)));
    assert!(run(&mut groups, 3000, 6000, &SETTINGS).is_empty());
    assert_eq!(groups.leave(IpAddr::V4(G1), 6000, 2), Ok(true));
    assert_eq!(groups.leave(IpAddr::V4(G1), 6000, 2), Err(GroupError::NotMember));
}

#[test]
fn what_isnt_a_group_or_isnt_joined_is_refused() {
    let mut groups = Groups::new();
    assert_eq!(
        groups.join(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 0, 2),
        Err(GroupError::NotMulticast)
    );
    assert_eq!(groups.leave(IpAddr::V4(G1), 0, 2), Err(GroupError::NotMember));
    // All systems and all nodes are heard anyway, and never reported or counted.
    assert_eq!(groups.join(IpAddr::V4(ALL_SYSTEMS), 0, 2), Ok(false));
    assert_eq!(groups.join(IpAddr::V6(ALL_NODES), 0, 2), Ok(false));
    assert!(run(&mut groups, 0, 3000, &SETTINGS).is_empty());
}

#[test]
fn a_general_query_is_answered_at_a_random_time_within_its_limit_with_every_group() {
    for seed in 0..50u64 {
        let mut groups = Groups::new();
        groups.join(IpAddr::V4(G1), 0, 2).unwrap();
        groups.join(IpAddr::V4(G2), 0, 2).unwrap();
        groups.join(IpAddr::V6(H1), 0, 2).unwrap();
        run(&mut groups, 0, 3000, &SETTINGS);
        // 50 tenths: 5 s.
        let query = parse_igmp_query(&igmp_query(Ipv4Addr::UNSPECIFIED, 50, true), ALL_SYSTEMS).unwrap();
        assert_eq!(query.max_response_ms, 5000);
        groups.query(
            query,
            false,
            10_000,
            seed.wrapping_mul(0x9e37_79b9_7f4a_7c15),
            &SETTINGS,
        );
        let sent = run(&mut groups, 10_000, 20_000, &SETTINGS);
        assert_eq!(sent.len(), 1, "one report with both: {sent:?}");
        let (at, dst, message) = &sent[0];
        assert!(*at < 15_000, "within the 5 s it allows: {at}");
        assert_eq!(*dst, IpAddr::V4(IGMPV3_ROUTERS));
        let (kind, mut reported) = igmpv3_records(message);
        reported.sort();
        assert_eq!((kind, reported), (MODE_IS_EXCLUDE, vec![G1, G2]));
    }
}

#[test]
fn the_delays_picked_are_spread_over_the_whole_of_the_interval() {
    let mut times = Vec::new();
    for seed in 0..200u64 {
        let mut groups = Groups::new();
        groups.join(IpAddr::V4(G1), 0, 0).unwrap();
        let query = parse_igmp_query(&igmp_query(Ipv4Addr::UNSPECIFIED, 100, true), ALL_SYSTEMS).unwrap();
        groups.query(
            query,
            false,
            0,
            seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 7,
            &SETTINGS,
        );
        times.push(run(&mut groups, 0, 10_000, &SETTINGS)[0].0);
    }
    assert!(
        times.iter().any(|&t| t < 2000) && times.iter().any(|&t| t > 8000),
        "{times:?}"
    );
}

#[test]
fn a_query_about_one_group_is_answered_about_that_one_only() {
    let mut groups = Groups::new();
    groups.join(IpAddr::V4(G1), 0, 2).unwrap();
    groups.join(IpAddr::V4(G2), 0, 2).unwrap();
    run(&mut groups, 0, 3000, &SETTINGS);
    let query = parse_igmp_query(&igmp_query(G2, 10, true), G2).unwrap();
    assert_eq!(query.group, Some(IpAddr::V4(G2)));
    groups.query(query, false, 3000, 5, &SETTINGS);
    let sent = run(&mut groups, 3000, 6000, &SETTINGS);
    assert_eq!(sent.len(), 1);
    assert_eq!(igmpv3_records(&sent[0].2), (MODE_IS_EXCLUDE, vec![G2]));
    // And nothing about one that isn't joined.
    let other = Ipv4Addr::new(239, 9, 9, 9);
    groups.query(
        parse_igmp_query(&igmp_query(other, 10, true), other).unwrap(),
        false,
        6000,
        5,
        &SETTINGS,
    );
    assert!(run(&mut groups, 6000, 9000, &SETTINGS).is_empty());
}

#[test]
fn an_igmpv2_querier_has_it_speak_version_2_until_it_goes_quiet() {
    let mut groups = Groups::new();
    groups.join(IpAddr::V4(G1), 0, 2).unwrap();
    run(&mut groups, 0, 3000, &SETTINGS);
    let query = parse_igmp_query(&igmp_query(Ipv4Addr::UNSPECIFIED, 100, false), ALL_SYSTEMS).unwrap();
    assert!(query.old);
    groups.query(query, false, 3000, 1234, &SETTINGS);
    assert!(groups.igmp_old(3000, &SETTINGS));
    let sent = run(&mut groups, 3000, 14_000, &SETTINGS);
    assert_eq!(sent.len(), 1);
    let (_, dst, message) = &sent[0];
    assert_eq!(*dst, IpAddr::V4(G1), "a version 2 report goes to its group");
    assert_eq!(message.len(), 8);
    assert_eq!(message[0], IGMPV2_REPORT);
    assert_eq!(&message[4..8], &G1.octets());
    assert_eq!(checksum::of(message), 0);
    // A leave in version 2 is to all routers.
    groups.leave(IpAddr::V4(G1), 20_000, 2).unwrap();
    let sent = drain(&mut groups, 20_000, &SETTINGS, &[]);
    assert_eq!(sent[0].0, IpAddr::V4(ALL_ROUTERS));
    assert_eq!(sent[0].1[0], IGMPV2_LEAVE);
    // Robustness times the query interval and a response interval later, it's version 3 again.
    assert!(groups.igmp_old(3000 + 2 * 125_000 + 9_999, &SETTINGS));
    assert!(!groups.igmp_old(3000 + 2 * 125_000 + 10_000, &SETTINGS));
    groups.join(IpAddr::V4(G2), 300_000, 2).unwrap();
    let sent = drain(&mut groups, 300_000, &SETTINGS, &[]);
    assert_eq!(sent[0].1[0], IGMPV3_REPORT);
}

#[test]
fn without_igmpv3_its_version_2_from_the_start() {
    let settings = Settings {
        igmp_v3: false,
        ..SETTINGS
    };
    let mut groups = Groups::new();
    groups.join(IpAddr::V4(G1), 0, 2).unwrap();
    let sent = drain(&mut groups, 0, &settings, &[]);
    assert_eq!(sent[0].1[0], IGMPV2_REPORT);
    assert_eq!(sent[0].0, IpAddr::V4(G1));
}

#[test]
fn igmp_off_hears_groups_but_says_nothing_and_leaves_at_once() {
    let settings = Settings {
        igmp: false,
        ..SETTINGS
    };
    let mut groups = Groups::new();
    groups.join(IpAddr::V4(G1), 0, 0).unwrap();
    assert!(groups.hears(IpAddr::V4(G1)));
    let query = parse_igmp_query(&igmp_query(Ipv4Addr::UNSPECIFIED, 10, true), ALL_SYSTEMS).unwrap();
    groups.query(query, false, 0, 3, &settings);
    assert!(run(&mut groups, 0, 3000, &settings).is_empty());
    groups.leave(IpAddr::V4(G1), 3000, 0).unwrap();
    for i in 0..4 {
        groups.join(IpAddr::V4(Ipv4Addr::new(239, 0, 0, i)), 3000, 0).unwrap();
    }
}

#[test]
fn mld_joins_and_answers_in_version_2_with_the_solicited_node_groups_asked_about() {
    let mut groups = Groups::new();
    groups.join(IpAddr::V6(H1), 0, 2).unwrap();
    let sent = run(&mut groups, 0, 3000, &SETTINGS);
    assert_eq!(sent.len(), 2);
    for (_, dst, message) in &sent {
        assert_eq!(*dst, IpAddr::V6(MLDV2_ROUTERS));
        assert_eq!(mldv2_records(message), (CHANGE_TO_EXCLUDE, vec![H1]));
    }
    let query = parse_mld_query(&mld_query(Ipv6Addr::UNSPECIFIED, 1000, true), ROUTER, ALL_NODES, 1).unwrap();
    assert!(!query.old);
    groups.query(query, true, 3000, 99, &SETTINGS);
    let solicited = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 1, 0xff00, 0x1234);
    let mut message = None;
    for now in 3000..5000 {
        let sent = drain(&mut groups, now, &SETTINGS, &[solicited, solicited]);
        if let Some(first) = sent.into_iter().next() {
            message = Some(first.1);
            break;
        }
    }
    let (kind, reported) = mldv2_records(&message.expect("an answer"));
    assert_eq!(kind, MODE_IS_EXCLUDE);
    assert_eq!(
        reported,
        vec![H1, solicited],
        "the joined group and the solicited-node one, once"
    );
}

#[test]
fn an_mldv1_querier_is_answered_in_version_1_unless_thats_off() {
    let mut groups = Groups::new();
    groups.join(IpAddr::V6(H1), 0, 2).unwrap();
    run(&mut groups, 0, 3000, &SETTINGS);
    let query = parse_mld_query(&mld_query(H1, 500, false), ROUTER, H1, 1).unwrap();
    assert!(query.old);
    groups.query(query, true, 3000, 1, &SETTINGS);
    let sent = run(&mut groups, 3000, 4000, &SETTINGS);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, IpAddr::V6(H1));
    assert_eq!(sent[0].2[0], MLDV1_REPORT);
    assert_eq!(&sent[0].2[8..24], &H1.octets());
    groups.leave(IpAddr::V6(H1), 5000, 2).unwrap();
    let sent = drain(&mut groups, 5000, &SETTINGS, &[]);
    assert_eq!((sent[0].0, sent[0].1[0]), (IpAddr::V6(ALL_ROUTERS_V6), MLDV1_DONE));

    let settings = Settings {
        mld_v1: false,
        ..SETTINGS
    };
    let mut groups = Groups::new();
    groups.join(IpAddr::V6(H1), 0, 2).unwrap();
    run(&mut groups, 0, 3000, &settings);
    groups.query(query, true, 3000, 1, &settings);
    assert!(!groups.mld_old(3000));
    assert!(
        run(&mut groups, 3000, 4000, &settings).is_empty(),
        "a version 1 query is ignored"
    );
}

#[test]
fn max_response_codes_past_the_threshold_are_a_mantissa_and_an_exponent() {
    // RFC 3376 §4.1.1: 0x80 is mantissa 0 and exponent 0, (0x10) << 3 = 128 tenths.
    assert_eq!(max_response(0x7f, 4), 0x7f);
    assert_eq!(max_response(0x80, 4), 128);
    assert_eq!(max_response(0xff, 4), 31744);
    // RFC 3810 §5.1.3: 0x8000 is (0x1000) << 3 = 32768 ms.
    assert_eq!(max_response(0x7fff, 12), 0x7fff);
    assert_eq!(max_response(0x8000, 12), 32768);
    assert_eq!(max_response(0xffff, 12), 8_387_584);
    let query = parse_igmp_query(&igmp_query(Ipv4Addr::UNSPECIFIED, 0x80, true), ALL_SYSTEMS).unwrap();
    assert_eq!(query.max_response_ms, 12_800);
}

#[test]
fn queries_that_arent_right_are_ignored() {
    let general = igmp_query(Ipv4Addr::UNSPECIFIED, 10, true);
    assert!(parse_igmp_query(&general, ALL_SYSTEMS).is_some());
    assert_eq!(parse_igmp_query(&general, G1), None, "a general query to a group");
    let mut bad = general.clone();
    bad[2] ^= 1;
    assert_eq!(parse_igmp_query(&bad, ALL_SYSTEMS), None, "a bad checksum");
    assert_eq!(parse_igmp_query(&general[..10], ALL_SYSTEMS), None, "neither length");
    assert_eq!(
        parse_igmp_query(&igmp_query(G1, 10, true), G2),
        None,
        "about one group, to another"
    );
    let unicast = Ipv4Addr::new(10, 0, 0, 1);
    assert_eq!(parse_igmp_query(&igmp_query(unicast, 10, true), unicast), None);

    let mld = mld_query(Ipv6Addr::UNSPECIFIED, 1000, true);
    assert!(parse_mld_query(&mld, ROUTER, ALL_NODES, 1).is_some());
    let global = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
    assert_eq!(
        parse_mld_query(&mld, global, ALL_NODES, 1),
        None,
        "not from a link-local address"
    );
    assert_eq!(
        parse_mld_query(&mld, ROUTER, ALL_NODES, 255),
        None,
        "not a hop limit of 1"
    );
    assert_eq!(parse_mld_query(&mld, ROUTER, H1, 1), None, "general, not to all nodes");
    assert_eq!(parse_mld_query(&mld[..26], ROUTER, ALL_NODES, 1), None);
}

#[test]
fn a_join_while_its_leave_is_still_being_told_is_a_join_again() {
    let mut groups = Groups::new();
    groups.join(IpAddr::V4(G1), 0, 2).unwrap();
    run(&mut groups, 0, 3000, &SETTINGS);
    groups.leave(IpAddr::V4(G1), 3000, 2).unwrap();
    drain(&mut groups, 3000, &SETTINGS, &[]);
    assert_eq!(groups.join(IpAddr::V4(G1), 3000, 2), Ok(true));
    let sent = run(&mut groups, 3000, 6000, &SETTINGS);
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|(_, _, m)| igmpv3_records(m).0 == CHANGE_TO_EXCLUDE));
    assert!(groups.hears(IpAddr::V4(G1)));
}
