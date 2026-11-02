//! On-off services, with transitions finishing in the call, later on a thread, and in an interrupt handler.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use common::{in_interrupt, until};
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering::SeqCst};
use hermes::notify::Notify;
use hermes::onoff::{OnOff, OnOffError, State, Transitions};
use hermes::sync::Semaphore;
use hermes::time::Timeout;

workers!(P5 5);

static STARTS: AtomicU32 = AtomicU32::new(0);
static STOPS: AtomicU32 = AtomicU32::new(0);
static RESETS: AtomicU32 = AtomicU32::new(0);
/// What a transition that finishes at once finishes with.
static OUTCOME: AtomicI32 = AtomicI32::new(0);

fn reset_counts() {
    STARTS.store(0, SeqCst);
    STOPS.store(0, SeqCst);
    RESETS.store(0, SeqCst);
    OUTCOME.store(0, SeqCst);
}

fn counts() -> (u32, u32, u32) {
    (STARTS.load(SeqCst), STOPS.load(SeqCst), RESETS.load(SeqCst))
}

// Those that finish in the call.
fn start_now(service: &'static OnOff<3>) {
    STARTS.fetch_add(1, SeqCst);
    service.transition_done(OUTCOME.load(SeqCst));
}

fn stop_now(service: &'static OnOff<3>) {
    STOPS.fetch_add(1, SeqCst);
    service.transition_done(OUTCOME.load(SeqCst));
}

fn reset_now(service: &'static OnOff<3>) {
    RESETS.fetch_add(1, SeqCst);
    service.transition_done(0);
}

// Those that finish when they're told to.
fn start_later(_: &'static OnOff<3>) {
    STARTS.fetch_add(1, SeqCst);
}

fn stop_later(_: &'static OnOff<3>) {
    STOPS.fetch_add(1, SeqCst);
}

const NOW: Transitions<3> = Transitions {
    start: start_now,
    stop: stop_now,
    reset: Some(reset_now),
};

const LATER: Transitions<3> = Transitions {
    start: start_later,
    stop: stop_later,
    reset: None,
};

