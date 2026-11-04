//! A node from `node.eds`, driven by frames as a master would send them, with what it sends checked
//! against CiA 301's layouts.

use super::sdo::{ClientStep, SdoClient, abort_frame};
use super::*;
use crate::testutil::Rng;
use std::vec::Vec;

const EDS: &str = include_str!("node.eds");
const ID: u8 = 5;

type TestNode = Node<160, 2048, 1024>;

fn node_with(options: Options) -> TestNode {
    let mut node = TestNode::with_eds(EDS, ID, options).unwrap();
    node.boot(0);
    node
}

fn node() -> TestNode {
    node_with(Options {
        storage: true,
        ..Options::DEFAULT
    })
}

fn frames(node: &mut TestNode) -> Vec<Msg> {
    core::iter::from_fn(|| node.take_frame()).collect()
}

fn events(node: &mut TestNode) -> Vec<Event> {
    core::iter::from_fn(|| node.next_event()).collect()
}

fn nmt(node: &mut TestNode, command: u8, target: u8, now: u64) {
    node.on_frame(&Msg::new(NMT_ID, &[command, target]), now);
}

fn sync(node: &mut TestNode, now: u64) {
    node.on_frame(&Msg::new(SYNC_ID, &[]), now);
}

/// One SDO request and its answer.
fn sdo(node: &mut TestNode, request: [u8; 8], now: u64) -> Option<[u8; 8]> {
    node.on_frame(&Msg::new(SDO_RX_BASE + u16::from(ID), &request), now);
    let answers: Vec<Msg> = frames(node)
        .into_iter()
        .filter(|msg| msg.id == SDO_TX_BASE + u16::from(ID))
        .collect();
    assert!(answers.len() <= 1);
    answers.first().map(|msg| msg.data)
}

/// A whole transfer with a client, which ends with what it came to.
fn transfer(node: &mut TestNode, client: &mut SdoClient<1024>, first: [u8; 8]) -> ClientStep {
    let mut request = first;
    loop {
        let answer = sdo(node, request, 0).expect("an answer");
        match client.on_response(&answer) {
            ClientStep::Send(next) => request = next,
            other => return other,
        }
    }
}

fn write(node: &mut TestNode, index: u16, sub: u8, data: &[u8]) -> Result<(), u32> {
    let mut client = SdoClient::<1024>::new();
    let first = client.download(index, sub, data).unwrap();
    match transfer(node, &mut client, first) {
        ClientStep::Done => Ok(()),
        ClientStep::Aborted(code) => Err(code),
        other => panic!("{other:?}"),
    }
}

fn write_u32(node: &mut TestNode, index: u16, sub: u8, value: u32) -> Result<(), u32> {
    let size = node.od.entry(node.od.find(index, sub).unwrap()).kind.size().unwrap();
    write(node, index, sub, &value.to_le_bytes()[..size])
}

fn read(node: &mut TestNode, index: u16, sub: u8) -> Result<Vec<u8>, u32> {
    let mut client = SdoClient::<1024>::new();
    let first = client.upload(index, sub);
    match transfer(node, &mut client, first) {
        ClientStep::Done => Ok(client.value().to_vec()),
        ClientStep::Aborted(code) => Err(code),
        other => panic!("{other:?}"),
    }
}

fn operational() -> TestNode {
    let mut node = node();
    nmt(&mut node, 0x01, ID, 0);
    frames(&mut node);
    events(&mut node);
    node
}

#[test]
fn it_boots_into_pre_operational_saying_so() {
    let mut node = TestNode::with_eds(EDS, ID, Options::DEFAULT).unwrap();
    assert_eq!(node.state(), NmtState::Initialising);
    node.boot(0);
    assert_eq!(frames(&mut node), [Msg::new(0x705, &[0])]);
    assert_eq!(node.state(), NmtState::PreOperational);
    assert_eq!(events(&mut node), [Event::State(NmtState::PreOperational)]);
    assert!(matches!(
        TestNode::with_eds(EDS, 0, Options::DEFAULT),
        Err(NodeError::BadId)
    ));
    assert!(matches!(
        TestNode::with_eds(EDS, 128, Options::DEFAULT),
        Err(NodeError::BadId)
    ));
}

