//! A binary log in a file: frames, a line each, for `tools/log_decode` to read.
#![no_std]
#![no_main]

extern crate alloc;

use hermes::log::{self, Arg, Body, file};
use hermes::{fs, log_info, storage};
use hermes_kcore::log::frame::parse_line;

hermes::log_module!(file_test, Debug);

hermes::ktest! {
    fn each_line_is_a_frame_holding_a_record() {
        let mut disk = storage::ram_disk(1024 * 1024);
        fs::format(&mut disk).unwrap();
        fs::mount("ram", disk).unwrap();
        log_info!("the {} of {}", 7u8, "text");
        log::flush();
        file::close();
        let data = fs::read(hermes_config::LOG_BACKEND_FILE_PATH).unwrap();
        let mut lines = data.split(|b| *b == b'\n').filter(|l| !l.is_empty());
        let line = lines.next().unwrap();
        assert!(lines.next().is_none());
        let mut record = [0; log::MAX_RECORD];
        let len = parse_line(line, &mut record).unwrap();
        let Body::Dictionary { mut args, .. } = log::decode(&record[..len]).unwrap().body else {
            panic!();
        };
        assert_eq!(args.next(), Some(Ok(Arg::Uint(7))));
        assert_eq!(args.next(), Some(Ok(Arg::Str("text"))));
    }
}

hermes::ktest_main!("file_binary");
