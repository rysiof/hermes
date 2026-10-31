//! Power domains, generated from the devicetree's `power-domains`, with one inside another.
#![no_std]
#![no_main]

#[allow(dead_code)]
mod common;

use common::*;
use hermes::device::Device;
use hermes::pm::PowerState::*;
use hermes::pm::device::{resume, runtime_get, runtime_put, state, suspend};
use hermes::pm::domain::{turn_off, turn_on};
use hermes::pm::{PmAction::*, PmError};
use hermes_dt::{labels, power::DOMAIN_EDGES};

fn edge(child: u32, parent: u32) -> bool {
    DOMAIN_EDGES.contains(&(child, parent))
}

fn parent_of(device: &'static Device) -> Option<u32> {
    device.identity.power_domain
}

hermes::ktest! {
    fn the_tree_comes_from_the_devicetree() {
        assert!(edge(labels::pd_inner::ORDINAL, labels::pd_top::ORDINAL));
        assert!(edge(labels::leaf_a::ORDINAL, labels::pd_top::ORDINAL));
        assert!(edge(labels::leaf_plain::ORDINAL, labels::pd_top::ORDINAL));
        assert!(edge(labels::leaf_b::ORDINAL, labels::pd_inner::ORDINAL));
        assert!(edge(labels::leaf_c::ORDINAL, labels::pd_inner::ORDINAL));
        assert_eq!(DOMAIN_EDGES.len(), 5);
        assert_eq!(parent_of(&LEAF_B), Some(labels::pd_inner::ORDINAL));
        assert_eq!(parent_of(pd_inner()), Some(labels::pd_top::ORDINAL));
        assert_eq!(parent_of(pd_top()), None);
        assert_eq!(parent_of(&SOLO), None);
    }

    fn a_domain_starts_before_what_it_powers() {
        assert!(labels::pd_top::ORDINAL < labels::pd_inner::ORDINAL);
        assert!(labels::pd_inner::ORDINAL < labels::leaf_b::ORDINAL);
    }

    fn a_domain_is_a_device() {
        assert!(pd_top().is_ready());
        assert!(pd_inner().is_ready());
        assert!(switch(pd_top()).is_powered());
    }

    fn turning_off_takes_everything_below_deepest_first() {
        fresh();
        turn_off(pd_top()).unwrap();
        take_log_per_device(&[
            (&PROBE_A, &[Suspend, TurnOff]),
            (&PROBE_B, &[Suspend, TurnOff]),
            (&PROBE_C, &[Suspend, TurnOff]),
        ]);
        for device in [pd_top(), pd_inner(), &LEAF_A, &LEAF_B, &LEAF_C, &LEAF_PLAIN] {
            assert_eq!(state(device), Off, "{}", device.path());
        }
        assert!(!switch(pd_top()).is_powered());
        assert!(!switch(pd_inner()).is_powered());
        assert_eq!(state(&SOLO), Active, "not in this domain");
        turn_on(pd_top()).unwrap();
    }

    fn turning_on_brings_it_all_back() {
        fresh();
        turn_off(pd_top()).unwrap();
        clear_log();
        turn_on(pd_top()).unwrap();
        take_log_per_device(&[
            (&PROBE_A, &[TurnOn, Resume]),
            (&PROBE_B, &[TurnOn, Resume]),
            (&PROBE_C, &[TurnOn, Resume]),
        ]);
        for device in [pd_top(), pd_inner(), &LEAF_A, &LEAF_B, &LEAF_C, &LEAF_PLAIN] {
            assert_eq!(state(device), Active, "{}", device.path());
        }
        assert!(switch(pd_top()).is_powered());
        assert!(switch(pd_inner()).is_powered());
    }

    fn what_was_asleep_comes_back_asleep() {
        fresh();
        suspend(&LEAF_A).unwrap();
        turn_off(pd_top()).unwrap();
        turn_on(pd_top()).unwrap();
        assert_eq!(state(&LEAF_A), Suspended);
        assert_eq!(state(&LEAF_B), Active);
    }

    fn a_nested_domain_goes_on_its_own() {
        fresh();
        turn_off(pd_inner()).unwrap();
        assert_eq!(state(pd_inner()), Off);
        assert_eq!(state(&LEAF_B), Off);
        assert_eq!(state(pd_top()), Active);
        assert_eq!(state(&LEAF_A), Active);
        assert!(!switch(pd_inner()).is_powered());
        assert!(switch(pd_top()).is_powered());
    }

    fn turned_off_on_its_own_stays_off_when_the_outer_one_comes_back() {
        fresh();
        turn_off(pd_inner()).unwrap();
        turn_off(pd_top()).unwrap();
        turn_on(pd_top()).unwrap();
        assert_eq!(state(pd_top()), Active);
        assert_eq!(state(pd_inner()), Off);
        assert_eq!(state(&LEAF_B), Off);
        turn_on(pd_inner()).unwrap();
        assert_eq!(state(&LEAF_B), Active);
    }

    fn turning_on_a_leaf_brings_up_the_way_to_it() {
        fresh();
        turn_off(pd_top()).unwrap();
        turn_on(&LEAF_B).unwrap();
        assert_eq!(state(pd_top()), Active);
        assert_eq!(state(pd_inner()), Active);
        assert_eq!(state(&LEAF_B), Active);
    }

    fn a_held_child_refuses_at_every_level_above() {
        fresh();
        runtime_get(&LEAF_B).unwrap();
        clear_log();
        assert_eq!(turn_off(pd_top()), BUSY);
        assert_eq!(turn_off(pd_inner()), BUSY);
        assert_eq!(turn_off(&LEAF_B), BUSY);
        take_log(&[]);
        assert_eq!(state(pd_top()), Active);
        assert_eq!(state(&LEAF_A), Active, "nothing was touched");
        // A sibling can go.
        turn_off(&LEAF_C).unwrap();
        runtime_put(&LEAF_B).unwrap();
        turn_off(pd_top()).unwrap();
        assert_eq!(state(&LEAF_B), Off);
        turn_on(&LEAF_C).unwrap();
    }

    fn a_refusing_child_undoes_the_whole_thing() {
        fresh();
        PROBE_C.fail_next(TurnOff, -21);
        assert_eq!(turn_off(pd_top()), Err(PmError::Driver(-21)));
        for device in [pd_top(), pd_inner(), &LEAF_A, &LEAF_B, &LEAF_C, &LEAF_PLAIN] {
            assert_eq!(state(device), Active, "{}", device.path());
        }
        assert!(switch(pd_top()).is_powered());
        assert!(switch(pd_inner()).is_powered());
    }

    fn a_get_under_an_off_domain_brings_it_back() {
        fresh();
        turn_off(pd_top()).unwrap();
        runtime_get(&LEAF_B).unwrap();
        assert!(switch(pd_top()).is_powered());
        assert_eq!(state(pd_inner()), Active);
        assert_eq!(state(&LEAF_B), Active);
        // Its neighbours got their power back too.
        assert_eq!(state(&LEAF_A), Active);
        assert_eq!(state(&LEAF_C), Active);
        assert_eq!(turn_off(pd_top()), BUSY);
        runtime_put(&LEAF_B).unwrap();
    }

    fn something_without_power_cant_be_resumed_or_suspended() {
        fresh();
        turn_off(pd_top()).unwrap();
        assert_eq!(resume(&LEAF_A), Err(PmError::InvalidState));
        assert_eq!(suspend(&LEAF_A), Err(PmError::InvalidState));
        turn_on(pd_top()).unwrap();
    }

    fn a_driver_with_no_callback_still_loses_power() {
        fresh();
        turn_off(pd_top()).unwrap();
        assert_eq!(state(&LEAF_PLAIN), Off);
        turn_on(pd_top()).unwrap();
        assert_eq!(state(&LEAF_PLAIN), Active);
    }

    fn turning_off_twice_is_fine() {
        fresh();
        turn_off(&SOLO).unwrap();
        clear_log();
        turn_off(&SOLO).unwrap();
        take_log(&[]);
        turn_on(&SOLO).unwrap();
        take_log(&[event(&PROBE_SOLO, TurnOn), event(&PROBE_SOLO, Resume)]);
    }
}

hermes::ktest_main!("pm_domain");