#[test]
fn nmt_moves_it_between_states_and_others_commands_dont() {
    let mut node = node();
    events(&mut node);
    nmt(&mut node, 0x01, ID + 1, 0);
    assert_eq!(node.state(), NmtState::PreOperational, "for another node");
    nmt(&mut node, 0x01, ID, 0);
    assert_eq!(node.state(), NmtState::Operational);
    nmt(&mut node, 0x02, 0, 0);
    assert_eq!(node.state(), NmtState::Stopped, "for all");
    nmt(&mut node, 0x80, ID, 0);
    assert_eq!(node.state(), NmtState::PreOperational);
    nmt(&mut node, 0x7e, ID, 0);
    assert_eq!(node.state(), NmtState::PreOperational, "not a command");
    node.on_frame(&Msg::new(NMT_ID, &[0x01]), 0);
    assert_eq!(node.state(), NmtState::PreOperational, "too short");
    assert_eq!(
        events(&mut node),
        [
            Event::State(NmtState::Operational),
            Event::State(NmtState::Stopped),
            Event::State(NmtState::PreOperational)
        ]
    );
}

#[test]
fn stopped_it_answers_no_sdo_and_sends_no_pdo() {
    let mut node = operational();
    nmt(&mut node, 0x02, ID, 0);
    assert_eq!(sdo(&mut node, [0x40, 0x00, 0x10, 0, 0, 0, 0, 0], 0), None);
    sync(&mut node, 1);
    assert!(frames(&mut node).is_empty());
    nmt(&mut node, 0x80, ID, 2);
    assert!(sdo(&mut node, [0x40, 0x00, 0x10, 0, 0, 0, 0, 0], 2).is_some());
    sync(&mut node, 3);
    assert!(frames(&mut node).is_empty(), "no PDOs before operational");
}

#[test]
fn its_heartbeat_goes_at_its_period_with_its_state() {
    let mut node = node();
    frames(&mut node);
    assert_eq!(node.deadline(), None);
    write_u32(&mut node, 0x1017, 0, 100).unwrap();
    node.poll(99);
    assert!(frames(&mut node).is_empty());
    node.poll(100);
    assert_eq!(frames(&mut node), [Msg::new(0x705, &[0x7f])]);
    nmt(&mut node, 0x02, ID, 150);
    assert_eq!(node.deadline(), Some(200));
    node.poll(200);
    assert_eq!(frames(&mut node), [Msg::new(0x705, &[0x04])], "stopped, and still sent");
    nmt(&mut node, 0x80, ID, 250);
    write_u32(&mut node, 0x1017, 0, 0).unwrap();
    node.poll(10_000);
    assert!(frames(&mut node).is_empty());
}

#[test]
fn a_heartbeat_it_watches_going_quiet_is_an_error_until_it_comes_back() {
    let mut node = node();
    write_u32(&mut node, 0x1016, 1, 0x0010_00c8).unwrap();
    frames(&mut node);
    events(&mut node);
    // Nothing's watched until the first comes.
    node.poll(1000);
    assert!(events(&mut node).is_empty());
    node.on_frame(&Msg::new(0x710, &[0x05]), 1000);
    node.poll(1199);
    assert!(events(&mut node).is_empty());
    node.poll(1200);
    assert_eq!(events(&mut node), [Event::HeartbeatLost(0x10)]);
    assert_eq!(
        frames(&mut node),
        [Msg::new(0x85, &[0x30, 0x81, 0x11, 0x10, 0, 0, 0, 0])]
    );
    assert_eq!(node.read(0x1001, 0), Some(&[0x11][..]));
    assert_eq!(node.read(0x1003, 1), Some(&0x8130u32.to_le_bytes()[..]));
    node.poll(5000);
    assert!(events(&mut node).is_empty(), "once");
    node.on_frame(&Msg::new(0x710, &[0x05]), 5000);
    assert_eq!(events(&mut node), [Event::HeartbeatBack(0x10)]);
    assert_eq!(frames(&mut node), [Msg::new(0x85, &[0, 0, 0, 0, 0, 0, 0, 0])]);
    node.on_frame(&Msg::new(0x710, &[0x00]), 5100);
    assert_eq!(events(&mut node), [Event::RemoteBoot(0x10)]);
    node.on_frame(&Msg::new(0x711, &[0x05]), 5100);
    node.poll(10_000);
    assert_eq!(
        events(&mut node),
        [Event::HeartbeatLost(0x10)],
        "and not 0x11's, which nobody watches"
    );
}

