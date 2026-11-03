//! SAE J1939 between two nodes, each on a thread: through the loopback controller on every board, and on
//! `qemu_versal` from one CANFD controller to the other, as classic frames. They want the same address, and
//! the lower NAME has it; then single frames, a broadcast of many, and one of many to one node with flow
//! control, with each node keeping to the groups it's asked for. The rules are tested on the host.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::can::{self, Mode};
use hermes::j1939::{Error, GLOBAL, Inbox, Message, Name, Node, Pgn};
use hermes::sync::Semaphore;
use hermes::time::{Timeout, uptime_millis};
use hermes_drivers::can::CanRef;

#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

/// Both would like this one.
const PREFERRED: u8 = 0x30;
/// Engine controller 1, a broadcast of one frame; DM1, of many; and proprietary A, of many to one node.
const EEC1: Pgn = Pgn(61444);
const DM1: Pgn = Pgn(0xfeca);
const PROPRIETARY_A: Pgn = Pgn(0xef00);
/// Engine temperature, which the second node isn't asked to keep to.
const ET1: Pgn = Pgn(65262);

fn controllers() -> (CanRef, CanRef) {
    match (can::get("can0"), can::get("can1")) {
        (Some(a), Some(b)) => (a, b),
        _ => {
            let loopback = can::get("loopback0").expect("the overlay has one or the other");
            (loopback, loopback)
        }
    }
}

fn start_controllers() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.load(SeqCst) {
        return;
    }
    STARTED.store(true, SeqCst);
    let (a, b) = controllers();
    let two = can::get("can1").is_some();
    let both = [a, b];
    for can in &both[..if two { 2 } else { 1 }] {
        can.set_mode(if two { Mode::Normal } else { Mode::Loopback }).unwrap();
        can.set_bitrate(250_000).unwrap();
        can.start().unwrap();
    }
}

/// The higher NAME, which can take another address: it'll lose.
fn name_a() -> Name {
    Name::new(true, 0, 0, 0, 0x81, 0, 0, 0x123, 200)
}

/// The lower, which keeps the address.
fn name_b() -> Name {
    Name::new(true, 0, 0, 0, 0x81, 0, 0, 0x123, 100)
}

static INBOX_A: Inbox = Inbox::new();
static INBOX_B: Inbox = Inbox::new();

static B_ADDRESS: AtomicU32 = AtomicU32::new(0);
static B_READY: Semaphore = Semaphore::new(0, 1);
static STOP: AtomicBool = AtomicBool::new(false);

/// What the second node has been handed: how many of each, and the last's length, source and a checksum.
static GOT_EEC1: AtomicU32 = AtomicU32::new(0);
static GOT_ET1: AtomicU32 = AtomicU32::new(0);
static GOT_DM1: AtomicU32 = AtomicU32::new(0);
static GOT_PROPRIETARY: AtomicU32 = AtomicU32::new(0);
static LAST_LENGTH: AtomicU32 = AtomicU32::new(0);
static LAST_SOURCE: AtomicU32 = AtomicU32::new(0);
static LAST_DESTINATION: AtomicU32 = AtomicU32::new(0);
static LAST_SUM: AtomicU32 = AtomicU32::new(0);

fn bump(counter: &AtomicU32) {
    counter.store(counter.load(SeqCst) + 1, SeqCst);
}

fn sum(data: &[u8]) -> u32 {
    data.iter().enumerate().fold(0u32, |sum, (at, byte)| {
        sum.wrapping_mul(31).wrapping_add(u32::from(*byte) ^ at as u32)
    })
}

fn on_b(message: &Message) {
    match message.pgn {
        EEC1 => bump(&GOT_EEC1),
        ET1 => bump(&GOT_ET1),
        DM1 => bump(&GOT_DM1),
        PROPRIETARY_A => bump(&GOT_PROPRIETARY),
        _ => {}
    }
    LAST_LENGTH.store(message.data.len() as u32, SeqCst);
    LAST_SOURCE.store(u32::from(message.source), SeqCst);
    LAST_DESTINATION.store(u32::from(message.destination), SeqCst);
    LAST_SUM.store(sum(message.data), SeqCst);
}

fn node_b() {
    let mut node: Node = Node::open(&INBOX_B, controllers().1, name_b(), PREFERRED).unwrap();
    node.accept(EEC1).unwrap();
    node.accept(DM1).unwrap();
    node.accept(PROPRIETARY_A).unwrap();
    node.start().unwrap();
    B_READY.give();
    while !STOP.load(SeqCst) {
        node.poll(20, &mut on_b).unwrap();
        B_ADDRESS.store(node.address().map_or(0, u32::from), SeqCst);
    }
}

hermes::thread!(NODE_B, stack = 32768, priority = 12, node_b);

fn reset_counts() {
    for counter in [&GOT_EEC1, &GOT_ET1, &GOT_DM1, &GOT_PROPRIETARY, &LAST_LENGTH] {
        counter.store(0, SeqCst);
    }
}

