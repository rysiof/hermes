//! Configuration that outlasts a reboot, on any board:
//!
//! The app's configuration is a JSON object with a CRC-32 after it, kept as one setting on NVS, on
//! flash simulated in RAM. Each "boot" forgets what's in memory, opens the store again and loads what's
//! there, then counts itself and saves. A backup of the setting goes out as base64, as it might to a
//! person's notes, and coming back in, the CRC is what tells a mistyped one from a good one.
//!
//!     bazel run //samples/settings:settings_qemu_riscv64
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
// Cortex-M0 and RV32E can't add atomically by themselves, and this does it for them.
use hermes::hash_map::HashMap;
use hermes::json::{Event, JsonError, Reader, Writer};
use hermes::settings::{self, SettingsError};
use hermes::{ExitCode, base64, crc, println};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

/// The partition in `prj.overlay`.
const PARTITION: &str = "settings";
const KEY: &str = "app/config";
/// Longest JSON text, with room for its CRC after it.
const MAX_CONFIG: usize = 128;
const MAX_BACKUP: usize = base64::encoded_len(MAX_CONFIG);

const DEFAULT_INTERVAL_MS: u32 = 1000;

// The configuration in memory, which a reboot loses.
static BOOTS: AtomicU32 = AtomicU32::new(0);
static INTERVAL_MS: AtomicU32 = AtomicU32::new(DEFAULT_INTERVAL_MS);
static LED: AtomicBool = AtomicBool::new(false);
static LOADED: AtomicBool = AtomicBool::new(false);

/// Why a value didn't make a configuration. Handlers report an `i32`, so these are what they say.
#[derive(Clone, Copy, Debug)]
enum ConfigError {
    TooShort = -1,
    BadCrc = -2,
    NotJson = -3,
    Missing = -4,
}

/// What a member of the object can be, here.
#[derive(Clone, Copy)]
enum Value {
    Number(u64),
    Bool(bool),
}

/// The configuration as JSON, with its CRC-32 after it, little-endian.
fn encode(out: &mut [u8; MAX_CONFIG]) -> Result<usize, JsonError> {
    let mut writer = Writer::new(&mut out[..MAX_CONFIG - 4]);
    writer.begin_object()?;
    writer.key("version")?;
    writer.uint(1)?;
    writer.key("boots")?;
    writer.uint(BOOTS.load(SeqCst).into())?;
    writer.key("interval_ms")?;
    writer.uint(INTERVAL_MS.load(SeqCst).into())?;
    writer.key("led")?;
    writer.boolean(LED.load(SeqCst))?;
    writer.end_object()?;
    let length = writer.finish()?.len();
    let crc = crc::crc32_ieee(&out[..length]);
    out[length..length + 4].copy_from_slice(&crc.to_le_bytes());
    Ok(length + 4)
}

/// Checks the CRC and returns the JSON it covers.
fn checked(value: &[u8]) -> Result<&str, ConfigError> {
    let split = value.len().checked_sub(4).ok_or(ConfigError::TooShort)?;
    let (text, stored) = value.split_at(split);
    if crc::crc32_ieee(text).to_le_bytes() != stored {
        return Err(ConfigError::BadCrc);
    }
    core::str::from_utf8(text).map_err(|_| ConfigError::NotJson)
}

/// The members of a flat JSON object, by name. Anything else in it is passed over.
fn members(text: &str) -> Result<HashMap<&str, Value, 8>, JsonError> {
    let mut map = HashMap::new();
    let mut reader = Reader::new(text);
    let mut key = None;
    while let Some(event) = reader.next_event()? {
        let value = match event {
            Event::Key(name) => {
                key = Some(name.raw());
                continue;
            }
            Event::Number(number) => Value::Number(number.as_u64()?),
            Event::Bool(flag) => Value::Bool(flag),
            // The object itself. One inside it is a member's value, and passed over below.
            Event::ObjectStart if key.is_none() => continue,
            Event::ObjectEnd => continue,
            other => {
                key = None;
                reader.skip(other)?;
                continue;
            }
        };
        if let Some(name) = key.take() {
            map.insert(name, value).map_err(|_| JsonError::TooSmall)?;
        }
    }
    Ok(map)
}