#[test]
fn a_second_time_for_the_same_node_is_refused() {
    let mut node = node();
    write_u32(&mut node, 0x1016, 1, 0x0010_00c8).unwrap();
    assert_eq!(
        write_u32(&mut node, 0x1016, 2, 0x0010_0100),
        Err(Abort::Incompatible.code())
    );
    write_u32(&mut node, 0x1016, 2, 0x0011_0100).unwrap();
    // The same node with no time is no time at all.
    write_u32(&mut node, 0x1016, 2, 0x0010_0000).unwrap();
}

#[test]
fn sdo_through_the_node_holds_to_its_dictionary() {
    let mut node = node();
    assert_eq!(read(&mut node, 0x1018, 1), Ok(0x4852_4d53u32.to_le_bytes().to_vec()));
    assert_eq!(read(&mut node, 0x1008, 0), Ok(b"Hermes I/O node".to_vec()));
    assert_eq!(read(&mut node, 0x1200, 1), Ok(0x605u32.to_le_bytes().to_vec()));
    assert_eq!(read(&mut node, 0x1018, 9), Err(Abort::NoSubindex.code()));
    assert_eq!(read(&mut node, 0x5555, 0), Err(Abort::NoObject.code()));
    assert_eq!(write_u32(&mut node, 0x1000, 0, 1), Err(Abort::ReadOnly.code()));
    assert_eq!(write_u32(&mut node, 0x2001, 0, 1001), Err(Abort::ValueHigh.code()));
    assert_eq!(write(&mut node, 0x2001, 0, &[1]), Err(Abort::TooShort.code()));
    write_u32(&mut node, 0x2001, 0, 1000).unwrap();
    write(&mut node, 0x2002, 0, b"a longer label than fits 4").unwrap();
    assert_eq!(read(&mut node, 0x2002, 0), Ok(b"a longer label than fits 4".to_vec()));
    assert_eq!(write(&mut node, 0x2002, 0, &[b'x'; 33]), Err(Abort::TooLong.code()));
    let blob: Vec<u8> = (0..1000u32).map(|x| x as u8).collect();
    write(&mut node, 0x2003, 0, &blob).unwrap();
    assert_eq!(read(&mut node, 0x2003, 0), Ok(blob));
    let written: Vec<Event> = events(&mut node)
        .into_iter()
        .filter(|event| matches!(event, Event::Written { .. }))
        .collect();
    assert_eq!(
        written,
        [
            Event::Written { index: 0x2001, sub: 0 },
            Event::Written { index: 0x2002, sub: 0 },
            Event::Written { index: 0x2003, sub: 0 }
        ]
    );
}

#[test]
fn a_segmented_write_to_what_cant_be_written_is_refused_before_any_segment() {
    let mut node = node();
    frames(&mut node);
    let abort = sdo(&mut node, [0x21, 0x08, 0x10, 0, 15, 0, 0, 0], 0).unwrap();
    assert_eq!(abort, abort_frame(0x1008, 0, Abort::ReadOnly.code()));
}

#[test]
fn a_synchronous_tpdo_goes_at_each_sync_when_operational() {
    let mut node = node();
    frames(&mut node);
    node.write(0x2000, 0, &7u32.to_le_bytes(), 0).unwrap();
    sync(&mut node, 0);
    assert!(frames(&mut node).is_empty(), "pre-operational");
    nmt(&mut node, 0x01, ID, 0);
    sync(&mut node, 1);
    assert_eq!(frames(&mut node), [Msg::new(0x285, &[7, 0, 0, 0, 0, 0, 0, 0])]);
    // Every second SYNC, once it's been made so.
    assert_eq!(write_u32(&mut node, 0x1801, 2, 2), Ok(()));
    sync(&mut node, 2);
    assert!(frames(&mut node).is_empty());
    sync(&mut node, 3);
    assert_eq!(frames(&mut node).len(), 1);
    // Type 0, only when there's something.
    write_u32(&mut node, 0x1801, 2, 0).unwrap();
    sync(&mut node, 4);
    assert!(frames(&mut node).is_empty());
    node.trigger(1, 4);
    assert!(frames(&mut node).is_empty(), "not until the SYNC");
    sync(&mut node, 5);
    assert_eq!(frames(&mut node).len(), 1);
}

