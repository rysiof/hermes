//! Makes images for MCUboot, and for Hermes's bootloader, which reads the same format, from what the build
//! links: `imgtool sign` with RAM loading, on `hermes_dfu::image`, the code the bootloader checks with.
//!
//!     image_sign sign --key <key> --version 1.2.3 [--header-size 32] [--security-counter N]
//!                     [--pad <slot size> [--confirm]] <image.elf> <signed.bin>
//!     image_sign raw <image.elf> <image.bin>        # what's loaded, alone; prints its load address
//!     image_sign public-key <key>                   # the hex for CONFIG_BOOT_SIGNATURE_PUBLIC_KEY
//!     image_sign pem <key> <private.pem> <public.pem>   # the same key for imgtool, as PKCS#8 and SPKI
//!     image_sign verify <public key hex> <signed.bin>
//!     image_sign info <signed.bin>
//!
//! A key is a file of 64 hex digits, an Ed25519 seed, as for `tools/module_sign`. An ELF image is whatever its
//! loadable segments hold, from the lowest physical address to the end of the highest, with gaps as zeros, to
//! be loaded at that lowest address, which has to be its entry point.

use hermes_crypto::ed25519::SigningKey;
use hermes_dfu::image::{self, Body, Build, Version};
use hermes_dfu::trailer;
use hermes_kcore::base64;
use hermes_kcore::storage::sim::SimFlash;
use hermes_kcore::storage::{Flash, FlashGeometry, StorageError};
use std::process::ExitCode;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn seed(path: &str) -> Result<[u8; 32], String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if digits.len() != 64 {
        return Err(format!("{path}: a key is 64 hex digits"));
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).map_err(|e| format!("{path}: {e}"))?;
    }
    Ok(out)
}

fn read(path: &str) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{path}: {e}"))
}

fn write(path: &str, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("{path}: {e}"))
}

fn number(text: &str) -> Result<usize, String> {
    let parsed = match text.strip_prefix("0x") {
        Some(digits) => usize::from_str_radix(digits, 16),
        None => text.parse(),
    };
    parsed.map_err(|e| format!("{text}: {e}"))
}

/// What an ELF file loads, and where: its loadable segments laid out from the lowest physical address.
fn loaded(elf: &[u8]) -> Result<(u64, Vec<u8>), String> {
    let field = |at: usize, size: usize| -> Result<u64, String> {
        let bytes = elf.get(at..at + size).ok_or("the ELF file ends too soon")?;
        let mut word = [0; 8];
        if elf[5] == 1 {
            word[..size].copy_from_slice(bytes);
            Ok(u64::from_le_bytes(word))
        } else {
            word[8 - size..].copy_from_slice(bytes);
            Ok(u64::from_be_bytes(word))
        }
    };
    if elf.get(..4) != Some(b"\x7fELF") {
        return Err("not an ELF file".into());
    }
    let wide = match elf[4] {
        1 => false,
        2 => true,
        _ => return Err("an ELF file of no class".into()),
    };
    let word = if wide { 8 } else { 4 };
    let entry = field(24, word)?;
    let (phoff, phentsize, phnum) = if wide {
        (field(32, 8)?, field(54, 2)?, field(56, 2)?)
    } else {
        (field(28, 4)?, field(42, 2)?, field(44, 2)?)
    };
    let mut segments = Vec::new();
    for index in 0..phnum {
        let at = (phoff + index * phentsize) as usize;
        let kind = field(at, 4)?;
        let (offset, paddr, filesz) = if wide {
            (field(at + 8, 8)?, field(at + 24, 8)?, field(at + 32, 8)?)
        } else {
            (field(at + 4, 4)?, field(at + 12, 4)?, field(at + 16, 4)?)
        };
        // PT_LOAD, with something in the file.
        if kind == 1 && filesz > 0 {
            segments.push((paddr, offset as usize, filesz as usize));
        }
    }
    let base = segments.iter().map(|s| s.0).min().ok_or("nothing to load")?;
    let end = segments.iter().map(|s| s.0 + s.2 as u64).max().unwrap();
    if entry != base {
        return Err(format!(
            "the entry point {entry:#x} isn't where the image starts, {base:#x}"
        ));
    }
    let mut out = vec![0; (end - base) as usize];
    for (paddr, offset, size) in segments {
        let from = elf
            .get(offset..offset + size)
            .ok_or("a segment past the end of the file")?;
        let at = (paddr - base) as usize;
        out[at..at + size].copy_from_slice(from);
    }
    Ok((base, out))
}

/// A whole slot of `size` bytes, as imgtool's `--pad` makes one: the image, erased flash, and the trailer's
/// magic at the end, with `image_ok` too for `--confirm`.
fn pad(signed: &[u8], size: usize, confirm: bool) -> Result<Vec<u8>, String> {
    if signed.len() + trailer::SIZE > size {
        return Err(format!("{} bytes and a trailer don't fit in {size}", signed.len()));
    }
    let mut slot = vec![0xff; size];
    slot[..signed.len()].copy_from_slice(signed);
    slot[size - trailer::MAGIC_FROM_END..].copy_from_slice(&trailer::MAGIC);
    if confirm {
        slot[size - trailer::IMAGE_OK_FROM_END] = 1;
    }
    Ok(slot)
}

