//! Bluetooth Low Energy, as Zephyr's `subsys/bluetooth`: GAP's roles, a GATT server and client, over a host that
//! talks HCI to a controller in the same image, the link layer on the board's radio. See docs/DESIGN.md §7.49.
//!
//! The host runs on a thread of its own, woken when the controller has something for it, so a GATT server
//! answers whatever the application is doing. Calls here hold the host for as long as it takes to hand the
//! controller its commands, which it answers at once, and a GATT client's waits for the server's answer.
//!
//! ```ignore
//! static HEART_RATE: [Characteristic; 1] = [...];
//! static SERVICES: [Service; 1] = [Service { uuid: Uuid::U16(0x180d), characteristics: &HEART_RATE }];
//! let me = hermes::bluetooth::enable(&SERVICES)?;
//! hermes::bluetooth::advertise(100, true, &data, &[])?;
//! while let Some(event) = hermes::bluetooth::next_event(10_000) { ... }
//! ```
//!
//! A connection is its handle, a [`Conn`], which [`Event::Connected`] gives and what's about one says: up to
//! `BT_MAX_CONN` at once, in either role, §7.67.

#[cfg(CONFIG_BT_MESH)]
pub mod mesh;

use crate::sync::{Locked, Semaphore};
use crate::time::Timeout;
use hermes_drivers::bluetooth::nrf_radio::{self, Peripherals};
use hermes_kcore::bluetooth::Queue;
use hermes_kcore::bluetooth::host::HostConfig;

/// Room for credit-based channels only if they're built: each is some 540 bytes, and the host's made on the stack.
const CHANNELS: usize = if cfg!(CONFIG_BT_L2CAP_DYNAMIC_CHANNEL) {
    hermes_kcore::bluetooth::host::MAX_CHANNELS
} else {
    0
};
type Host = hermes_kcore::bluetooth::host::Host<CHANNELS>;

pub use hermes_drivers::bluetooth::nrf_radio::Stats;
pub use hermes_kcore::bluetooth::chsel::ChannelMap;
pub use hermes_kcore::bluetooth::gap;
pub use hermes_kcore::bluetooth::gatt::{
    Characteristic, INDICATE, NOTIFY, READ, ServerEvent, Service, WRITE, WRITE_WITHOUT_RESPONSE,
};
pub use hermes_kcore::bluetooth::host::{Bond, Found, HostEvent as Event, cccd_of, find_characteristic};
pub use hermes_kcore::bluetooth::ll::{ConnParams, Role};
pub use hermes_kcore::bluetooth::{Address, Uuid};

/// A connection: HCI's handle for it, as Zephyr's `struct bt_conn *` is.
pub type Conn = u16;

/// What a call can come to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// [`enable`] hasn't been called, or no connection's up for what needs one.
    NotReady,
    /// A procedure's already under way, or what was asked can't be done in this state.
    Busy,
    /// The controller refused a command: its opcode, and HCI's status.
    Hci {
        opcode: u16,
        status: u8,
    },
    /// The ATT server's error code for a request.
    Att(u8),
    /// What was asked for wasn't built: its role's Kconfig symbol is off.
    NotSupported,
    TimedOut,
}

macro_rules! radio_peripherals {
    ($node:ident) => {
        const RADIO: Peripherals = {
            use hermes_dt::nodes::$node as n;
            Peripherals {
                radio: n::REG_ADDR,
                timer: n::TIMER::REG_ADDR,
                wake_timer: n::WAKE_TIMER::REG_ADDR,
                ppi: n::PPI::REG_ADDR,
                rng: n::RNG::REG_ADDR,
                clock: n::CLOCK::REG_ADDR,
                ficr: n::FICR::REG_ADDR,
                ecb: n::ECB::REG_ADDR,
            }
        };
        crate::irq_connect!(hermes_dt::nodes::$node, nrf_radio::on_radio_interrupt);
        crate::irq_connect!(hermes_dt::nodes::$node::WAKE_TIMER, nrf_radio::on_wake_interrupt);
    };
}

hermes_dt::dt_foreach_okay_nordic_nrf_radio!(radio_peripherals);

