//! A policy can choose to turn the machine off, when idle, which the default never does.
#![no_std]
#![no_main]

use hermes::pm::SystemState;
use hermes::pm::policy;
use hermes::pm::system::{self, Change};
use hermes::test;

fn off_when_nothing_is_soon(_us_until_due: Option<u64>) -> SystemState {
    SystemState::SoftOff
}

fn notifier(_change: Change) {
    test::case("the_idle_thread_did_it", || {});
    test::finish(1);
}

fn entry() {
    test::begin("soft_off_by_policy", 1);
    system::on_change(notifier).unwrap();
    policy::set_policy(Some(off_when_nothing_is_soon));
    // Never comes back from this.
    hermes::time::sleep(1000);
    panic!("still running");
}

hermes::main!(entry);
