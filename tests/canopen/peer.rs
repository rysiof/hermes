//! A CANopen node with a stranger for its master: python-canopen 2.4.1, on Linux's own CAN stack, through QEMU's
//! `can-host-socketcan` and a vcan interface, by `tests/canopen/master.py`. Both ends read the same EDS. This side
//! is the node and what its application does with process data; the far end checks every answer, and the run fails
//! if it says so.
#![no_std]
#![no_main]

use hermes::can::{self, Mode};
use hermes::canopen::{Event, Inbox, NmtState, Node, Options};
use hermes::settings;
use hermes::time::uptime_millis;
use hermes_kcore::storage::Flash;

const EDS: &str = include_str!("node.eds");

static INBOX: Inbox = Inbox::new();

#[derive(Default)]
struct Seen {
    syncs: u32,
    rpdos: [u32; 2],
    resets: u32,
    operational: u32,
    lost: u32,
    back: u32,
    finished: bool,
}

hermes::ktest! {
    fn python_canopen_is_the_master() {
        let mut flash = hermes::flash_map::open("canopen").unwrap();
        let size = flash.geometry().size;
        flash.erase(0, size).unwrap();
        settings::use_nvs("canopen").unwrap();

        let can = can::get("can0").unwrap();
        can.set_mode(Mode::Normal).unwrap();
        can.set_bitrate(500_000).unwrap();
        can.start().unwrap();
        // No more segments to a block than the controller's FIFO holds, as QEMU hands on in one burst whatever
        // Linux sent while it was held up: CANFD's and Xilinx CAN's hold 64 frames, an SJA1000's 64 bytes five.
        let block_size = if can.capabilities().fd { 16 } else { 4 };
        let options = Options { storage: true, block_size };
        let mut node: Node = Node::new(&INBOX, can);
        node.open(EDS, 5, options).unwrap();
        node.start().unwrap();

        let mut seen = Seen::default();
        let until = uptime_millis() + 150_000;
        while !seen.finished && uptime_millis() < until {
            node.poll(50, &mut |core, event| {
                let now = uptime_millis();
                match event {
                    Event::Sync(_) => {
                        seen.syncs += 1;
                        let count = u32::from_le_bytes(core.read(0x2000, 0).unwrap().try_into().unwrap());
                        core.write(0x2000, 0, &(count + 1).to_le_bytes(), now).unwrap();
                    }
                    // The outputs, looped back to the inputs, which go by TPDO 1 when they change.
                    Event::Rpdo(0) => {
                        seen.rpdos[0] += 1;
                        let outputs = core.read(0x6200, 1).unwrap()[0];
                        core.write(0x6000, 1, &[outputs], now).unwrap();
                    }
                    // The setpoint and offset, summed, which goes in TPDO 2 at the next SYNC.
                    Event::Rpdo(1) => {
                        seen.rpdos[1] += 1;
                        let setpoint = u16::from_le_bytes(core.read(0x2100, 0).unwrap().try_into().unwrap());
                        let offset = i32::from_le_bytes(core.read(0x2101, 0).unwrap().try_into().unwrap());
                        let sum = (i64::from(setpoint) + i64::from(offset)) as u32;
                        core.write(0x2200, 0, &sum.to_le_bytes(), now).unwrap();
                    }
                    Event::Reset(_) => seen.resets += 1,
                    Event::State(NmtState::Operational) => seen.operational += 1,
                    Event::HeartbeatLost(0x10) => seen.lost += 1,
                    Event::HeartbeatBack(0x10) => seen.back += 1,
                    Event::Written { index: 0x2002, sub: 0 } => {
                        seen.finished = core.read(0x2002, 0) == Some(&b"finished"[..]);
                    }
                    _ => {}
                }
            })
            .unwrap();
        }
        assert!(seen.finished, "the master never said it was done");
        assert!(seen.syncs >= 5, "{}", seen.syncs);
        assert!(seen.rpdos[0] >= 1 && seen.rpdos[1] >= 2, "{:?}", seen.rpdos);
        assert!(seen.operational >= 2, "{}", seen.operational);
        assert_eq!((seen.lost, seen.back), (1, 1));
        // Two of the master's, and however many it took to see the first boot-up.
        assert!(seen.resets >= 2, "{}", seen.resets);
        hermes::println!(
            "canopen: {} SYNCs, {:?} RPDOs, {} resets, under python-canopen",
            seen.syncs, seen.rpdos, seen.resets
        );
    }
}

hermes::ktest_main!("canopen_peer");
