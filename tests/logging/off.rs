//! Without `CONFIG_LOG`, calls compile and do nothing, though they're still type-checked.
#![no_std]
#![no_main]

hermes::log_module!(off, Debug);

hermes::stats_group!(OFF, "off", { count: counter, level: gauge });

fn unused_but_for_the_log() -> u32 {
    panic!("the arguments of a log call that's compiled out mustn't be evaluated");
}

hermes::ktest! {
    fn nothing_happens() {
        assert!(!cfg!(CONFIG_LOG));
        assert!(!cfg!(CONFIG_TELEMETRY));
        let value = 5;
        hermes::log_error!("value {}", value);
        hermes::log_info!("value {}", unused_but_for_the_log());
        hermes::stat_inc!(OFF::count);
        hermes::stat_set!(OFF::level, 3);
    }
}

static DOMAIN: hermes::domain::MemDomain = hermes::domain::MemDomain::new();

fn asks_anyway() {
    let refused = hermes_user::log(hermes_user::LogLevel::Info, "off", b"x") == Err(hermes_user::Error::NoSuchCall);
    hermes_user::exit(usize::from(!refused));
}

hermes::user_thread!(ASKS, stack = 8192, domain = &DOMAIN, priority = 10, asks_anyway);

hermes::ktest! {
    fn user_mode_is_told_there_is_no_such_call() {
        ASKS.start();
        ASKS.join();
        assert_eq!(ASKS.end(), Some(hermes::thread::ThreadEnd::Exited(0)));
    }
}

hermes::ktest_main!("off");
