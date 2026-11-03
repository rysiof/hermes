// Two DroneCAN nodes, 10 on the main thread and 20 on a thread of its own, each on the controller the test
// file's `controllers` gives it. Then frames from a node 30 that isn't there, sent by hand, some of them
// damaged on purpose. The protocol's rules are tested on the host, against pydronecan's frames.

use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::SeqCst};
use hermes::dronecan::{Error, Health, Identity, Mode, Node, RxError, SoftwareVersion};
use hermes::sync::Semaphore;
use hermes::time::{Timeout, uptime_millis};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;
use hermes_kcore::can::dronecan::{ESC_RAW_COMMAND, GET_NODE_INFO, Header, Kind, NodeInfo, encode_raw_command, frames};

static NODE_A: Node = Node::new();
static NODE_B: Node = Node::new();
const ID_A: u8 = 10;
const ID_B: u8 = 20;
/// Nobody's, for frames sent by hand.
const ID_GHOST: u8 = 30;

static IDENTITY_A: Identity = Identity {
    name: "org.hermes.test.a",
    software: SoftwareVersion {
        major: 1,
        minor: 0,
        optional_field_flags: 0,
        vcs_commit: 0,
        image_crc: 0,
    },
    hardware: (1, 0),
    unique_id: [0xaa; 16],
};

static IDENTITY_B: Identity = Identity {
    name: "org.hermes.test.node-twenty",
    software: SoftwareVersion {
        major: 2,
        minor: 7,
        optional_field_flags: 3,
        vcs_commit: 0x824d_dfe0,
        image_crc: 0x0123_4567_89ab_cdef,
    },
    hardware: (5, 6),
    unique_id: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
};

static B_RUNNING: Semaphore = Semaphore::new(0, 1);

static RAW_COMMANDS: AtomicU32 = AtomicU32::new(0);
static RAW_SOURCE: AtomicU32 = AtomicU32::new(0);
static RAW_COUNT: AtomicU32 = AtomicU32::new(0);
static RAW_FIRST: AtomicI32 = AtomicI32::new(0);
static RAW_LAST: AtomicI32 = AtomicI32::new(0);

fn on_raw_command(source: u8, commands: &[i16]) {
    RAW_SOURCE.store(u32::from(source), SeqCst);
    RAW_COUNT.store(commands.len() as u32, SeqCst);
    RAW_FIRST.store(i32::from(commands.first().copied().unwrap_or(0)), SeqCst);
    RAW_LAST.store(i32::from(commands.last().copied().unwrap_or(0)), SeqCst);
    RAW_COMMANDS.fetch_add(1, SeqCst);
}

fn node_b() {
    let node = NODE_B.start(controllers().1, ID_B, &IDENTITY_B).unwrap();
    node.on_raw_command(on_raw_command).unwrap();
    B_RUNNING.give();
    loop {
        node.spin(1000).unwrap();
    }
}

hermes::thread!(NODE_B_THREAD, stack = 8192, priority = 6, node_b);

fn start_nodes() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !STARTED.swap(true, SeqCst) {
        start_controllers();
        NODE_A.start(controllers().0, ID_A, &IDENTITY_A).unwrap();
        NODE_B_THREAD.start();
        B_RUNNING.take(Timeout::from_millis(10_000)).unwrap();
    }
}

/// Spins node A until `done` or ten seconds have gone.
#[track_caller]
fn spin_until(done: impl Fn() -> bool) {
    let deadline = uptime_millis() + 10_000;
    while !done() {
        assert!(
            uptime_millis() < deadline,
            "it never happened: B has {:?}",
            NODE_B.stats()
        );
        NODE_A.spin(5).unwrap();
    }
}

/// Sends a RawCommand for twenty ESCs from the node that isn't there, frame by frame, after `damage` has had
/// its way with the frames.
fn send_ghost_command(first: i16, damage: impl Fn(usize, &mut [u8])) {
    static TRANSFER: AtomicU32 = AtomicU32::new(0);
    let commands: [i16; 20] = core::array::from_fn(|index| first + index as i16);
    let mut payload = [0; 35];
    let length = encode_raw_command(&commands, &mut payload).unwrap();
    let id = Header::message(8, ESC_RAW_COMMAND.id, ID_GHOST).id().unwrap();
    let transfer = TRANSFER.fetch_add(1, SeqCst) as u8;
    for (index, frame) in frames(&ESC_RAW_COMMAND, transfer, &payload[..length]).enumerate() {
        let mut data = frame.data;
        damage(index, &mut data[..usize::from(frame.length)]);
        let frame =
            hermes::can::Frame::data(hermes::can::Id::Extended(id), &data[..usize::from(frame.length)]).unwrap();
        controllers().0.send(&frame).unwrap();
    }
}

