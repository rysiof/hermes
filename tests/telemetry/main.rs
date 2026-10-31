//! Statistics and the telemetry service, from threads, interrupts and a module in user mode.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;
use hermes::stats::Stat;
use hermes::telemetry::{self, Kind};
use hermes::thread::{ThreadEnd, sleep};
use hermes::{ipc, irq, loader, log, log_info, mem, println, stat_add, stat_inc, stat_set, time, user};
use hermes_kcore::log::frame::{TELEMETRY_PREFIX, write_frame_as};
use hermes_kcore::telemetry::{END, Entry, OP_GET, parse_reply, read_request};

hermes::log_module!(telemetry_test, Debug);

hermes::stats_group!(TEST, "test", {
    interrupts: counter,
    thread_events: counter,
    fixed: counter,
    level: gauge,
});

hermes::stats_group!(OTHER, "other", {
    only_one: gauge,
});

const INTERRUPTS: u32 = 50;

fn on_soft() {
    stat_inc!(TEST::interrupts);
}

/// Fetches every statistic through the service, in pages of what fits `capacity`.
fn all_through_service(capacity: usize) -> Vec<(Kind, String, u64)> {
    let mut buffer = alloc::vec![0; capacity];
    let mut cursor = 0;
    let mut entries = Vec::new();
    loop {
        let len = ipc::call("telemetry", &read_request(cursor), &mut buffer).unwrap();
        let reply = parse_reply(&buffer[..len]).unwrap();
        assert!(reply.count > 0, "a page with nothing on it never finishes");
        for entry in reply.entries() {
            let Entry { kind, name, value } = entry.unwrap();
            entries.push((kind, name.to_string(), value));
        }
        if reply.next == END {
            assert_eq!(reply.total as usize, entries.len(), "the total should be what was seen");
            return entries;
        }
        cursor = reply.next;
    }
}

fn value_of(entries: &[(Kind, String, u64)], name: &str) -> Option<u64> {
    entries.iter().find(|e| e.1 == name).map(|e| e.2)
}

fn get(name: &str) -> Result<u64, user::Error> {
    // No allocation in here, as it's asked what the heap is doing.
    let mut request = [0; 64];
    request[0] = OP_GET;
    request[1..1 + name.len()].copy_from_slice(name.as_bytes());
    let mut buffer = [0; 128];
    let len = ipc::call("telemetry", &request[..1 + name.len()], &mut buffer)?;
    let reply = parse_reply(&buffer[..len]).unwrap();
    assert_eq!(reply.op, OP_GET);
    assert_eq!(reply.count, 1);
    let entry = reply.entries().next().unwrap().unwrap();
    assert_eq!(entry.name, name);
    Ok(entry.value)
}

