//! MCUmgr's file, settings, statistics and shell groups by UDP, asked by smpclient: `tools/smpclient/mcumgr_stranger.py`,
//! on a tap device in a namespace of the run's own.
#![no_std]
#![no_main]

extern crate alloc;

use core::fmt::Write as _;
use hermes::shell::Shell;
use hermes::{fs, settings, storage};

include!("stranger_common.rs");

hermes::stats_group!(OBS, "obs", { hits: counter, level: gauge });

fn stranger(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
    if args[0] == "fail" {
        return Err(-5);
    }
    writeln!(shell, "said {}", args[0]).map_err(|_| -1)
}

hermes::shell_cmd!(
    "stranger",
    usage = "<word>",
    args = 1..=1,
    help = "Says its word",
    handler = stranger
);

fn serve() {
    hermes::mcumgr::udp::serve();
}

hermes::thread!(SERVER, stack = 16384, priority = 12, serve);

hermes::ktest! {
    fn smpclient_uses_every_group() {
        let mut disk = storage::ram_disk(256 * 1024);
        fs::format(&mut disk).unwrap();
        fs::mount("ram", disk).unwrap();
        settings::use_file("/ram/SETTINGS.TXT").unwrap();
        for _ in 0..3 {
            hermes::stat_inc!(OBS::hits);
        }
        hermes::stat_set!(OBS::level, 42);
        start();
        SERVER.start();
        // smpclient does all it does before this is answered.
        tell(format_args!("serving"));
        let file = fs::read("/ram/UP.BIN").unwrap();
        assert_eq!(file.len(), 20_000);
        assert!(file.iter().enumerate().all(|(at, &byte)| byte == (at * 7 + at / 256) as u8));
        ended(1);
    }
}

hermes::ktest_main!("net_mcumgr_stranger");
