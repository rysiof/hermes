//! A mesh provisioner: it provisions itself, then the first device whose unprovisioned beacon it hears, over
//! PB-ADV, gives it an application key, reads its composition data, binds each of its models but configuration's
//! to the key, and switches its Generic OnOff Server on and off. The device is Zephyr's own `samples/bluetooth/mesh`
//! or Hermes's `node.rs`. See docs/DESIGN.md §7.74.
#![no_std]
#![no_main]

use hermes::bluetooth::mesh::{self, Event, model, op, provisioner, status};
use hermes::bluetooth::{self, Service};
use hermes::println;

static NONE: [Service; 0] = [];
static MODELS: [u16; 4] = [model::CFG_SRV, model::CFG_CLI, model::HEALTH_SRV, model::ONOFF_CLI];
const NET_KEY: [u8; 16] = *b"Hermes mesh net!";
const APP_KEY: [u8; 16] = *b"Hermes mesh app!";

/// Sends a Configuration Client message, again if no status comes, until one does: the status.
fn configure(node: u16, status_op: u16, send: impl Fn() -> Result<(), bluetooth::Error>) -> u8 {
    for _ in 0..5 {
        while mesh::sending() {
            hermes::time::sleep(50);
        }
        send().unwrap();
        if let Some(Event::ConfigStatus { status, .. }) = mesh::wait_for(
            10_000,
            |e| matches!(e, Event::ConfigStatus { src, opcode, .. } if *src == node && *opcode == status_op),
        ) {
            return status;
        }
        println!("no status {:#06x} from {:#06x}: again", status_op, node);
    }
    panic!("node {:#06x} never answered", node);
}

hermes::ktest! {
    fn provisions_configures_and_switches_a_node() {
        let mut dev_key = [0u8; 16];
        let me = bluetooth::enable(&NONE).unwrap();
        dev_key[..6].copy_from_slice(&me.bytes);
        mesh::init(&MODELS, 0x05f1, 0x4802, 0x0001).unwrap();
        mesh::provision(NET_KEY, 0, 0, 0x0001, dev_key).unwrap();
        assert_eq!(mesh::app_key_add(0, 0, APP_KEY).unwrap(), status::SUCCESS);
        assert_eq!(mesh::bind(model::ONOFF_CLI, 0).unwrap(), status::SUCCESS);
        let Some(Event::UnprovisionedBeacon { uuid }) =
            mesh::wait_for(30_000, |e| matches!(e, Event::UnprovisionedBeacon { .. }))
        else {
            panic!("no device");
        };
        println!("unprovisioned beacon from {:02x?}", uuid);
        provisioner::provision_adv(uuid).unwrap();
        let Some(Event::NodeAdded { address, elements }) =
            mesh::wait_for(60_000, |e| matches!(e, Event::NodeAdded { .. } | Event::ProvisioningFailed { .. }))
        else {
            panic!("provisioning didn't finish");
        };
        println!("node {:#06x} added, {} element(s)", address, elements);

        let s = configure(address, op::APP_KEY_STATUS, || provisioner::app_key_add(address, 0, 0, &APP_KEY));
        assert_eq!(s, status::SUCCESS);
        println!("app key added");
        let s = configure(address, op::COMP_DATA_STATUS, || provisioner::comp_data_get(address));
        assert_eq!(s, status::SUCCESS);
        let mut comp = [0u8; 64];
        let (src, n) = provisioner::composition(&mut comp).unwrap();
        assert_eq!(src, address);
        // Page 0: CID, PID, VID, CRPL and features, then element 0's location and its SIG models.
        let cid = u16::from_le_bytes([comp[0], comp[1]]);
        let sig = usize::from(comp[12]);
        println!("composition: CID {:#06x}, {} SIG models, {} bytes", cid, sig, n);
        let mut bound_onoff = false;
        for i in 0..sig {
            let id = u16::from_le_bytes([comp[14 + 2 * i], comp[15 + 2 * i]]);
            if id == model::CFG_SRV || id == model::CFG_CLI {
                continue;
            }
            let s = configure(address, op::MOD_APP_STATUS, || provisioner::mod_app_bind(address, address, 0, id));
            println!("model {:#06x} bound: status {}", id, s);
            assert_eq!(s, status::SUCCESS);
            bound_onoff |= id == model::ONOFF_SRV;
        }
        assert!(bound_onoff, "no Generic OnOff Server");

        let mut tid = 0u8;
        for on in [true, false, true] {
            tid += 1;
            let mut answered = false;
            for _ in 0..3 {
                mesh::onoff_set(address, on, tid, true).unwrap();
                if let Some(Event::OnOffStatus { on: state, .. }) = mesh::wait_for(5_000, |e| {
                    matches!(e, Event::OnOffStatus { src, .. } if *src == address)
                }) {
                    println!("OnOff status from {:#06x}: {}", address, state);
                    assert_eq!(state, on);
                    answered = true;
                    break;
                }
            }
            assert!(answered, "no OnOff status");
        }
    }
}

hermes::ktest_main!("mesh_provisioner");
