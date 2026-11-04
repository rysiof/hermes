//! Settings across real resets, with QEMU's own log as witness that they were. The image goes through
//! its stages by how it booted, so if it ever comes up wrong, it fails, and if it never gets through,
//! the runner's timeout does that for it.
//!
//! It's built three ways, by `.conf`. Real flash under QEMU, on the boards with some: this is what
//! says flash contents really do survive QEMU's reset. Flash simulated in retained RAM, on every
//! board, which a cold reset takes with it. And a file on a real SD card. With `CONFIG_SETTINGS_ZMS`,
//! the flash has ZMS on it rather than NVS: see `tests/zms`.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::boot::{self, BootReason};
use hermes::settings::{self, SettingsError};
use hermes::{Arch, Cpu, ExitCode, ResetKind, println, test};

const CASES: usize = 4;
/// Nothing in it survives a cold reset. That's its whole difference from real storage.
const LOST_WHEN_COLD: bool = cfg!(CONFIG_FLASH_SIMULATOR);

static SEEN_ADDR: AtomicU32 = AtomicU32::new(0);
static SEEN_PORT: AtomicU32 = AtomicU32::new(0);
static SEEN_NAME: AtomicU32 = AtomicU32::new(0);
static SEEN_OTHER: AtomicU32 = AtomicU32::new(0);
static COMMITS: AtomicU32 = AtomicU32::new(0);

fn net_set(rest: &str, value: &[u8]) -> Result<(), i32> {
    match rest {
        "ip/addr" if value == b"10.0.0.1" => {
            SEEN_ADDR.fetch_add(1, SeqCst);
        }
        "port" => SEEN_PORT.store(u32::from(u16::from_le_bytes([value[0], value[1]])), SeqCst),
        _ => {
            SEEN_OTHER.fetch_add(1, SeqCst);
        }
    }
    Ok(())
}

fn sys_set(rest: &str, value: &[u8]) -> Result<(), i32> {
    if rest == "name" && value == b"before" {
        SEEN_NAME.fetch_add(1, SeqCst);
    } else {
        SEEN_OTHER.fetch_add(1, SeqCst);
    }
    Ok(())
}

fn commit() -> Result<(), i32> {
    COMMITS.fetch_add(1, SeqCst);
    Ok(())
}

hermes::settings_handler!("net", set = net_set, commit = commit);
hermes::settings_handler!("sys", set = sys_set);

#[cfg(CONFIG_FILE_SYSTEM)]
fn open() {
    use hermes::{fs, storage};
    fs::mount("sd", storage::sd_card().unwrap()).unwrap();
    settings::use_file("/sd/SETTINGS.LOG").unwrap();
}

#[cfg(not(CONFIG_FILE_SYSTEM))]
fn partition() -> &'static str {
    if cfg!(CONFIG_FLASH_SIMULATOR) {
        "sim_storage"
    } else {
        "storage"
    }
}

#[cfg(all(not(CONFIG_FILE_SYSTEM), not(CONFIG_SETTINGS_ZMS)))]
fn open() {
    settings::use_nvs(partition()).unwrap();
}

#[cfg(all(not(CONFIG_FILE_SYSTEM), CONFIG_SETTINGS_ZMS))]
fn open() {
    settings::use_zms(partition()).unwrap();
}

fn seen() -> (u32, u32, u32, u32) {
    (
        SEEN_ADDR.load(SeqCst),
        SEEN_PORT.load(SeqCst),
        SEEN_NAME.load(SeqCst),
        SEEN_OTHER.load(SeqCst),
    )
}

fn first_boot() {
    test::begin("settings_reset", CASES);
    test::case("a_new_place_has_nothing_in_it", || {
        settings::load().unwrap();
        assert_eq!(seen(), (0, 0, 0, 0));
        assert_eq!(COMMITS.load(SeqCst), 1);
    });
    settings::save_one("net/ip/addr", b"10.0.0.1").unwrap();
    settings::save_one("net/port", &80u16.to_le_bytes()).unwrap();
    settings::save_one("sys/name", b"before").unwrap();
    settings::save_one("sys/gone", b"deleted before the reset").unwrap();
    settings::delete("sys/gone").unwrap();
    boot::sys_reboot(ResetKind::Warm);
}

fn second_boot() {
    test::resume();
    test::case("saved_settings_survive_a_warm_reset", || {
        settings::load().unwrap();
        assert_eq!(seen(), (1, 80, 1, 0));
        assert_eq!(COMMITS.load(SeqCst), 1);
    });
    settings::save_one("net/port", &8080u16.to_le_bytes()).unwrap();
    settings::delete("sys/name").unwrap();
    boot::sys_reboot(ResetKind::Warm);
}

fn third_boot() {
    test::resume();
    test::case("changes_and_deletions_survive_another", || {
        settings::load().unwrap();
        assert_eq!(seen(), (1, 8080, 0, 0));
    });
    boot::sys_reboot(ResetKind::Cold);
}

fn last_boot() {
    test::resume();
    test::case("a_cold_reset_is_survived_by_what_is_really_storage", || {
        settings::load().unwrap();
        if LOST_WHEN_COLD {
            assert_eq!(seen(), (0, 0, 0, 0));
            assert_eq!(
                settings::read_one("net/port", &mut [0; 2]),
                Err(SettingsError::NotFound)
            );
        } else {
            assert_eq!(seen(), (1, 8080, 0, 0));
        }
    });
    test::finish(CASES);
    Cpu::exit(ExitCode::Success)
}

fn entry() {
    println!("boot: {:?} {}", boot::reason(), boot::warm_boots());
    open();
    match (boot::reason(), boot::warm_boots()) {
        (BootReason::PowerOn, 0) => first_boot(),
        (BootReason::SoftwareWarm, 1) => second_boot(),
        (BootReason::SoftwareWarm, 2) => third_boot(),
        (BootReason::SoftwareCold, 0) => last_boot(),
        (reason, boots) => panic!("unexpected boot: {:?}, {} warm", reason, boots),
    }
}

hermes::main!(entry);
