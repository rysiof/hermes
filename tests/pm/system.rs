//! System power states, as the idle thread chooses and enters them.
#![no_std]
#![no_main]

#[allow(dead_code)]
mod common;

use common::*;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::SeqCst};
use hermes::irq;
use hermes::pm::PmAction::*;
use hermes::pm::PowerState;
use hermes::pm::SystemState::{self, *};
use hermes::pm::device::{runtime_get, runtime_put, state, suspend};
use hermes::pm::policy::{self, state_lock, state_unlock};
use hermes::pm::system::{self, Change, Phase};
use hermes::time::sleep;

const NOTIFIER_ID: u8 = 100;

fn notifier_event(state: SystemState, phase: Phase) -> Event {
    Event {
        who: NOTIFIER_ID + phase as u8,
        what: state as u8,
    }
}

fn logging_notifier(change: Change) {
    log(notifier_event(change.state, change.phase));
    assert_eq!(
        system::state(),
        if change.phase == Phase::Entering {
            change.state
        } else {
            Active
        }
    );
}

static FIRST: AtomicU8 = AtomicU8::new(0);
static ENTRIES: AtomicU32 = AtomicU32::new(0);
static EXITS: AtomicU32 = AtomicU32::new(0);

/// Just the first state after each test clears it, as a long sleep passes through shallower ones
/// as its end gets nearer.
fn first_state_notifier(change: Change) {
    match change.phase {
        Phase::Entering => {
            if ENTRIES.fetch_add(1, SeqCst) == 0 {
                FIRST.store(change.state as u8, SeqCst);
            }
        }
        Phase::Exited => {
            EXITS.fetch_add(1, SeqCst);
        }
    }
}

fn state_for_sleep(ms: u64) -> SystemState {
    ENTRIES.store(0, SeqCst);
    EXITS.store(0, SeqCst);
    FIRST.store(Active as u8, SeqCst);
    system::on_change(first_state_notifier).unwrap();
    sleep(ms);
    system::remove_on_change(first_state_notifier);
    assert_eq!(
        ENTRIES.load(SeqCst),
        EXITS.load(SeqCst),
        "entries and exits don't pair up"
    );
    SystemState::from_raw(FIRST.load(SeqCst))
}

static SOFT_RAN: AtomicBool = AtomicBool::new(false);
static SOFT_SAW_AWAKE: AtomicBool = AtomicBool::new(false);
static SOFT_SAW_ACTIVE_SYSTEM: AtomicBool = AtomicBool::new(false);

/// An interrupt that wakes the system: the device has to be back before this runs.
fn on_soft() {
    SOFT_RAN.store(true, SeqCst);
    SOFT_SAW_AWAKE.store(state(&LEAF_A) == PowerState::Active, SeqCst);
    SOFT_SAW_ACTIVE_SYSTEM.store(system::state() == Active, SeqCst);
}

/// Raises the soft line from inside the suspend, so that it's pending when the CPU waits.
fn raising_notifier(change: Change) {
    if change.phase == Phase::Entering {
        irq::raise_soft();
    }
}

fn prefer_standby(_us: Option<u64>) -> SystemState {
    Standby
}

fn prefer_active(_us: Option<u64>) -> SystemState {
    Active
}

// Each well inside its state's range on the shared power_states.dtsi: a machine that's busy with other
// things can stall the CPU for tens of milliseconds, which would come off the time left.
const SHORT: u64 = 5;
const DEEP: u64 = 400;
/// For when a policy forces the state. A sleep that's over before it gets to idle wouldn't enter any.
const FORCED: u64 = 20;

