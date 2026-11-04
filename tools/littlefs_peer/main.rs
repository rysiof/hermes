//! kcore's littlefs on an image file, on the host, so that what it does can be held up against the C
//! library's, through littlefs-python. Commands come on standard input, one a line, with data in hex:
//!
//! ```text
//! write PATH HEX      creates or replaces a file
//! append PATH HEX     adds to the end of one
//! patch PATH AT HEX   writes over part of one, at a byte offset
//! truncate PATH SIZE
//! mkdir PATH
//! remove PATH
//! rename FROM TO
//! dump                prints `D path` and `F path size hex` for everything, depth first, in order
//! ```
//!
//! `lfs_tool IMAGE BLOCK_SIZE PROG_SIZE [OFFSET [BLOCKS]] [--format]`: the filesystem is `BLOCKS` blocks
//! at `OFFSET` bytes into the image, all of what's after it by default. The image is written back at
//! the end, and an error stops everything with a line saying what it was and a failing status.

use hermes_kcore::fs::littlefs::{Config, Error, Lfs, OpenFlags, SeekFrom};
use hermes_kcore::storage::{Flash, FlashGeometry, StorageError, check_range};
use std::io::{BufRead, Write};
use std::process::ExitCode;

/// Flash in memory that starts as the image was, and keeps to flash's rules from there.
struct ImageFlash {
    memory: Vec<u8>,
    erase_size: usize,
    write_size: usize,
}

impl Flash for ImageFlash {
    fn geometry(&self) -> FlashGeometry {
        FlashGeometry {
            size: self.memory.len(),
            erase_size: self.erase_size,
            write_size: self.write_size,
        }
    }

    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
        check_range(offset, buffer.len(), self.memory.len())?;
        buffer.copy_from_slice(&self.memory[offset..offset + buffer.len()]);
        Ok(())
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        check_range(offset, data.len(), self.memory.len())?;
        if !offset.is_multiple_of(self.write_size) || !data.len().is_multiple_of(self.write_size) {
            return Err(StorageError::Misaligned);
        }
        let target = &mut self.memory[offset..offset + data.len()];
        if target.iter().zip(data).any(|(old, new)| new & !old != 0) {
            return Err(StorageError::NotErased);
        }
        target.copy_from_slice(data);
        Ok(())
    }

    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
        check_range(offset, length, self.memory.len())?;
        self.memory[offset..offset + length].fill(0xff);
        Ok(())
    }
}

type Fs = Lfs<ImageFlash, 512, 32, 2>;

/// Hex, or `-` for nothing.
fn hex(text: &str) -> Vec<u8> {
    if text == "-" {
        return Vec::new();
    }
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn to_hex(data: &[u8]) -> String {
    data.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read_all(fs: &mut Fs, path: &str) -> Result<Vec<u8>, Error> {
    let file = fs.open(path, OpenFlags::READ)?;
    let mut out = vec![0; fs.size(&file)? as usize];
    let mut done = 0;
    while done < out.len() {
        let got = fs.read(&file, &mut out[done..])?;
        if got == 0 {
            return Err(Error::Corrupt);
        }
        done += got;
    }
    fs.close(file)?;
    Ok(out)
}

fn dump(fs: &mut Fs, path: &str, out: &mut Vec<String>) -> Result<(), Error> {
    let mut entries = Vec::new();
    fs.read_dir(path, &mut |info| {
        entries.push((info.name().to_string(), info.is_dir, info.size));
        true
    })?;
    for (name, is_dir, size) in entries {
        let full = if path == "/" {
            format!("/{name}")
        } else {
            format!("{path}/{name}")
        };
        if is_dir {
            out.push(format!("D {full}"));
            dump(fs, &full, out)?;
        } else {
            let data = read_all(fs, &full)?;
            if data.len() != size as usize {
                return Err(Error::Corrupt);
            }
            out.push(format!("F {full} {size} {}", to_hex(&data)));
        }
    }
    Ok(())
}

fn run(fs: &mut Fs, line: &str, out: &mut impl Write) -> Result<(), Error> {
    let words: Vec<&str> = line.split_whitespace().collect();
    match words.as_slice() {
        ["write", path, data] => {
            let file = fs.open(path, OpenFlags::CREATE)?;
            fs.write(&file, &hex(data))?;
            fs.close(file)
        }
        ["write", path] => {
            let file = fs.open(path, OpenFlags::CREATE)?;
            fs.close(file)
        }
        ["append", path, data] => {
            let file = fs.open(path, OpenFlags::APPEND)?;
            fs.write(&file, &hex(data))?;
            fs.close(file)
        }
        ["patch", path, at, data] => {
            let flags = OpenFlags {
                read: true,
                write: true,
                ..OpenFlags::default()
            };
            let file = fs.open(path, flags)?;
            fs.seek(&file, SeekFrom::Start(at.parse().unwrap()))?;
            fs.write(&file, &hex(data))?;
            fs.close(file)
        }
        ["truncate", path, size] => {
            let flags = OpenFlags {
                read: true,
                write: true,
                ..OpenFlags::default()
            };
            let file = fs.open(path, flags)?;
            fs.truncate(&file, size.parse().unwrap())?;
            fs.close(file)
        }
        ["mkdir", path] => fs.mkdir(path),
        ["remove", path] => fs.remove(path),
        ["rename", from, to] => fs.rename(from, to),
        ["dump"] => {
            let mut lines = Vec::new();
            dump(fs, "/", &mut lines)?;
            for line in lines {
                writeln!(out, "{line}").unwrap();
            }
            writeln!(out, "END").unwrap();
            Ok(())
        }
        [] => Ok(()),
        _ => Err(Error::Invalid),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let format = args.iter().any(|arg| arg == "--format");
    let numbers: Vec<usize> = args[2..]
        .iter()
        .filter(|arg| !arg.starts_with("--"))
        .map(|arg| arg.parse().unwrap())
        .collect();
    let (block_size, prog_size) = (numbers[0], numbers[1]);
    let offset = numbers.get(2).copied().unwrap_or(0);
    let image = std::fs::read(&args[1]).unwrap();
    let blocks = numbers.get(3).copied().unwrap_or((image.len() - offset) / block_size);
    let flash = ImageFlash {
        memory: image[offset..offset + blocks * block_size].to_vec(),
        erase_size: block_size,
        write_size: prog_size,
    };
    let config = Config::for_flash(&flash, 100);
    let opened = if format {
        Fs::format(flash, &config)
    } else {
        Fs::mount(flash, &config)
    };
    let mut fs = match opened {
        Ok(fs) => fs,
        Err((_, error)) => {
            println!("ERROR mounting: {error:?}");
            return ExitCode::FAILURE;
        }
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut status = ExitCode::SUCCESS;
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        if let Err(error) = run(&mut fs, &line, &mut out) {
            writeln!(out, "ERROR {line:.60}: {error:?}").unwrap();
            status = ExitCode::FAILURE;
            break;
        }
    }
    let flash = fs.into_flash();
    let mut image = image;
    image[offset..offset + blocks * block_size].copy_from_slice(&flash.memory);
    std::fs::write(&args[1], image).unwrap();
    status
}
