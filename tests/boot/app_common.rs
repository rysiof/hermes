// An application for the bootloader to run, included by app_a.rs and app_b.rs with their own NAME and SEED, so
// that the two are different images, each big enough for its swap to take several sectors. It says what it
// is, and then does what the host says on the console, a line at a time:
//
//     confirm | reboot | exit | test | perm | swap-type | list

use hermes::dfu::{PRIMARY, mcuboot};
use hermes::{ExitCode, ResetKind, println};

/// Something to make the image span sectors, different in each, and read at boot so that it's kept.
const BLOB_SIZE: usize = 300 * 1024;

const fn blob(seed: u32) -> [u8; BLOB_SIZE] {
    let mut out = [0u8; BLOB_SIZE];
    let mut state = seed;
    let mut i = 0;
    while i < BLOB_SIZE {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        out[i] = state as u8;
        i += 1;
    }
    out
}

static BLOB: [u8; BLOB_SIZE] = blob(SEED);

fn checksum() -> u32 {
    let blob = core::hint::black_box(&BLOB);
    blob.iter().fold(0x811c_9dc5u32, |hash, byte| (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193))
}

fn line(buffer: &mut [u8]) -> &str {
    let mut length = 0;
    loop {
        let Ok(byte) = hermes::console::input::read(hermes::time::Timeout::Forever) else { continue };
        match byte {
            b'\r' | b'\n' if length > 0 => return core::str::from_utf8(&buffer[..length]).unwrap_or(""),
            b'\r' | b'\n' => {}
            _ if length < buffer.len() => {
                buffer[length] = byte;
                length += 1;
            }
            _ => {}
        }
    }
}

fn entry() {
    let version = match mcuboot::read_bank_header(PRIMARY) {
        Ok(header) => header.version,
        Err(error) => {
            println!("app: no header in the primary slot: {error:?}");
            hermes::exit(ExitCode::Failure);
        }
    };
    println!(
        "app {NAME}: running {version}, confirmed {:?}, blob {:08x}, boot {:?}",
        mcuboot::is_img_confirmed(),
        checksum(),
        hermes::boot::reason()
    );
    let mut buffer = [0u8; 64];
    loop {
        println!("app {NAME}: ready");
        match line(&mut buffer) {
            "confirm" => println!("app {NAME}: confirm {:?}", mcuboot::write_img_confirmed()),
            "test" => println!("app {NAME}: test {:?}", mcuboot::request_upgrade(false)),
            "perm" => println!("app {NAME}: perm {:?}", mcuboot::request_upgrade(true)),
            "swap-type" => println!("app {NAME}: swap type {:?}", mcuboot::swap_type()),
            "list" => {
                for image in mcuboot::images().into_iter().flatten().flatten() {
                    println!(
                        "app {NAME}: slot {} {} pending {} confirmed {} active {} permanent {}",
                        image.slot, image.version, image.pending, image.confirmed, image.active, image.permanent
                    );
                }
            }
            "reboot" => hermes::boot::sys_reboot(ResetKind::Warm),
            "exit" => hermes::exit(ExitCode::Success),
            other => println!("app {NAME}: what's {other:?}?"),
        }
    }
}

hermes::main!(entry);
