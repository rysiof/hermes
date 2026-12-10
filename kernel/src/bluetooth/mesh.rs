//! Bluetooth Mesh, Zephyr's `subsys/bluetooth/mesh` and `bt_mesh_*`, on the advertising bearer: a node that a
//! provisioner provisions over PB-ADV and configures, with the Configuration and Health Servers and whatever models
//! the application names, the Generic OnOff Server and Client among them; or a provisioner itself. The node is
//! `hermes_kcore::bluetooth::mesh`'s, in a static, driven by the host's thread: every non-connectable advertising
//! report goes to it, and what it sends goes out as non-connectable advertising beside the scanning, one
//! advertisement at a time, as Zephyr's advertising bearer does. See docs/DESIGN.md §7.74.
//!
//! ```ignore
//! bluetooth::enable(&[])?;
//! mesh::init(&[model::CFG_SRV, model::HEALTH_SRV, model::ONOFF_SRV], 0x05f1, 1, 1)?;
//! mesh::prov_enable(uuid);
//! mesh::wait_for(60_000, |e| matches!(e, Event::Provisioned { .. }));
//! ```

use super::{Error, Host, RADIO, run};
use crate::sync::{Locked, Semaphore};
use crate::time::Timeout;
use core::sync::atomic::{AtomicBool, Ordering};
use hermes_drivers::bluetooth::nrf_radio;
use hermes_kcore::bluetooth::Queue;
use hermes_kcore::bluetooth::mesh::crypto::{Crypto, cmac_with};
use hermes_kcore::bluetooth::mesh::prov::{ProvCrypto, ProvData};
use hermes_kcore::bluetooth::mesh::{Config, Mesh};

pub use hermes_kcore::bluetooth::mesh::access::{model, op, status};
pub use hermes_kcore::bluetooth::mesh::{ALL_NODES, Event, SendKey};

/// Mesh's AES: the chip's ECB, as the link layer's CCM has it; and AES-CMAC on it.
fn ecb(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    nrf_radio::ecb_encrypt(RADIO.ecb, key, block)
}

fn ecb_cmac(key: &[u8; 16], message: &[u8]) -> [u8; 16] {
    cmac_with(ecb, key, message)
}

const CRYPTO: ProvCrypto = ProvCrypto {
    mesh: Crypto {
        aes: ecb,
        cmac: ecb_cmac,
    },
    public_key: hermes_crypto::p256::ecdh_public_key,
    dh: hermes_crypto::p256::ecdh,
    random: super::random,
};

const fn config(models: &'static [u16], cid: u16, pid: u16, vid: u16) -> Config {
    Config {
        crypto: Some(CRYPTO),
        cid,
        pid,
        vid,
        models,
        relay: cfg!(CONFIG_BT_MESH_RELAY),
        static_oob: None,
    }
}

/// The node, a few KiB, made in place.
static MESH: Locked<Mesh> = Locked::new(Mesh::new(config(&[], 0, 0, 0)));
static ACTIVE: AtomicBool = AtomicBool::new(false);
static EVENTS: Locked<Queue<Event, 16>> = Locked::new(Queue::new());
static EVENT_COUNT: Semaphore = Semaphore::new(0, 16);
/// When the advertisement being sent is done with, if one is.
static SENDING_UNTIL: Locked<Option<u32>> = Locked::new(None);

/// Scanning's interval and window, continuous, as Zephyr's mesh scans.
const SCAN_MS: u32 = 30;

fn now_ms() -> u32 {
    crate::time::uptime_millis() as u32
}

fn due(now: u32, at: u32) -> bool {
    now.wrapping_sub(at) as i32 >= 0
}

fn take_events(mesh: &mut Mesh) {
    while let Some(e) = mesh.take_event() {
        if let Ok(mut q) = EVENTS.lock(Timeout::Forever) {
            if q.is_full() {
                q.pop();
            } else {
                EVENT_COUNT.give();
            }
            let _ = q.push(e);
        }
    }
}

/// Whether the node's been made, so that the host's thread hands it what's heard.
pub(super) fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// A non-connectable advertiser's report: the host's thread's, with the host held.
pub(super) fn heard(data: &[u8]) {
    if let Ok(mut m) = MESH.lock(Timeout::Forever) {
        m.received(data, now_ms());
        take_events(&mut m);
    }
}