fn pem(label: &str, der: &[u8]) -> String {
    let mut text = vec![0; base64::encoded_len(der.len())];
    base64::encode(der, &mut text).unwrap();
    let body: Vec<String> = text
        .chunks(64)
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect();
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", body.join("\n"))
}

/// A file, as flash, for checking it as the bootloader would.
struct FileFlash(SimFlash<Vec<u8>>);

impl FileFlash {
    fn new(bytes: &[u8]) -> Self {
        let size = bytes.len().next_multiple_of(4096).max(4096);
        let mut flash = SimFlash::new(vec![0; size], 4096, 1);
        flash.write(0, bytes).unwrap();
        Self(flash)
    }
}

impl Flash for FileFlash {
    fn geometry(&self) -> FlashGeometry {
        self.0.geometry()
    }
    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
        self.0.read(offset, buffer)
    }
    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        self.0.write(offset, data)
    }
    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
        self.0.erase(offset, length)
    }
}

fn sign(args: &[String]) -> Result<(), String> {
    let mut key = None;
    let mut version = None;
    let mut header_size = 32;
    let mut security_counter = None;
    let mut slot = None;
    let mut confirm = false;
    let mut files = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--key" => key = Some(seed(value()?)?),
            "--version" => version = Some(Version::parse(value()?).ok_or("a version is 1.2.3, or 1.2.3+4")?),
            "--header-size" => header_size = number(value()?)?,
            "--security-counter" => security_counter = Some(number(value()?)? as u32),
            "--pad" => slot = Some(number(value()?)?),
            "--confirm" => confirm = true,
            _ => files.push(arg.clone()),
        }
    }
    let [input, output] = files.as_slice() else {
        return Err("sign needs an image and where to put it".into());
    };
    let key = SigningKey::from_seed(&key.ok_or("sign needs --key")?);
    let (load_addr, body) = loaded(&read(input)?)?;
    let build = Build {
        version: version.ok_or("sign needs --version")?,
        load_addr: u32::try_from(load_addr).map_err(|_| format!("{load_addr:#x} is past what a header can say"))?,
        header_size: u16::try_from(header_size).map_err(|_| "--header-size is too big")?,
        security_counter,
        extra_flags: 0,
    };
    let mut signed = vec![0; image::signed_len(body.len(), &build)];
    image::sign(&mut signed, &body, &build, &key).map_err(|e| format!("{e:?}"))?;
    let out = match slot {
        Some(size) => pad(&signed, size, confirm)?,
        None => signed,
    };
    write(output, &out)
}

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [command, rest @ ..] if command == "sign" => sign(rest),
        [command, input, output] if command == "raw" => {
            let (load_addr, body) = loaded(&read(input)?)?;
            println!("{load_addr:#x}");
            write(output, &body)
        }
        [command, key] if command == "public-key" => {
            println!("{}", hex(&SigningKey::from_seed(&seed(key)?).public_key()));
            Ok(())
        }
        [command, key, private, public] if command == "pem" => {
            let seed = seed(key)?;
            let mut pkcs8 = vec![
                0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
            ];
            pkcs8.extend_from_slice(&seed);
            let mut spki = image::ED25519_SPKI_PREFIX.to_vec();
            spki.extend_from_slice(&SigningKey::from_seed(&seed).public_key());
            write(private, pem("PRIVATE KEY", &pkcs8).as_bytes())?;
            write(public, pem("PUBLIC KEY", &spki).as_bytes())
        }
        [command, public, input] if command == "verify" => {
            if public.len() != 64 || !public.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("a public key is 64 hex digits".into());
            }
            let key = hermes_crypto::module_sig::public_key_from_hex(public);
            let bytes = read(input)?;
            let mut flash = FileFlash::new(&bytes);
            let checked =
                image::validate(&mut flash, bytes.len(), &key, Body::InSlot).map_err(|e| format!("{input}: {e:?}"))?;
            println!(
                "{input}: {} signed by the key, {} bytes",
                checked.header.version, checked.size
            );
            Ok(())
        }
        [command, input] if command == "info" => {
            let bytes = read(input)?;
            let mut flash = FileFlash::new(&bytes);
            let checked = image::check_hash(&mut flash, bytes.len()).map_err(|e| format!("{input}: {e:?}"))?;
            let header = checked.header;
            println!("version {}", header.version);
            println!("load address {:#x}", header.load_addr);
            println!("size {}", checked.size);
            println!("hash {}", hex(&checked.hash));
            Ok(())
        }
        _ => Err("usage: image_sign sign|raw|public-key|pem|verify|info ...: see its source".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("image_sign: {message}");
            ExitCode::FAILURE
        }
    }
}
