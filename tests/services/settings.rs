//! Settings and the subsystems that take them: on NVS on flash in RAM, or in a file on a RAM disk, by
//! which `.conf` this is built with. Nothing here depends on which.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicI32, AtomicU32, Ordering::SeqCst};
use hermes::settings::{self, SettingsError};

static NET_SETS: AtomicU32 = AtomicU32::new(0);
static IP_SETS: AtomicU32 = AtomicU32::new(0);
static COMMITS: AtomicU32 = AtomicU32::new(0);
/// What the handler for `bad` returns.
static BAD_SETS: AtomicU32 = AtomicU32::new(0);
static REENTERED: AtomicI32 = AtomicI32::new(0);

fn net_set(rest: &str, value: &[u8]) -> Result<(), i32> {
    NET_SETS.fetch_add(1, SeqCst);
    assert_eq!(rest, "mac");
    assert_eq!(value, b"aa:bb");
    Ok(())
}

fn ip_set(rest: &str, value: &[u8]) -> Result<(), i32> {
    IP_SETS.fetch_add(1, SeqCst);
    assert_eq!(rest, "addr");
    assert_eq!(value, b"10.0.0.1");
    Ok(())
}

fn commit() -> Result<(), i32> {
    COMMITS.fetch_add(1, SeqCst);
    Ok(())
}

fn export(save: &mut dyn FnMut(&str, &[u8]) -> Result<(), SettingsError>) -> Result<(), SettingsError> {
    save("net/mac", b"aa:bb")?;
    save("net/ip/addr", b"10.0.0.1")
}

fn bad_set(_rest: &str, _value: &[u8]) -> Result<(), i32> {
    BAD_SETS.fetch_add(1, SeqCst);
    Err(-5)
}

fn calling_back_set(_rest: &str, _value: &[u8]) -> Result<(), i32> {
    let result = settings::save_one("elsewhere/x", b"y");
    REENTERED.store(if result == Err(SettingsError::InHandler) { 1 } else { -1 }, SeqCst);
    Ok(())
}

hermes::settings_handler!("net", set = net_set, commit = commit, export = export);
hermes::settings_handler!("net/ip", set = ip_set);
hermes::settings_handler!("bad", set = bad_set);
hermes::settings_handler!("back", set = calling_back_set);

#[cfg(CONFIG_FILE_SYSTEM)]
fn fresh() {
    use hermes::{fs, storage};
    // A volume may be left from before, along with the settings in it.
    if let Ok(disk) = fs::unmount("ram") {
        drop(disk);
    }
    let mut disk = storage::ram_disk(1024 * 1024);
    fs::format(&mut disk).unwrap();
    fs::mount("ram", disk).unwrap();
    settings::use_file("/ram/SETTINGS.LOG").unwrap();
    reset_counts();
}

#[cfg(not(CONFIG_FILE_SYSTEM))]
fn fresh() {
    use hermes_kcore::storage::Flash;
    let mut part = hermes::flash_map::open("first").unwrap();
    let size = part.geometry().size;
    part.erase(0, size).unwrap();
    use_flash();
    reset_counts();
}

/// NVS on the partition, or with `CONFIG_SETTINGS_ZMS`, ZMS: see `tests/zms`.
#[cfg(all(not(CONFIG_FILE_SYSTEM), not(CONFIG_SETTINGS_ZMS)))]
fn use_flash() {
    settings::use_nvs("first").unwrap();
}

#[cfg(all(not(CONFIG_FILE_SYSTEM), CONFIG_SETTINGS_ZMS))]
fn use_flash() {
    settings::use_zms("first").unwrap();
}

fn reset_counts() {
    NET_SETS.store(0, SeqCst);
    IP_SETS.store(0, SeqCst);
    COMMITS.store(0, SeqCst);
    BAD_SETS.store(0, SeqCst);
}

/// What's kept as if it had been started again.
#[cfg(CONFIG_FILE_SYSTEM)]
fn reopen() {
    settings::use_file("/ram/SETTINGS.LOG").unwrap();
}

#[cfg(not(CONFIG_FILE_SYSTEM))]
fn reopen() {
    use_flash();
}

