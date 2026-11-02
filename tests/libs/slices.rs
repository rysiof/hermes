//! Slices of different lengths at one priority. Each thread spins on the clock and looks at how long it was
//! since it last had the CPU, which is how long the other one had it. A stalled host only makes that
//! longer. So a long slice being respected can be asked of every stint, from below, and a short one only
//! by seeing one that short among as many as it takes.
#![no_std]
#![no_main]

#[macro_use]
mod common;

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::thread::{current, slice, yield_now};
use hermes::time::{millis_to_ticks, now};

workers!(A 5, B 5, C 6, D 6);

const LONG: u32 = 40;
const SHORT: u32 = 2;
/// What everyone else gets in this image: more than `SHORT` and less than `LONG`.
const DEFAULT: u32 = hermes_config::TIMESLICE_TICKS;
/// How many of the long stints to see.
const ROUNDS: u32 = 15;

static READY: AtomicU32 = AtomicU32::new(0);
static TURN: AtomicU32 = AtomicU32::new(0);
static STOP: AtomicBool = AtomicBool::new(false);
static A_RAN_FOR: AtomicU32 = AtomicU32::new(u32::MAX);
static B_RAN_FOR: AtomicU32 = AtomicU32::new(u32::MAX);
static B_STINTS: AtomicU32 = AtomicU32::new(0);
static A_EXPIRED: AtomicU32 = AtomicU32::new(0);
static B_EXPIRED: AtomicU32 = AtomicU32::new(0);
static D_RAN: AtomicBool = AtomicBool::new(false);

/// Takes effect the next time it's on the CPU, so nothing's counted until they've both set theirs, and
/// been switched away from since.
fn set_up(ticks: u32, on_expiry: fn(hermes::ThreadId)) {
    slice::set_for_thread(current(), Some(ticks), Some(on_expiry));
    READY.fetch_add(1, SeqCst);
    while READY.load(SeqCst) < 2 {
        yield_now();
    }
    yield_now();
}

/// Spins, noting the shortest time away, until something says to stop.
fn spin(me: u32, away_for: &AtomicU32, mut after_gap: impl FnMut()) {
    let give_up = now() + millis_to_ticks(90_000);
    let mut last = None;
    while !STOP.load(SeqCst) {
        // A slice can end anywhere in here. Measured from the start of the last look to after this one,
        // what was away is all inside that, however it falls.
        let time = now();
        assert!(time < give_up, "they haven't got through {ROUNDS} turns");
        if TURN.swap(me, SeqCst) != me {
            // The other's last stint was cut short by its leaving, so it says nothing of its slice.
            if STOP.load(SeqCst) {
                break;
            }
            if let Some(last) = last {
                away_for.fetch_min((now() - last) as u32, SeqCst);
                after_gap();
            }
        }
        last = Some(time);
    }
}

hermes::ktest! {
    fn each_thread_gets_its_own_length_of_slice_and_its_function_called() {
        // Both are above main, which wouldn't get to start the second, so the first does.
        A.run(|| {
            B.run(|| {
                set_up(LONG, |_| {
                    B_EXPIRED.fetch_add(1, SeqCst);
                });
                spin(2, &A_RAN_FOR, || {
                    let stints = B_STINTS.fetch_add(1, SeqCst) + 1;
                    if stints >= ROUNDS && A_RAN_FOR.load(SeqCst) < DEFAULT {
                        STOP.store(true, SeqCst);
                    }
                });
            });
            set_up(SHORT, |_| {
                A_EXPIRED.fetch_add(1, SeqCst);
            });
            // While A was away, B had the CPU.
            spin(1, &B_RAN_FOR, || {});
        });
        A.join();
        B.join();
        let (a, b) = (A_RAN_FOR.load(SeqCst), B_RAN_FOR.load(SeqCst));
        assert!(b >= LONG, "B had just {b} ticks in a stint, of its {LONG}");
        assert!(a < DEFAULT, "A never had less than {a} ticks, and is allowed {SHORT}");
        assert!(A_EXPIRED.load(SeqCst) >= ROUNDS, "{} ended", A_EXPIRED.load(SeqCst));
        assert!(B_EXPIRED.load(SeqCst) >= ROUNDS - 1, "{} ended", B_EXPIRED.load(SeqCst));
    }

    fn a_slice_of_zero_for_a_priority_means_never_sliced() {
        // Cases don't come in the order they're written.
        D_RAN.store(false, SeqCst);
        slice::set_for_priority(6, Some(0));
        C.run(|| {
            D.run(|| D_RAN.store(true, SeqCst));
            let start = now();
            while now() - start < u64::from(DEFAULT) * 5 {
                core::hint::spin_loop();
            }
            assert!(!D_RAN.load(SeqCst), "it was sliced after all");
        });
        C.join();
        D.join();
        assert!(D_RAN.load(SeqCst));
        slice::set_for_priority(6, None);
    }

    fn back_on_the_default_a_priority_is_sliced_again() {
        D_RAN.store(false, SeqCst);
        C.run(|| {
            D.run(|| D_RAN.store(true, SeqCst));
            let give_up = now() + millis_to_ticks(30_000);
            while !D_RAN.load(SeqCst) {
                assert!(now() < give_up, "never gave way");
            }
        });
        C.join();
        D.join();
    }
}

hermes::ktest_main!("slices");
