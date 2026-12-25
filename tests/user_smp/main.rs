//! User mode with several CPUs: threads of different domains running at the same time on different CPUs
//! keep apart, and a change to a domain is in force on every CPU in it by the time the change returns.
//! See §7.60 of the design.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use hermes::domain::{self, MemDomain, UserData};
use hermes::smp::cpu_bit;
use hermes::thread::{Thread, ThreadEnd, set_current_cpu_mask, sleep};

const PRIORITY: u8 = 10;
/// How long a thread gets to do what it's been asked, in ms: a lot, for a busy host.
const PATIENCE: u32 = 20_000;

static DOM_A: MemDomain = MemDomain::new();
static DOM_B: MemDomain = MemDomain::new();
/// Each counts in its own, all the time it runs.
static A_COUNT: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static B_COUNT: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
/// Something of each's that the other tries to write, when told to by its own flag, which only the kernel
/// writes besides.
static A_SECRET: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0xa));
static B_SECRET: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0xb));
static A_GO: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static B_GO: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

fn a_counts_then_writes_bs() {
    while A_GO.load(SeqCst) == 0 {
        A_COUNT.fetch_add(1, SeqCst);
        // Reading its own, which never changes, as the other CPU switches maps all the while.
        assert_eq!(A_SECRET.load(SeqCst), 0xa);
    }
    B_SECRET.store(0xbad, SeqCst);
}

fn b_counts_then_writes_as() {
    while B_GO.load(SeqCst) == 0 {
        B_COUNT.fetch_add(1, SeqCst);
        assert_eq!(B_SECRET.load(SeqCst), 0xb);
    }
    A_SECRET.store(0xbad, SeqCst);
}

hermes::user_thread!(T_A, stack = 8192, domain = &DOM_A, priority = PRIORITY, a_counts_then_writes_bs);
hermes::user_thread!(T_B, stack = 8192, domain = &DOM_B, priority = PRIORITY, b_counts_then_writes_as);

static DOM_S: MemDomain = MemDomain::new();
/// What's taken away from under the thread counting in it.
static S_COUNT: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

fn counts_until_it_cannot() {
    loop {
        S_COUNT.fetch_add(1, SeqCst);
    }
}

hermes::user_thread!(T_S, stack = 8192, domain = &DOM_S, priority = PRIORITY, counts_until_it_cannot);

static DOM_G: MemDomain = MemDomain::new();
static G_WAIT: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
static G_GO: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));
/// What's given to the thread waiting, after it's started, on another CPU.
static G_NEW: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

fn waits_then_uses_what_it_was_given() {
    while G_GO.load(SeqCst) == 0 {
        G_WAIT.fetch_add(1, SeqCst);
    }
    G_NEW.store(1, SeqCst);
}

hermes::user_thread!(T_G, stack = 8192, domain = &DOM_G, priority = PRIORITY, waits_then_uses_what_it_was_given);

static DOM_F: MemDomain = MemDomain::new();
/// What `T_F` writes and was never given.
static F_NOT_ITS: UserData<AtomicUsize> = UserData::new(AtomicUsize::new(0));

fn faults_at_once() {
    F_NOT_ITS.store(1, SeqCst);
}

hermes::user_thread!(T_F, stack = 8192, domain = &DOM_F, priority = PRIORITY, faults_at_once);

fn address_of(data: &'static UserData<AtomicUsize>) -> usize {
    data.region().start
}

/// Waits until `thread` has ended, which it must within `PATIENCE`.
fn finish(thread: &'static Thread) -> ThreadEnd {
    let mut waited = 0;
    while !thread.is_finished() {
        assert!(waited < PATIENCE, "the thread never finished");
        sleep(1);
        waited += 1;
    }
    thread.end().expect("the thread finished")
}

/// Until `counter` has gone up `times` times while this CPU kept going and looked, which is what says
/// the thread counting runs at the same time as this one.
fn goes_up_as_this_runs(counter: &AtomicUsize, times: usize) {
    for _ in 0..times {
        let before = counter.load(SeqCst);
        let mut spins = 0u64;
        while counter.load(SeqCst) == before {
            spins += 1;
            if spins.is_multiple_of(1 << 20) {
                // A host can be very slow to get to a CPU: give it a moment, though not this test's turn.
                sleep(1);
                assert!(spins < 1 << 34, "the counting thread isn't running");
            }
        }
    }
}

