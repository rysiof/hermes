//! Messages in a file, on a volume in RAM, read back through the file system.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use hermes::log::{self, file};
use hermes::{fs, log_info, storage};

hermes::log_module!(file_test, Debug);

fn read_log() -> String {
    file::close();
    String::from_utf8(fs::read(hermes_config::LOG_BACKEND_FILE_PATH).unwrap()).unwrap()
}

/// Times and threads differ, so they're what's stripped, as `tools/log_decode` does.
fn messages(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(|line| line.split_once("<inf> ").unwrap().1)
}

hermes::ktest! {
    fn with_nowhere_to_go_messages_are_counted_and_nothing_breaks() {
        let before = file::lost();
        log_info!("lost {}", 1);
        log::flush();
        assert_eq!(file::lost(), before + 1);
    }

    fn messages_reach_the_file() {
        let mut disk = storage::ram_disk(1024 * 1024);
        fs::format(&mut disk).unwrap();
        fs::mount("ram", disk).unwrap();
        log_info!("first {}", 1);
        log_info!("second {}", 2);
        log::flush();
        let text = read_log();
        let mut lines = messages(&text);
        assert!(lines.next().unwrap().ends_with("file_test: first 1"));
        assert!(lines.next().unwrap().ends_with("file_test: second 2"));
        assert!(lines.next().is_none());
    }

    fn a_reopened_file_carries_on() {
        log_info!("third {}", 3);
        log::flush();
        let text = read_log();
        assert_eq!(messages(&text).count(), 3);
        assert!(text.ends_with("file_test: third 3\n"));
    }

    fn a_lot_of_messages_all_get_there() {
        for i in 0..200 {
            log_info!("number {}", i);
            if i % 10 == 0 {
                log::flush();
            }
        }
        log::flush();
        let stats = log::stats();
        assert_eq!(stats.dropped, 0);
        let text = read_log();
        for (i, line) in messages(&text).skip(3).enumerate() {
            let number: usize = line.rsplit_once(' ').unwrap().1.parse().unwrap();
            assert_eq!(number, i);
        }
        assert_eq!(messages(&text).count(), 203);
    }

    fn the_volume_going_away_loses_messages_but_nothing_else() {
        file::close();
        fs::unmount("ram").unwrap();
        let before = file::lost();
        log_info!("nowhere");
        log::flush();
        assert_eq!(file::lost(), before + 1);
    }
}

hermes::ktest_main!("file");
