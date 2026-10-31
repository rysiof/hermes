//! Binary logging as the image sees it: what goes in the queue and on the console, and its overflow.
#![no_std]
#![no_main]

use hermes::log::{self, Arg, Body, Level, Threshold, memory};
use hermes::log_info;
use hermes::thread::sleep;
use hermes_kcore::log::record::Writer;

hermes::log_module!(binary, Debug);

fn read_one() -> ([u8; log::MAX_RECORD], usize) {
    let mut buffer = [0; log::MAX_RECORD];
    let len = memory::read(&mut buffer).expect("there should be a message");
    (buffer, len)
}

hermes::ktest! {
    fn a_record_holds_only_numbers_and_typed_arguments() {
        log::flush();
        memory::clear();
        log_info!("a message of some length that isn't in the record {} {} {} {}", 7u32, -1i8, "str", true);
        log::flush();
        let (buffer, len) = read_one();
        let record = log::decode(&buffer[..len]).unwrap();
        let Body::Dictionary { level, module, site, args } = record.body else {
            panic!("{:?}", record.body);
        };
        assert_eq!(level, Level::Info);
        assert_eq!(module, log::id::module_id("binary"));
        assert!(site != 0);
        let mut args = args.map(Result::unwrap);
        assert_eq!(args.next(), Some(Arg::Uint(7)));
        assert_eq!(args.next(), Some(Arg::I8(-1)));
        assert_eq!(args.next(), Some(Arg::Str("str")));
        assert_eq!(args.next(), Some(Arg::Bool(true)));
        assert_eq!(args.next(), None);
        assert!(len < 40, "{len} bytes");
    }

    fn a_string_is_copied_at_the_call() {
        log::flush();
        memory::clear();
        let mut local = [b'a'; 4];
        {
            let text = core::str::from_utf8(&local).unwrap();
            log_info!("{}", text);
        }
        local.fill(b'z');
        log::flush();
        let (buffer, len) = read_one();
        let Body::Dictionary { mut args, .. } = log::decode(&buffer[..len]).unwrap().body else {
            panic!();
        };
        assert_eq!(args.next(), Some(Ok(Arg::Str("aaaa"))));
        assert_eq!(local[0], b'z');
    }

    fn too_much_is_cut_and_says_so() {
        log::flush();
        memory::clear();
        let long = [b'x'; 500];
        log_info!("{} {}", core::str::from_utf8(&long).unwrap(), 5u8);
        log::flush();
        let (buffer, len) = read_one();
        let record = log::decode(&buffer[..len]).unwrap();
        assert!(record.truncated);
        let Body::Dictionary { mut args, .. } = record.body else {
            panic!();
        };
        // The string fills what there is, and what came after it is gone.
        assert!(matches!(args.next(), Some(Ok(Arg::Str(text))) if text.len() > 32));
        assert_eq!(args.next(), None);
    }

    fn runtime_filters_apply() {
        log::flush();
        memory::clear();
        log::set_level("binary", Threshold::Error);
        log_info!("not this");
        log::set_level("binary", Threshold::Debug);
        log::flush();
        let mut buffer = [0; log::MAX_RECORD];
        assert_eq!(memory::read(&mut buffer), None);
    }

    fn overflow_is_exact_here_too() {
        while hermes::time::now() < 200 {
            sleep(1);
        }
        log::flush();
        memory::clear();
        // First byte, thread, two bytes of time, module and site numbers, one small integer, and
        // the queue's two for a length.
        let cost = 1 + 1 + 2 + 2 + 4 + 2 + 2;
        let room = hermes_config::LOG_BUFFER_SIZE as usize / cost;
        let before = log::stats();
        for _ in 0..room + 5 {
            log_info!("will overflow {}", 1u8);
        }
        let after = log::stats();
        assert_eq!(after.accepted - before.accepted, room as u64);
        assert_eq!(after.dropped - before.dropped, 5);
        log::flush();
        let mut buffer = [0; log::MAX_RECORD];
        let mut last = None;
        let mut messages = 0;
        while let Some(len) = memory::read(&mut buffer) {
            let body = log::decode(&buffer[..len]).unwrap().body;
            if let Body::Dropped { count } = body {
                last = Some(count);
            } else {
                messages += 1;
            }
        }
        assert_eq!(messages, room);
        assert_eq!(last, Some(5));
    }

    fn the_record_is_in_the_format_the_tool_expects() {
        // The host tool's own tests have this record too.
        let mut buffer = [0; 32];
        let header = log::Header { thread: 3, ticks: 1234, from_isr: false };
        let mut writer = Writer::dictionary(&mut buffer, Level::Warn, header, 0x1234, 0xdead_beef);
        writer.arg(Arg::Uint(300));
        let len = writer.finish();
        assert_eq!(buffer[..len], [0x09, 3, 0xd2, 0x09, 0x34, 0x12, 0xef, 0xbe, 0xad, 0xde, 1, 0xac, 0x02]);
    }
}

hermes::ktest_main!("binary");