/// Both nodes going, both after the same address, until each has one. The first node's here, on this thread.
fn both_claimed() -> Node {
    start_controllers();
    reset_counts();
    STOP.store(false, SeqCst);
    B_ADDRESS.store(0, SeqCst);
    let mut node: Node = Node::open(&INBOX_A, controllers().0, name_a(), PREFERRED).unwrap();
    NODE_B.start();
    B_READY.take(Timeout::from_millis(10_000)).unwrap();
    node.start().unwrap();
    let until = uptime_millis() + 3000;
    while (node.address().is_none() || B_ADDRESS.load(SeqCst) == 0) && uptime_millis() < until {
        node.poll(10, &mut |_| {}).unwrap();
    }
    node
}

fn done(node: Node) {
    drop(node);
    STOP.store(true, SeqCst);
    NODE_B.join();
}

/// Drives the first node a while, so that the second has time to take in what it's sent.
fn settle(node: &mut Node, count: &AtomicU32, want: u32) {
    let until = uptime_millis() + 3000;
    while count.load(SeqCst) < want && uptime_millis() < until {
        node.poll(10, &mut |_| {}).unwrap();
    }
}

fn pattern(length: usize) -> [u8; 1785] {
    let mut data = [0; 1785];
    for (at, byte) in data[..length].iter_mut().enumerate() {
        *byte = (at * 7 + (at >> 8)) as u8;
    }
    data
}

hermes::ktest! {
    fn the_lower_name_keeps_the_address_and_the_other_takes_another() {
        let node = both_claimed();
        assert_eq!(B_ADDRESS.load(SeqCst), u32::from(PREFERRED));
        assert_eq!(node.address(), Some(128));
        done(node);
    }

    fn single_frames_reach_the_node_that_keeps_to_their_group_and_no_other() {
        let mut node = both_claimed();
        node.send(3, EEC1, GLOBAL, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        node.send(6, ET1, GLOBAL, &[9; 8]).unwrap();
        node.send(3, EEC1, GLOBAL, &[8, 7, 6, 5, 4, 3, 2, 1]).unwrap();
        settle(&mut node, &GOT_EEC1, 2);
        assert_eq!(GOT_EEC1.load(SeqCst), 2);
        assert_eq!(GOT_ET1.load(SeqCst), 0, "not asked for");
        assert_eq!(LAST_SOURCE.load(SeqCst), 128);
        assert_eq!(LAST_SUM.load(SeqCst), sum(&[8, 7, 6, 5, 4, 3, 2, 1]));
        done(node);
    }

    fn a_broadcast_of_many_frames_arrives_whole() {
        let mut node = both_claimed();
        let data = pattern(100);
        node.send_and_wait(6, DM1, GLOBAL, &data[..100], 5000, &mut |_| {}).unwrap();
        settle(&mut node, &GOT_DM1, 1);
        assert_eq!(GOT_DM1.load(SeqCst), 1);
        assert_eq!(LAST_LENGTH.load(SeqCst), 100);
        assert_eq!(LAST_DESTINATION.load(SeqCst), u32::from(GLOBAL));
        assert_eq!(LAST_SUM.load(SeqCst), sum(&data[..100]));
        done(node);
    }

    fn many_frames_to_one_node_go_as_it_asks_for_them() {
        let mut node = both_claimed();
        let data = pattern(1785);
        let to = B_ADDRESS.load(SeqCst) as u8;
        node.send_and_wait(6, PROPRIETARY_A, to, &data, 10_000, &mut |_| {}).unwrap();
        settle(&mut node, &GOT_PROPRIETARY, 1);
        assert_eq!(GOT_PROPRIETARY.load(SeqCst), 1);
        assert_eq!(LAST_LENGTH.load(SeqCst), 1785);
        assert_eq!(LAST_DESTINATION.load(SeqCst), u32::from(PREFERRED));
        assert_eq!(LAST_SUM.load(SeqCst), sum(&data));
        // To a node that isn't there, nobody answers, and it's given up.
        assert_eq!(
            node.send_and_wait(6, PROPRIETARY_A, 0x55, &data[..50], 5000, &mut |_| {}),
            Err(Error::Aborted(hermes::j1939::AbortReason::TimedOut))
        );
        done(node);
    }

    fn nothing_is_sent_without_an_address() {
        start_controllers();
        let mut node: Node = Node::open(&INBOX_A, controllers().0, name_a(), PREFERRED).unwrap();
        assert_eq!(node.send(6, EEC1, GLOBAL, &[0; 8]), Err(Error::NoAddress));
        node.start().unwrap();
        assert_eq!(node.send(6, EEC1, GLOBAL, &[0; 8]), Err(Error::NoAddress));
        let until = uptime_millis() + 1000;
        while node.address().is_none() && uptime_millis() < until {
            node.poll(10, &mut |_| {}).unwrap();
        }
        assert_eq!(node.address(), Some(PREFERRED));
        assert_eq!(node.send(6, DM1, GLOBAL, &[0; 1786]), Err(Error::TooLong));
    }
}

hermes::ktest_main!("j1939");