#[test]
fn a_sync_counter_and_a_start_value() {
    let mut node = operational();
    write_u32(&mut node, 0x1801, 1, 0x8000_0285).unwrap();
    write_u32(&mut node, 0x1801, 2, 2).unwrap();
    write_u32(&mut node, 0x1801, 6, 3).unwrap();
    write_u32(&mut node, 0x1801, 1, 0x285).unwrap();
    let mut sent = Vec::new();
    for counter in 1..=8u8 {
        node.on_frame(&Msg::new(SYNC_ID, &[counter]), u64::from(counter));
        if !frames(&mut node).is_empty() {
            sent.push(counter);
        }
    }
    // The first two SYNCs from 3, and every second after.
    assert_eq!(sent, [4, 6, 8]);
}

#[test]
fn an_event_driven_tpdo_goes_on_a_change_held_to_its_inhibit_time() {
    let mut node = operational();
    node.write(0x6000, 1, &[0x01], 10).unwrap();
    assert_eq!(frames(&mut node), [Msg::new(0x185, &[0x01])]);
    node.write(0x6000, 1, &[0x01], 11).unwrap();
    assert!(frames(&mut node).is_empty(), "no change");
    // Its inhibit time changes only with it invalid.
    assert_eq!(write_u32(&mut node, 0x1800, 3, 100), Err(Abort::Value.code()));
    write_u32(&mut node, 0x1800, 1, 0x8000_0185).unwrap();
    write_u32(&mut node, 0x1800, 3, 100).unwrap();
    write_u32(&mut node, 0x1800, 1, 0x185).unwrap();
    node.write(0x6000, 1, &[0x02], 20).unwrap();
    node.write(0x6000, 1, &[0x03], 25).unwrap();
    assert_eq!(frames(&mut node), [Msg::new(0x185, &[0x02])]);
    assert_eq!(node.deadline(), Some(30));
    node.poll(29);
    assert!(frames(&mut node).is_empty());
    node.poll(30);
    assert_eq!(
        frames(&mut node),
        [Msg::new(0x185, &[0x03])],
        "the latest, once 10 ms have gone by"
    );
}

#[test]
fn an_event_timer_sends_it_again_and_again() {
    let mut node = operational();
    write_u32(&mut node, 0x1800, 5, 50).unwrap();
    node.trigger(0, 100);
    assert_eq!(frames(&mut node).len(), 1);
    node.poll(149);
    assert!(frames(&mut node).is_empty());
    node.poll(150);
    assert_eq!(frames(&mut node).len(), 1);
    node.poll(200);
    assert_eq!(frames(&mut node).len(), 1);
}

#[test]
fn pdo_identifiers_change_only_with_the_pdo_invalid() {
    let mut node = operational();
    assert_eq!(write_u32(&mut node, 0x1800, 1, 0x190), Err(Abort::Value.code()));
    assert_eq!(
        write_u32(&mut node, 0x1800, 1, 0x2000_0190),
        Err(Abort::Value.code()),
        "29 bits"
    );
    write_u32(&mut node, 0x1800, 1, 0x8000_0185).unwrap();
    write_u32(&mut node, 0x1800, 1, 0x190).unwrap();
    node.trigger(0, 0);
    assert_eq!(frames(&mut node)[0].id, 0x190);
    assert_eq!(
        write_u32(&mut node, 0x1800, 2, 252),
        Err(Abort::Value.code()),
        "remote frames aren't kept"
    );
    assert_eq!(write_u32(&mut node, 0x1400, 2, 241), Err(Abort::Value.code()));
}