static HOST: Locked<Option<Host>> = Locked::new(None);
/// Given when the controller has something for the host.
static NEWS: Semaphore = Semaphore::new(0, 1);
/// What the application's to hear, and how much of it there is.
static EVENTS: Locked<Queue<Event, 32>> = Locked::new(Queue::new());
static EVENT_COUNT: Semaphore = Semaphore::new(0, 32);
/// The end of a GATT client's procedure, and its result.
static DONE: Semaphore = Semaphore::new(0, 1);
static DONE_RESULT: Locked<Option<Result<(), u8>>> = Locked::new(None);
/// A command that failed while a call was handing them over.
static FAILED: Locked<Option<(u16, u8)>> = Locked::new(None);

/// How many bonds are kept, `BT_MAX_PAIRED`.
#[cfg(CONFIG_BT_SMP)]
const MAX_PAIRED: usize = hermes_config::BT_MAX_PAIRED as usize;
#[cfg(not(CONFIG_BT_SMP))]
const MAX_PAIRED: usize = 1;

/// How long a GATT client's procedure may take: the server answers in a connection event or two.
#[cfg(CONFIG_BT_GATT_CLIENT)]
const PROCEDURE_MS: u64 = 10_000;

/// SMP's cryptography: kernel/crypto's AES-CMAC and P-256.
#[cfg(CONFIG_BT_SMP)]
const SMP: Option<hermes_kcore::bluetooth::smp::Crypto> = Some(hermes_kcore::bluetooth::smp::Crypto {
    cmac: hermes_crypto::cmac::aes_cmac,
    public_key: hermes_crypto::p256::ecdh_public_key,
    dh: hermes_crypto::p256::ecdh,
});
#[cfg(not(CONFIG_BT_SMP))]
const SMP: Option<hermes_kcore::bluetooth::smp::Crypto> = None;

/// The link layer's AES, for its CCM: the chip's ECB. kernel/crypto's, in software, takes some 1.6 ms of Renode's
/// virtual time for a PDU's decryption and its answer's encryption, where the answer has to go at 150 µs:
/// docs/DESIGN.md §7.67.
#[cfg(CONFIG_BT_CTLR_LE_ENC)]
const AES: Option<hermes_kcore::bluetooth::ccm::Aes> = Some(ecb_encrypt);

#[cfg(CONFIG_BT_CTLR_LE_ENC)]
fn ecb_encrypt(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    nrf_radio::ecb_encrypt(RADIO.ecb, key, block)
}
#[cfg(not(CONFIG_BT_CTLR_LE_ENC))]
const AES: Option<hermes_kcore::bluetooth::ccm::Aes> = None;

fn news() {
    NEWS.give();
}

/// The bonds as settings keep them, `bt/bond/0` and on, one each, under `BT_SETTINGS`; and this device's IRK, as
/// `bt/irk`, so that a peer that has it still knows this device after a reset. Zephyr keeps `bt/keys/<address>`
/// and `bt/id`; this keeps slots, as settings here are read by key.
#[cfg(CONFIG_BT_SETTINGS)]
mod store {
    use super::*;
    use crate::settings;
    use hermes_kcore::bluetooth::host::MAX_BONDS;

    fn key(i: usize, out: &mut [u8; 12]) -> &str {
        out[..8].copy_from_slice(b"bt/bond/");
        out[8] = b'0' + i as u8;
        core::str::from_utf8(&out[..9]).unwrap_or("bt/bond/0")
    }

    /// What's stored, into the host.
    pub fn load(host: &mut Host) {
        let mut name = [0u8; 12];
        for i in 0..MAX_BONDS {
            let mut b = [0u8; 39];
            if let Ok(n) = settings::read_one(key(i, &mut name), &mut b)
                && let Some(bond) = Bond::from_bytes(&b[..n.min(39)])
            {
                host.add_bond(bond);
            }
        }
    }

    /// The host's bonds, all of them, in place of what was stored.
    pub fn save(host: &Host) {
        let mut name = [0u8; 12];
        let mut i = 0;
        for bond in host.bonds() {
            let mut b = [0u8; 39];
            let n = bond.to_bytes(&mut b);
            let _ = settings::save_one(key(i, &mut name), &b[..n]);
            i += 1;
        }
        for j in i..MAX_BONDS {
            let _ = settings::delete(key(j, &mut name));
        }
    }

