//! MCUmgr's file, settings, statistics and shell groups over UDP, with no bootloader and no image group: `tools/net_peer`
//! drives them with tools/mcumgr's client through QEMU's hostfwd (`mcumgr_peer.py`), and this checks the file it
//! uploaded as the file system here has it, by the CRC-32 the host worked out.
#![no_std]
#![no_main]

use core::fmt::Write as _;
use hermes::shell::Shell;
use hermes::{fs, settings, storage};

include!("common.rs");

hermes::stats_group!(OBS, "obs", { hits: counter, level: gauge });

fn mcumgr_test(shell: &mut Shell, args: &[&str]) -> Result<(), i32> {
    if args[0] == "fail" {
        return Err(-5);
    }
    if args[0] == "long" {
        // 612 bytes, more than MCUmgr's shell group once kept, in characters of two bytes each.
        for _ in 0..6 {
            for _ in 0..50 {
                write!(shell, "\u{e9}").map_err(|_| -1)?;
            }
            writeln!(shell).map_err(|_| -1)?;
        }
        return Ok(());
    }
    write!(shell, "said").map_err(|_| -1)?;
    for arg in args {
        write!(shell, " {arg}").map_err(|_| -1)?;
    }
    writeln!(shell).map_err(|_| -1)
}

hermes::shell_cmd!(
    "mcumgr_test",
    usage = "<words>",
    args = 1..=4,
    help = "Says its words",
    handler = mcumgr_test
);

hermes::thread!(SERVER, stack = 16384, priority = 12, serve);

fn serve() {
    hermes::mcumgr::udp::serve();
}

hermes::ktest! {
    fn the_host_uses_every_group() {
        let mut disk = storage::ram_disk(256 * 1024);
        fs::format(&mut disk).unwrap();
        fs::mount("ram", disk).unwrap();
        settings::use_file("/ram/SETTINGS.TXT").unwrap();
        fs::create_dir("/ram/SUB").unwrap();
        for _ in 0..3 {
            hermes::stat_inc!(OBS::hits);
        }
        hermes::stat_set!(OBS::level, 42);
        // Up, with an address, before the server starts.
        let _ = interface();
        SERVER.start();

        let mut answer = [0; 1024];
        let verdict = ask("mcumgr 1337", &mut answer);
        let crc = verdict.strip_prefix("ok crc=").unwrap_or_else(|| panic!("{verdict}"));
        let crc = u32::from_str_radix(crc, 16).unwrap();
        let file = fs::read("/ram/UP.BIN").unwrap();
        assert_eq!(file.len(), 3000);
        assert_eq!(hermes::crc::crc32_ieee(&file), crc);
        // The upload that was given up left what it had, and no more.
        assert_eq!(fs::read("/ram/PART.BIN").unwrap(), b"aaaaaaaaaa");
        // Nothing outside /ram was made.
        assert!(fs::metadata("/UP.BIN").is_err());
    }
}

hermes::ktest_main!("mcumgr_groups");