#[test]
fn mapping_follows_cia_301s_order_and_rules() {
    let mut node = operational();
    assert_eq!(write_u32(&mut node, 0x1a00, 0, 0), Err(Abort::State.code()), "in use");
    write_u32(&mut node, 0x1800, 1, 0x8000_0185).unwrap();
    assert_eq!(
        write_u32(&mut node, 0x1a00, 1, 0x2000_0020),
        Err(Abort::State.code()),
        "sub-index 0 isn't 0"
    );
    write_u32(&mut node, 0x1a00, 0, 0).unwrap();
    assert_eq!(
        write_u32(&mut node, 0x1a00, 1, 0x2001_0010),
        Err(Abort::NotMappable.code()),
        "not mappable"
    );
    assert_eq!(
        write_u32(&mut node, 0x1a00, 1, 0x2000_0010),
        Err(Abort::NotMappable.code()),
        "not its length"
    );
    assert_eq!(
        write_u32(&mut node, 0x1a00, 1, 0x5000_0020),
        Err(Abort::NotMappable.code()),
        "not there"
    );
    // A TPDO maps what can be read, and an RPDO what can be written.
    assert_eq!(write_u32(&mut node, 0x1601, 1, 0x2000_0020), Err(Abort::State.code()));
    write_u32(&mut node, 0x1a00, 1, 0x2000_0020).unwrap();
    write_u32(&mut node, 0x1a00, 2, 0x2200_0020).unwrap();
    write_u32(&mut node, 0x1a00, 3, 0x6000_0108).unwrap();
    assert_eq!(write_u32(&mut node, 0x1a00, 0, 3), Err(Abort::PdoTooLong.code()));
    assert_eq!(write_u32(&mut node, 0x1a00, 0, 9), Err(Abort::Value.code()));
    write_u32(&mut node, 0x1a00, 0, 2).unwrap();
    write_u32(&mut node, 0x1800, 1, 0x185).unwrap();
    node.write(0x2000, 0, &0x0102_0304u32.to_le_bytes(), 0).unwrap();
    node.write(0x2200, 0, &0x0506_0708u32.to_le_bytes(), 0).unwrap();
    node.trigger(0, 1);
    assert_eq!(
        frames(&mut node).last(),
        Some(&Msg::new(0x185, &[4, 3, 2, 1, 8, 7, 6, 5]))
    );
    // An RPDO can't map what can't be written.
    write_u32(&mut node, 0x1401, 1, 0x8000_0305).unwrap();
    write_u32(&mut node, 0x1601, 0, 0).unwrap();
    assert_eq!(
        write_u32(&mut node, 0x1601, 1, 0x2000_0020),
        Err(Abort::NotMappable.code())
    );
}

#[test]
fn rpdos_are_taken_when_operational_and_whole() {
    let mut node = node();
    frames(&mut node);
    node.on_frame(&Msg::new(0x205, &[0x5a]), 0);
    assert_eq!(node.read(0x6200, 1), Some(&[0][..]), "pre-operational");
    nmt(&mut node, 0x01, ID, 0);
    events(&mut node);
    node.on_frame(&Msg::new(0x205, &[0x5a]), 0);
    assert_eq!(node.read(0x6200, 1), Some(&[0x5a][..]));
    assert_eq!(events(&mut node), [Event::Rpdo(0)]);
    // RPDO 2 is 6 bytes: a setpoint and an offset.
    node.on_frame(&Msg::new(0x305, &[0x10, 0x00, 0xff, 0xff, 0xff]), 0);
    assert_eq!(node.read(0x2100, 0), Some(&[0, 0][..]), "too short, so not taken");
    assert_eq!(frames(&mut node), [Msg::new(0x85, &[0x10, 0x82, 0x11, 1, 5, 6, 0, 0])]);
    node.on_frame(&Msg::new(0x305, &[0x10, 0x00, 0xfe, 0xff, 0xff, 0xff, 0x99, 0x99]), 0);
    assert_eq!(
        node.read(0x2100, 0),
        Some(&[0x10, 0][..]),
        "longer, and the first bytes taken"
    );
    assert_eq!(node.read(0x2101, 0), Some(&(-2i32).to_le_bytes()[..]));
    assert_eq!(frames(&mut node), [Msg::new(0x85, &[0; 8])], "the error's over");
}

#[test]
fn a_synchronous_rpdo_is_taken_at_the_next_sync() {
    let mut node = operational();
    write_u32(&mut node, 0x1400, 2, 0).unwrap();
    node.on_frame(&Msg::new(0x205, &[0x77]), 0);
    assert_eq!(node.read(0x6200, 1), Some(&[0][..]));
    sync(&mut node, 1);
    assert_eq!(node.read(0x6200, 1), Some(&[0x77][..]));
}

