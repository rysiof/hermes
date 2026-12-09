//! QEMU's firmware configuration device, `fw_cfg`, as Zephyr's `qemu_fwcfg` drives it: items chosen by a
//! sixteen-bit key and read a byte at a time from wherever the last selection left off, and files, named items
//! found in a directory at key 0x19. Writing needs its DMA interface, as QEMU dropped writes through the data
//! register long ago: a descriptor of a control word, a length and an address, all big-endian, whose address
//! is handed to the device, which does the whole transfer before the write that hands it over returns, and
//! then clears the control word, or leaves its error bit. QEMU's `ramfb` is one such file, written once to
//! say where its framebuffer is: see [`ramfb_settings`].
//!
//! How the device is reached is a [`Port`]: in memory on Arm and RISC-V, through I/O ports on a PC.

use crate::virtio::SharedMemory;

pub const KEY_SIGNATURE: u16 = 0x00;
pub const KEY_ID: u16 = 0x01;
pub const KEY_UUID: u16 = 0x02;
pub const KEY_FILE_DIR: u16 = 0x19;
pub const SIGNATURE: [u8; 4] = *b"QEMU";
/// KEY_ID's bits: the traditional interface, which every version has, and DMA.
pub const FEATURE_TRADITIONAL: u32 = 1 << 0;
pub const FEATURE_DMA: u32 = 1 << 1;

pub const DMA_ERROR: u32 = 1 << 0;
pub const DMA_READ: u32 = 1 << 1;
pub const DMA_SKIP: u32 = 1 << 2;
pub const DMA_SELECT: u32 = 1 << 3;
pub const DMA_WRITE: u32 = 1 << 4;
const DMA_KEY_SHIFT: u32 = 16;
/// A descriptor: control, length and address.
pub const DESCRIPTOR: usize = 16;
/// A file's entry in the directory: its size, key, two bytes unused, and its name, NUL-padded.
pub const FILE_NAME: usize = 56;
/// No more files than this are looked through, as QEMU's directory has a few dozen: a count past it is
/// taken as a device that isn't answering as one.
pub const MOST_FILES: u32 = 4096;
/// How many times to look at the control word after handing a descriptor over. QEMU's is done at once.
pub const POLLS: u32 = 100_000;

/// Reaching the device. Selecting moves a position the device keeps, which reads go on from, so whoever
/// selects has the device to itself until it's read what it wants.
pub trait Port {
    fn select(&mut self, key: u16);
    /// The next byte of what's selected, or 0 past its end.
    fn read(&mut self) -> u8;
    /// Hands over the physical address of a descriptor.
    fn dma(&mut self, descriptor: u64);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FwCfgError {
    /// No device answers with QEMU's signature.
    Absent,
    /// It has no DMA, which writing needs.
    NoDma,
    /// No file of that name.
    NotFound,
    /// The device said a transfer failed, or never said it was done.
    Device,
    /// Someone else has it, and this caller can't wait: an interrupt handler.
    Busy,
    /// More than the memory for the transfer, or the file, takes.
    TooBig,
}

impl FwCfgError {
    pub const fn code(self) -> i32 {
        match self {
            Self::Absent => -19,
            Self::NoDma => -134,
            Self::NotFound => -2,
            Self::Device => -5,
            Self::Busy => -16,
            Self::TooBig => -22,
        }
    }
}

/// What it says it can do, from KEY_ID, once its signature's been seen to be QEMU's.
pub fn features(port: &mut impl Port) -> Result<u32, FwCfgError> {
    port.select(KEY_SIGNATURE);
    if SIGNATURE.iter().any(|&expected| port.read() != expected) {
        return Err(FwCfgError::Absent);
    }
    port.select(KEY_ID);
    Ok(u32::from_le_bytes(read_bytes(port)))
}

fn read_bytes<const N: usize>(port: &mut impl Port) -> [u8; N] {
    let mut bytes = [0; N];
    bytes.iter_mut().for_each(|byte| *byte = port.read());
    bytes
}

/// A file: the key that selects it, and how long it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct File {
    pub key: u16,
    pub size: u32,
}

