//! Sv48 asked of a hart without it: never gets here, as the kernel stops when satp reads back Bare. §7.72.
#![no_std]
#![no_main]

hermes::ktest! {
    fn never_runs() {
        hermes::println!("translated by a mode the hart has not got");
    }
}

hermes::ktest_main!("sv48_absent");