    /// The IRK that's stored, or a new one, stored.
    pub fn irk() -> [u8; 16] {
        let mut irk = [0u8; 16];
        if settings::read_one("bt/irk", &mut irk) == Ok(16) {
            return irk;
        }
        random(&mut irk);
        let _ = settings::save_one("bt/irk", &irk);
        irk
    }
}

fn random(out: &mut [u8]) {
    nrf_radio::random_from(RADIO.rng, out);
}

/// How often the host's thread wakes with no news, for L2CAP's response timer.
const TICK_MS: u64 = 250;

fn rx_thread() {
    loop {
        #[cfg_attr(not(CONFIG_BT_MESH), allow(unused_mut))]
        let mut wait = cfg!(CONFIG_BT_L2CAP_DYNAMIC_CHANNEL).then_some(TICK_MS);
        // Mesh's timers and its bearer's advertising want it when they want it.
        #[cfg(CONFIG_BT_MESH)]
        if let Some(ms) = mesh::wait_ms() {
            wait = Some(wait.map_or(ms, |w| w.min(ms)));
        }
        let _ = NEWS.take(wait.map_or(Timeout::Forever, Timeout::from_millis));
        if let Ok(mut host) = HOST.lock(Timeout::Forever)
            && let Some(host) = host.as_mut()
        {
            pump(host);
        }
    }
}

crate::thread!(
    BT_RX,
    stack = hermes_config::BT_RX_STACK_SIZE as usize,
    priority = hermes_config::BT_RX_PRIO as u8,
    rx_thread
);

/// Moves packets between the host and the controller until neither has any, and hands on what the host says; and
/// with mesh, what's heard to it, and what it sends to the advertising, until that's done too.
fn pump(host: &mut Host) {
    if cfg!(CONFIG_BT_L2CAP_DYNAMIC_CHANNEL) {
        host.tick(crate::time::uptime_millis() as u32);
    }
    loop {
        exchange(host);
        handle_events(host);
        if !bearer(host) {
            break;
        }
    }
}

/// Mesh's advertising bearer's turn, with mesh: whether it gave the host commands, so that they go.
fn bearer(_host: &mut Host) -> bool {
    #[cfg(CONFIG_BT_MESH)]
    return mesh::bearer(_host);
    #[cfg(not(CONFIG_BT_MESH))]
    false
}

fn exchange(host: &mut Host) {
    loop {
        let mut moved = false;
        while let Some((kind, packet)) = host.to_controller() {
            nrf_radio::with(|c, now| c.from_host(kind, packet.as_slice(), now));
            moved = true;
        }
        while let Some((kind, packet)) = nrf_radio::with(|c, _| c.to_host()) {
            host.from_controller(kind, packet.as_slice());
            moved = true;
        }
        if !moved {
            break;
        }
    }
}

fn handle_events(host: &mut Host) {
    while let Some(e) = host.take_event() {
        match e {
            Event::Ready => {}
            // A non-connectable advertiser's report is mesh's, once it's started.
            #[cfg(CONFIG_BT_MESH)]
            Event::AdvReport { kind: 0x03, data, .. } if mesh::active() => mesh::heard(data.as_slice()),
            #[cfg(CONFIG_BT_SETTINGS)]
            Event::Bonded { conn, bond } => {
                store::save(host);
                queue_event(Event::Bonded { conn, bond });
            }
            Event::CommandFailed { opcode, status } => {
                if let Ok(mut f) = FAILED.lock(Timeout::Forever) {
                    *f = Some((opcode, status));
                }
            }
            Event::ClientDone { result } => {
                if let Ok(mut d) = DONE_RESULT.lock(Timeout::Forever) {
                    *d = Some(result);
                }
                DONE.give();
            }
            e => queue_event(e),
        }
    }
}

/// For the application to take.
fn queue_event(e: Event) {
    if let Ok(mut q) = EVENTS.lock(Timeout::Forever) {
        if q.is_full() {
            // The oldest goes, as a controller's queue loses advertising reports.
            q.pop();
        } else {
            EVENT_COUNT.give();
        }
        let _ = q.push(e);
    }
}

