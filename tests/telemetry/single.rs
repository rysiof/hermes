//! Statistics in an image with no threads and no user mode, so no service: only the kernel's API.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::telemetry;
use hermes::{irq, stat_add, stat_inc, stat_set, time};

hermes::stats_group!(SINGLE, "single", { events: counter, level: gauge });

static HANDLED: AtomicU32 = AtomicU32::new(0);

fn on_soft() {
    stat_inc!(SINGLE::events);
    HANDLED.fetch_add(1, SeqCst);
}

hermes::ktest! {
    fn there_is_no_user_mode_here() {
        assert!(!cfg!(CONFIG_MULTITHREADING));
        assert!(!cfg!(CONFIG_USERSPACE));
    }

    fn statistics_work_and_can_be_read_by_name() {
        let before = u64::from(SINGLE::events.get());
        stat_add!(SINGLE::events, 5);
        stat_set!(SINGLE::level, 3);
        assert_eq!(telemetry::read("single.events"), Some(before + 5));
        assert_eq!(telemetry::read("single.level"), Some(3));
        assert_eq!(telemetry::read("single.nothing"), None);
        assert!(telemetry::read("kernel.uptime_ms").is_some());
    }

    fn interrupts_are_counted() {
        irq::connect(irq::SOFT_LINE, 1, on_soft).unwrap();
        let before = telemetry::irq_count(irq::SOFT_LINE);
        let events = SINGLE::events.get();
        irq::raise_soft();
        let deadline = time::now() + 5000;
        while HANDLED.load(SeqCst) == 0 {
            assert!(time::now() < deadline);
            core::hint::spin_loop();
        }
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(telemetry::irq_count(irq::SOFT_LINE), before + 1);
        assert_eq!(SINGLE::events.get(), events + 1);
    }

    fn every_statistic_can_be_walked() {
        let mut names = 0;
        let total = telemetry::read_entries(0, |_| {
            names += 1;
            true
        });
        assert_eq!(names, total);
        assert!(total >= 4);
    }
}

hermes::ktest_main!("telemetry_single");