/// Runs the node's timers, and starts and stops the advertising that carries what it sends: the host's thread's,
/// with the host held. Whether it gave the host commands.
pub(super) fn bearer(host: &mut Host) -> bool {
    if !active() {
        return false;
    }
    let now = now_ms();
    let Ok(mut m) = MESH.lock(Timeout::Forever) else {
        return false;
    };
    m.tick(now);
    take_events(&mut m);
    let Ok(mut until) = SENDING_UNTIL.lock(Timeout::Forever) else {
        return false;
    };
    let mut commanded = false;
    if let Some(end) = *until {
        if !due(now, end) {
            return false;
        }
        host.stop_advertising();
        *until = None;
        commanded = true;
    }
    if let Some(adv) = m.take_adv() {
        // Each event's a 20 ms interval and advDelay's 0 to 10 ms apart: enough time for `transmits` of them.
        let interval = u32::from(adv.interval_ms);
        host.advertise(interval, false, adv.data.as_slice(), &[]);
        *until = Some(now.wrapping_add(u32::from(adv.transmits) * (interval + 10)));
        commanded = true;
    }
    commanded
}

/// How long the host's thread may sleep before the node or its bearer want it, in milliseconds.
pub(super) fn wait_ms() -> Option<u64> {
    if !active() {
        return None;
    }
    let now = now_ms();
    let mut next = MESH.lock(Timeout::Forever).ok().and_then(|m| m.deadline());
    if let Some(end) = SENDING_UNTIL.lock(Timeout::Forever).ok().and_then(|u| *u)
        && next.is_none_or(|n| end.wrapping_sub(now) as i32 <= n.wrapping_sub(now) as i32)
    {
        next = Some(end);
    }
    next.map(|n| u64::from((n.wrapping_sub(now) as i32).max(1) as u32))
}

/// Has the host's thread look at the node: after a call that gave it something to send.
fn kick() {
    super::news();
}

fn with<R>(body: impl FnOnce(&mut Mesh, u32) -> R) -> Result<R, Error> {
    let r = {
        let mut m = MESH.lock(Timeout::Forever).map_err(|_| Error::NotReady)?;
        let r = body(&mut m, now_ms());
        take_events(&mut m);
        r
    };
    kick();
    Ok(r)
}

fn ok(sent: bool) -> Result<(), Error> {
    if sent { Ok(()) } else { Err(Error::Busy) }
}

/// Makes the node, with element 0's SIG `models`, the Configuration Server first, and composition data page 0's
/// company, product and version, and starts scanning for it, as Zephyr's `bt_mesh_init`. After
/// [`super::enable`].
pub fn init(models: &'static [u16], cid: u16, pid: u16, vid: u16) -> Result<(), Error> {
    with(|m, _| m.set_config(config(models, cid, pid, vid)))?;
    ACTIVE.store(true, Ordering::Release);
    run(|h| h.scan(false, SCAN_MS, SCAN_MS, false))
}

/// Sends unprovisioned device beacons with `uuid` and waits to be provisioned over PB-ADV, as Zephyr's
/// `bt_mesh_prov_enable(BT_MESH_PROV_ADV)`: [`Event::Provisioned`] says when it has been.
#[cfg(CONFIG_BT_MESH_PROVISIONEE)]
pub fn prov_enable(uuid: [u8; 16]) -> Result<(), Error> {
    with(|m, now| m.prov_enable(uuid, now))
}

/// Provisions this node by its own hand, as Zephyr's `bt_mesh_provision`: what a provisioner does first.
pub fn provision(
    net_key: [u8; 16],
    net_index: u16,
    iv_index: u32,
    address: u16,
    dev_key: [u8; 16],
) -> Result<(), Error> {
    let data = ProvData {
        net_key,
        key_index: net_index,
        flags: 0,
        iv_index,
        address,
    };
    ok(with(|m, now| m.provision(data, dev_key, now))?)
}

/// This node's own application key, as Zephyr's `bt_mesh_app_key_add`: a Configuration Server status code.
pub fn app_key_add(net_index: u16, app_index: u16, key: [u8; 16]) -> Result<u8, Error> {
    with(|m, _| m.app_key_add(net_index, app_index, key))
}

/// Binds one of this node's models to an application key: a status code.
pub fn bind(model_id: u16, app_index: u16) -> Result<u8, Error> {
    with(|m, _| m.bind(model_id, app_index))
}

/// Subscribes one of this node's models to a group: a status code.
pub fn subscribe(model_id: u16, group: u16) -> Result<u8, Error> {
    with(|m, _| m.subscribe(model_id, group))
}

/// Whether this node relays, if it can, `BT_MESH_RELAY`.
pub fn set_relay(on: bool) -> Result<(), Error> {
    with(|m, _| m.set_relay(on))
}