/// Does `body` to the host, and hands whatever commands it made to the controller, which answers them at once.
fn run<R>(body: impl FnOnce(&mut Host) -> R) -> Result<R, Error> {
    let mut guard = HOST.lock(Timeout::Forever).map_err(|_| Error::NotReady)?;
    let host = guard.as_mut().ok_or(Error::NotReady)?;
    if let Ok(mut f) = FAILED.lock(Timeout::Forever) {
        *f = None;
    }
    let result = body(host);
    pump(host);
    drop(guard);
    match FAILED.lock(Timeout::Forever).ok().and_then(|mut f| f.take()) {
        Some((opcode, status)) => Err(Error::Hci { opcode, status }),
        None => Ok(result),
    }
}

/// The host, made and put in its static: a function of its own, never inlined, so that its frame, with the host's
/// temporaries in it, isn't on the stack beneath the controller's while the radio's driver makes that. Together
/// they ran a 40 KiB main stack into its guard (§7.73).
#[inline(never)]
fn make_host(services: &'static [Service], address: Address) -> Result<(), Error> {
    let mut host = HOST.lock(Timeout::Forever).map_err(|_| Error::NotReady)?;
    #[cfg(CONFIG_BT_SETTINGS)]
    let irk = store::irk();
    #[cfg(not(CONFIG_BT_SETTINGS))]
    let irk = {
        let mut irk = [0u8; 16];
        random(&mut irk);
        irk
    };
    *host = Some(Host::new(HostConfig {
        address,
        services,
        smp: SMP,
        random,
        keys: hermes_kcore::bluetooth::smp::Local {
            bondable: cfg!(CONFIG_BT_BONDABLE),
            irk,
            identity: address,
        },
        max_bonds: MAX_PAIRED,
        dynamic_channels: cfg!(CONFIG_BT_L2CAP_DYNAMIC_CHANNEL),
    }));
    // In place: the host's too big to move about on the stack.
    #[cfg(CONFIG_BT_SETTINGS)]
    if let Some(h) = host.as_mut() {
        store::load(h);
    }
    Ok(())
}

/// Starts the radio, the controller and the host, with `services` as the GATT server's database. Returns the
/// chip's own address, which it advertises and connects with.
pub fn enable(services: &'static [Service]) -> Result<Address, Error> {
    let max_conn = hermes_config::BT_MAX_CONN as usize;
    let address = nrf_radio::init(&RADIO, cfg!(CONFIG_BT_CTLR_CHAN_SEL_2), AES, max_conn, news);
    make_host(services, address)?;
    BT_RX.start();
    // The first hands over the commands that bring the controller up, and takes its answers.
    run(|_| ())?;
    if !run(|h| h.is_ready())? {
        return Err(Error::NotReady);
    }
    Ok(address)
}

/// The next thing that's happened, waiting up to `timeout_ms` for it.
pub fn next_event(timeout_ms: u64) -> Option<Event> {
    EVENT_COUNT.take(Timeout::from_millis(timeout_ms)).ok()?;
    EVENTS.lock(Timeout::Forever).ok()?.pop()
}

/// Waits up to `timeout_ms` for an event that `want` takes, returning it; the others are dropped.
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

/// What the radio's driver has seen.
pub fn radio_stats() -> Stats {
    nrf_radio::stats()
}

/// Advertises every `interval_ms`, with `data` and, to an active scanner's request, `scan_response`: connectable
/// if `connectable`, which needs the peripheral role. Busy once [`mesh::init`] has the one advertising set for
/// its bearer.
#[cfg(CONFIG_BT_BROADCASTER)]
pub fn advertise(interval_ms: u32, connectable: bool, data: &[u8], scan_response: &[u8]) -> Result<(), Error> {
    if connectable && !cfg!(CONFIG_BT_PERIPHERAL) {
        return Err(Error::NotSupported);
    }
    mesh_free()?;
    run(|h| h.advertise(interval_ms, connectable, data, scan_response))
}

#[cfg(CONFIG_BT_BROADCASTER)]
pub fn stop_advertising() -> Result<(), Error> {
    mesh_free()?;
    run(|h| h.stop_advertising())
}

