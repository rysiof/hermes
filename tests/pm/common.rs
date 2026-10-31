//! Devices shared by the power management tests: a driver that records what it's asked for, and can
//! be told to refuse.

use core::sync::atomic::{AtomicI32, AtomicU8, AtomicUsize, Ordering::SeqCst};
use hermes::device::Device;
use hermes::pm::domain;
use hermes::pm::{PmAction, PmError, PowerState};
use hermes_drivers::power_domain::sim::SimPowerDomain;

/// What happens to a device, or a state notified, in the order it happened.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Event {
    pub who: u8,
    pub what: u8,
}

pub const fn event(who: &Probe, action: PmAction) -> Event {
    let what = match action {
        PmAction::Suspend => 0,
        PmAction::Resume => 1,
        PmAction::TurnOn => 2,
        PmAction::TurnOff => 3,
    };
    Event { who: who.id, what }
}

const LOG_SIZE: usize = 64;

static LOG: [AtomicU8; LOG_SIZE * 2] = [const { AtomicU8::new(0) }; LOG_SIZE * 2];
static LOG_LEN: AtomicUsize = AtomicUsize::new(0);

/// Anything beyond the first so many is dropped. A long sleep can go round many times, and what
/// matters there is how it starts.
pub fn log(event: Event) {
    let at = LOG_LEN.load(SeqCst);
    if at < LOG_SIZE {
        LOG[at * 2].store(event.who, SeqCst);
        LOG[at * 2 + 1].store(event.what, SeqCst);
        LOG_LEN.store(at + 1, SeqCst);
    }
}

fn logged(at: usize) -> Event {
    Event {
        who: LOG[at * 2].load(SeqCst),
        what: LOG[at * 2 + 1].load(SeqCst),
    }
}

/// True if the log since the last call holds just these, in this order. Clears it.
pub fn take_log(expected: &[Event]) {
    let len = LOG_LEN.swap(0, SeqCst);
    for at in 0..len {
        hermes::println!("log[{}]: {:?}", at, logged(at));
        assert!(at < expected.len(), "more happened than expected");
        assert_eq!(logged(at), expected[at], "at {}", at);
    }
    assert_eq!(len, expected.len(), "less happened than expected");
}

pub fn clear_log() {
    LOG_LEN.store(0, SeqCst);
}

/// A driver's view of a device.
pub struct Probe {
    pub id: u8,
    fail: AtomicI32,
    fail_action: AtomicI32,
}

impl Probe {
    pub const fn new(id: u8) -> Self {
        Self {
            id,
            fail: AtomicI32::new(0),
            fail_action: AtomicI32::new(-1),
        }
    }

    /// The next `action` fails with `code`, once.
    pub fn fail_next(&self, action: PmAction, code: i32) {
        self.fail.store(code, SeqCst);
        self.fail_action.store(action as i32, SeqCst);
    }
}

pub static SEEN_DURING: AtomicU8 = AtomicU8::new(0);

/// A driver is only ever called with power, which is what going deepest first comes to.
fn assert_domain_is_powered(device: &'static Device) {
    let Some(ordinal) = device.identity.power_domain else {
        return;
    };
    let domain = hermes::device::all().find(|d| d.identity.ordinal == ordinal).unwrap();
    assert!(switch(domain).is_powered(), "{} acted without power", device.path());
}

pub fn probe_action(device: &'static Device, action: PmAction) -> Result<(), i32> {
    let probe = device.api::<Probe>().expect("a test device without a probe");
    assert_domain_is_powered(device);
    SEEN_DURING.store(device.power_state() as u8, SeqCst);
    log(event(probe, action));
    if action == PmAction::Resume {
        RESUMED_IN_INTERRUPT.store(hermes::irq::in_isr(), SeqCst);
    }
    if action == PmAction::Resume && SLOW_RESUME.load(SeqCst) {
        hermes::time::sleep(20);
    }
    if probe.fail_action.load(SeqCst) == action as i32 {
        probe.fail_action.store(-1, SeqCst);
        return Err(probe.fail.load(SeqCst));
    }
    Ok(())
}

pub static PROBE_A: Probe = Probe::new(1);
pub static PROBE_B: Probe = Probe::new(2);
pub static PROBE_C: Probe = Probe::new(3);
pub static PROBE_SOLO: Probe = Probe::new(4);