/// A GetNodeInfo response to node A, from `source`, sent by hand on the controller A can hear B's frames on.
fn send_forged_answer(source: u8, transfer_id: u8) {
    let status = hermes::dronecan::NodeStatus {
        uptime_sec: 1,
        health: Health::Ok,
        mode: Mode::Operational,
        sub_mode: 0,
        vendor_specific_status_code: 0,
    };
    let info = NodeInfo::new(status, IDENTITY_B.software, (0, 0), [0; 16], "org.hermes.forged").unwrap();
    let mut payload = [0; 128];
    let length = info.encode(&mut payload).unwrap();
    let header = Header {
        priority: 24,
        data_type: GET_NODE_INFO.id,
        kind: Kind::Response { destination: ID_A },
        source,
    };
    let id = hermes::can::Id::Extended(header.id().unwrap());
    for frame in frames(&GET_NODE_INFO, transfer_id, &payload[..length]) {
        controllers()
            .1
            .send(&hermes::can::Frame::data(id, frame.bytes()).unwrap())
            .unwrap();
    }
}

hermes::ktest! {
    fn each_node_hears_how_the_other_is_once_a_second() {
        start_nodes();
        NODE_A.set_health(Health::Warning);
        NODE_A.set_mode(Mode::Maintenance);
        NODE_A.set_vendor_status(0xbeef);
        // Both say so at once and then once a second: by two and a half, three times each.
        let until = uptime_millis() + 2500;
        while uptime_millis() < until {
            NODE_A.spin(until - uptime_millis()).unwrap();
        }
        let b = NODE_A.status_of(ID_B).unwrap().expect("B's status");
        assert_eq!(b.health, Health::Ok);
        assert_eq!(b.mode, Mode::Operational);
        assert!((1..=3).contains(&b.uptime_sec), "B's been up {} s", b.uptime_sec);
        let a = NODE_B.status_of(ID_A).unwrap().expect("A's status");
        assert_eq!(a.health, Health::Warning);
        assert_eq!(a.mode, Mode::Maintenance);
        assert_eq!(a.vendor_specific_status_code, 0xbeef);
        assert!((1..=3).contains(&a.uptime_sec), "A's been up {} s", a.uptime_sec);
        let stats = NODE_A.stats().unwrap();
        assert!((2..=4).contains(&stats.transfers), "{stats:?}");
        assert_eq!(stats.errors, 0);
        assert_eq!(NODE_A.status_of(ID_GHOST), Ok(None));
        // The loopback controller hands each node what it sent itself, which isn't news.
        assert_eq!(NODE_A.status_of(ID_A), Ok(None));
        assert_eq!(NODE_B.status_of(ID_B), Ok(None));
    }

    fn get_node_info_comes_back_in_frames_and_together() {
        start_nodes();
        // On the loopback controller, A sees what the damaged transfers' case sends too, once it looks.
        NODE_A.spin(50).unwrap();
        let errors = NODE_A.stats().unwrap().errors;
        let info = NODE_A.request_node_info(ID_B, 5000).unwrap();
        assert_eq!(info.name(), IDENTITY_B.name.as_bytes());
        assert_eq!(info.software, IDENTITY_B.software);
        assert_eq!((info.hardware_major, info.hardware_minor), IDENTITY_B.hardware);
        assert_eq!(info.unique_id, IDENTITY_B.unique_id);
        assert_eq!(info.status.health, Health::Ok);
        // Twice, for its transfer ID going round.
        let again = NODE_A.request_node_info(ID_B, 5000).unwrap();
        assert_eq!(again.name(), IDENTITY_B.name.as_bytes());
        assert_eq!(NODE_A.stats().unwrap().errors, errors);
    }

    fn nobody_answers_for_a_node_that_isnt_there() {
        start_nodes();
        assert_eq!(NODE_A.request_node_info(ID_GHOST, 300), Err(Error::TimedOut));
        assert_eq!(NODE_A.request_node_info(0, 300).unwrap_err(), Error::InvalidNodeId);
        // Stopped, it can start again, and only once.
        NODE_A.stop().unwrap();
        assert_eq!(NODE_A.stop(), Err(Error::NotStarted));
        assert_eq!(NODE_A.status_of(ID_B), Err(Error::NotStarted));
        NODE_A.start(controllers().0, ID_A, &IDENTITY_A).unwrap();
        assert_eq!(NODE_A.start(controllers().0, ID_A, &IDENTITY_A).err(), Some(Error::AlreadyStarted));
        assert_eq!(NODE_B.start(controllers().1, ID_B, &IDENTITY_B).err(), Some(Error::AlreadyStarted));
        // Started again, its next request has transfer ID 0. Answers to A that aren't to that are there for it
        // to find as it waits, from the right node with the wrong ID and from the wrong node with the right one,
        // and it mustn't take either.
        send_forged_answer(ID_GHOST, 7);
        send_forged_answer(ID_B, 0);
        assert_eq!(NODE_A.request_node_info(ID_GHOST, 300), Err(Error::TimedOut));
    }

    fn raw_commands_reach_the_other_node() {
        start_nodes();
        let before = RAW_COMMANDS.load(SeqCst);
        NODE_A.publish_raw_command(&[100, -100]).unwrap();
        spin_until(|| RAW_COMMANDS.load(SeqCst) == before + 1);
        assert_eq!(RAW_SOURCE.load(SeqCst), u32::from(ID_A));
        assert_eq!(RAW_COUNT.load(SeqCst), 2);
        assert_eq!((RAW_FIRST.load(SeqCst), RAW_LAST.load(SeqCst)), (100, -100));
        // Twenty of them is 35 bytes, and with the CRC, six frames.
        let commands: [i16; 20] = core::array::from_fn(|index| (index as i16 - 10) * 819);
        NODE_A.publish_raw_command(&commands).unwrap();
        spin_until(|| RAW_COMMANDS.load(SeqCst) == before + 2);
        assert_eq!(RAW_COUNT.load(SeqCst), 20);
        assert_eq!((RAW_FIRST.load(SeqCst), RAW_LAST.load(SeqCst)), (-8190, 7371));
        assert_eq!(NODE_A.publish_raw_command(&[8192]), Err(Error::Encode(hermes::dronecan::EncodeError::OutOfRange)));
    }

    fn damaged_transfers_are_turned_away_and_good_ones_still_come() {
        start_nodes();
        let before = RAW_COMMANDS.load(SeqCst);
        let errors = || NODE_B.stats().unwrap().errors;
        let start = errors();
        // A byte of the third frame's payload changed: the CRC in the first no longer agrees.
        send_ghost_command(1, |index, data| if index == 2 { data[0] ^= 0x40 });
        spin_until(|| errors() > start);
        assert_eq!(errors(), start + 1);
        assert_eq!(NODE_B.stats().unwrap().last_error, Some(RxError::Crc));
        // The second frame's toggle the same as the first's: refused there, and the four after belong to nothing.
        send_ghost_command(2, |index, data| if index == 1 { *data.last_mut().unwrap() ^= 0x20 });
        spin_until(|| errors() >= start + 6);
        assert_eq!(errors(), start + 6);
        assert_eq!(NODE_B.stats().unwrap().last_error, Some(RxError::NotStarted));
        // Another transfer's ID in the fourth: that, and the two after.
        send_ghost_command(3, |index, data| if index == 3 { *data.last_mut().unwrap() ^= 0x01 });
        spin_until(|| errors() >= start + 9);
        assert_eq!(errors(), start + 9);
        assert_eq!(RAW_COMMANDS.load(SeqCst), before);
        // And one as it should be.
        send_ghost_command(4, |_, _| {});
        spin_until(|| RAW_COMMANDS.load(SeqCst) == before + 1);
        assert_eq!(RAW_SOURCE.load(SeqCst), u32::from(ID_GHOST));
        assert_eq!((RAW_FIRST.load(SeqCst), RAW_LAST.load(SeqCst)), (4, 23));
        assert_eq!(errors(), start + 9);
        assert_eq!(NODE_B.stats().unwrap().dropped, 0);
    }
}