#[test]
fn an_rpdo_that_stops_coming_is_an_error() {
    let mut node = operational();
    write_u32(&mut node, 0x1400, 5, 100).unwrap();
    events(&mut node);
    node.on_frame(&Msg::new(0x205, &[1]), 1000);
    node.poll(1099);
    assert!(frames(&mut node).is_empty());
    node.poll(1100);
    assert_eq!(events(&mut node), [Event::Rpdo(0), Event::RpdoTimeout(0)]);
    assert_eq!(frames(&mut node), [Msg::new(0x85, &[0x50, 0x82, 0x11, 0, 0, 0, 0, 0])]);
    node.on_frame(&Msg::new(0x205, &[1]), 1200);
    assert_eq!(frames(&mut node), [Msg::new(0x85, &[0; 8])]);
}

#[test]
fn emergencies_keep_a_history_and_their_inhibit_time() {
    let mut node = node();
    frames(&mut node);
    node.raise(0x5000, 0x80, [1, 2, 3, 4, 5], 0);
    node.raise(0x5000, 0x80, [1, 2, 3, 4, 5], 0);
    assert_eq!(
        frames(&mut node),
        [Msg::new(0x85, &[0x00, 0x50, 0x81, 1, 2, 3, 4, 5])],
        "once"
    );
    write_u32(&mut node, 0x1015, 0, 50).unwrap();
    node.raise(0x4200, 0x08, [0; 5], 100);
    node.raise(0x3100, 0x04, [0; 5], 101);
    assert_eq!(frames(&mut node), [Msg::new(0x85, &[0x00, 0x42, 0x89, 0, 0, 0, 0, 0])]);
    node.poll(104);
    assert!(frames(&mut node).is_empty(), "5 ms between them");
    node.poll(105);
    assert_eq!(frames(&mut node), [Msg::new(0x85, &[0x00, 0x31, 0x8d, 0, 0, 0, 0, 0])]);
    assert_eq!(read(&mut node, 0x1003, 0), Ok(std::vec![3]));
    assert_eq!(read(&mut node, 0x1003, 1), Ok(0x3100u32.to_le_bytes().to_vec()));
    assert_eq!(read(&mut node, 0x1003, 3), Ok(0x5000u32.to_le_bytes().to_vec()));
    assert_eq!(write_u32(&mut node, 0x1003, 0, 1), Err(Abort::Value.code()));
    write_u32(&mut node, 0x1003, 0, 0).unwrap();
    assert_eq!(read(&mut node, 0x1003, 1), Ok(std::vec![0; 4]));
    for code in [0x5000, 0x4200, 0x3100] {
        node.clear(code, 1000);
    }
    assert_eq!(node.read(0x1001, 0), Some(&[0][..]));
    assert_eq!(
        frames(&mut node),
        [Msg::new(0x85, &[0; 8])],
        "the reset, once all are gone"
    );
    // Invalid, it sends none.
    write_u32(&mut node, 0x1014, 0, 0x8000_0085).unwrap();
    node.raise(0x5000, 0x80, [0; 5], 2000);
    assert!(frames(&mut node).is_empty());
}

#[test]
fn storing_is_answered_once_its_done_and_refused_without_storage() {
    let mut node = node();
    events(&mut node);
    let save = SAVE.to_le_bytes();
    assert_eq!(
        sdo(&mut node, [0x23, 0x10, 0x10, 1, save[0], save[1], save[2], save[3]], 0),
        None
    );
    assert_eq!(events(&mut node), [Event::Store(1)]);
    node.stored(Ok(()));
    assert_eq!(frames(&mut node), [Msg::new(0x585, &[0x60, 0x10, 0x10, 1, 0, 0, 0, 0])]);
    assert_eq!(
        sdo(&mut node, [0x23, 0x10, 0x10, 2, save[0], save[1], save[2], save[3]], 0),
        None
    );
    node.stored(Err(()));
    assert_eq!(
        frames(&mut node),
        [Msg::new(0x585, &abort_frame(0x1010, 2, Abort::Store.code()))]
    );
    assert_eq!(
        write_u32(&mut node, 0x1010, 1, 0x1234),
        Err(Abort::Store.code()),
        "not \"save\""
    );
    assert_eq!(
        write_u32(&mut node, 0x1011, 1, SAVE),
        Err(Abort::Store.code()),
        "not \"load\""
    );
    let load = LOAD.to_le_bytes();
    assert_eq!(
        sdo(&mut node, [0x23, 0x11, 0x10, 3, load[0], load[1], load[2], load[3]], 0),
        None
    );
    assert_eq!(events(&mut node).last(), Some(&Event::Restore(3)));
    node.stored(Ok(()));
    assert_eq!(frames(&mut node), [Msg::new(0x585, &[0x60, 0x11, 0x10, 3, 0, 0, 0, 0])]);
    assert_eq!(read(&mut node, 0x1010, 1), Ok(std::vec![1, 0, 0, 0]), "on command");
    let mut without = node_with(Options::DEFAULT);
    assert_eq!(write_u32(&mut without, 0x1010, 1, SAVE), Err(Abort::Store.code()));
    assert_eq!(read(&mut without, 0x1010, 1), Ok(std::vec![0, 0, 0, 0]));
}