hermes::ktest! {
    fn statistics_count_from_threads() {
        let before = TEST::thread_events.get();
        stat_inc!(TEST::thread_events);
        stat_add!(TEST::thread_events, 9);
        assert_eq!(TEST::thread_events.get(), before + 10);
    }

    fn gauges_hold_what_they_are_told() {
        stat_set!(TEST::level, 7);
        assert_eq!(TEST::level.get(), 7);
        stat_set!(TEST::level, 3);
        assert_eq!(telemetry::read("test.level"), Some(3));
    }

    fn statistics_count_from_interrupts_with_every_line_counted() {
        irq::connect(irq::SOFT_LINE, 1, on_soft).unwrap();
        let line_before = telemetry::irq_count(irq::SOFT_LINE);
        let counted_before = TEST::interrupts.get();
        for i in 1..=INTERRUPTS {
            irq::raise_soft();
            let deadline = time::now() + 5000;
            while TEST::interrupts.get() - counted_before < i {
                assert!(time::now() < deadline, "interrupt {i} never came");
                core::hint::spin_loop();
            }
        }
        irq::disconnect(irq::SOFT_LINE);
        assert_eq!(TEST::interrupts.get() - counted_before, INTERRUPTS);
        assert_eq!(telemetry::irq_count(irq::SOFT_LINE) - line_before, INTERRUPTS);
        assert_eq!(telemetry::irq_count(1 << 20), 0);
        // And it's there to be read as the service sees it.
        let name = alloc::format!("irq.line{}", irq::SOFT_LINE);
        assert_eq!(telemetry::read(&name), Some(u64::from(telemetry::irq_count(irq::SOFT_LINE))));
    }

    fn context_switches_are_counted() {
        let before = telemetry::context_switches();
        for _ in 0..10 {
            sleep(1);
        }
        let after = telemetry::context_switches();
        // There and back would be 20, but where a switch is deferred, as on Cortex-M, a wakeup can
        // overtake it, and that sleep then takes no switch at all.
        assert!(after - before >= 10, "{before} to {after}");
    }

    fn cpu_time_goes_to_the_thread_that_used_it() {
        let me = hermes::thread::current();
        // Time only counts once a thread's switched away from.
        sleep(1);
        let before = telemetry::thread_cpu_ticks(me);
        let start = time::now();
        while time::now() - start < 20 {
            core::hint::spin_loop();
        }
        sleep(1);
        let used = telemetry::thread_cpu_ticks(me) - before;
        assert!((20..2000).contains(&used), "used {used}");
        // Whereas idle, which it's not, isn't charged to it while it sleeps.
        let before = telemetry::thread_cpu_ticks(me);
        sleep(500);
        assert!(telemetry::thread_cpu_ticks(me) - before < 250);
    }

    fn the_kernels_own_figures_are_right() {
        let all = all_through_service(512);
        let uptime = value_of(&all, "kernel.uptime_ms").unwrap();
        let now = time::uptime_millis();
        assert!(uptime <= now, "{uptime} {now}");
        assert!(value_of(&all, "kernel.context_switches").unwrap() > 0);
        let heap = mem::stats();
        assert_eq!(value_of(&all, "heap.capacity"), Some(heap.capacity as u64));
        assert!(value_of(&all, "heap.free_bytes").is_some());
        assert!(value_of(&all, "heap.allocated_bytes").is_some());
        assert!(value_of(&all, "heap.peak_allocated_bytes").is_some());
        assert!(value_of(&all, "heap.allocations").is_some());
        assert!(value_of(&all, "heap.largest_free").is_some());
        let kinds = |name: &str| all.iter().find(|e| e.1 == name).unwrap().0;
        assert_eq!(kinds("kernel.uptime_ms"), Kind::Gauge);
        assert_eq!(kinds("kernel.context_switches"), Kind::Counter);
        assert_eq!(kinds("heap.free_bytes"), Kind::Gauge);
    }

    fn heap_figures_follow_the_heap() {
        let block = mem::alloc(4096, 8).unwrap();
        assert_eq!(get("heap.free_bytes").unwrap(), mem::stats().free_bytes as u64);
        assert_eq!(get("heap.allocations").unwrap(), mem::stats().allocations as u64);
        let during = get("heap.allocations").unwrap();
        // SAFETY: from `alloc` just above, and not used since.
        unsafe { mem::free(block) };
        assert_eq!(get("heap.allocations").unwrap(), during - 1);
    }

    fn dropped_logs_are_reported() {
        log::flush();
        let before = telemetry::read("kernel.log_dropped").unwrap();
        for _ in 0..2000 {
            log_info!("filling up the queue");
        }
        let dropped = log::stats().dropped;
        assert!(dropped > before);
        assert_eq!(telemetry::read("kernel.log_dropped"), Some(dropped));
        log::flush();
    }

    fn the_service_is_registered_and_pages_cover_everything() {
        stat_set!(TEST::level, 99);
        let whole = all_through_service(4096);
        // Small enough to take many pages, though big enough for the longest name in use.
        let paged = all_through_service(80);
        let names = |entries: &[(Kind, String, u64)]| entries.iter().map(|e| e.1.clone()).collect::<Vec<_>>();
        assert_eq!(names(&whole), names(&paged));
        for name in ["test.interrupts", "test.fixed", "test.level", "test.thread_events", "other.only_one"] {
            assert!(value_of(&whole, name).is_some(), "{name} is missing");
        }
        assert_eq!(value_of(&paged, "test.level"), Some(99));
        let mut sorted = names(&whole);
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), whole.len(), "something appears twice");
    }

    fn the_service_refuses_what_it_should() {
        let mut reply = [0; 64];
        use user::Error;
        assert_eq!(ipc::call("telemetry", b"", &mut reply), Err(Error::Invalid));
        assert_eq!(ipc::call("telemetry", b"\x07", &mut reply), Err(Error::Invalid));
        assert_eq!(ipc::call("telemetry", b"\x01\x00", &mut reply), Err(Error::Invalid));
        assert_eq!(ipc::call("telemetry", b"\x02", &mut reply), Err(Error::Invalid));
        assert_eq!(ipc::call("telemetry", b"\x02\xff\xfe", &mut reply), Err(Error::Invalid));
        assert_eq!(ipc::call("telemetry", &[1; 65], &mut reply), Err(Error::Invalid));
        assert_eq!(get("no.such.statistic"), Err(Error::NotFound));
        // Too small for the header, or for anything at all.
        assert_eq!(ipc::call("telemetry", &read_request(0), &mut reply[..9]), Err(Error::TooBig));
        assert_eq!(ipc::call("telemetry", &read_request(0), &mut reply[..10 + 4]), Err(Error::TooBig));
        // A cursor past the end is the end.
        let len = ipc::call("telemetry", &read_request(0xfffe), &mut reply).unwrap();
        let answer = parse_reply(&reply[..len]).unwrap();
        assert_eq!((answer.count, answer.next), (0, END));
    }

    fn a_module_in_user_mode_can_ask() {
        stat_set!(TEST::fixed, 1234);
        let module = loader::load(loader::embedded("telemetry_client").unwrap()).unwrap();
        assert_eq!(loader::wait(module), Some(ThreadEnd::Exited(0)));
        loader::unload(module).unwrap();
    }

    fn the_host_can_decode_what_the_service_says() {
        // Frames for the harness to pass to tools/log_decode, which checks telemetry_expected.txt.
        stat_set!(TEST::fixed, 1234);
        stat_set!(OTHER::only_one, 7);
        let mut buffer = [0; 512];
        let mut cursor = 0;
        loop {
            let len = ipc::call("telemetry", &read_request(cursor), &mut buffer).unwrap();
            let mut line = String::new();
            write_frame_as(TELEMETRY_PREFIX, &buffer[..len], &mut line).unwrap();
            println!("{}", line);
            let reply = parse_reply(&buffer[..len]).unwrap();
            if reply.next == END {
                break;
            }
            cursor = reply.next;
        }
    }

    fn snapshots_can_be_written_on_demand_and_periodically() {
        log::flush();
        struct Finder;
        static SEEN: Stat = Stat::new();
        impl log::Backend for Finder {
            fn write(&self, record: &[u8]) {
                if let Ok(record) = log::decode(record)
                    && let log::Body::Text { module: "telemetry", message, .. } = record.body
                    && message.starts_with("test.fixed=1234")
                {
                    SEEN.add(1);
                }
            }
        }
        static FINDER: Finder = Finder;
        assert!(log::add_backend(&FINDER));

        telemetry::write_snapshot();
        log::flush();
        assert_eq!(SEEN.get(), 1, "one snapshot on demand");

        telemetry::set_snapshot_period(20);
        let deadline = time::now() + 5000;
        while SEEN.get() < 4 {
            assert!(time::now() < deadline, "snapshots aren't coming");
            sleep(5);
            log::flush();
        }
        telemetry::set_snapshot_period(0);
        // One may have been on its way, but after that they stop.
        sleep(30);
        log::flush();
        let stopped = SEEN.get();
        sleep(100);
        log::flush();
        assert_eq!(SEEN.get(), stopped);
    }

    fn names_are_formatted_as_the_wire_format_says() {
        let mut text = String::new();
        write!(text, "{}", telemetry::read("test.fixed").unwrap()).unwrap();
        assert_eq!(text, "1234");
    }
}

hermes::ktest_main!("telemetry");
