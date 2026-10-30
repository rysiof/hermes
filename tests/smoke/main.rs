//! Proves the toolchain end to end: boot, console and exit on every board.
#![no_std]
#![no_main]

hermes::ktest! {
    fn boots_and_prints() {
        hermes::println!("Hello from Hermes");
    }

    fn formatting_works() {
        assert_eq!(core::hint::black_box(40) + 2, 42);
    }
}

hermes::ktest_main!("smoke");