/// The controller has one advertising set, which mesh's bearer takes once it's started: the application's own
/// advertising, which it would stop and replace, is refused then.
#[cfg(CONFIG_BT_BROADCASTER)]
fn mesh_free() -> Result<(), Error> {
    #[cfg(CONFIG_BT_MESH)]
    if mesh::active() {
        return Err(Error::Busy);
    }
    Ok(())
}

/// Scans every `interval_ms` for `window_ms`, actively, asking advertisers for their scan responses, or not.
#[cfg(CONFIG_BT_OBSERVER)]
pub fn scan(active: bool, interval_ms: u32, window_ms: u32, filter_duplicates: bool) -> Result<(), Error> {
    run(|h| h.scan(active, interval_ms, window_ms, filter_duplicates))
}

#[cfg(CONFIG_BT_OBSERVER)]
pub fn stop_scan() -> Result<(), Error> {
    run(|h| h.stop_scan())
}

/// Connects to an advertiser; [`Event::Connected`] says when it has.
#[cfg(CONFIG_BT_CENTRAL)]
pub fn connect(peer: Address, params: ConnParams) -> Result<(), Error> {
    run(|h| h.connect(peer, params))
}

/// Moves the central's connection to these channels, by LL_CHANNEL_MAP_IND.
#[cfg(CONFIG_BT_CENTRAL)]
pub fn set_channel_map(map: ChannelMap) -> Result<(), Error> {
    run(|h| h.set_channel_map(map))
}

/// Other parameters for the connection: a central's controller changes them; a peripheral asks its central, by
/// L2CAP's connection parameter update, which [`Event::ConnParamsRequested`] answers.
pub fn update_connection(conn: Conn, params: ConnParams) -> Result<(), Error> {
    let role = run(|h| h.connection(conn).map(|c| c.0))?.ok_or(Error::NotReady)?;
    let built = match role {
        Role::Master => cfg!(CONFIG_BT_CENTRAL),
        Role::Slave => cfg!(CONFIG_BT_PERIPHERAL),
    };
    if !built {
        return Err(Error::NotSupported);
    }
    run(|h| h.update_connection(conn, params))
}

pub fn disconnect(conn: Conn, reason: u8) -> Result<(), Error> {
    run(|h| h.disconnect(conn, reason))
}

/// The role, parameters and ATT_MTU of the connection `conn`, if it's up.
pub fn connection(conn: Conn) -> Option<(Role, ConnParams, u16)> {
    run(|h| h.connection(conn)).ok().flatten()
}

/// How many connections are up.
pub fn connections() -> usize {
    run(|h| h.connections().count()).unwrap_or(0)
}

/// GATT's server, which answers a client by itself: its values, and telling a client of them.
pub mod server {
    use super::*;

    /// The value handle of a characteristic of the database, by its service's UUID and its own.
    pub fn handle_of(service: Uuid, characteristic: Uuid) -> Option<u16> {
        run(|h| h.server.handle_of(service, characteristic)).ok().flatten()
    }

    pub fn set_value(handle: u16, value: &[u8]) -> Result<bool, Error> {
        run(|h| h.server.set_value(handle, value))
    }

    /// The value as a client last wrote it, or as it was set.
    pub fn value(handle: u16, out: &mut [u8]) -> Option<usize> {
        run(|h| {
            h.server.value(handle).map(|v| {
                let n = v.len().min(out.len());
                out[..n].copy_from_slice(&v[..n]);
                n
            })
        })
        .ok()
        .flatten()
    }

    /// Sets the value and notifies the client, returning whether it had asked to be.
    pub fn notify(handle: u16, value: &[u8]) -> Result<bool, Error> {
        run(|h| h.notify(handle, value))
    }

    /// Sets the value and indicates it, returning whether the client had asked for that, and there was no
    /// indication unconfirmed. [`ServerEvent::Confirmed`] says when it's confirmed.
    pub fn indicate(handle: u16, value: &[u8]) -> Result<bool, Error> {
        run(|h| h.indicate(handle, value))
    }
}

/// GATT's client: each call waits for the server's answer, or for the whole of a discovery.
#[cfg(CONFIG_BT_GATT_CLIENT)]
pub mod client {
    use super::*;

    /// What a discovery found.
    pub struct FoundList {
        items: [Option<Found>; 16],
    }