fn faulted_at(end: ThreadEnd, address: usize) {
    match end {
        ThreadEnd::Faulted { address: at, .. } => assert_eq!(at, address, "faulted, but somewhere else"),
        other => panic!("should have faulted at {address:#x}: {other:?}"),
    }
}

hermes::ktest! {
    // verifies: HRM-MPU-009
    fn user_threads_of_two_domains_run_at_once_on_two_cpus_and_keep_apart() {
        set_current_cpu_mask(cpu_bit(0));
        for data in [&A_COUNT, &A_SECRET, &A_GO] {
            DOM_A.add_data(data).unwrap();
        }
        for data in [&B_COUNT, &B_SECRET, &B_GO] {
            DOM_B.add_data(data).unwrap();
        }
        T_A.set_cpu_mask(cpu_bit(1));
        T_B.set_cpu_mask(cpu_bit(2));
        T_A.start();
        T_B.start();
        // Both counting while this CPU watches: three at once, two of them in user mode in two domains.
        for _ in 0..50 {
            goes_up_as_this_runs(&A_COUNT, 1);
            goes_up_as_this_runs(&B_COUNT, 1);
        }
        // A can't reach B's while B runs on its own map next door, and B carries on.
        A_GO.store(1, SeqCst);
        faulted_at(finish(&T_A), address_of(&B_SECRET));
        assert_eq!(B_SECRET.load(SeqCst), 0xb);
        goes_up_as_this_runs(&B_COUNT, 100);
        // Nor B A's, after A's CPU has been in A's domain and left it.
        B_GO.store(1, SeqCst);
        faulted_at(finish(&T_B), address_of(&A_SECRET));
        assert_eq!(A_SECRET.load(SeqCst), 0xa);
    }

    // verifies: HRM-MPU-010
    fn memory_taken_from_a_domain_is_gone_on_its_other_cpu_by_the_time_that_returns() {
        set_current_cpu_mask(cpu_bit(0));
        T_S.set_cpu_mask(cpu_bit(1));
        for round in 0..20 {
            S_COUNT.store(0, SeqCst);
            DOM_S.add_data(&S_COUNT).unwrap();
            T_S.start();
            goes_up_as_this_runs(&S_COUNT, 100);
            // CPU 1 is in the domain, in user mode, with what it's using in its TLB.
            domain::remove_region(DOM_S.id(), S_COUNT.region());
            let left = S_COUNT.load(SeqCst);
            faulted_at(finish(&T_S), address_of(&S_COUNT));
            assert_eq!(S_COUNT.load(SeqCst), left, "round {round}: it went on counting after it was taken away");
        }
    }

    // verifies: HRM-MPU-010
    fn memory_given_to_a_domain_is_there_on_its_other_cpu_by_the_time_that_returns() {
        set_current_cpu_mask(cpu_bit(0));
        DOM_G.add_data(&G_WAIT).unwrap();
        DOM_G.add_data(&G_GO).unwrap();
        T_G.set_cpu_mask(cpu_bit(2));
        for round in 0..20 {
            G_GO.store(0, SeqCst);
            G_NEW.store(0, SeqCst);
            T_G.start();
            goes_up_as_this_runs(&G_WAIT, 100);
            DOM_G.add_data(&G_NEW).unwrap();
            G_GO.store(1, SeqCst);
            assert_eq!(finish(&T_G), ThreadEnd::Exited(0), "round {round}");
            assert_eq!(G_NEW.load(SeqCst), 1);
            domain::remove_region(DOM_G.id(), G_NEW.region());
        }
    }

    fn a_thread_that_faulted_is_started_again_from_another_cpu_the_moment_it_has_ended() {
        // This CPU does nothing but look for it to have ended, so it's often seen between its end and its
        // CPU's switch away from it, when it's still on the stacks it'd be started on again.
        set_current_cpu_mask(cpu_bit(0));
        T_F.set_cpu_mask(cpu_bit(1));
        for _ in 0..500 {
            T_F.start();
            let mut spins = 0u64;
            while !T_F.is_finished() {
                spins += 1;
                if spins.is_multiple_of(1 << 20) {
                    sleep(1);
                    assert!(spins < 1 << 34, "it never ended");
                }
            }
            faulted_at(T_F.end().expect("it ended"), address_of(&F_NOT_ITS));
        }
        assert_eq!(F_NOT_ITS.load(SeqCst), 0);
    }
}

hermes::ktest_main!("user_smp");
