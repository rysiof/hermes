//! spike
#![no_std]
#![no_main]

hermes::log_module!(spike, Debug);

hermes::ktest! {
    fn spike() {
        let x = 5u32;
        hermes::println!("{}", hermes_config::LOG_MAX_LEVEL);
        hermes::println!("{:?}", cfg!(CONFIG_LOG));
        hermes::println!("{:?}", hermes::log::stats());
        hermes::log_info!("hello {} from the spike", x);
        hermes::println!("{:?}", hermes::log::stats());
        hermes::log_debug!("debug {:x}", 255u32);
        hermes::log::flush();
        hermes::println!("{:?}", hermes::log::stats());
    }
}
hermes::ktest_main!("logging");
