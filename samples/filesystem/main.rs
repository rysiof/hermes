//! Files on a FAT volume in RAM, on any board with the memory for one:
//!
//! A RAM disk is formatted and mounted at `/ram`. A log file is written, appended to, read back
//! and read from the middle after a seek, then moved into a directory. The directory is listed
//! with sizes, and the volume is unmounted and mounted again to show that it all stayed.
//!
//!     bazel run //samples/filesystem:filesystem_qemu_riscv64
#![no_std]
#![no_main]

use hermes::fs::{self, File, FsError, OpenOptions, SeekFrom};
use hermes::{ExitCode, println, storage};

const DISK_BYTES: usize = 512 * 1024;

/// Appends one line to a file, creating it the first time.
fn append_line(path: &str, line: &str) -> Result<(), FsError> {
    let mut file = File::open(path, OpenOptions::APPEND)?;
    file.write(line.as_bytes())?;
    file.write(b"\n")?;
    file.close()
}

/// Prints what's in a directory, one entry a line.
fn list(path: &str) -> Result<(), FsError> {
    println!("{}:", path);
    for entry in fs::read_dir(path)? {
        if entry.is_dir {
            println!("  {:<12} <dir>", entry.name());
        } else {
            println!("  {:<12} {:>5} bytes", entry.name(), entry.size);
        }
    }
    Ok(())
}

fn show_space() -> Result<(), FsError> {
    let stats = fs::stats("ram")?;
    println!(
        "{:?}, {} of {} clusters of {} bytes free",
        stats.kind, stats.free_clusters, stats.clusters, stats.cluster_size
    );
    Ok(())
}

fn run() -> Result<(), FsError> {
    let mut disk = storage::ram_disk(DISK_BYTES);
    let kind = fs::format(&mut disk)?;
    println!("formatted {} KiB as {:?}", DISK_BYTES / 1024, kind);
    fs::mount("ram", disk)?;
    println!("mounted at /ram");
    show_space()?;

    // A whole file at once, then a line at a time.
    fs::write("/ram/LOG.TXT", b"boot\n")?;
    append_line("/ram/LOG.TXT", "sensor up")?;
    append_line("/ram/LOG.TXT", "reading 42")?;
    let log = fs::read("/ram/LOG.TXT")?;
    println!("LOG.TXT has {} bytes:", log.len());
    for line in core::str::from_utf8(&log).unwrap_or("?").lines() {
        println!("  | {}", line);
    }

    // Reading from the middle: the third line starts after "boot\nsensor up\n".
    let mut file = File::open("/ram/LOG.TXT", OpenOptions::READ)?;
    file.seek(SeekFrom::Start(15))?;
    let mut word = [0; 7];
    let read = file.read(&mut word)?;
    println!(
        "at 15: \"{}\", now at {} of {}",
        core::str::from_utf8(&word[..read]).unwrap_or("?"),
        file.position(),
        file.size()
    );
    file.seek(SeekFrom::End(-3))?;
    let read = file.read(&mut word)?;
    println!("last 3: {:?}", core::str::from_utf8(&word[..read]).unwrap_or("?"));
    file.close()?;

    // A file of 3000 bytes, so that it takes more than one cluster.
    let data: [u8; 3000] = core::array::from_fn(|i| (i % 251) as u8);
    fs::write("/ram/DATA.BIN", &data)?;

    fs::create_dir("/ram/ARCHIVE")?;
    fs::rename("/ram/LOG.TXT", "/ram/ARCHIVE/OLD.TXT")?;
    println!("moved LOG.TXT to ARCHIVE/OLD.TXT");
    match fs::read("/ram/LOG.TXT") {
        Err(FsError::NotFound) => println!("LOG.TXT is gone"),
        other => println!("LOG.TXT unexpectedly: {:?}", other.map(|data| data.len())),
    }
    list("/ram")?;
    list("/ram/ARCHIVE")?;
    show_space()?;

    // Unmounting gives the disk back. Mounting it again finds everything as it was.
    let disk = fs::unmount("ram")?;
    println!("unmounted");
    match fs::read("/ram/DATA.BIN") {
        Err(FsError::NotMounted) => println!("/ram is not mounted now"),
        other => println!("/ram unexpectedly: {:?}", other.map(|data| data.len())),
    }
    fs::mount("ram", disk)?;
    println!("mounted again");
    let old = fs::read("/ram/ARCHIVE/OLD.TXT")?;
    println!("ARCHIVE/OLD.TXT: {} bytes, last line {:?}", old.len(), last_line(&old));
    let same = fs::read("/ram/DATA.BIN")? == data;
    println!("DATA.BIN {}", if same { "unchanged" } else { "CHANGED" });
    list("/ram")?;

    fs::remove_file("/ram/DATA.BIN")?;
    fs::remove_file("/ram/ARCHIVE/OLD.TXT")?;
    fs::remove_dir("/ram/ARCHIVE")?;
    show_space()?;
    drop(fs::unmount("ram")?);
    Ok(())
}

fn last_line(text: &[u8]) -> &str {
    core::str::from_utf8(text).unwrap_or("?").lines().last().unwrap_or("")
}

fn entry() {
    println!("Hermes filesystem sample");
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