hermes::ktest! {
    fn the_states_come_from_the_devicetree() {
        let states = policy::states();
        assert_eq!(states.len(), 5);
        let standby = states.iter().find(|s| s.state == Standby).unwrap();
        assert_eq!(standby.min_residency_us, hermes_dt::labels::standby::MIN_RESIDENCY_US);
        assert_eq!(standby.exit_latency_us, hermes_dt::labels::standby::EXIT_LATENCY_US);
        assert!(states.iter().any(|s| s.state == SoftOff));
    }

    fn a_short_sleep_only_gets_runtime_idle() {
        assert_eq!(state_for_sleep(SHORT), RuntimeIdle);
    }

    fn longer_sleeps_go_deeper() {
        assert_eq!(state_for_sleep(40), SuspendToIdle);
        assert_eq!(state_for_sleep(150), Standby);
        assert_eq!(state_for_sleep(DEEP), SuspendToRam);
    }

    fn a_thread_never_sees_anything_but_active() {
        sleep(30);
        assert_eq!(system::state(), Active);
    }

    fn the_sequence_is_notify_suspend_wake_resume_notify() {
        fresh();
        // leaf_plain has no callback, so it stays awake, and with it pd_top. The rest of the tree
        // is free to go, last started first.
        system::on_change(logging_notifier).unwrap();
        // One pass only: a sleep that ends within a state's reach would go round several times.
        policy::set_policy(Some(prefer_standby));
        sleep(FORCED);
        policy::set_policy(Some(prefer_active));
        system::remove_on_change(logging_notifier);
        policy::set_policy(None);
        let [d, c, b, a] = probes_in_suspend_order();
        take_first_pass(&[
            notifier_event(Standby, Phase::Entering),
            event(d, Suspend),
            event(c, Suspend),
            event(b, Suspend),
            event(a, Suspend),
            event(a, Resume),
            event(b, Resume),
            event(c, Resume),
            event(d, Resume),
            notifier_event(Standby, Phase::Exited),
        ]);
        for device in all_devices() {
            assert_eq!(state(device), PowerState::Active, "{}", device.path());
        }
        // Ports whose wait takes the interrupt there and then wake in its handler. On the others the
        // interrupt is still pending, so the idle thread gets there first.
        let in_handler = cfg!(any(CONFIG_ARCH_X86_64, CONFIG_ARCH_SIM));
        assert_eq!(RESUMED_IN_INTERRUPT.load(SeqCst), in_handler);
    }

    fn runtime_idle_leaves_devices_alone() {
        fresh();
        system::on_change(logging_notifier).unwrap();
        sleep(SHORT);
        system::remove_on_change(logging_notifier);
        take_first_pass(&[
            notifier_event(RuntimeIdle, Phase::Entering),
            notifier_event(RuntimeIdle, Phase::Exited),
        ]);
    }

    fn a_held_device_isnt_suspended_and_neither_is_its_chain() {
        fresh();
        runtime_get(&LEAF_B).unwrap();
        clear_log();
        policy::set_policy(Some(prefer_standby));
        sleep(FORCED);
        policy::set_policy(Some(prefer_active));
        policy::set_policy(None);
        // Others go, but never leaf_b or the domains above it.
        assert!(!logged_suspend_of(&PROBE_B), "a held device went to sleep");
        assert_eq!(state(&LEAF_B), PowerState::Active);
        assert_eq!(state(pd_inner()), PowerState::Active);
        clear_log();
        runtime_put(&LEAF_B).unwrap();
    }

    fn what_was_already_asleep_stays_asleep() {
        fresh();
        suspend(&SOLO).unwrap();
        clear_log();
        policy::set_policy(Some(prefer_standby));
        sleep(FORCED);
        policy::set_policy(None);
        assert!(!logged_any(&PROBE_SOLO), "it wasn't the system's to touch");
        assert_eq!(state(&SOLO), PowerState::Suspended);
    }

    fn a_device_that_wont_sleep_means_staying_awake() {
        fresh();
        // The third to go refuses, so the fourth is never asked, and the first two come back.
        let [d, c, b, _] = probes_in_suspend_order();
        b.fail_next(Suspend, -31);
        system::on_change(logging_notifier).unwrap();
        policy::set_policy(Some(prefer_standby));
        sleep(FORCED);
        system::remove_on_change(logging_notifier);
        policy::set_policy(None);
        take_first_pass(&[
            notifier_event(Standby, Phase::Entering),
            event(d, Suspend),
            event(c, Suspend),
            event(b, Suspend),
            event(c, Resume),
            event(d, Resume),
            notifier_event(Standby, Phase::Exited),
        ]);
        for device in all_devices() {
            assert_eq!(state(device), PowerState::Active, "{}", device.path());
        }
    }

    fn a_lock_forbids_a_state() {
        state_lock(SuspendToRam);
        assert!(policy::is_locked(SuspendToRam));
        assert_eq!(state_for_sleep(DEEP), Standby);
        state_lock(Standby);
        assert_eq!(state_for_sleep(DEEP), SuspendToIdle);
        state_unlock(Standby);
        state_unlock(SuspendToRam);
        assert!(!policy::is_locked(SuspendToRam));
        assert_eq!(state_for_sleep(DEEP), SuspendToRam);
    }

    fn locks_count() {
        state_lock(SuspendToRam);
        state_lock(SuspendToRam);
        state_unlock(SuspendToRam);
        assert_eq!(state_for_sleep(DEEP), Standby);
        state_unlock(SuspendToRam);
    }

    fn with_every_state_locked_nothing_changes() {
        for state in [RuntimeIdle, SuspendToIdle, Standby, SuspendToRam] {
            state_lock(state);
        }
        assert_eq!(state_for_sleep(DEEP), Active);
        assert_eq!(ENTRIES.load(SeqCst), 0, "no state, so nothing to tell anyone");
        for state in [RuntimeIdle, SuspendToIdle, Standby, SuspendToRam] {
            state_unlock(state);
        }
    }

    fn a_policy_can_override() {
        policy::set_policy(Some(prefer_standby));
        assert_eq!(state_for_sleep(SHORT), Standby, "deeper than the time would justify");
        policy::set_policy(Some(prefer_active));
        assert_eq!(state_for_sleep(DEEP), Active);
        policy::set_policy(None);
        assert_eq!(state_for_sleep(SHORT), RuntimeIdle);
    }

    fn a_lock_beats_a_policy() {
        policy::set_policy(Some(prefer_standby));
        state_lock(Standby);
        assert_eq!(state_for_sleep(DEEP), SuspendToRam, "the default decides instead");
        state_unlock(Standby);
        policy::set_policy(None);
    }

    fn devices_are_back_before_the_waking_interrupt_runs() {
        fresh();
        SOFT_RAN.store(false, SeqCst);
        irq::connect(irq::SOFT_LINE, 1, on_soft).unwrap();
        system::on_change(raising_notifier).unwrap();
        policy::set_policy(Some(prefer_standby));
        sleep(FORCED);
        policy::set_policy(None);
        system::remove_on_change(raising_notifier);
        irq::disconnect(irq::SOFT_LINE);
        assert!(SOFT_RAN.load(SeqCst));
        assert!(SOFT_SAW_AWAKE.load(SeqCst), "the handler found its device asleep");
        assert!(SOFT_SAW_ACTIVE_SYSTEM.load(SeqCst), "the handler found the system asleep");
    }

    fn notifiers_run_out_of_room_and_can_be_removed() {
        fn a(_: Change) {}
        fn b(_: Change) {}
        fn c(_: Change) {}
        fn d(_: Change) {}
        fn e(_: Change) {}
        system::on_change(a).unwrap();
        system::on_change(b).unwrap();
        system::on_change(c).unwrap();
        system::on_change(d).unwrap();
        assert_eq!(system::on_change(e), BUSY);
        system::remove_on_change(c);
        system::on_change(e).unwrap();
        for notifier in [a, b, d, e] {
            system::remove_on_change(notifier);
        }
    }

    fn soft_off_is_refused_while_locked() {
        state_lock(SoftOff);
        assert_eq!(system::soft_off().map(|_| ()), BUSY);
        state_unlock(SoftOff);
    }

    fn the_default_policy_never_turns_the_machine_off() {
        // Longer than soft-off's numbers ask for, and every other state locked. Getting past this
        // at all says it didn't.
        for state in [RuntimeIdle, SuspendToIdle, Standby, SuspendToRam] {
            state_lock(state);
        }
        sleep(1500);
        for state in [RuntimeIdle, SuspendToIdle, Standby, SuspendToRam] {
            state_unlock(state);
        }
    }
}

hermes::ktest_main!("pm_system");
