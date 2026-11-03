//! An image with networking left as it comes, which is off: nothing of it's there to use.
#![no_std]
#![no_main]

#[cfg(CONFIG_NETWORKING)]
compile_error!("Networking has to be something an image asks for.");

hermes::ktest! {
    fn the_kernel_still_runs() {
        assert_eq!(1 + 1, 2);
    }
}

hermes::ktest_main!("net_off");