hermes::device_define!(pub LEAF_A, node = hermes_dt::labels::leaf_a, level = PostKernel, pm = probe_action, api = &PROBE_A);
hermes::device_define!(pub LEAF_B, node = hermes_dt::labels::leaf_b, level = PostKernel, pm = probe_action, api = &PROBE_B);
hermes::device_define!(pub LEAF_C, node = hermes_dt::labels::leaf_c, level = PostKernel, pm = probe_action, api = &PROBE_C);
hermes::device_define!(pub SOLO, node = hermes_dt::labels::solo, level = PostKernel, pm = probe_action, api = &PROBE_SOLO);
hermes::device_define!(pub LEAF_PLAIN, node = hermes_dt::labels::leaf_plain, level = PostKernel);

pub fn pd_top() -> &'static Device {
    hermes::device::get("pd_top").unwrap()
}

pub fn pd_inner() -> &'static Device {
    hermes::device::get("pd_inner").unwrap()
}

pub fn switch(device: &'static Device) -> &'static SimPowerDomain {
    device.api::<SimPowerDomain>().expect("not a simulated domain")
}

pub fn all_devices() -> [&'static Device; 7] {
    [pd_top(), pd_inner(), &LEAF_A, &LEAF_B, &LEAF_C, &LEAF_PLAIN, &SOLO]
}

/// Puts everything back as it was at boot. Each test starts with this, and they run in link order.
pub fn fresh() {
    domain::turn_on(&SOLO).expect("couldn't reset");
    for device in all_devices() {
        assert_eq!(device.usage(), 0, "{} is held by an earlier test", device.path());
        domain::turn_on(device).expect("couldn't reset");
    }
    clear_log();
    for device in all_devices() {
        assert_eq!(device.power_state(), PowerState::Active, "{}", device.path());
    }
}

/// What most refusals are.
pub const BUSY: Result<(), PmError> = Err(PmError::Busy);

/// Makes a resume block in the driver, as a real one waiting for hardware might.
pub static SLOW_RESUME: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether the latest resume ran in an interrupt handler.
pub static RESUMED_IN_INTERRUPT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// True if the log has this event, whatever else it has.
pub fn logged_event(wanted: Event) -> bool {
    (0..LOG_LEN.load(SeqCst)).any(|at| logged(at) == wanted)
}

/// Checks each driver was asked for just these, in this order, and nothing else was asked of any
/// driver. Siblings under a domain go in no particular order. Clears the log.
pub fn take_log_per_device(expected: &[(&Probe, &[PmAction])]) {
    let mut total = 0;
    for (probe, actions) in expected {
        let mut seen = (0..LOG_LEN.load(SeqCst)).map(logged).filter(|e| e.who == probe.id);
        for action in *actions {
            assert_eq!(seen.next(), Some(event(probe, *action)), "device {}", probe.id);
        }
        assert_eq!(seen.next(), None, "device {} did more", probe.id);
        total += actions.len();
    }
    assert_eq!(LOG_LEN.load(SeqCst), total, "another device did something");
    clear_log();
}

/// The probes, last to start first: the order they should go to sleep in.
pub fn probes_in_suspend_order() -> [&'static Probe; 4] {
    let mut devices = [
        (LEAF_A.identity.ordinal, &PROBE_A),
        (LEAF_B.identity.ordinal, &PROBE_B),
        (LEAF_C.identity.ordinal, &PROBE_C),
        (SOLO.identity.ordinal, &PROBE_SOLO),
    ];
    devices.sort_unstable_by_key(|d| core::cmp::Reverse(d.0));
    devices.map(|d| d.1)
}

/// True if the driver was asked to suspend.
pub fn logged_suspend_of(probe: &Probe) -> bool {
    logged_event(event(probe, PmAction::Suspend))
}

/// True if the driver was asked for anything.
pub fn logged_any(probe: &Probe) -> bool {
    (0..LOG_LEN.load(SeqCst)).any(|at| LOG[at * 2].load(SeqCst) == probe.id)
}

/// Like `take_log`, for what can be followed by more of the same: a sleep can go round several
/// times, or the timer can get in. The log has to start with this, and then clears.
pub fn take_first_pass(expected: &[Event]) {
    for (at, wanted) in expected.iter().enumerate() {
        hermes::println!("log[{}]: {:?}", at, logged(at));
        assert!(at < LOG_LEN.load(SeqCst), "less happened than expected");
        assert_eq!(logged(at), *wanted, "at {}", at);
    }
    clear_log();
}