    impl FoundList {
        pub fn iter(&self) -> impl Iterator<Item = Found> + '_ {
            self.items.iter().flatten().copied()
        }
    }

    fn procedure(start: impl FnOnce(&mut Host) -> bool) -> Result<(), Error> {
        while DONE.take(Timeout::NoWait).is_ok() {}
        if !run(start)? {
            return Err(Error::Busy);
        }
        DONE.take(Timeout::from_millis(PROCEDURE_MS))
            .map_err(|_| Error::TimedOut)?;
        match DONE_RESULT.lock(Timeout::Forever).ok().and_then(|mut d| d.take()) {
            Some(Ok(())) => Ok(()),
            Some(Err(code)) => Err(Error::Att(code)),
            None => Err(Error::TimedOut),
        }
    }

    fn found() -> Result<FoundList, Error> {
        run(|h| {
            let mut items = [None; 16];
            for (slot, f) in items.iter_mut().zip(h.found()) {
                *slot = Some(f);
            }
            FoundList { items }
        })
    }

    /// Exchange MTU: the ATT_MTU agreed.
    pub fn exchange_mtu(conn: Conn) -> Result<u16, Error> {
        procedure(|h| h.exchange_mtu(conn))?;
        run(|h| h.connection(conn).map_or(23, |c| c.2))
    }

    /// The first primary service with this UUID: its handle range.
    pub fn discover_service(conn: Conn, uuid: Uuid) -> Result<(u16, u16), Error> {
        procedure(|h| h.discover_service(conn, uuid))?;
        found()?
            .iter()
            .find_map(|f| match f {
                Found::Service { start, end } => Some((start, end)),
                _ => None,
            })
            .ok_or(Error::Att(0x0a))
    }

    pub fn discover_characteristics(conn: Conn, start: u16, end: u16) -> Result<FoundList, Error> {
        procedure(|h| h.discover_characteristics(conn, start, end))?;
        found()
    }

    pub fn discover_descriptors(conn: Conn, start: u16, end: u16) -> Result<FoundList, Error> {
        procedure(|h| h.discover_descriptors(conn, start, end))?;
        found()
    }

    /// Reads a value into `out`, returning how much there was of it.
    pub fn read(conn: Conn, handle: u16, out: &mut [u8]) -> Result<usize, Error> {
        procedure(|h| h.read(conn, handle))?;
        run(|h| {
            let v = h.read_value();
            let n = v.len().min(out.len());
            out[..n].copy_from_slice(&v[..n]);
            n
        })
    }

    pub fn write(conn: Conn, handle: u16, value: &[u8]) -> Result<(), Error> {
        procedure(|h| h.write(conn, handle, value))
    }

    /// Writes a CCCD: notifications, indications, both or neither.
    pub fn subscribe(conn: Conn, cccd: u16, notify: bool, indicate: bool) -> Result<(), Error> {
        write(
            conn,
            cccd,
            &(u16::from(notify) | u16::from(indicate) << 1).to_le_bytes(),
        )
    }
}

/// Asks for the link to be secure, as Zephyr's `bt_conn_set_security`: a central with a bond with this peer encrypts
/// with it, and otherwise pairs, by LE Secure Connections and Just Works; a peripheral asks its central to do the
/// same, by Security Request. [`Event::Paired`] says how pairing went, [`Event::Encrypted`] whether the link is
/// encrypted, and [`Event::Bonded`] what's kept, if both ends bond.
#[cfg(CONFIG_BT_SMP)]
pub fn pair(conn: Conn) -> Result<(), Error> {
    if run(|h| h.pair(conn))? {
        Ok(())
    } else {
        Err(Error::Busy)
    }
}

/// The key the last pairing agreed, most significant byte first, which encryption starts with.
#[cfg(CONFIG_BT_SMP)]
pub fn ltk(conn: Conn) -> Option<[u8; 16]> {
    run(|h| h.ltk(conn)).ok().flatten()
}

/// Whether the connection `conn` is encrypted.
pub fn is_encrypted(conn: Conn) -> bool {
    run(|h| h.is_encrypted(conn)).unwrap_or(false)
}

/// The bond with `peer`, if there is one.
#[cfg(CONFIG_BT_SMP)]
pub fn bond(peer: Address) -> Option<Bond> {
    run(|h| h.bond(peer)).ok().flatten()
}