pub fn is_provisioned() -> bool {
    with(|m, _| m.is_provisioned()).unwrap_or(false)
}

/// This node's unicast address, once it's provisioned.
pub fn address() -> u16 {
    with(|m, _| m.address()).unwrap_or(0)
}

/// The application keys a model's bound to.
pub fn bindings(model_id: u16) -> [Option<u16>; 2] {
    with(|m, _| m.model(model_id).map_or([None; 2], |s| s.keys)).unwrap_or([None; 2])
}

/// The Generic OnOff Server's state.
pub fn onoff() -> bool {
    with(|m, _| m.onoff()).unwrap_or(false)
}

/// Sends an access message, its opcode and parameters, from element 0, under `key`, with the Default TTL or `ttl`.
pub fn send(dst: u16, key: SendKey, ttl: Option<u8>, payload: &[u8]) -> Result<(), Error> {
    ok(with(|m, _| m.send_access(dst, key, ttl, payload))?)
}

/// Whether a segmented message is still being sent: one at a time is.
pub fn sending() -> bool {
    with(|m, _| m.sending()).unwrap_or(false)
}

/// Generic OnOff Set from the Generic OnOff Client, under the key it's bound to.
pub fn onoff_set(dst: u16, on: bool, tid: u8, acknowledged: bool) -> Result<(), Error> {
    ok(with(|m, _| m.onoff_set(dst, on, tid, acknowledged))?)
}

/// Generic OnOff Get from the Generic OnOff Client.
pub fn onoff_get(dst: u16) -> Result<(), Error> {
    ok(with(|m, _| m.onoff_get(dst))?)
}

/// The next thing that's happened, waiting up to `timeout_ms` for it.
pub fn next_event(timeout_ms: u64) -> Option<Event> {
    EVENT_COUNT.take(Timeout::from_millis(timeout_ms)).ok()?;
    EVENTS.lock(Timeout::Forever).ok()?.pop()
}

/// Waits up to `timeout_ms` for an event that `want` takes; the others are dropped.
pub fn wait_for(timeout_ms: u64, want: impl Fn(&Event) -> bool) -> Option<Event> {
    let deadline = crate::time::uptime_millis() + timeout_ms;
    loop {
        let left = deadline.saturating_sub(crate::time::uptime_millis());
        let e = next_event(left)?;
        if want(&e) {
            return Some(e);
        }
    }
}

/// A provisioner's, `BT_MESH_PROVISIONER`: provisioning others over PB-ADV and configuring them with the
/// Configuration Client, as Zephyr's `bt_mesh_provision_adv` and `bt_mesh_cfg_cli_*`, each of which returns once
/// it's sent: [`Event::NodeAdded`] and [`Event::ConfigStatus`] say how it went.
#[cfg(CONFIG_BT_MESH_PROVISIONER)]
pub mod provisioner {
    use super::*;

    /// Provisions the device with `uuid`, giving it the next free address.
    pub fn provision_adv(uuid: [u8; 16]) -> Result<(), Error> {
        let mut id = [0u8; 4];
        super::super::random(&mut id);
        ok(with(|m, now| m.provision_adv(uuid, u32::from_be_bytes(id), now))?)
    }

    pub fn app_key_add(node: u16, net_index: u16, app_index: u16, key: &[u8; 16]) -> Result<(), Error> {
        ok(with(|m, _| m.cfg_app_key_add(node, net_index, app_index, key))?)
    }

    pub fn comp_data_get(node: u16) -> Result<(), Error> {
        ok(with(|m, _| m.cfg_comp_data_get(node))?)
    }

    /// The last Composition Data Status heard: its source, and page 0's data, into `out`, and its length.
    pub fn composition(out: &mut [u8]) -> Option<(u16, usize)> {
        with(|m, _| {
            m.composition().map(|(src, data)| {
                let n = data.len().min(out.len());
                out[..n].copy_from_slice(&data[..n]);
                (src, n)
            })
        })
        .ok()
        .flatten()
    }

    pub fn mod_app_bind(node: u16, element: u16, app_index: u16, model_id: u16) -> Result<(), Error> {
        ok(with(|m, _| m.cfg_mod_app_bind(node, element, app_index, model_id))?)
    }

    pub fn mod_sub_add(node: u16, element: u16, group: u16, model_id: u16) -> Result<(), Error> {
        ok(with(|m, _| m.cfg_mod_sub_add(node, element, group, model_id))?)
    }

    pub fn relay_set(node: u16, on: bool) -> Result<(), Error> {
        ok(with(|m, _| m.cfg_relay_set(node, on))?)
    }
}