fn apply(value: &[u8]) -> Result<(), ConfigError> {
    let text = checked(value)?;
    let map = members(text).map_err(|_| ConfigError::NotJson)?;
    let number = |name| match map.get(&name) {
        Some(Value::Number(n)) => u32::try_from(*n).map_err(|_| ConfigError::NotJson),
        _ => Err(ConfigError::Missing),
    };
    BOOTS.store(number("boots")?, SeqCst);
    INTERVAL_MS.store(number("interval_ms")?, SeqCst);
    LED.store(matches!(map.get(&"led"), Some(Value::Bool(true))), SeqCst);
    LOADED.store(true, SeqCst);
    println!("  loaded {} ({} members, CRC good)", text, map.len());
    Ok(())
}

/// Takes `app/...` settings as they're loaded.
fn app_set(rest: &str, value: &[u8]) -> Result<(), i32> {
    if rest != "config" {
        return Ok(());
    }
    apply(value).map_err(|error| {
        println!("  config refused: {:?}", error);
        error as i32
    })
}

/// Hears that loading is done.
fn app_commit() -> Result<(), i32> {
    if !LOADED.load(SeqCst) {
        println!("  nothing stored: defaults");
    }
    Ok(())
}

/// What the settings subsystem hands a handler's export, to keep a value under a key.
type Save<'a> = dyn FnMut(&str, &[u8]) -> Result<(), SettingsError> + 'a;

/// Says what `settings::save` should keep.
fn app_export(save: &mut Save) -> Result<(), SettingsError> {
    let mut value = [0; MAX_CONFIG];
    let length = encode(&mut value).map_err(|_| SettingsError::ValueTooLong)?;
    save(KEY, &value[..length])
}

hermes::settings_handler!("app", set = app_set, commit = app_commit, export = app_export);

/// What a reboot does to memory, and what starting up does after it.
fn boot(number: u32) -> Result<(), SettingsError> {
    BOOTS.store(0, SeqCst);
    INTERVAL_MS.store(DEFAULT_INTERVAL_MS, SeqCst);
    LED.store(false, SeqCst);
    LOADED.store(false, SeqCst);
    println!("boot {}:", number);
    settings::use_nvs(PARTITION)?;
    settings::load()?;
    BOOTS.fetch_add(1, SeqCst);
    println!(
        "  boots={} interval_ms={} led={}",
        BOOTS.load(SeqCst),
        INTERVAL_MS.load(SeqCst),
        LED.load(SeqCst)
    );
    Ok(())
}

/// The stored setting, as base64.
fn backup(out: &mut [u8; MAX_BACKUP]) -> Result<&str, SettingsError> {
    let mut value = [0; MAX_CONFIG];
    let length = settings::read_one(KEY, &mut value)?;
    let encoded = base64::encode(&value[..length], out).map_err(|_| SettingsError::ValueTooLong)?;
    Ok(core::str::from_utf8(&out[..encoded]).unwrap_or("?"))
}

/// Puts a backup back, if it's what was backed up.
fn restore(text: &str) -> Result<(), SettingsError> {
    let mut value = [0; MAX_CONFIG];
    let Ok(length) = base64::decode(text.as_bytes(), &mut value) else {
        println!("restore: not base64");
        return Ok(());
    };
    match checked(&value[..length]) {
        Ok(json) => {
            settings::save_one(KEY, &value[..length])?;
            println!("restore: saved {}", json);
        }
        Err(error) => println!("restore: refused, {:?}", error),
    }
    Ok(())
}

fn run() -> Result<(), SettingsError> {
    // The first boot finds nothing and saves defaults.
    boot(1)?;
    settings::save()?;

    // The second, as if someone had changed two things since.
    boot(2)?;
    INTERVAL_MS.store(250, SeqCst);
    LED.store(true, SeqCst);
    println!("  changed: interval_ms=250 led=true");
    settings::save()?;
    let mut saved = [0; MAX_BACKUP];
    let saved = backup(&mut saved)?;
    println!("backup: {}", saved);

    boot(3)?;
    settings::save()?;

    // The backup from the second boot, with one character copied wrong: still base64, but not the
    // same bytes, which the CRC finds.
    let mut typo = [0; MAX_BACKUP];
    let typo = &mut typo[..saved.len()];
    typo.copy_from_slice(saved.as_bytes());
    typo[10] = if typo[10] == b'A' { b'B' } else { b'A' };
    restore(core::str::from_utf8(typo).unwrap_or("?"))?;
    // And as it was.
    restore(saved)?;

    // Which the next boot finds, in place of what the third saved.
    boot(4)?;
    Ok(())
}

fn entry() {
    println!("Hermes settings sample");
    match run() {
        Ok(()) => {
            println!("done");
            hermes::exit(ExitCode::Success);
        }
        Err(error) => {
            println!("failed: {:?}", error);
            hermes::exit(ExitCode::Failure);
        }
    }
}

hermes::main!(entry);