/// L2CAP's LE credit-based channels, Zephyr's `BT_L2CAP_DYNAMIC_CHANNEL` and `bt_l2cap_chan_*`: a channel to a PSM on
/// a connection, carrying SDUs of up to [`l2cap::MTU`] bytes each way, segmented to each end's MPS and sent on the
/// credits the other gives. This end takes one SDU at a time, giving the peer a credit for more once [`l2cap::recv`]
/// has taken it. See docs/DESIGN.md §7.73.
#[cfg(CONFIG_BT_L2CAP_DYNAMIC_CHANNEL)]
pub mod l2cap {
    use super::*;

    pub use hermes_kcore::bluetooth::coc::{MPS, MTU};

    /// A channel: this end's channel identifier for it.
    pub type Chan = u16;

    /// Accepts channels to `psm`, as Zephyr's `bt_l2cap_server_register`; [`Event::ChannelConnected`] says when a
    /// peer's opened one.
    pub fn listen(psm: u16) -> Result<(), Error> {
        if run(|h| h.listen(psm))? {
            Ok(())
        } else {
            Err(Error::Busy)
        }
    }

    /// Opens a channel to `psm` on the connection, waiting up to `timeout_ms` for the peer to answer: the channel and
    /// the peer's MTU, or the peer's result as an [`Error::Hci`] with opcode 0. Other events that come meanwhile
    /// are dropped, as [`wait_for`] drops them.
    pub fn connect(conn: Conn, psm: u16, timeout_ms: u64) -> Result<(Chan, u16), Error> {
        let chan = run(|h| h.open_channel(conn, psm))?.ok_or(Error::Busy)?;
        match wait_for(timeout_ms, |e| {
            matches!(e, Event::ChannelConnected { chan: c, .. } if *c == chan)
                || matches!(e, Event::ChannelRefused { conn: c, psm: p, .. } if *c == conn && *p == psm)
        }) {
            Some(Event::ChannelConnected { peer_mtu, .. }) => Ok((chan, peer_mtu)),
            Some(Event::ChannelRefused { result, .. }) => Err(Error::Hci {
                opcode: 0,
                status: result as u8,
            }),
            _ => Err(Error::TimedOut),
        }
    }

    /// Sends an SDU, which goes as the peer's credits allow; [`Event::ChannelSent`] says when it's all gone. Busy
    /// if one's still going, or the channel isn't open; NotSupported if it's longer than the peer's MTU or
    /// [`MTU`], the most this end sends.
    pub fn send(chan: Chan, sdu: &[u8]) -> Result<(), Error> {
        let mtu = run(|h| h.channel(chan).map(|c| c.peer_mtu))?.ok_or(Error::NotReady)?;
        if sdu.len() > usize::from(mtu).min(MTU) {
            return Err(Error::NotSupported);
        }
        if run(|h| h.send_sdu(chan, sdu))? {
            Ok(())
        } else {
            Err(Error::Busy)
        }
    }

    /// The SDU that's come on the channel, into `out`, and its length; then the peer may send another.
    /// [`Event::ChannelReceived`] says one's come, but that event can be lost, to a full queue or to a
    /// [`wait_for`] that wanted another: the SDU stays until it's taken, and [`pending`] says it's there.
    pub fn recv(chan: Chan, out: &mut [u8]) -> Option<usize> {
        run(|h| h.take_sdu(chan, out)).ok().flatten()
    }

    /// How long the SDU waiting on the channel is, whether or not its event was seen.
    pub fn pending(chan: Chan) -> Option<usize> {
        run(|h| h.pending_sdu(chan)).ok().flatten()
    }

    /// Closes the channel; [`Event::ChannelDisconnected`] says when the peer's agreed.
    pub fn disconnect(chan: Chan) -> Result<(), Error> {
        if run(|h| h.close_channel(chan))? {
            Ok(())
        } else {
            Err(Error::NotReady)
        }
    }

    /// The channel's peer MTU and MPS, and the credits each end has, if it's there.
    pub fn info(chan: Chan) -> Option<hermes_kcore::bluetooth::coc::Channel> {
        run(|h| h.channel(chan).copied()).ok().flatten()
    }
}