hermes::ktest! {
    fn the_first_starts_it_and_the_last_stops_it() {
        static SERVICE: OnOff<3> = OnOff::new(NOW);
        static ONE: Notify = Notify::spin();
        static TWO: Notify = Notify::spin();
        reset_counts();
        ONE.start();
        TWO.start();
        assert_eq!(SERVICE.state(), State::Off);
        SERVICE.request(&ONE).unwrap();
        assert_eq!(ONE.result(), Some(0), "started in the call, and told");
        SERVICE.request(&TWO).unwrap();
        assert_eq!(TWO.result(), Some(0), "already on");
        assert_eq!(counts(), (1, 0, 0));
        assert_eq!((SERVICE.state(), SERVICE.refs()), (State::On, 2));
        SERVICE.release().unwrap();
        assert_eq!(counts(), (1, 0, 0));
        SERVICE.release().unwrap();
        assert_eq!(counts(), (1, 1, 0));
        assert_eq!((SERVICE.state(), SERVICE.refs()), (State::Off, 0));
        assert_eq!(SERVICE.release(), Err(OnOffError::NotHeld));
    }

    fn a_transition_finished_by_a_handler_wakes_who_is_waiting() {
        static SERVICE: OnOff<3> = OnOff::new(LATER);
        static SEM: Semaphore = Semaphore::new(0, 1);
        static READY: Notify = Notify::semaphore(&SEM);
        static STAGE: AtomicU32 = AtomicU32::new(0);
        reset_counts();
        READY.start();
        P5.run(|| {
            SERVICE.request(&READY).unwrap();
            STAGE.store(1, SeqCst);
            SEM.take(Timeout::Forever).unwrap();
            STAGE.store(2, SeqCst);
        });
        assert_eq!(STAGE.load(SeqCst), 1);
        assert_eq!(SERVICE.state(), State::ToOn);
        assert_eq!(READY.result(), None);
        in_interrupt(|| SERVICE.transition_done(5));
        until(|| STAGE.load(SeqCst) == 2);
        assert_eq!(READY.result(), Some(5));
        assert_eq!(SERVICE.state(), State::On);
        P5.join();
        // And stopping the same way.
        SERVICE.release().unwrap();
        assert_eq!(SERVICE.state(), State::ToOff);
        in_interrupt(|| SERVICE.transition_done(0));
        assert_eq!(SERVICE.state(), State::Off);
        assert_eq!(counts(), (1, 1, 0));
    }

    fn asking_during_a_stop_starts_it_again_once_that_is_over() {
        static SERVICE: OnOff<3> = OnOff::new(LATER);
        static ONE: Notify = Notify::spin();
        static TWO: Notify = Notify::spin();
        reset_counts();
        ONE.start();
        TWO.start();
        SERVICE.request(&ONE).unwrap();
        SERVICE.transition_done(0);
        SERVICE.release().unwrap();
        SERVICE.request(&TWO).unwrap();
        assert_eq!(counts(), (1, 1, 0), "the stop has to finish first");
        SERVICE.transition_done(0);
        assert_eq!(SERVICE.state(), State::ToOn);
        assert_eq!(counts(), (2, 1, 0));
        assert_eq!(TWO.result(), None);
        SERVICE.transition_done(0);
        assert_eq!(TWO.result(), Some(0));
    }

    fn a_failure_is_told_to_everyone_and_lasts_until_it_is_reset() {
        static SERVICE: OnOff<3> = OnOff::new(NOW);
        static ONE: Notify = Notify::spin();
        static TWO: Notify = Notify::spin();
        reset_counts();
        ONE.start();
        TWO.start();
        OUTCOME.store(-7, SeqCst);
        SERVICE.request(&ONE).unwrap();
        assert_eq!(ONE.result(), Some(-7));
        assert_eq!((SERVICE.state(), SERVICE.refs()), (State::Error, 0));
        assert_eq!(SERVICE.request(&TWO), Err(OnOffError::Failed));
        ONE.start();
        SERVICE.reset(&ONE).unwrap();
        assert_eq!(ONE.result(), Some(0));
        assert_eq!(counts(), (1, 0, 1));
        assert_eq!(SERVICE.state(), State::Off);
        OUTCOME.store(0, SeqCst);
        SERVICE.request(&TWO).unwrap();
        assert_eq!(TWO.result(), Some(0));
        assert_eq!(SERVICE.state(), State::On);
    }

    fn with_no_reset_function_a_reset_says_so_and_stays_failed() {
        static SERVICE: OnOff<3> = OnOff::new(LATER);
        static ONE: Notify = Notify::spin();
        reset_counts();
        ONE.start();
        SERVICE.request(&ONE).unwrap();
        SERVICE.transition_done(-1);
        ONE.start();
        SERVICE.reset(&ONE).unwrap();
        assert_eq!(ONE.result(), Some(-1));
        assert_eq!(SERVICE.state(), State::Error);
    }

    fn a_cancelled_request_is_never_told_and_the_service_tidies_up() {
        static SERVICE: OnOff<3> = OnOff::new(LATER);
        static ONE: Notify = Notify::spin();
        reset_counts();
        ONE.start();
        SERVICE.request(&ONE).unwrap();
        assert_eq!(SERVICE.cancel(&ONE), Ok(State::ToOn));
        assert_eq!(SERVICE.cancel(&ONE), Err(OnOffError::Already));
        SERVICE.transition_done(0);
        assert_eq!(ONE.result(), None);
        assert_eq!(SERVICE.state(), State::ToOff, "nobody wants it");
        SERVICE.transition_done(0);
        assert_eq!(SERVICE.state(), State::Off);
        assert_eq!(counts(), (1, 1, 0));
    }

    fn a_client_callback_can_release_right_there() {
        static SERVICE: OnOff<3> = OnOff::new(NOW);
        static ONE: Notify = Notify::callback(|_, _| SERVICE.release().unwrap());
        reset_counts();
        ONE.start();
        SERVICE.request(&ONE).unwrap();
        assert_eq!(counts(), (1, 1, 0), "started, told, released and stopped, all in the one call");
        assert_eq!(SERVICE.state(), State::Off);
    }

    fn monitors_hear_every_change_in_order() {
        static SERVICE: OnOff<3> = OnOff::new(NOW);
        static ONE: Notify = Notify::spin();
        static SEEN: AtomicU32 = AtomicU32::new(0);
        fn watch(state: State, _result: i32) {
            let digit = match state {
                State::ToOn => 1,
                State::On => 2,
                State::ToOff => 3,
                State::Off => 4,
                _ => 9,
            };
            SEEN.store(SEEN.load(SeqCst) * 10 + digit, SeqCst);
        }
        reset_counts();
        SERVICE.add_monitor(watch).unwrap();
        ONE.start();
        SERVICE.request(&ONE).unwrap();
        SERVICE.release().unwrap();
        assert_eq!(SEEN.load(SeqCst), 1234);
    }

    fn more_waiting_than_there_is_room_for_is_refused_not_lost() {
        static SERVICE: OnOff<3> = OnOff::new(LATER);
        static CLIENTS: [Notify; 4] = [const { Notify::spin() }; 4];
        reset_counts();
        for client in &CLIENTS {
            client.start();
        }
        for client in &CLIENTS[..3] {
            SERVICE.request(client).unwrap();
        }
        assert_eq!(SERVICE.request(&CLIENTS[3]), Err(OnOffError::TooMany));
        SERVICE.transition_done(0);
        assert_eq!(SERVICE.refs(), 3);
        assert!(CLIENTS[..3].iter().all(|c| c.result() == Some(0)));
    }
}

hermes::ktest_main!("onoff");
