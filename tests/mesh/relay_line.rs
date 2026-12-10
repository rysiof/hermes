//! Four mesh nodes in a line on Renode's medium, each in range of the one before and the one after only, which
//! relay: each takes its address, 1 to 4, from its FICR's, and all are provisioned alike by their own hand, as
//! Zephyr's `samples/bluetooth/mesh` does on its button. Node 1 switches node 4's Generic OnOff Server, three hops
//! away: with TTL 3, which reaches it, and with TTL 2, which runs out at node 3. Then a segmented message each way
//! between them, its segments and their acknowledgments relayed. See docs/DESIGN.md §7.74.
#![no_std]
#![no_main]

use hermes::bluetooth::mesh::{self, Event, SendKey, model, status};
use hermes::bluetooth::{self, Service};
use hermes::println;

static NONE: [Service; 0] = [];
static MODELS: [u16; 4] = [model::CFG_SRV, model::HEALTH_SRV, model::ONOFF_SRV, model::ONOFF_CLI];
const NET_KEY: [u8; 16] = *b"Hermes mesh net!";
const APP_KEY: [u8; 16] = *b"Hermes mesh app!";
const FIRST: u16 = 1;
const LAST: u16 = 4;
/// An opcode no model here has: the transport layer acknowledges it all the same.
const LONG_OP: u8 = 0x7e;

fn await_sent(dst: u16) -> bool {
    matches!(
        mesh::wait_for(20_000, |e| matches!(e, Event::Sent { dst: d, .. } if *d == dst)),
        Some(Event::Sent { ok: true, .. })
    )
}

/// A long access message, three segments' worth.
fn long_message(from: u16) -> [u8; 30] {
    let mut m = [0u8; 30];
    m[0] = LONG_OP;
    for (i, b) in m[1..].iter_mut().enumerate() {
        *b = (from as u8).wrapping_mul(31).wrapping_add(i as u8);
    }
    m
}

hermes::ktest! {
    fn relays_down_the_line() {
        let me = bluetooth::enable(&NONE).unwrap();
        let address = u16::from(me.bytes[0]);
        assert!((FIRST..=LAST).contains(&address));
        mesh::init(&MODELS, 0x05f1, 0x4803, 0x0001).unwrap();
        let mut dev_key = [0u8; 16];
        dev_key[0] = address as u8;
        mesh::provision(NET_KEY, 0, 0, address, dev_key).unwrap();
        assert_eq!(mesh::app_key_add(0, 0, APP_KEY).unwrap(), status::SUCCESS);
        for m in [model::HEALTH_SRV, model::ONOFF_SRV, model::ONOFF_CLI] {
            assert_eq!(mesh::bind(m, 0).unwrap(), status::SUCCESS);
        }
        println!("node {:#06x} up", address);
        match address {
            FIRST => {
                // The others up first.
                hermes::time::sleep(2_000);
                // TTL 2: node 2 relays it at TTL 1, node 3 takes it as TTL 1 and relays it no further.
                let set = [0x82, 0x03, 0, 7];
                mesh::send(LAST, SendKey::App(0), Some(2), &set).unwrap();
                hermes::time::sleep(3_000);
                // TTL 3, acknowledged: it gets there, and so does the status back, relayed twice.
                let mut answered = false;
                for tid in 8..12 {
                    mesh::onoff_set(LAST, true, tid, true).unwrap();
                    if let Some(Event::OnOffStatus { src, on }) =
                        mesh::wait_for(5_000, |e| matches!(e, Event::OnOffStatus { .. }))
                    {
                        println!("OnOff status from {:#06x}: {}", src, on);
                        assert_eq!((src, on), (LAST, true));
                        answered = true;
                        break;
                    }
                }
                assert!(answered, "no status from the far end");
                // A segmented message to the far end, acknowledged back down the line.
                mesh::send(LAST, SendKey::App(0), None, &long_message(FIRST)).unwrap();
                assert!(await_sent(LAST), "segments to {:#06x} unacknowledged", LAST);
                println!("segmented message to {:#06x} acknowledged", LAST);
                // And one from it, which it sends once it's had this end's.
                assert!(
                    mesh::wait_for(30_000, |e| matches!(e, Event::Attention { .. })).is_some(),
                    "nothing from the far end"
                );
            }
            LAST => {
                // TTL 2 ran out: the first set never came, and the second did.
                let Some(Event::OnOffSet { src, on }) =
                    mesh::wait_for(30_000, |e| matches!(e, Event::OnOffSet { .. }))
                else {
                    panic!("never set");
                };
                println!("set {} by {:#06x}", on, src);
                assert_eq!((src, on), (FIRST, true));
                assert!(mesh::onoff());
                // A segmented message back, once the other end's had time for its own: its acknowledgment, and then
                // an Attention Set the other end waits for.
                hermes::time::sleep(8_000);
                mesh::send(FIRST, SendKey::App(0), None, &long_message(LAST)).unwrap();
                assert!(await_sent(FIRST), "segments to {:#06x} unacknowledged", FIRST);
                println!("segmented message to {:#06x} acknowledged", FIRST);
                mesh::send(FIRST, SendKey::App(0), Some(5), &[0x80, 0x06, 9]).unwrap();
                hermes::time::sleep(3_000);
            }
            _ => {
                // A relay, until the ends are done.
                hermes::time::sleep(40_000);
                println!("relay done");
            }
        }
    }
}

hermes::ktest_main!("mesh_relay_line");
