//! A mesh node that a provisioner provisions over PB-ADV and configures: Zephyr's own `mesh_provisioner` sample, or
//! Hermes's `provisioner.rs`. It has the Configuration and Health Servers and the Generic OnOff Server and Client;
//! once its OnOff Client's bound to the key the provisioner gave, it switches every node on and off, and its own
//! OnOff Server is switched by whoever's client is out there. See docs/DESIGN.md §7.74.
#![no_std]
#![no_main]

use hermes::bluetooth::mesh::{self, ALL_NODES, Event, model};
use hermes::bluetooth::{self, Service};
use hermes::println;

static NONE: [Service; 0] = [];
static MODELS: [u16; 4] = [model::CFG_SRV, model::HEALTH_SRV, model::ONOFF_SRV, model::ONOFF_CLI];

/// Waits for `model` to be bound to a key, which a provisioner does once it's read the composition data.
fn bound(model_id: u16, timeout_ms: u64) -> Option<u16> {
    let end = hermes::time::uptime_millis() + timeout_ms;
    while hermes::time::uptime_millis() < end {
        if let Some(k) = mesh::bindings(model_id)[0] {
            return Some(k);
        }
        hermes::time::sleep(200);
    }
    None
}

hermes::ktest! {
    fn is_provisioned_configured_and_switched() {
        let me = bluetooth::enable(&NONE).unwrap();
        mesh::init(&MODELS, 0x05f1, 0x4801, 0x0001).unwrap();
        // The bearer has the one advertising set now: the application's own is refused, not silently replaced.
        assert_eq!(bluetooth::advertise(100, false, &[2, 1, 6], &[]), Err(bluetooth::Error::Busy));
        // A UUID of its own: "HE" and its address.
        let mut uuid = [0u8; 16];
        uuid[0] = b'H';
        uuid[1] = b'E';
        uuid[2..8].copy_from_slice(&me.bytes);
        mesh::prov_enable(uuid).unwrap();
        let Some(Event::Provisioned { address }) =
            mesh::wait_for(120_000, |e| matches!(e, Event::Provisioned { .. }))
        else {
            panic!("not provisioned");
        };
        println!("provisioned as {:#06x}", address);
        assert_eq!(mesh::address(), address);
        // Every model but configuration's is bound, the OnOff Client last, as the composition data lists them.
        let key = bound(model::ONOFF_CLI, 60_000).expect("never configured");
        assert_eq!(mesh::bindings(model::HEALTH_SRV)[0], Some(key));
        assert_eq!(mesh::bindings(model::ONOFF_SRV)[0], Some(key));
        println!("configured: models bound to app key {}", key);
        // Switches every node's OnOff Server, acknowledged, every two seconds, and hears the statuses of those that
        // have one; until another node's client has switched this one's server, on and off.
        let mut tid = 0u8;
        let mut set_by = None;
        let mut seen = [false; 2];
        let end = hermes::time::uptime_millis() + 60_000;
        let mut next_send = 0;
        while hermes::time::uptime_millis() < end && seen != [true; 2] {
            let now = hermes::time::uptime_millis();
            if now >= next_send {
                tid = tid.wrapping_add(1);
                mesh::onoff_set(ALL_NODES, tid & 1 == 1, tid, true).unwrap();
                next_send = now + 2_000;
            }
            match mesh::next_event(200) {
                Some(Event::OnOffSet { src, on }) if src != address => {
                    println!("set {} by {:#06x}", on, src);
                    set_by = Some(src);
                    seen[usize::from(on)] = true;
                    assert_eq!(mesh::onoff(), on);
                }
                Some(Event::OnOffStatus { src, on }) => println!("OnOff status from {:#06x}: {}", src, on),
                _ => {}
            }
        }
        assert_eq!(seen, [true; 2], "not switched by another node");
        println!("switched by {:#06x}", set_by.unwrap_or(0));
        // Two more of its own, for whoever's answered already to hear.
        for _ in 0..2 {
            tid = tid.wrapping_add(1);
            mesh::onoff_set(ALL_NODES, tid & 1 == 1, tid, true).unwrap();
            hermes::time::sleep(2_000);
        }
    }
}

hermes::ktest_main!("mesh_node");