/// Looks for a file by its whole name in the directory.
pub fn find_file(port: &mut impl Port, name: &str) -> Result<File, FwCfgError> {
    port.select(KEY_FILE_DIR);
    let count = u32::from_be_bytes(read_bytes(port));
    if count > MOST_FILES {
        return Err(FwCfgError::Absent);
    }
    let wanted = name.as_bytes();
    for _ in 0..count {
        let size = u32::from_be_bytes(read_bytes(port));
        let key = u16::from_be_bytes(read_bytes(port));
        let _reserved: [u8; 2] = read_bytes(port);
        let entry: [u8; FILE_NAME] = read_bytes(port);
        let length = entry.iter().position(|&byte| byte == 0).unwrap_or(FILE_NAME);
        if &entry[..length] == wanted {
            return Ok(File { key, size });
        }
    }
    Err(FwCfgError::NotFound)
}

/// Writes all of an item, from its start, by DMA, through `memory`: the descriptor at its start and the data
/// after it, as the device reads both from there. The device has to have said it has DMA, by [`features`].
pub fn write(port: &mut impl Port, memory: &mut impl SharedMemory, key: u16, data: &[u8]) -> Result<(), FwCfgError> {
    if DESCRIPTOR + data.len() > memory.size() || data.len() > u32::MAX as usize {
        return Err(FwCfgError::TooBig);
    }
    let base = memory.base();
    let control = DMA_SELECT | DMA_WRITE | u32::from(key) << DMA_KEY_SHIFT;
    let mut descriptor = [0u8; DESCRIPTOR];
    descriptor[0..4].copy_from_slice(&control.to_be_bytes());
    descriptor[4..8].copy_from_slice(&(data.len() as u32).to_be_bytes());
    descriptor[8..16].copy_from_slice(&(base + DESCRIPTOR as u64).to_be_bytes());
    memory.write(DESCRIPTOR, data);
    memory.write(0, &descriptor);
    // The descriptor and the data are in memory before the device is told where.
    memory.barrier();
    port.dma(base);
    for _ in 0..POLLS {
        memory.barrier();
        let mut word = [0; 4];
        memory.read(0, &mut word);
        let control = u32::from_be_bytes(word);
        if control & DMA_ERROR != 0 {
            return Err(FwCfgError::Device);
        }
        if control == 0 {
            return Ok(());
        }
    }
    Err(FwCfgError::Device)
}

/// The name of QEMU's ramfb's file, and how long it is.
pub const RAMFB_FILE: &str = "etc/ramfb";
pub const RAMFB_SETTINGS: usize = 28;
/// DRM's XRGB8888, `XR24`, the only format this uses: four bytes a pixel, blue first, the fourth unused.
pub const FOURCC_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");

/// What ramfb's file is written with, all big-endian: where the framebuffer is, its DRM format, no flags, its
/// width and height, and the bytes from one line to the next.
pub fn ramfb_settings(address: u64, fourcc: u32, width: u32, height: u32, stride: u32) -> [u8; RAMFB_SETTINGS] {
    let mut settings = [0; RAMFB_SETTINGS];
    settings[0..8].copy_from_slice(&address.to_be_bytes());
    settings[8..12].copy_from_slice(&fourcc.to_be_bytes());
    settings[12..16].copy_from_slice(&0u32.to_be_bytes());
    settings[16..20].copy_from_slice(&width.to_be_bytes());
    settings[20..24].copy_from_slice(&height.to_be_bytes());
    settings[24..28].copy_from_slice(&stride.to_be_bytes());
    settings
}

/// Sets up QEMU's ramfb: finds its file, checks it's the length it should be, and writes it. QEMU only shows
/// the framebuffer if it's at least 16 pixels each way and lies in RAM, and otherwise says nothing.
pub fn start_ramfb(
    port: &mut impl Port,
    memory: &mut impl SharedMemory,
    framebuffer: u64,
    width: u32,
    height: u32,
) -> Result<(), FwCfgError> {
    if features(port)? & FEATURE_DMA == 0 {
        return Err(FwCfgError::NoDma);
    }
    let file = find_file(port, RAMFB_FILE)?;
    if file.size as usize != RAMFB_SETTINGS {
        return Err(FwCfgError::TooBig);
    }
    let settings = ramfb_settings(framebuffer, FOURCC_XRGB8888, width, height, width * 4);
    write(port, memory, file.key, &settings)
}

#[cfg(test)]
mod tests;