#[test]
fn resets_put_defaults_back_over_their_range() {
    let mut node = node();
    write_u32(&mut node, 0x1017, 0, 500).unwrap();
    write_u32(&mut node, 0x2001, 0, 7).unwrap();
    events(&mut node);
    nmt(&mut node, 0x82, ID, 0);
    assert_eq!(node.state(), NmtState::Initialising);
    assert_eq!(events(&mut node), [Event::Reset(Reset::Communication)]);
    assert_eq!(node.read(0x1017, 0), Some(&[0, 0][..]));
    assert_eq!(node.read(0x2001, 0), Some(&[7, 0][..]));
    node.on_frame(&Msg::new(0x605, &[0x40, 0, 0x10, 0, 0, 0, 0, 0]), 0);
    assert!(frames(&mut node).is_empty(), "initialising, it does nothing");
    node.boot(0);
    assert_eq!(frames(&mut node), [Msg::new(0x705, &[0])]);
    nmt(&mut node, 0x81, 0, 0);
    assert_eq!(events(&mut node).last(), Some(&Event::Reset(Reset::Node)));
    assert_eq!(node.read(0x2001, 0), Some(&[100, 0][..]));
}

#[test]
fn guarding_is_answered_with_a_toggling_bit() {
    let mut node = node();
    frames(&mut node);
    let guard = Msg {
        rtr: true,
        ..Msg::new(0x705, &[])
    };
    node.on_frame(&guard, 0);
    node.on_frame(&guard, 0);
    assert_eq!(frames(&mut node), [Msg::new(0x705, &[0x7f]), Msg::new(0x705, &[0xff])]);
}

#[test]
fn as_a_sync_producer_it_counts_and_answers_its_own() {
    let mut node = operational();
    write_u32(&mut node, 0x1019, 0, 3).unwrap();
    write_u32(&mut node, 0x1006, 0, 10_000).unwrap();
    write_u32(&mut node, 0x1005, 0, 0x4000_0080).unwrap();
    assert_eq!(write_u32(&mut node, 0x1005, 0, 0x4000_0081), Err(Abort::Value.code()));
    let mut counters = Vec::new();
    for now in (10..=40).step_by(10) {
        node.poll(now);
        let sent = frames(&mut node);
        counters.push(sent[0].data[0]);
        assert_eq!(sent[1].id, 0x285, "its TPDO, on its own SYNC");
    }
    assert_eq!(counters, [1, 2, 3, 1]);
}

#[test]
fn nonsense_from_the_bus_doesnt_upset_it() {
    let mut rng = Rng::new(301);
    let mut node = operational();
    for step in 0..200_000u64 {
        let mut data = [0u8; 8];
        data.iter_mut().for_each(|byte| *byte = rng.next() as u8);
        // Mostly what it listens to, so that nonsense gets far.
        let id = match rng.below(4) {
            0 => 0x605,
            1 => [0x000, 0x080, 0x205, 0x305, 0x710][rng.pick(5)],
            _ => rng.below(0x800) as u16,
        };
        if id == 0 && data[0] == 0x81 || id == 0 && data[0] == 0x82 {
            data[0] = 0x01;
        }
        let msg = Msg {
            rtr: rng.below(50) == 0,
            ..Msg::new(id, &data[..rng.pick(9)])
        };
        node.on_frame(&msg, step);
        node.poll(step);
        while node.take_frame().is_some() {}
        while let Some(event) = node.next_event() {
            if let Event::Store(_) | Event::Restore(_) = event {
                node.stored(Ok(()));
            }
        }
    }
}