hermes::ktest! {
    fn what_is_saved_can_be_read_back() {
        fresh();
        let mut value = [0; 32];
        assert_eq!(settings::read_one("a/b", &mut value), Err(SettingsError::NotFound));
        settings::save_one("a/b", b"one").unwrap();
        assert_eq!(settings::read_one("a/b", &mut value), Ok(3));
        assert_eq!(&value[..3], b"one");
        settings::save_one("a/b", b"two!").unwrap();
        reopen();
        assert_eq!(settings::read_one("a/b", &mut value), Ok(4));
        assert_eq!(&value[..4], b"two!");
        assert_eq!(settings::read_one("a/b", &mut [0; 1]), Err(SettingsError::BufferTooSmall(4)));
        settings::delete("a/b").unwrap();
        settings::delete("a/b").unwrap();
        assert_eq!(settings::read_one("a/b", &mut value), Err(SettingsError::NotFound));
    }

    fn keys_and_values_that_wont_do_are_refused() {
        fresh();
        assert_eq!(settings::save_one("a//b", b"x"), Err(SettingsError::BadKey));
        assert_eq!(settings::delete(""), Err(SettingsError::BadKey));
        assert_eq!(settings::read_one("/a", &mut [0; 1]), Err(SettingsError::BadKey));
        let big = [0; hermes_config::SETTINGS_MAX_VALUE as usize + 1];
        assert_eq!(settings::save_one("a", &big), Err(SettingsError::ValueTooLong));
        assert_eq!(settings::save_one("a", &big[1..]), Ok(()));
    }

    fn loading_hands_each_to_the_handler_with_the_longest_name() {
        fresh();
        settings::save_one("net/mac", b"aa:bb").unwrap();
        settings::save_one("net/ip/addr", b"10.0.0.1").unwrap();
        settings::save_one("nobody/cares", b"x").unwrap();
        settings::save_one("network/not/net", b"x").unwrap();
        settings::load().unwrap();
        assert_eq!(NET_SETS.load(SeqCst), 1);
        assert_eq!(IP_SETS.load(SeqCst), 1);
        assert_eq!(COMMITS.load(SeqCst), 1);
    }

    fn loading_a_subtree_is_only_what_is_below_it() {
        fresh();
        settings::save_one("net/mac", b"aa:bb").unwrap();
        settings::save_one("net/ip/addr", b"10.0.0.1").unwrap();
        settings::load_subtree("net/ip").unwrap();
        assert_eq!(NET_SETS.load(SeqCst), 0);
        assert_eq!(IP_SETS.load(SeqCst), 1);
    }

    fn saving_asks_each_handler_what_it_wants_kept() {
        fresh();
        settings::save().unwrap();
        settings::load().unwrap();
        assert_eq!(NET_SETS.load(SeqCst), 1);
        assert_eq!(IP_SETS.load(SeqCst), 1);
    }

    fn a_handler_saying_no_is_reported_and_stops_nothing() {
        fresh();
        settings::save_one("bad/one", b"x").unwrap();
        settings::save_one("bad/two", b"x").unwrap();
        settings::save_one("net/mac", b"aa:bb").unwrap();
        assert_eq!(settings::load(), Err(SettingsError::Handler(-5)));
        assert_eq!(BAD_SETS.load(SeqCst), 2);
        assert_eq!(NET_SETS.load(SeqCst), 1);
        assert_eq!(COMMITS.load(SeqCst), 1);
    }

    fn a_handler_cant_call_back_in() {
        fresh();
        settings::save_one("back/x", b"y").unwrap();
        settings::load().unwrap();
        assert_eq!(REENTERED.load(SeqCst), 1);
    }

    fn many_changes_stay_right_as_space_gets_reclaimed() {
        fresh();
        // Set once, and it has to outlast it all.
        settings::save_one("still/here", b"never changed").unwrap();
        settings::save_one("gone/soon", b"deleted").unwrap();
        settings::delete("gone/soon").unwrap();
        let mut value = [0; 40];
        for round in 0..400u32 {
            value.fill(round as u8);
            let key = [b'k', b'0' + (round % 8) as u8];
            settings::save_one(core::str::from_utf8(&key).unwrap(), &value).unwrap();
        }
        reopen();
        let mut back = [0; 40];
        for index in 0..8u32 {
            let key = [b'k', b'0' + index as u8];
            assert_eq!(settings::read_one(core::str::from_utf8(&key).unwrap(), &mut back), Ok(40));
            assert_eq!(back, [(392 + index) as u8; 40]);
        }
        assert_eq!(settings::read_one("still/here", &mut back), Ok(13));
        assert_eq!(&back[..13], b"never changed");
        assert_eq!(settings::read_one("gone/soon", &mut back), Err(SettingsError::NotFound));
    }
}

hermes::ktest_main!("settings");
