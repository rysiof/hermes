//! FAT12, FAT16 and FAT32: readable and writable by other systems, as an SD card has to be.
//!
//! All of this is safe code over a [`BlockDevice`], and treats what it reads as untrusted: a
//! damaged or hostile disk gets an error, not a panic, and can't send it round in circles.
//!
//! Names are 8.3 only. Long names written by other systems are ignored when reading, so such a
//! file is reached by its short name, and removed along with its long name. Allocation scans the
//! FAT, one sector at a time through a cache.
//!
//! FAT itself isn't safe against losing power: updates aren't atomic, so a cut can leave lost
//! clusters or a wrong file size. That's FAT's nature, and why [`Volume::sync`] exists.

use crate::calendar::DateTime;
use crate::storage::{BlockDevice, SECTOR_SIZE, StorageError};

/// Why a filesystem operation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsError {
    Storage(StorageError),
    /// There's no FAT filesystem there, or it's damaged.
    Corrupt,
    /// A variation this doesn't handle, such as sectors other than 512 bytes.
    Unsupported,
    NotFound,
    AlreadyExists,
    /// Not an 8.3 name, or a path this can't make sense of.
    InvalidName,
    /// Something in the path that should be a directory isn't.
    NotADirectory,
    IsADirectory,
    DirectoryNotEmpty,
    /// The disk, or a FAT12/16 root directory, is full.
    NoSpace,
    /// The file wasn't opened for this, or is read-only.
    NotPermitted,
    /// The file is too big for FAT, whose limit is 4 GiB.
    TooBig,
    /// It's open, or a volume has files open.
    Busy,
    /// No volume is mounted under that name.
    NotMounted,
}

impl From<StorageError> for FsError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FatKind {
    Fat12,
    Fat16,
    Fat32,
}

const ENTRY_SIZE: usize = 32;
const ATTR_READ_ONLY: u8 = 0x01;
const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LONG_NAME: u8 = 0x0f;
const DELETED: u8 = 0xe5;
const NO_SECTOR: u64 = u64::MAX;
const FIRST_CLUSTER: u32 = 2;
/// 1980-01-01, the earliest date FAT can say, for when there's no clock to do better with.
const DEFAULT_DATE: u16 = 0x0021;

/// A file or directory's name on disk, padded with spaces.
type RawName = [u8; 11];

const DOT: RawName = *b".          ";
const DOT_DOT: RawName = *b"..         ";

/// How a file is opened.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct OpenOptions {
    pub read: bool,
    pub write: bool,
    pub create: bool,
    pub truncate: bool,
    pub append: bool,
}

impl OpenOptions {
    pub const READ: Self = Self {
        read: true,
        write: false,
        create: false,
        truncate: false,
        append: false,
    };
    /// Reading and writing, creating the file if need be, and starting it afresh.
    pub const CREATE: Self = Self {
        read: true,
        write: true,
        create: true,
        truncate: true,
        append: false,
    };
    pub const APPEND: Self = Self {
        read: true,
        write: true,
        create: true,
        truncate: false,
        append: true,
    };
}

/// Where in a file to move to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SeekFrom {
    Start(u32),
    End(i64),
    Current(i64),
}

/// An open file. It belongs with the volume it came from, and [`Volume::close`] saves its size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct File {
    first_cluster: u32,
    size: u32,
    position: u32,
    /// The cluster holding `position`, and which one of the file's that is.
    current: Option<(u32, u32)>,
    entry_sector: u64,
    entry_offset: usize,
    options: OpenOptions,
    modified: bool,
}

impl File {
    pub fn size(&self) -> u32 {
        self.size
    }

    pub fn position(&self) -> u32 {
        self.position
    }

    /// Where its directory entry is, which identifies the file on this volume.
    pub fn identity(&self) -> (u64, usize) {
        (self.entry_sector, self.entry_offset)
    }
}

/// What a directory says about something in it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Metadata {
    pub name: [u8; 12],
    pub name_len: usize,
    pub size: u32,
    pub is_dir: bool,
    pub read_only: bool,
    /// When it was last written, as FAT says it, or `None` for the root, or nonsense on the disk.
    pub modified: Option<DateTime>,
    /// When it was made, by the same rules.
    pub created: Option<DateTime>,
}

impl Metadata {
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("?")
    }
}

/// Where a walk through a directory has got to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DirCursor {
    cluster: u32,
    /// Sectors from the start of the cluster, or of a fixed root.
    sector: u32,
    offset: usize,
    steps: u32,
}

/// Space on a volume.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FsStats {
    pub kind: FatKind,
    pub cluster_size: u32,
    pub clusters: u32,
    pub free_clusters: u32,
}

#[derive(Clone, Copy)]
struct RawEntry {
    name: RawName,
    attr: u8,
    cluster: u32,
    size: u32,
    /// As it is on the disk, or `None` if that's nothing, or this is new. Writing fills it in.
    created: Option<DateTime>,
    modified: Option<DateTime>,
    /// Writing this means its contents changed, rather than where it's kept.
    touch: bool,
}

#[derive(Clone, Copy)]
struct Found {
    entry: RawEntry,
    sector: u64,
    offset: usize,
}

/// What a boot sector says.
#[derive(Clone, Copy)]
struct Layout {
    kind: FatKind,
    sectors_per_cluster: u32,
    fat_count: u32,
    fat_size: u32,
    first_fat: u64,
    first_root: u64,
    root_sectors: u32,
    root_cluster: u32,
    first_data: u64,
    clusters: u32,
    /// FAT32's note of how much is free, which goes stale as soon as anything is allocated.
    fs_info: Option<u64>,
}

/// A mounted filesystem.
pub struct Volume<D: BlockDevice> {
    disk: D,
    layout: Layout,
    next_free: u32,
    cache: [u8; SECTOR_SIZE],
    cached: u64,
    dirty: bool,
    fs_info_stale: bool,
    clock: Option<Clock>,
}

/// Says what the time is, if it knows. A date FAT can't say, as from a clock that hasn't been set,
/// counts as not knowing.
pub type Clock = fn() -> Option<DateTime>;

fn le16(data: &[u8], at: usize) -> u32 {
    u32::from(u16::from_le_bytes([data[at], data[at + 1]]))
}

fn le32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn looks_like_boot_sector(sector: &[u8]) -> bool {
    let bytes_per_sector = le16(sector, 11);
    (sector[0] == 0xeb || sector[0] == 0xe9)
        && bytes_per_sector.is_power_of_two()
        && (512..=4096).contains(&bytes_per_sector)
        && sector[13].is_power_of_two()
        && sector[16] != 0
}

/// The first FAT partition in a master boot record.
fn first_fat_partition(sector: &[u8]) -> Option<u64> {
    const FAT_TYPES: [u8; 6] = [0x01, 0x04, 0x06, 0x0b, 0x0c, 0x0e];
    (0..4).find_map(|index| {
        let at = 446 + index * 16;
        let start = le32(sector, at + 8);
        (FAT_TYPES.contains(&sector[at + 4]) && start != 0).then_some(u64::from(start))
    })
}

fn read_layout<D: BlockDevice>(disk: &mut D) -> Result<Layout, FsError> {
    let mut sector = [0; SECTOR_SIZE];
    disk.read(0, &mut sector)?;
    if sector[510] != 0x55 || sector[511] != 0xaa {
        return Err(FsError::Corrupt);
    }
    let mut start = 0;
    if !looks_like_boot_sector(&sector) {
        start = first_fat_partition(&sector).ok_or(FsError::Corrupt)?;
        disk.read(start, &mut sector)?;
        if sector[510] != 0x55 || sector[511] != 0xaa || !looks_like_boot_sector(&sector) {
            return Err(FsError::Corrupt);
        }
    }
    if le16(&sector, 11) as usize != SECTOR_SIZE {
        return Err(FsError::Unsupported);
    }
    let sectors_per_cluster = u32::from(sector[13]);
    let reserved = le16(&sector, 14);
    let fat_count = u32::from(sector[16]);
    let root_entries = le16(&sector, 17);
    let total = match le16(&sector, 19) {
        0 => le32(&sector, 32),
        small => small,
    };
    let fat_size = match le16(&sector, 22) {
        0 => le32(&sector, 36),
        small => small,
    };
    if reserved == 0 || fat_size == 0 || total == 0 {
        return Err(FsError::Corrupt);
    }
    let root_sectors = (root_entries * ENTRY_SIZE as u32).div_ceil(SECTOR_SIZE as u32);
    let first_data = u64::from(reserved) + u64::from(fat_count) * u64::from(fat_size) + u64::from(root_sectors);
    let data_sectors = u64::from(total).checked_sub(first_data).ok_or(FsError::Corrupt)?;
    let clusters = data_sectors / u64::from(sectors_per_cluster);
    if clusters == 0 || u64::from(total) > disk.sector_count().saturating_sub(start) {
        return Err(FsError::Corrupt);
    }
    // How the standard says to tell them apart: by cluster count, and nothing else.
    let kind = match clusters {
        ..4085 => FatKind::Fat12,
        4085..65525 => FatKind::Fat16,
        _ => FatKind::Fat32,
    };
    let root_cluster = if kind == FatKind::Fat32 { le32(&sector, 44) } else { 0 };
    if (kind == FatKind::Fat32) != (root_entries == 0) {
        return Err(FsError::Corrupt);
    }
    if kind == FatKind::Fat32 && (root_cluster < FIRST_CLUSTER || u64::from(root_cluster) >= clusters + 2) {
        return Err(FsError::Corrupt);
    }
    if (clusters + 2) * entry_bits(kind) / 8 > u64::from(fat_size) * SECTOR_SIZE as u64 {
        return Err(FsError::Corrupt);
    }
    Ok(Layout {
        kind,
        sectors_per_cluster,
        fat_count,
        fat_size,
        first_fat: start + u64::from(reserved),
        first_root: start + u64::from(reserved) + u64::from(fat_count) * u64::from(fat_size),
        root_sectors,
        root_cluster,
        first_data: start + first_data,
        clusters: clusters as u32,
        fs_info: match le16(&sector, 48) {
            sector_number @ 1.. if kind == FatKind::Fat32 && sector_number < reserved => {
                Some(start + u64::from(sector_number))
            }
            _ => None,
        },
    })
}

const fn entry_bits(kind: FatKind) -> u64 {
    match kind {
        FatKind::Fat12 => 12,
        FatKind::Fat16 => 16,
        FatKind::Fat32 => 32,
    }
}

/// Turns one path component into its on-disk form.
fn parse_name(text: &str) -> Result<RawName, FsError> {
    let (base, extension) = match text.split_once('.') {
        Some(parts) => parts,
        None => (text, ""),
    };
    if base.is_empty() || base.len() > 8 || extension.len() > 3 {
        return Err(FsError::InvalidName);
    }
    let mut name = [b' '; 11];
    let valid = |byte: u8| byte.is_ascii_alphanumeric() || b"$%'-_@~`!(){}^#&".contains(&byte);
    for (slot, byte) in name[..8].iter_mut().zip(base.bytes()) {
        if !valid(byte) {
            return Err(FsError::InvalidName);
        }
        *slot = byte.to_ascii_uppercase();
    }
    for (slot, byte) in name[8..].iter_mut().zip(extension.bytes()) {
        if !valid(byte) {
            return Err(FsError::InvalidName);
        }
        *slot = byte.to_ascii_uppercase();
    }
    Ok(name)
}

fn display_name(raw: &RawName) -> ([u8; 12], usize) {
    let mut out = [0; 12];
    let mut length = 0;
    for byte in raw[..8].iter().filter(|b| **b != b' ') {
        out[length] = *byte;
        length += 1;
    }
    if raw[8] != b' ' {
        out[length] = b'.';
        length += 1;
        for byte in raw[8..].iter().filter(|b| **b != b' ') {
            out[length] = *byte;
            length += 1;
        }
    }
    (out, length)
}

/// The most entries a FAT directory may have.
const MAX_DIR_ENTRIES: u32 = 65536;

impl<D: BlockDevice> Volume<D> {
    /// Mounts what's on `disk`: a filesystem at its start, or in the first FAT partition. If that
    /// fails, the disk comes back with the reason.
    pub fn mount(mut disk: D) -> Result<Self, (D, FsError)> {
        match read_layout(&mut disk) {
            Ok(layout) => Ok(Self {
                disk,
                layout,
                next_free: FIRST_CLUSTER,
                cache: [0; SECTOR_SIZE],
                cached: NO_SECTOR,
                dirty: false,
                fs_info_stale: false,
                clock: None,
            }),
            Err(error) => Err((disk, error)),
        }
    }

    /// Says where to ask the time when writing to a directory. Without this, every date is the
    /// earliest FAT can say, every time is midnight, and what a file had before is forgotten.
    pub fn set_clock(&mut self, clock: Option<Clock>) {
        self.clock = clock;
    }

    /// Gives the disk back. Anything not yet saved by [`Volume::sync`] is lost.
    pub fn into_disk(self) -> D {
        self.disk
    }

    pub fn kind(&self) -> FatKind {
        self.layout.kind
    }

    fn cluster_size(&self) -> u32 {
        self.layout.sectors_per_cluster * SECTOR_SIZE as u32
    }

    fn write_out_cache(&mut self) -> Result<(), FsError> {
        if !self.dirty {
            return Ok(());
        }
        self.disk.write(self.cached, &self.cache)?;
        // A FAT sector goes to every copy of the FAT.
        let l = self.layout;
        let fat_end = l.first_fat + u64::from(l.fat_size);
        if (l.first_fat..fat_end).contains(&self.cached) {
            for copy in 1..u64::from(l.fat_count) {
                self.disk
                    .write(self.cached + copy * u64::from(l.fat_size), &self.cache)?;
            }
        }
        self.dirty = false;
        Ok(())
    }

    fn load(&mut self, sector: u64) -> Result<(), FsError> {
        if self.cached != sector {
            self.write_out_cache()?;
            self.cached = NO_SECTOR;
            self.disk.read(sector, &mut self.cache)?;
            self.cached = sector;
        }
        Ok(())
    }

    /// As `load`, for a sector about to be overwritten whole, so that it needn't be read.
    fn load_blank(&mut self, sector: u64) -> Result<(), FsError> {
        if self.cached != sector {
            self.write_out_cache()?;
            self.cached = sector;
        }
        Ok(())
    }

    fn fat_byte(&mut self, offset: u64) -> Result<u8, FsError> {
        self.load(self.layout.first_fat + offset / SECTOR_SIZE as u64)?;
        Ok(self.cache[(offset % SECTOR_SIZE as u64) as usize])
    }

    fn set_fat_byte(&mut self, offset: u64, value: u8) -> Result<(), FsError> {
        self.load(self.layout.first_fat + offset / SECTOR_SIZE as u64)?;
        self.cache[(offset % SECTOR_SIZE as u64) as usize] = value;
        self.dirty = true;
        Ok(())
    }

    fn fat_get(&mut self, cluster: u32) -> Result<u32, FsError> {
        self.check_cluster(cluster)?;
        let c = u64::from(cluster);
        Ok(match self.layout.kind {
            FatKind::Fat12 => {
                let at = c + c / 2;
                let value = u32::from(self.fat_byte(at)?) | u32::from(self.fat_byte(at + 1)?) << 8;
                if cluster & 1 == 0 { value & 0xfff } else { value >> 4 }
            }
            FatKind::Fat16 => u32::from(self.fat_byte(c * 2)?) | u32::from(self.fat_byte(c * 2 + 1)?) << 8,
            FatKind::Fat32 => {
                let mut value = 0;
                for index in 0..4 {
                    value |= u32::from(self.fat_byte(c * 4 + index)?) << (8 * index);
                }
                value & 0x0fff_ffff
            }
        })
    }

    /// FSInfo counts free clusters, and isn't kept up to date here. Other systems trust it, so
    /// the first change to the FAT says the count is unknown, as the format allows.
    fn invalidate_fs_info(&mut self) -> Result<(), FsError> {
        if self.fs_info_stale {
            return Ok(());
        }
        self.fs_info_stale = true;
        if let Some(sector) = self.layout.fs_info {
            self.load(sector)?;
            if le32(&self.cache, 0) == 0x4161_5252 && le32(&self.cache, 484) == 0x6141_7272 {
                self.cache[488..496].fill(0xff);
                self.dirty = true;
            }
        }
        Ok(())
    }

    fn fat_set(&mut self, cluster: u32, value: u32) -> Result<(), FsError> {
        self.check_cluster(cluster)?;
        self.invalidate_fs_info()?;
        let c = u64::from(cluster);
        match self.layout.kind {
            FatKind::Fat12 => {
                let at = c + c / 2;
                if cluster & 1 == 0 {
                    let high = self.fat_byte(at + 1)? & 0xf0;
                    self.set_fat_byte(at, value as u8)?;
                    self.set_fat_byte(at + 1, high | (value >> 8) as u8 & 0x0f)?;
                } else {
                    let low = self.fat_byte(at)? & 0x0f;
                    self.set_fat_byte(at, low | (value << 4) as u8)?;
                    self.set_fat_byte(at + 1, (value >> 4) as u8)?;
                }
            }
            FatKind::Fat16 => {
                self.set_fat_byte(c * 2, value as u8)?;
                self.set_fat_byte(c * 2 + 1, (value >> 8) as u8)?;
            }
            FatKind::Fat32 => {
                // The top four bits are reserved, and have to be kept.
                let top = self.fat_byte(c * 4 + 3)? & 0xf0;
                for index in 0..3 {
                    self.set_fat_byte(c * 4 + index, (value >> (8 * index)) as u8)?;
                }
                self.set_fat_byte(c * 4 + 3, top | (value >> 24) as u8 & 0x0f)?;
            }
        }
        Ok(())
    }

    fn check_cluster(&self, cluster: u32) -> Result<(), FsError> {
        if cluster < FIRST_CLUSTER || u64::from(cluster) >= u64::from(self.layout.clusters) + 2 {
            return Err(FsError::Corrupt);
        }
        Ok(())
    }

    fn end_of_chain(&self) -> u32 {
        match self.layout.kind {
            FatKind::Fat12 => 0xfff,
            FatKind::Fat16 => 0xffff,
            FatKind::Fat32 => 0x0fff_ffff,
        }
    }

    /// The cluster after this one, or `None` at the end of the chain.
    fn next_cluster(&mut self, cluster: u32) -> Result<Option<u32>, FsError> {
        let value = self.fat_get(cluster)?;
        let first_end = self.end_of_chain() & !7;
        if value >= first_end {
            return Ok(None);
        }
        // Free and bad clusters can't be part of a chain, which `check_cluster` also refuses.
        self.check_cluster(value)?;
        Ok(Some(value))
    }

    /// Finds a free cluster and marks it as the end of a chain.
    fn allocate(&mut self, after: Option<u32>) -> Result<u32, FsError> {
        let clusters = self.layout.clusters;
        let span = clusters;
        for step in 0..span {
            let cluster = FIRST_CLUSTER + (self.next_free - FIRST_CLUSTER + step) % clusters;
            if self.fat_get(cluster)? == 0 {
                self.fat_set(cluster, self.end_of_chain())?;
                if let Some(previous) = after {
                    self.fat_set(previous, cluster)?;
                }
                self.next_free = cluster;
                return Ok(cluster);
            }
        }
        Err(FsError::NoSpace)
    }

    fn free_chain(&mut self, first: u32) -> Result<(), FsError> {
        let mut at = Some(first);
        let mut steps = 0;
        while let Some(cluster) = at {
            steps += 1;
            if steps > self.layout.clusters {
                return Err(FsError::Corrupt);
            }
            at = self.next_cluster(cluster)?;
            self.fat_set(cluster, 0)?;
            self.next_free = self.next_free.min(cluster);
        }
        Ok(())
    }

    fn cluster_sector(&self, cluster: u32) -> u64 {
        self.layout.first_data + u64::from(cluster - FIRST_CLUSTER) * u64::from(self.layout.sectors_per_cluster)
    }

    fn zero_cluster(&mut self, cluster: u32) -> Result<(), FsError> {
        let first = self.cluster_sector(cluster);
        for sector in 0..u64::from(self.layout.sectors_per_cluster) {
            self.load_blank(first + sector)?;
            self.cache = [0; SECTOR_SIZE];
            self.dirty = true;
        }
        Ok(())
    }

    fn root_directory(&self) -> u32 {
        self.layout.root_cluster
    }

    fn cursor(&self, directory: u32) -> DirCursor {
        DirCursor {
            cluster: directory,
            sector: 0,
            offset: 0,
            steps: 0,
        }
    }

    /// Where a cursor points, or `None` if it's past the end of a fixed root directory.
    fn cursor_location(&self, cursor: &DirCursor) -> Option<(u64, usize)> {
        if cursor.cluster == 0 {
            (cursor.sector < self.layout.root_sectors)
                .then(|| (self.layout.first_root + u64::from(cursor.sector), cursor.offset))
        } else {
            Some((
                self.cluster_sector(cursor.cluster) + u64::from(cursor.sector),
                cursor.offset,
            ))
        }
    }

    /// Moves to the next entry. False means the chain ended, with the cursor on its last entry.
    fn advance(&mut self, cursor: &mut DirCursor) -> Result<bool, FsError> {
        cursor.steps += 1;
        if cursor.steps > MAX_DIR_ENTRIES {
            return Err(FsError::Corrupt);
        }
        if cursor.offset + ENTRY_SIZE < SECTOR_SIZE {
            cursor.offset += ENTRY_SIZE;
            return Ok(true);
        }
        if cursor.cluster == 0 || cursor.sector + 1 < self.layout.sectors_per_cluster {
            cursor.offset = 0;
            cursor.sector += 1;
            return Ok(true);
        }
        match self.next_cluster(cursor.cluster)? {
            Some(next) => {
                *cursor = DirCursor {
                    cluster: next,
                    sector: 0,
                    offset: 0,
                    steps: cursor.steps,
                };
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn read_entry(&mut self, sector: u64, offset: usize) -> Result<RawEntry, FsError> {
        self.load(sector)?;
        let data = &self.cache[offset..offset + ENTRY_SIZE];
        let mut name = [0; 11];
        name.copy_from_slice(&data[..11]);
        let high = if self.layout.kind == FatKind::Fat32 {
            le16(data, 20)
        } else {
            0
        };
        Ok(RawEntry {
            name,
            attr: data[11],
            cluster: high << 16 | le16(data, 26),
            size: le32(data, 28),
            created: DateTime::from_fat(le16(data, 16) as u16, le16(data, 14) as u16),
            modified: DateTime::from_fat(le16(data, 24) as u16, le16(data, 22) as u16),
            touch: true,
        })
    }

    fn write_entry(&mut self, sector: u64, offset: usize, entry: &RawEntry) -> Result<(), FsError> {
        self.load(sector)?;
        // If nothing knows the time, nothing else matters, what's on the disk included: what's written
        // has to stay as it always was without a clock.
        let now = self
            .clock
            .and_then(|clock| clock())
            .filter(|time| time.to_fat().is_some());
        let fat = |time: DateTime| time.to_fat().unwrap_or((DEFAULT_DATE, 0));
        let (created, modified) = match now {
            Some(now) => (
                fat(entry.created.unwrap_or(now)),
                fat(if entry.touch {
                    now
                } else {
                    entry.modified.unwrap_or(now)
                }),
            ),
            None => ((DEFAULT_DATE, 0), (DEFAULT_DATE, 0)),
        };
        let data = &mut self.cache[offset..offset + ENTRY_SIZE];
        data.fill(0);
        data[..11].copy_from_slice(&entry.name);
        data[11] = entry.attr;
        data[14..16].copy_from_slice(&created.1.to_le_bytes());
        data[16..18].copy_from_slice(&created.0.to_le_bytes());
        // It says "accessed", and nothing here keeps that up, so it's when it was last written.
        data[18..20].copy_from_slice(&modified.0.to_le_bytes());
        data[20..22].copy_from_slice(&((entry.cluster >> 16) as u16).to_le_bytes());
        data[22..24].copy_from_slice(&modified.1.to_le_bytes());
        data[24..26].copy_from_slice(&modified.0.to_le_bytes());
        data[26..28].copy_from_slice(&(entry.cluster as u16).to_le_bytes());
        data[28..32].copy_from_slice(&entry.size.to_le_bytes());
        self.dirty = true;
        Ok(())
    }

    fn find_in_directory(&mut self, directory: u32, name: &RawName) -> Result<Option<Found>, FsError> {
        let mut cursor = self.cursor(directory);
        loop {
            let Some((sector, offset)) = self.cursor_location(&cursor) else {
                return Ok(None);
            };
            let entry = self.read_entry(sector, offset)?;
            if entry.name[0] == 0 {
                return Ok(None);
            }
            let hidden = entry.name[0] == DELETED || entry.attr == ATTR_LONG_NAME || entry.attr & ATTR_VOLUME_ID != 0;
            if !hidden && entry.name == *name {
                return Ok(Some(Found { entry, sector, offset }));
            }
            if !self.advance(&mut cursor)? {
                return Ok(None);
            }
        }
    }

    /// Walks a path to the directory it ends in, returning that and the last name, if any.
    fn walk<'p>(&mut self, path: &'p str) -> Result<(u32, Option<&'p str>), FsError> {
        let mut directory = self.root_directory();
        let mut parts = path.split('/').filter(|part| !part.is_empty()).peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                return Ok((directory, Some(part)));
            }
            let name = parse_name(part)?;
            let found = self.find_in_directory(directory, &name)?.ok_or(FsError::NotFound)?;
            if found.entry.attr & ATTR_DIRECTORY == 0 {
                return Err(FsError::NotADirectory);
            }
            directory = found.entry.cluster;
            self.check_cluster(directory)?;
        }
        Ok((directory, None))
    }

    fn add_entry(&mut self, directory: u32, entry: &RawEntry) -> Result<(u64, usize), FsError> {
        let mut cursor = self.cursor(directory);
        loop {
            let Some((sector, offset)) = self.cursor_location(&cursor) else {
                return Err(FsError::NoSpace);
            };
            let first = self.read_entry(sector, offset)?.name[0];
            if first == 0 || first == DELETED {
                self.write_entry(sector, offset, entry)?;
                // Zero means the rest of the directory is unused, so it has to stay said.
                if first == 0
                    && self.advance(&mut cursor)?
                    && let Some((next_sector, next_offset)) = self.cursor_location(&cursor)
                {
                    self.load(next_sector)?;
                    self.cache[next_offset] = 0;
                    self.dirty = true;
                }
                return Ok((sector, offset));
            }
            if !self.advance(&mut cursor)? {
                let last = cursor.cluster;
                let grown = self.allocate(Some(last))?;
                self.zero_cluster(grown)?;
                let sector = self.cluster_sector(grown);
                self.write_entry(sector, 0, entry)?;
                return Ok((sector, 0));
            }
        }
    }

    /// Marks an entry deleted, along with any long name stored just before it.
    fn remove_entry(&mut self, directory: u32, found: &Found) -> Result<(), FsError> {
        let mut cursor = self.cursor(directory);
        let mut long_name_start = None;
        loop {
            let (sector, offset) = self.cursor_location(&cursor).ok_or(FsError::Corrupt)?;
            if (sector, offset) == (found.sector, found.offset) {
                break;
            }
            let entry = self.read_entry(sector, offset)?;
            if entry.attr == ATTR_LONG_NAME && entry.name[0] != DELETED {
                long_name_start.get_or_insert(cursor);
            } else {
                long_name_start = None;
            }
            if !self.advance(&mut cursor)? {
                return Err(FsError::Corrupt);
            }
        }
        let mut at = long_name_start.unwrap_or(cursor);
        loop {
            let (sector, offset) = self.cursor_location(&at).ok_or(FsError::Corrupt)?;
            self.load(sector)?;
            self.cache[offset] = DELETED;
            self.dirty = true;
            if (sector, offset) == (found.sector, found.offset) {
                return Ok(());
            }
            if !self.advance(&mut at)? {
                return Err(FsError::Corrupt);
            }
        }
    }

    /// Opens a file by its path from the root.
    pub fn open(&mut self, path: &str, options: OpenOptions) -> Result<File, FsError> {
        if !options.read && !options.write {
            return Err(FsError::NotPermitted);
        }
        if !options.write && (options.create || options.truncate || options.append) {
            return Err(FsError::NotPermitted);
        }
        let (directory, last) = self.walk(path)?;
        let name = parse_name(last.ok_or(FsError::IsADirectory)?)?;
        let (mut entry, sector, offset) = match self.find_in_directory(directory, &name)? {
            Some(found) => {
                if found.entry.attr & ATTR_DIRECTORY != 0 {
                    return Err(FsError::IsADirectory);
                }
                if found.entry.attr & ATTR_READ_ONLY != 0 && options.write {
                    return Err(FsError::NotPermitted);
                }
                (found.entry, found.sector, found.offset)
            }
            None if options.create => {
                let entry = RawEntry {
                    name,
                    attr: ATTR_ARCHIVE,
                    cluster: 0,
                    size: 0,
                    created: None,
                    modified: None,
                    touch: true,
                };
                let (sector, offset) = self.add_entry(directory, &entry)?;
                (entry, sector, offset)
            }
            None => return Err(FsError::NotFound),
        };
        if options.truncate && entry.cluster != 0 {
            self.free_chain(entry.cluster)?;
            entry.cluster = 0;
            entry.size = 0;
            self.write_entry(sector, offset, &entry)?;
        }
        Ok(File {
            first_cluster: entry.cluster,
            size: entry.size,
            position: if options.append { entry.size } else { 0 },
            current: None,
            entry_sector: sector,
            entry_offset: offset,
            options,
            modified: false,
        })
    }

    /// The cluster holding a file's position. `extend` makes one if the file ends just before it.
    fn cluster_at_position(&mut self, file: &mut File, extend: bool) -> Result<u32, FsError> {
        let wanted = file.position / self.cluster_size();
        let (mut cluster, mut index) = match file.current {
            Some((cluster, index)) if index <= wanted => (cluster, index),
            _ => {
                if file.first_cluster == 0 {
                    if !extend {
                        return Err(FsError::Corrupt);
                    }
                    file.first_cluster = self.allocate(None)?;
                    file.modified = true;
                }
                (file.first_cluster, 0)
            }
        };
        while index < wanted {
            cluster = match self.next_cluster(cluster)? {
                Some(next) => next,
                None if extend => self.allocate(Some(cluster))?,
                None => return Err(FsError::Corrupt),
            };
            index += 1;
        }
        file.current = Some((cluster, index));
        Ok(cluster)
    }

    fn position_sector(&mut self, file: &File, cluster: u32) -> (u64, usize) {
        let in_cluster = file.position % self.cluster_size();
        (
            self.cluster_sector(cluster) + u64::from(in_cluster / SECTOR_SIZE as u32),
            (in_cluster % SECTOR_SIZE as u32) as usize,
        )
    }

    /// Reads from the position, returning how much there was to read, which is 0 at the end.
    pub fn read(&mut self, file: &mut File, buffer: &mut [u8]) -> Result<usize, FsError> {
        if !file.options.read {
            return Err(FsError::NotPermitted);
        }
        let available = file.size.saturating_sub(file.position) as usize;
        let total = buffer.len().min(available);
        let mut done = 0;
        while done < total {
            let cluster = self.cluster_at_position(file, false)?;
            let (sector, offset) = self.position_sector(file, cluster);
            let chunk = (SECTOR_SIZE - offset).min(total - done);
            self.load(sector)?;
            buffer[done..done + chunk].copy_from_slice(&self.cache[offset..offset + chunk]);
            done += chunk;
            file.position += chunk as u32;
        }
        Ok(done)
    }

    /// Writes at the position, growing the file as needed. A full disk stops it early, which
    /// shows as a short count; only if nothing at all fitted is that an error.
    pub fn write(&mut self, file: &mut File, data: &[u8]) -> Result<usize, FsError> {
        if !file.options.write {
            return Err(FsError::NotPermitted);
        }
        if file.options.append {
            file.position = file.size;
        }
        let mut done = 0;
        while done < data.len() {
            let Some(room) = u32::MAX.checked_sub(file.position).filter(|room| *room > 0) else {
                return if done > 0 { Ok(done) } else { Err(FsError::TooBig) };
            };
            let cluster = match self.cluster_at_position(file, true) {
                Ok(cluster) => cluster,
                Err(FsError::NoSpace) if done > 0 => return Ok(done),
                Err(error) => return Err(error),
            };
            let (sector, offset) = self.position_sector(file, cluster);
            let chunk = (SECTOR_SIZE - offset).min(data.len() - done).min(room as usize);
            // Nothing past the file's end is worth keeping, so a whole sector needn't be read.
            if chunk == SECTOR_SIZE {
                self.load_blank(sector)?;
            } else {
                self.load(sector)?;
            }
            self.cache[offset..offset + chunk].copy_from_slice(&data[done..done + chunk]);
            self.dirty = true;
            done += chunk;
            file.position += chunk as u32;
            if file.position > file.size {
                file.size = file.position;
            }
            file.modified = true;
        }
        Ok(done)
    }

    /// Moves a file's position. It can't go past the end: FAT has no holes to leave there.
    pub fn seek(&mut self, file: &mut File, to: SeekFrom) -> Result<u32, FsError> {
        let target = match to {
            SeekFrom::Start(offset) => i64::from(offset),
            SeekFrom::End(offset) => i64::from(file.size).saturating_add(offset),
            SeekFrom::Current(offset) => i64::from(file.position).saturating_add(offset),
        };
        if target < 0 || target > i64::from(file.size) {
            return Err(FsError::Unsupported);
        }
        file.position = target as u32;
        Ok(file.position)
    }

    /// Records a file's size and first cluster in its directory, and saves everything.
    pub fn sync_file(&mut self, file: &mut File) -> Result<(), FsError> {
        if file.modified {
            let mut entry = self.read_entry(file.entry_sector, file.entry_offset)?;
            entry.cluster = file.first_cluster;
            entry.size = file.size;
            entry.attr |= ATTR_ARCHIVE;
            self.write_entry(file.entry_sector, file.entry_offset, &entry)?;
            file.modified = false;
        }
        self.sync()
    }

    /// Finishes with a file, saving what's been written to it.
    pub fn close(&mut self, mut file: File) -> Result<(), FsError> {
        self.sync_file(&mut file)
    }

    /// Makes sure everything so far is on the disk.
    pub fn sync(&mut self) -> Result<(), FsError> {
        self.write_out_cache()?;
        self.disk.flush()?;
        Ok(())
    }

    /// Finds something by its path. The root has no entry, so it has its own answer.
    pub fn metadata(&mut self, path: &str) -> Result<Metadata, FsError> {
        let (directory, last) = self.walk(path)?;
        let Some(last) = last else {
            let mut name = [0; 12];
            name[0] = b'/';
            return Ok(Metadata {
                name,
                name_len: 1,
                size: 0,
                is_dir: true,
                read_only: false,
                modified: None,
                created: None,
            });
        };
        let name = parse_name(last)?;
        let found = self.find_in_directory(directory, &name)?.ok_or(FsError::NotFound)?;
        Ok(metadata_of(&found.entry))
    }

    /// Removes a file. Its space is free again at once, so don't do it to one that's open.
    pub fn remove_file(&mut self, path: &str) -> Result<(), FsError> {
        let (directory, last) = self.walk(path)?;
        let name = parse_name(last.ok_or(FsError::IsADirectory)?)?;
        let found = self.find_in_directory(directory, &name)?.ok_or(FsError::NotFound)?;
        if found.entry.attr & ATTR_DIRECTORY != 0 {
            return Err(FsError::IsADirectory);
        }
        if found.entry.attr & ATTR_READ_ONLY != 0 {
            return Err(FsError::NotPermitted);
        }
        if found.entry.cluster != 0 {
            self.free_chain(found.entry.cluster)?;
        }
        self.remove_entry(directory, &found)?;
        self.sync()
    }

    /// Makes a directory, whose parent must already exist.
    pub fn create_dir(&mut self, path: &str) -> Result<(), FsError> {
        let (parent, last) = self.walk(path)?;
        let name = parse_name(last.ok_or(FsError::AlreadyExists)?)?;
        if self.find_in_directory(parent, &name)?.is_some() {
            return Err(FsError::AlreadyExists);
        }
        let cluster = self.allocate(None)?;
        self.zero_cluster(cluster)?;
        let sector = self.cluster_sector(cluster);
        let dot = |name, cluster| RawEntry {
            name,
            attr: ATTR_DIRECTORY,
            cluster,
            size: 0,
            created: None,
            modified: None,
            touch: true,
        };
        self.write_entry(sector, 0, &dot(DOT, cluster))?;
        // A parent that's the root is written as zero, even on FAT32.
        let parent_cluster = if parent == self.root_directory() { 0 } else { parent };
        self.write_entry(sector, ENTRY_SIZE, &dot(DOT_DOT, parent_cluster))?;
        let entry = dot(name, cluster);
        if let Err(error) = self.add_entry(parent, &entry) {
            self.free_chain(cluster)?;
            return Err(error);
        }
        self.sync()
    }

    /// Removes an empty directory.
    pub fn remove_dir(&mut self, path: &str) -> Result<(), FsError> {
        let (parent, last) = self.walk(path)?;
        let name = parse_name(last.ok_or(FsError::NotPermitted)?)?;
        let found = self.find_in_directory(parent, &name)?.ok_or(FsError::NotFound)?;
        if found.entry.attr & ATTR_DIRECTORY == 0 {
            return Err(FsError::NotADirectory);
        }
        self.check_cluster(found.entry.cluster)?;
        let mut cursor = self.cursor(found.entry.cluster);
        if self.next_entry(&mut cursor)?.is_some() {
            return Err(FsError::DirectoryNotEmpty);
        }
        self.free_chain(found.entry.cluster)?;
        self.remove_entry(parent, &found)?;
        self.sync()
    }

    /// Gives a file or directory a new path. The new one mustn't exist yet.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        let (old_parent, old_last) = self.walk(from)?;
        let old_name = parse_name(old_last.ok_or(FsError::NotPermitted)?)?;
        let found = self
            .find_in_directory(old_parent, &old_name)?
            .ok_or(FsError::NotFound)?;
        let (new_parent, new_last) = self.walk(to)?;
        let new_name = parse_name(new_last.ok_or(FsError::AlreadyExists)?)?;
        if self.find_in_directory(new_parent, &new_name)?.is_some() {
            return Err(FsError::AlreadyExists);
        }
        let is_dir = found.entry.attr & ATTR_DIRECTORY != 0;
        if is_dir && self.is_within(new_parent, found.entry.cluster)? {
            return Err(FsError::NotPermitted);
        }
        let moved = RawEntry {
            name: new_name,
            touch: false,
            ..found.entry
        };
        self.add_entry(new_parent, &moved)?;
        // Adding can't have moved the old entry, as only new sectors are ever added.
        self.remove_entry(old_parent, &found)?;
        if is_dir && new_parent != old_parent {
            let sector = self.cluster_sector(found.entry.cluster);
            let parent_cluster = if new_parent == self.root_directory() {
                0
            } else {
                new_parent
            };
            let mut dot_dot = self.read_entry(sector, ENTRY_SIZE)?;
            if dot_dot.name != DOT_DOT {
                return Err(FsError::Corrupt);
            }
            dot_dot.cluster = parent_cluster;
            dot_dot.touch = false;
            self.write_entry(sector, ENTRY_SIZE, &dot_dot)?;
        }
        self.sync()
    }

    /// True if `directory` is `ancestor`, or inside it, which moving it there would disconnect.
    fn is_within(&mut self, directory: u32, ancestor: u32) -> Result<bool, FsError> {
        let mut at = directory;
        for _ in 0..self.layout.clusters {
            if at == ancestor {
                return Ok(true);
            }
            if at == self.root_directory() || at == 0 {
                return Ok(false);
            }
            self.check_cluster(at)?;
            let dot_dot = self.read_entry(self.cluster_sector(at), ENTRY_SIZE)?;
            if dot_dot.name != DOT_DOT {
                return Err(FsError::Corrupt);
            }
            at = dot_dot.cluster;
        }
        Err(FsError::Corrupt)
    }

    /// Starts listing a directory.
    pub fn read_dir(&mut self, path: &str) -> Result<DirCursor, FsError> {
        let (directory, last) = self.walk(path)?;
        let Some(last) = last else {
            return Ok(self.cursor(directory));
        };
        let name = parse_name(last)?;
        let found = self.find_in_directory(directory, &name)?.ok_or(FsError::NotFound)?;
        if found.entry.attr & ATTR_DIRECTORY == 0 {
            return Err(FsError::NotADirectory);
        }
        self.check_cluster(found.entry.cluster)?;
        Ok(self.cursor(found.entry.cluster))
    }

    /// The next thing in a directory, without its `.` and `..`.
    pub fn next_entry(&mut self, cursor: &mut DirCursor) -> Result<Option<Metadata>, FsError> {
        loop {
            let Some((sector, offset)) = self.cursor_location(cursor) else {
                return Ok(None);
            };
            let entry = self.read_entry(sector, offset)?;
            if entry.name[0] == 0 {
                return Ok(None);
            }
            let more = self.advance(cursor)?;
            let hidden = entry.name[0] == DELETED
                || entry.attr == ATTR_LONG_NAME
                || entry.attr & ATTR_VOLUME_ID != 0
                || entry.name == DOT
                || entry.name == DOT_DOT;
            if !hidden {
                if !more {
                    // Leaves a cursor that reads as finished next time.
                    cursor.cluster = 0;
                    cursor.sector = self.layout.root_sectors;
                }
                return Ok(Some(metadata_of(&entry)));
            }
            if !more {
                return Ok(None);
            }
        }
    }

    /// Counts up the space, which reads the whole FAT.
    pub fn stats(&mut self) -> Result<FsStats, FsError> {
        let mut free = 0;
        for cluster in FIRST_CLUSTER..FIRST_CLUSTER + self.layout.clusters {
            if self.fat_get(cluster)? == 0 {
                free += 1;
            }
        }
        Ok(FsStats {
            kind: self.layout.kind,
            cluster_size: self.cluster_size(),
            clusters: self.layout.clusters,
            free_clusters: free,
        })
    }
}

fn metadata_of(entry: &RawEntry) -> Metadata {
    let (name, name_len) = display_name(&entry.name);
    Metadata {
        name,
        name_len,
        size: entry.size,
        is_dir: entry.attr & ATTR_DIRECTORY != 0,
        read_only: entry.attr & ATTR_READ_ONLY != 0,
        modified: entry.modified,
        created: entry.created,
    }
}

const FAT32_RESERVED: u32 = 32;
const FAT32_BACKUP_BOOT: usize = 6;
const SMALL_ROOT_ENTRIES: u32 = 512;
const FAT_COPIES: u32 = 2;
/// The smallest disk that's worth formatting: a boot sector, FATs, a root and some data.
const MIN_SECTORS: u64 = 64;

struct Geometry {
    kind: FatKind,
    sectors_per_cluster: u32,
    reserved: u32,
    root_entries: u32,
    fat_size: u32,
}

fn fits(kind: FatKind, total: u32, sectors_per_cluster: u32) -> Option<Geometry> {
    let (reserved, root_entries) = if kind == FatKind::Fat32 {
        (FAT32_RESERVED, 0)
    } else {
        (1, SMALL_ROOT_ENTRIES)
    };
    let root_sectors = root_entries * ENTRY_SIZE as u32 / SECTOR_SIZE as u32;
    let data = u64::from(total).checked_sub(u64::from(reserved + root_sectors))?;
    // Each pass can only make the FAT bigger, which leaves fewer clusters, so this settles.
    let mut fat_size = 1u64;
    let clusters = loop {
        let clusters = data.checked_sub(u64::from(FAT_COPIES) * fat_size)? / u64::from(sectors_per_cluster);
        let needed = ((clusters + 2) * entry_bits(kind))
            .div_ceil(8)
            .div_ceil(SECTOR_SIZE as u64);
        if needed <= fat_size {
            break clusters;
        }
        fat_size = needed;
    };
    let in_range = match kind {
        FatKind::Fat12 => (1..4085).contains(&clusters),
        FatKind::Fat16 => (4085..65525).contains(&clusters),
        FatKind::Fat32 => clusters >= 65525,
    };
    in_range.then_some(Geometry {
        kind,
        sectors_per_cluster,
        reserved,
        root_entries,
        fat_size: fat_size as u32,
    })
}

fn choose_geometry(total: u32) -> Option<Geometry> {
    const ONE_GIB: u32 = 1 << 21;
    let sizes = [1, 2, 4, 8, 16, 32, 64, 128];
    if total >= ONE_GIB {
        return sizes[3..].iter().find_map(|size| fits(FatKind::Fat32, total, *size));
    }
    sizes
        .iter()
        .find_map(|size| fits(FatKind::Fat12, total, *size).or_else(|| fits(FatKind::Fat16, total, *size)))
        .or_else(|| sizes.iter().find_map(|size| fits(FatKind::Fat32, total, *size)))
}

/// Makes a new, empty filesystem on `disk`, of the kind that suits its size.
pub fn format<D: BlockDevice>(disk: &mut D) -> Result<FatKind, FsError> {
    format_as(disk, None)
}

/// As [`format`], insisting on a kind, which fails if FAT's rules don't allow it at this size.
pub fn format_as<D: BlockDevice>(disk: &mut D, kind: Option<FatKind>) -> Result<FatKind, FsError> {
    let count = disk.sector_count();
    if count < MIN_SECTORS {
        return Err(FsError::NoSpace);
    }
    let total = u32::try_from(count).unwrap_or(u32::MAX);
    let g = match kind {
        None => choose_geometry(total),
        Some(kind) => [1, 2, 4, 8, 16, 32, 64, 128]
            .iter()
            .find_map(|size| fits(kind, total, *size)),
    }
    .ok_or(FsError::Unsupported)?;
    let is_32 = g.kind == FatKind::Fat32;

    let mut boot = [0; SECTOR_SIZE];
    boot[..3].copy_from_slice(&[0xeb, if is_32 { 0x58 } else { 0x3c }, 0x90]);
    boot[3..11].copy_from_slice(b"HERMES  ");
    boot[11..13].copy_from_slice(&(SECTOR_SIZE as u16).to_le_bytes());
    boot[13] = g.sectors_per_cluster as u8;
    boot[14..16].copy_from_slice(&(g.reserved as u16).to_le_bytes());
    boot[16] = FAT_COPIES as u8;
    boot[17..19].copy_from_slice(&(g.root_entries as u16).to_le_bytes());
    if total < 0x1_0000 && !is_32 {
        boot[19..21].copy_from_slice(&(total as u16).to_le_bytes());
    } else {
        boot[32..36].copy_from_slice(&total.to_le_bytes());
    }
    boot[21] = 0xf8;
    if !is_32 {
        boot[22..24].copy_from_slice(&(g.fat_size as u16).to_le_bytes());
    }
    boot[24..26].copy_from_slice(&63u16.to_le_bytes());
    boot[26..28].copy_from_slice(&255u16.to_le_bytes());
    let (extended, type_name): (usize, &[u8; 8]) = match g.kind {
        FatKind::Fat12 => (36, b"FAT12   "),
        FatKind::Fat16 => (36, b"FAT16   "),
        FatKind::Fat32 => (64, b"FAT32   "),
    };
    if is_32 {
        boot[36..40].copy_from_slice(&g.fat_size.to_le_bytes());
        boot[44..48].copy_from_slice(&FIRST_CLUSTER.to_le_bytes());
        boot[48..50].copy_from_slice(&1u16.to_le_bytes());
        boot[50..52].copy_from_slice(&(FAT32_BACKUP_BOOT as u16).to_le_bytes());
    }
    boot[extended] = 0x80;
    boot[extended + 2] = 0x29;
    boot[extended + 3..extended + 7].copy_from_slice(&0x4845_524d_u32.to_le_bytes());
    boot[extended + 7..extended + 18].copy_from_slice(b"NO NAME    ");
    boot[extended + 18..extended + 26].copy_from_slice(type_name);
    boot[510] = 0x55;
    boot[511] = 0xaa;

    // Everything up to the first data sector starts out zero, the root included.
    let zero = [0; SECTOR_SIZE];
    let root_sectors = g.root_entries * ENTRY_SIZE as u32 / SECTOR_SIZE as u32;
    let root_area = if is_32 { g.sectors_per_cluster } else { root_sectors };
    let cleared = u64::from(g.reserved) + u64::from(FAT_COPIES * g.fat_size) + u64::from(root_area);
    for sector in 0..cleared {
        disk.write(sector, &zero)?;
    }

    // Written after, so an interrupted format isn't taken for a good filesystem.
    let mut fat = [0; SECTOR_SIZE];
    match g.kind {
        FatKind::Fat12 => fat[..3].copy_from_slice(&[0xf8, 0xff, 0xff]),
        FatKind::Fat16 => fat[..4].copy_from_slice(&[0xf8, 0xff, 0xff, 0xff]),
        FatKind::Fat32 => {
            fat[..4].copy_from_slice(&0x0fff_fff8_u32.to_le_bytes());
            fat[4..8].copy_from_slice(&0x0fff_ffff_u32.to_le_bytes());
            fat[8..12].copy_from_slice(&0x0fff_ffff_u32.to_le_bytes());
        }
    }
    for copy in 0..FAT_COPIES {
        disk.write(u64::from(g.reserved + copy * g.fat_size), &fat)?;
    }
    if is_32 {
        let mut info = [0; SECTOR_SIZE];
        info[..4].copy_from_slice(&0x4161_5252_u32.to_le_bytes());
        info[484..488].copy_from_slice(&0x6141_7272_u32.to_le_bytes());
        // Free count and next free cluster aren't kept up to date, so they say so.
        info[488..496].fill(0xff);
        info[508..512].copy_from_slice(&0xaa55_0000_u32.to_le_bytes());
        disk.write(1, &info)?;
        disk.write(FAT32_BACKUP_BOOT as u64 + 1, &info)?;
        disk.write(FAT32_BACKUP_BOOT as u64, &boot)?;
    }
    disk.write(0, &boot)?;
    disk.flush()?;
    Ok(g.kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::sim::RamDisk;
    use std::collections::BTreeMap;
    use std::format;
    use std::string::{String, ToString};
    use std::vec;
    use std::vec::Vec;

    const MIB: usize = 1024 * 1024;

    fn with_volume<R>(bytes: usize, body: impl FnOnce(&mut Volume<RamDisk<&mut [u8]>>) -> R) -> R {
        let mut memory = vec![0xaa; bytes];
        let mut disk = RamDisk::new(&mut memory[..]);
        format(&mut disk).unwrap();
        let mut volume = Volume::mount(disk).map_err(|e| e.1).unwrap();
        body(&mut volume)
    }

    fn with_volume_of<R>(bytes: usize, kind: FatKind, body: impl FnOnce(&mut Volume<RamDisk<&mut [u8]>>) -> R) -> R {
        let mut memory = vec![0xaa; bytes];
        let mut disk = RamDisk::new(&mut memory[..]);
        format_as(&mut disk, Some(kind)).unwrap();
        let mut volume = Volume::mount(disk).map_err(|e| e.1).unwrap();
        assert_eq!(volume.kind(), kind);
        body(&mut volume)
    }

    fn write_file<D: BlockDevice>(volume: &mut Volume<D>, path: &str, data: &[u8]) {
        let mut file = volume.open(path, OpenOptions::CREATE).unwrap();
        assert_eq!(volume.write(&mut file, data).unwrap(), data.len());
        volume.close(file).unwrap();
    }

    fn read_file<D: BlockDevice>(volume: &mut Volume<D>, path: &str) -> Vec<u8> {
        let mut file = volume.open(path, OpenOptions::READ).unwrap();
        let mut data = vec![0; file.size() as usize];
        assert_eq!(volume.read(&mut file, &mut data).unwrap(), data.len());
        data
    }

    #[test]
    fn format_picks_the_kind_the_size_calls_for() {
        for (bytes, kind) in [
            (MIB, FatKind::Fat12),
            (16 * MIB, FatKind::Fat16),
            (64 * MIB, FatKind::Fat16),
        ] {
            with_volume(bytes, |v| assert_eq!(v.kind(), kind, "{bytes}"));
        }
    }

    #[test]
    fn a_disk_too_small_or_blank_is_refused() {
        let mut memory = vec![0; 16 * SECTOR_SIZE];
        let mut disk = RamDisk::new(&mut memory[..]);
        assert_eq!(format(&mut disk), Err(FsError::NoSpace));
        assert_eq!(Volume::mount(disk).err().map(|e| e.1), Some(FsError::Corrupt));
    }

    #[test]
    fn a_small_file_round_trips_on_every_kind() {
        for bytes in [MIB, 16 * MIB] {
            with_volume(bytes, |v| {
                write_file(v, "/HELLO.TXT", b"hello world");
                assert_eq!(read_file(v, "/HELLO.TXT"), b"hello world");
                assert_eq!(v.metadata("/hello.txt").unwrap().size, 11);
            });
        }
    }

    #[test]
    fn fat32_works_too() {
        let mut memory = vec![0; 40 * MIB];
        let mut disk = RamDisk::new(&mut memory[..]);
        assert_eq!(format_as(&mut disk, Some(FatKind::Fat32)), Ok(FatKind::Fat32));
        let mut v = Volume::mount(disk).map_err(|e| e.1).unwrap();
        assert_eq!(v.kind(), FatKind::Fat32);
        write_file(&mut v, "/A.BIN", &[7; 5000]);
        v.create_dir("/SUB").unwrap();
        write_file(&mut v, "/SUB/B.BIN", &[9; 100]);
        assert_eq!(read_file(&mut v, "/SUB/B.BIN"), [9; 100]);
        assert_eq!(read_file(&mut v, "/A.BIN"), [7; 5000]);
        let stats = v.stats().unwrap();
        assert!(stats.free_clusters < stats.clusters);
    }

    #[test]
    fn fat32s_free_count_is_not_left_to_mislead_other_systems() {
        let mut memory = vec![0; 40 * MIB];
        let mut disk = RamDisk::new(&mut memory[..]);
        format_as(&mut disk, Some(FatKind::Fat32)).unwrap();
        drop(disk);
        // As another system's format would leave it: claiming to know how much is free.
        let at = SECTOR_SIZE + 488;
        memory[at..at + 4].copy_from_slice(&1234u32.to_le_bytes());
        let mut v = Volume::mount(RamDisk::new(&mut memory[..])).map_err(|e| e.1).unwrap();
        write_file(&mut v, "/A.BIN", &[1; 5000]);
        drop(v);
        assert_eq!(memory[at..at + 4], [0xff; 4]);
    }

    #[test]
    fn a_kind_the_size_rules_out_is_refused() {
        let mut memory = vec![0; MIB];
        let mut disk = RamDisk::new(&mut memory[..]);
        assert_eq!(format_as(&mut disk, Some(FatKind::Fat32)), Err(FsError::Unsupported));
    }

    #[test]
    fn a_file_survives_unmounting() {
        let mut memory = vec![0; MIB];
        let mut disk = RamDisk::new(&mut memory[..]);
        format(&mut disk).unwrap();
        let mut v = Volume::mount(disk).map_err(|e| e.1).unwrap();
        write_file(&mut v, "/KEEP.BIN", &[3; 3000]);
        let disk = v.into_disk();
        let mut v = Volume::mount(disk).map_err(|e| e.1).unwrap();
        assert_eq!(read_file(&mut v, "/KEEP.BIN"), [3; 3000]);
    }

    #[test]
    fn both_fat_copies_are_kept_alike() {
        let mut memory = vec![0; MIB];
        let mut disk = RamDisk::new(&mut memory[..]);
        format(&mut disk).unwrap();
        let mut v = Volume::mount(disk).map_err(|e| e.1).unwrap();
        write_file(&mut v, "/A.BIN", &[1; 20000]);
        let l = v.layout;
        drop(v);
        let size = l.fat_size as usize * SECTOR_SIZE;
        let first = l.first_fat as usize * SECTOR_SIZE;
        assert_eq!(memory[first..first + size], memory[first + size..first + 2 * size]);
    }

    #[test]
    fn names_follow_the_rules_of_8_3() {
        assert_eq!(&parse_name("hello.txt").unwrap(), b"HELLO   TXT");
        assert_eq!(&parse_name("A").unwrap(), b"A          ");
        for bad in [
            "",
            ".",
            "..",
            ".hidden",
            "toolongname",
            "abc.long",
            "a b",
            "a*b",
            "a.b.c",
            "é",
        ] {
            assert_eq!(parse_name(bad), Err(FsError::InvalidName), "{bad:?}");
        }
    }

    #[test]
    fn open_options_are_enforced() {
        with_volume(MIB, |v| {
            assert_eq!(v.open("/NO.TXT", OpenOptions::READ), Err(FsError::NotFound));
            write_file(v, "/A.TXT", b"abc");
            let mut file = v.open("/A.TXT", OpenOptions::READ).unwrap();
            assert_eq!(v.write(&mut file, b"x"), Err(FsError::NotPermitted));
            let write_only = OpenOptions {
                write: true,
                ..OpenOptions::default()
            };
            let mut file = v.open("/A.TXT", write_only).unwrap();
            assert_eq!(v.read(&mut file, &mut [0]), Err(FsError::NotPermitted));
            let nothing = OpenOptions::default();
            assert_eq!(v.open("/A.TXT", nothing), Err(FsError::NotPermitted));
            assert_eq!(v.open("/", OpenOptions::READ), Err(FsError::IsADirectory));
        });
    }

    #[test]
    fn appending_and_seeking_work_across_clusters() {
        with_volume(MIB, |v| {
            write_file(v, "/LOG.TXT", &[1; 700]);
            let mut file = v.open("/LOG.TXT", OpenOptions::APPEND).unwrap();
            assert_eq!(file.position(), 700);
            v.write(&mut file, &[2; 700]).unwrap();
            v.close(file).unwrap();
            let data = read_file(v, "/LOG.TXT");
            assert_eq!(data.len(), 1400);
            assert_eq!(data[699], 1);
            assert_eq!(data[700], 2);

            let options = OpenOptions {
                read: true,
                write: true,
                ..OpenOptions::default()
            };
            let mut file = v.open("/LOG.TXT", options).unwrap();
            assert_eq!(v.seek(&mut file, SeekFrom::End(-1)).unwrap(), 1399);
            assert_eq!(v.seek(&mut file, SeekFrom::Start(600)).unwrap(), 600);
            v.write(&mut file, &[9; 200]).unwrap();
            assert_eq!(v.seek(&mut file, SeekFrom::Current(-200)).unwrap(), 600);
            let mut back = [0; 200];
            assert_eq!(v.read(&mut file, &mut back).unwrap(), 200);
            assert_eq!(back, [9; 200]);
            assert_eq!(v.seek(&mut file, SeekFrom::Start(1401)), Err(FsError::Unsupported));
            assert_eq!(v.seek(&mut file, SeekFrom::Current(-5000)), Err(FsError::Unsupported));
            v.close(file).unwrap();
            assert_eq!(read_file(v, "/LOG.TXT").len(), 1400);
        });
    }

    #[test]
    fn truncating_gives_the_space_back() {
        with_volume(MIB, |v| {
            let free = v.stats().unwrap().free_clusters;
            write_file(v, "/BIG.BIN", &[1; 100_000]);
            assert!(v.stats().unwrap().free_clusters < free);
            write_file(v, "/BIG.BIN", b"x");
            assert_eq!(read_file(v, "/BIG.BIN"), b"x");
            assert_eq!(v.stats().unwrap().free_clusters, free - 1);
            v.remove_file("/BIG.BIN").unwrap();
            assert_eq!(v.stats().unwrap().free_clusters, free);
        });
    }

    #[test]
    fn a_full_disk_gives_a_short_write_and_then_an_error() {
        with_volume(MIB, |v| {
            let mut file = v.open("/FILL.BIN", OpenOptions::CREATE).unwrap();
            let chunk = [5; 4096];
            let mut total = 0;
            let error = loop {
                match v.write(&mut file, &chunk) {
                    Ok(4096) => total += 4096,
                    Ok(short) => {
                        total += short;
                    }
                    Err(error) => break error,
                }
            };
            assert_eq!(error, FsError::NoSpace);
            assert!(total > MIB / 2);
            v.close(file).unwrap();
            assert_eq!(v.stats().unwrap().free_clusters, 0);
            let data = read_file(v, "/FILL.BIN");
            assert_eq!(data.len(), total);
            assert!(data.iter().all(|b| *b == 5));
            v.remove_file("/FILL.BIN").unwrap();
            write_file(v, "/AFTER.TXT", b"room again");
        });
    }

    #[test]
    fn directories_nest_list_and_need_emptying() {
        with_volume(MIB, |v| {
            v.create_dir("/A").unwrap();
            v.create_dir("/A/B").unwrap();
            assert_eq!(v.create_dir("/A"), Err(FsError::AlreadyExists));
            assert_eq!(v.create_dir("/NO/C"), Err(FsError::NotFound));
            write_file(v, "/A/B/F.TXT", b"deep");
            assert_eq!(read_file(v, "A/B/F.TXT"), b"deep");
            assert_eq!(v.remove_dir("/A"), Err(FsError::DirectoryNotEmpty));
            assert_eq!(v.remove_file("/A/B"), Err(FsError::IsADirectory));
            assert_eq!(v.remove_dir("/A/B/F.TXT"), Err(FsError::NotADirectory));
            assert_eq!(v.open("/A/B/F.TXT/X", OpenOptions::READ), Err(FsError::NotADirectory));
            assert_eq!(v.remove_dir("/"), Err(FsError::NotPermitted));
            let mut cursor = v.read_dir("/A").unwrap();
            let entry = v.next_entry(&mut cursor).unwrap().unwrap();
            assert_eq!(entry.name(), "B");
            assert!(entry.is_dir);
            assert!(v.next_entry(&mut cursor).unwrap().is_none());
            v.remove_file("/A/B/F.TXT").unwrap();
            v.remove_dir("/A/B").unwrap();
            v.remove_dir("/A").unwrap();
            assert_eq!(v.metadata("/A"), Err(FsError::NotFound));
        });
    }

    #[test]
    fn a_subdirectory_grows_past_one_cluster_but_a_fixed_root_fills_up() {
        with_volume(MIB, |v| {
            v.create_dir("/MANY").unwrap();
            for index in 0..300 {
                write_file(v, &format!("/MANY/F{index}.TXT"), b"x");
            }
            for index in 0..300 {
                assert_eq!(read_file(v, &format!("/MANY/F{index}.TXT")), b"x");
            }
            let mut cursor = v.read_dir("/MANY").unwrap();
            let mut count = 0;
            while v.next_entry(&mut cursor).unwrap().is_some() {
                count += 1;
            }
            assert_eq!(count, 300);

            let mut made = 0;
            let error = loop {
                match v.open(&format!("/R{made}.TXT"), OpenOptions::CREATE) {
                    Ok(file) => {
                        v.close(file).unwrap();
                        made += 1;
                    }
                    Err(error) => break error,
                }
            };
            assert_eq!(error, FsError::NoSpace);
            assert_eq!(made, SMALL_ROOT_ENTRIES - 1, "the MANY directory takes one entry");
        });
    }

    #[test]
    fn deleted_entries_are_reused() {
        with_volume(MIB, |v| {
            for _ in 0..2000 {
                write_file(v, "/TMP.TXT", b"x");
                v.remove_file("/TMP.TXT").unwrap();
            }
            write_file(v, "/KEPT.TXT", b"y");
            assert_eq!(read_file(v, "/KEPT.TXT"), b"y");
        });
    }

    #[test]
    fn renaming_moves_files_and_directories() {
        with_volume(MIB, |v| {
            write_file(v, "/A.TXT", b"data");
            v.create_dir("/D").unwrap();
            v.create_dir("/E").unwrap();
            v.rename("/A.TXT", "/D/B.TXT").unwrap();
            assert_eq!(v.metadata("/A.TXT"), Err(FsError::NotFound));
            assert_eq!(read_file(v, "/D/B.TXT"), b"data");
            write_file(v, "/C.TXT", b"c");
            assert_eq!(v.rename("/C.TXT", "/D/B.TXT"), Err(FsError::AlreadyExists));
            v.rename("/D", "/E/F").unwrap();
            assert_eq!(read_file(v, "/E/F/B.TXT"), b"data");
            assert_eq!(v.rename("/E", "/E/F/G"), Err(FsError::NotPermitted));
        });
    }

    /// A long name, as another system would write it, ahead of a short one.
    #[test]
    fn long_names_from_elsewhere_are_skipped_and_removed_with_their_file() {
        with_volume(MIB, |v| {
            write_file(v, "/PAD.TXT", b"p");
            let mut cursor = v.cursor(v.root_directory());
            v.advance(&mut cursor).unwrap();
            let (long_sector, long_offset) = v.cursor_location(&cursor).unwrap();
            let long = RawEntry {
                name: *b"Alongname  ",
                attr: ATTR_LONG_NAME,
                cluster: 0,
                size: 0,
                created: None,
                modified: None,
                touch: true,
            };
            v.write_entry(long_sector, long_offset, &long).unwrap();
            v.advance(&mut cursor).unwrap();
            let (sector, offset) = v.cursor_location(&cursor).unwrap();
            let short = RawEntry {
                name: parse_name("LONGNA~1.TXT").unwrap(),
                attr: ATTR_ARCHIVE,
                cluster: 0,
                size: 0,
                created: None,
                modified: None,
                touch: true,
            };
            v.write_entry(sector, offset, &short).unwrap();

            assert_eq!(v.metadata("/LONGNA~1.TXT").unwrap().size, 0);
            let mut listing = v.read_dir("/").unwrap();
            let mut names = Vec::new();
            while let Some(entry) = v.next_entry(&mut listing).unwrap() {
                names.push(entry.name().to_string());
            }
            assert_eq!(names, ["PAD.TXT", "LONGNA~1.TXT"]);

            v.remove_file("/LONGNA~1.TXT").unwrap();
            assert_eq!(v.read_entry(long_sector, long_offset).unwrap().name[0], DELETED);
            assert_eq!(read_file(v, "/PAD.TXT"), b"p");
        });
    }

    #[test]
    fn a_filesystem_inside_a_partition_is_found() {
        let mut memory = vec![0; 4 * MIB];
        {
            let start = 2048 * SECTOR_SIZE;
            let mut inner = RamDisk::new(&mut memory[start..]);
            format(&mut inner).unwrap();
            let mut v = Volume::mount(inner).map_err(|e| e.1).unwrap();
            write_file(&mut v, "/IN.TXT", b"inside");
        }
        memory[446 + 4] = 0x06;
        memory[446 + 8..446 + 12].copy_from_slice(&2048u32.to_le_bytes());
        memory[510] = 0x55;
        memory[511] = 0xaa;
        let mut v = Volume::mount(RamDisk::new(&mut memory[..])).map_err(|e| e.1).unwrap();
        assert_eq!(read_file(&mut v, "/IN.TXT"), b"inside");
    }

    /// The whole API against a map of what it should contain, on each kind of FAT.
    #[test]
    fn random_operations_match_a_model() {
        for (bytes, kind, seed) in [
            (MIB, FatKind::Fat12, 11u64),
            (16 * MIB, FatKind::Fat16, 22),
            (40 * MIB, FatKind::Fat32, 33),
            (MIB, FatKind::Fat12, 44),
        ] {
            let mut state = seed;
            let mut rand = move |n: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % n
            };
            with_volume_of(bytes, kind, |v| {
                let mut model: BTreeMap<String, Vec<u8>> = BTreeMap::new();
                v.create_dir("/D").unwrap();
                v.create_dir("/D/E").unwrap();
                let dirs = ["", "/D", "/D/E"];
                for step in 0..1500u64 {
                    let path = format!("{}/F{}.BIN", dirs[rand(3) as usize], rand(12));
                    match rand(5) {
                        0 | 1 => {
                            let length = match rand(4) {
                                0 => rand(16) as usize,
                                1 => rand(600) as usize,
                                2 => rand(5000) as usize,
                                _ => rand(40000) as usize,
                            };
                            let data = vec![(step % 251) as u8; length];
                            let mut file = v.open(&path, OpenOptions::CREATE).unwrap();
                            match v.write(&mut file, &data) {
                                Ok(written) => {
                                    assert_eq!(written, length.min(written));
                                    model.insert(path.clone(), data[..written].to_vec());
                                }
                                Err(FsError::NoSpace) => {
                                    model.insert(path.clone(), Vec::new());
                                }
                                Err(error) => panic!("{error:?}"),
                            }
                            v.close(file).unwrap();
                        }
                        2 => {
                            let data = [(step % 251) as u8; 300];
                            if model.contains_key(&path) {
                                let mut file = v.open(&path, OpenOptions::APPEND).unwrap();
                                if let Ok(written) = v.write(&mut file, &data) {
                                    model.get_mut(&path).unwrap().extend_from_slice(&data[..written]);
                                }
                                v.close(file).unwrap();
                            }
                        }
                        3 => match model.remove(&path) {
                            Some(_) => v.remove_file(&path).unwrap(),
                            None => assert_eq!(v.remove_file(&path), Err(FsError::NotFound)),
                        },
                        _ => {
                            let target = format!("{}/G{}.BIN", dirs[rand(3) as usize], rand(4));
                            if let Some(data) = model.get(&path).cloned() {
                                if model.contains_key(&target) {
                                    assert_eq!(v.rename(&path, &target), Err(FsError::AlreadyExists));
                                } else {
                                    v.rename(&path, &target).unwrap();
                                    model.remove(&path);
                                    model.insert(target, data);
                                }
                            }
                        }
                    }
                    if step % 100 == 0 {
                        for (name, data) in &model {
                            assert_eq!(&read_file(v, name), data, "{name} at step {step}");
                        }
                    }
                }
                for (name, data) in &model {
                    assert_eq!(&read_file(v, name), data, "{name}");
                }
                // Everything removed leaves all the space free again.
                for name in model.keys() {
                    v.remove_file(name).unwrap();
                }
                v.remove_dir("/D/E").unwrap();
                v.remove_dir("/D").unwrap();
                let stats = v.stats().unwrap();
                // FAT32's root directory lives in a cluster, where the others have a fixed area.
                let root = u32::from(kind == FatKind::Fat32);
                assert_eq!(stats.free_clusters, stats.clusters - root, "clusters leaked");
            });
        }
    }

    /// Corrupt disks must produce errors, never a panic or a hang.
    #[test]
    fn random_corruption_never_panics_or_hangs() {
        let mut pristine = vec![0; MIB];
        {
            let mut disk = RamDisk::new(&mut pristine[..]);
            format(&mut disk).unwrap();
            let mut v = Volume::mount(disk).map_err(|e| e.1).unwrap();
            v.create_dir("/D").unwrap();
            write_file(&mut v, "/D/A.BIN", &[1; 3000]);
            write_file(&mut v, "/B.BIN", &[2; 9000]);
        }
        let used = 64 * 1024;
        let mut state = 0x1234_5678_9abc_def0_u64;
        let mut rand = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        for _ in 0..1500 {
            let mut memory = pristine.clone();
            for _ in 0..1 + rand(24) {
                let at = match rand(3) {
                    0 => rand(64) as usize,
                    _ => rand(used) as usize,
                };
                memory[at] = match rand(3) {
                    0 => 0xff,
                    1 => 0,
                    _ => rand(256) as u8,
                };
            }
            let Ok(mut v) = Volume::mount(RamDisk::new(&mut memory[..])) else {
                continue;
            };
            let _ = v.stats();
            for path in ["/B.BIN", "/D/A.BIN"] {
                if let Ok(mut file) = v.open(path, OpenOptions::READ) {
                    let mut buffer = [0; 1024];
                    while let Ok(1..) = v.read(&mut file, &mut buffer) {}
                }
            }
            if let Ok(mut cursor) = v.read_dir("/D") {
                while let Ok(Some(_)) = v.next_entry(&mut cursor) {}
            }
            let _ = v.remove_file("/B.BIN");
            if let Ok(mut file) = v.open("/NEW.BIN", OpenOptions::CREATE) {
                let _ = v.write(&mut file, &[3; 5000]);
                let _ = v.close(file);
            }
            let _ = v.remove_dir("/D");
        }
    }

    #[test]
    fn storage_errors_come_through() {
        struct Broken;
        impl BlockDevice for Broken {
            fn sector_count(&self) -> u64 {
                1000
            }
            fn read(&mut self, _: u64, _: &mut [u8]) -> Result<(), StorageError> {
                Err(StorageError::Device)
            }
            fn write(&mut self, _: u64, _: &[u8]) -> Result<(), StorageError> {
                Err(StorageError::Device)
            }
            fn flush(&mut self) -> Result<(), StorageError> {
                Ok(())
            }
        }
        assert_eq!(
            Volume::mount(Broken).err().map(|e| e.1),
            Some(FsError::Storage(StorageError::Device))
        );
        assert_eq!(format(&mut Broken), Err(FsError::Storage(StorageError::Device)));
    }

    std::thread_local! {
        static TEST_TIME: core::cell::Cell<Option<DateTime>> = const { core::cell::Cell::new(None) };
    }

    const EDIT: OpenOptions = OpenOptions {
        write: true,
        ..OpenOptions::READ
    };
    const TRUNCATE: OpenOptions = OpenOptions {
        write: true,
        truncate: true,
        ..OpenOptions::READ
    };

    fn test_clock() -> Option<DateTime> {
        TEST_TIME.with(|time| time.get())
    }

    fn set_test_time(time: Option<DateTime>) {
        TEST_TIME.with(|cell| cell.set(time));
    }

    /// The same work, each time: what a file's life comes to, in every kind of directory write.
    fn everything_that_writes_a_directory<D: BlockDevice>(volume: &mut Volume<D>) {
        write_file(volume, "/A.TXT", b"first");
        volume.create_dir("/DIR").unwrap();
        write_file(volume, "/DIR/B.TXT", b"second");
        let mut file = volume.open("/A.TXT", TRUNCATE).unwrap();
        volume.write(&mut file, b"third").unwrap();
        volume.close(file).unwrap();
        volume.rename("/DIR/B.TXT", "/C.TXT").unwrap();
        volume.create_dir("/OTHER").unwrap();
        volume.rename("/OTHER", "/DIR/OTHER").unwrap();
        volume.remove_file("/A.TXT").unwrap();
        write_file(volume, "/A.TXT", b"fourth");
        volume.sync().unwrap();
    }

    fn image_after(kind: FatKind, set_up: impl FnOnce(&mut Volume<RamDisk<&mut [u8]>>)) -> Vec<u8> {
        let megabytes = if kind == FatKind::Fat12 { 2 } else { 32 };
        let mut memory = vec![0xaa; megabytes * 1024 * 1024];
        let mut disk = RamDisk::new(&mut memory[..]);
        format_as(&mut disk, Some(kind)).unwrap();
        let mut volume = Volume::mount(disk).map_err(|e| e.1).unwrap();
        set_up(&mut volume);
        everything_that_writes_a_directory(&mut volume);
        drop(volume);
        memory
    }

    #[test]
    fn with_nothing_that_knows_the_time_every_byte_is_as_it_always_was() {
        for kind in [FatKind::Fat12, FatKind::Fat16] {
            let without = image_after(kind, |_| {});
            // A clock that doesn't know, and one whose idea of the time is one FAT can't say.
            set_test_time(None);
            assert!(image_after(kind, |v| v.set_clock(Some(test_clock))) == without);
            set_test_time(Some(DateTime::new(1970, 1, 1, 0, 1, 0)));
            assert!(image_after(kind, |v| v.set_clock(Some(test_clock))) == without);
            set_test_time(Some(DateTime::new(2108, 1, 1, 0, 0, 0)));
            assert!(image_after(kind, |v| v.set_clock(Some(test_clock))) == without);
            // That's a test of nothing if a clock couldn't change it.
            set_test_time(Some(DateTime::new(2031, 5, 6, 7, 8, 10)));
            assert!(image_after(kind, |v| v.set_clock(Some(test_clock))) != without);
        }
    }

    /// Written out by hand, so that a change here shows even if everything else agrees with it.
    #[test]
    fn without_a_clock_entries_say_1980_and_midnight() {
        let mut memory = vec![0xaa; 512 * 1024];
        let mut disk = RamDisk::new(&mut memory[..]);
        format_as(&mut disk, Some(FatKind::Fat12)).unwrap();
        let mut volume = Volume::mount(disk).map_err(|e| e.1).unwrap();
        write_file(&mut volume, "/A.TXT", b"x");
        let found = volume.find_in_directory(volume.root_directory(), &parse_name("A.TXT").unwrap());
        let found = found.unwrap().unwrap();
        volume.load(found.sector).unwrap();
        let entry = &volume.cache[found.offset..found.offset + ENTRY_SIZE];
        assert_eq!(&entry[12..20], &[0, 0, 0, 0, 0x21, 0, 0x21, 0]);
        assert_eq!(&entry[22..26], &[0, 0, 0x21, 0]);
    }

    #[test]
    fn a_clock_stamps_what_gets_written_and_keeps_what_doesnt_change() {
        with_volume(1024 * 1024, |v| {
            let made = DateTime::new(2024, 2, 29, 23, 59, 58);
            let later = DateTime::new(2031, 5, 6, 7, 8, 10);
            let last = DateTime::new(2100, 2, 28, 1, 2, 4);
            v.set_clock(Some(test_clock));

            set_test_time(Some(made));
            write_file(v, "/A.TXT", b"first");
            let meta = v.metadata("/A.TXT").unwrap();
            assert_eq!(meta.created, Some(made));
            assert_eq!(meta.modified, Some(made));
            v.create_dir("/DIR").unwrap();
            assert_eq!(v.metadata("/DIR").unwrap().created, Some(made));

            // Writing moves the one and not the other.
            set_test_time(Some(later));
            let mut file = v.open("/A.TXT", EDIT).unwrap();
            v.write(&mut file, b"changed").unwrap();
            v.close(file).unwrap();
            let meta = v.metadata("/A.TXT").unwrap();
            assert_eq!(meta.created, Some(made));
            assert_eq!(meta.modified, Some(later));

            // Opening a file and reading it isn't changing it.
            set_test_time(Some(last));
            let mut file = v.open("/A.TXT", OpenOptions::READ).unwrap();
            let mut buffer = [0; 8];
            v.read(&mut file, &mut buffer).unwrap();
            v.close(file).unwrap();
            assert_eq!(v.metadata("/A.TXT").unwrap().modified, Some(later));

            // Nor is giving it a new name.
            v.rename("/A.TXT", "/DIR/B.TXT").unwrap();
            let meta = v.metadata("/DIR/B.TXT").unwrap();
            assert_eq!(meta.created, Some(made));
            assert_eq!(meta.modified, Some(later));

            // A slot being reused is a new file.
            write_file(v, "/A.TXT", b"new");
            let meta = v.metadata("/A.TXT").unwrap();
            assert_eq!(meta.created, Some(last));
            assert_eq!(meta.modified, Some(last));

            // Truncating is changing it, without it being new.
            set_test_time(Some(later));
            let file = v.open("/DIR/B.TXT", TRUNCATE).unwrap();
            v.close(file).unwrap();
            let meta = v.metadata("/DIR/B.TXT").unwrap();
            assert_eq!(meta.created, Some(made));
            assert_eq!(meta.modified, Some(later));
        });
    }

    #[test]
    fn stamps_are_in_the_fields_other_systems_read() {
        with_volume(1024 * 1024, |v| {
            v.set_clock(Some(test_clock));
            set_test_time(Some(DateTime::new(2031, 5, 6, 7, 8, 9)));
            write_file(v, "/A.TXT", b"x");
            let found = v.find_in_directory(v.root_directory(), &parse_name("A.TXT").unwrap());
            let found = found.unwrap().unwrap();
            v.load(found.sector).unwrap();
            let entry = &v.cache[found.offset..found.offset + ENTRY_SIZE];
            let date = (51u16 << 9 | 5 << 5 | 6).to_le_bytes();
            // An odd second has to be rounded down, as there are only even ones.
            let time = (7u16 << 11 | 8 << 5 | 4).to_le_bytes();
            assert_eq!(&entry[14..16], &time, "creation time");
            assert_eq!(&entry[16..18], &date, "creation date");
            assert_eq!(&entry[18..20], &date, "access date");
            assert_eq!(&entry[22..24], &time, "write time");
            assert_eq!(&entry[24..26], &date, "write date");
        });
    }

    #[test]
    fn a_clock_going_away_means_as_if_there_never_was_one() {
        with_volume(1024 * 1024, |v| {
            v.set_clock(Some(test_clock));
            set_test_time(Some(DateTime::new(2031, 5, 6, 7, 8, 10)));
            write_file(v, "/A.TXT", b"first");
            set_test_time(None);
            let mut file = v.open("/A.TXT", EDIT).unwrap();
            v.write(&mut file, b"again").unwrap();
            v.close(file).unwrap();
            let meta = v.metadata("/A.TXT").unwrap();
            assert_eq!(meta.modified, Some(DateTime::new(1980, 1, 1, 0, 0, 0)));
            assert_eq!(meta.created, Some(DateTime::new(1980, 1, 1, 0, 0, 0)));
        });
    }

    #[test]
    fn dates_on_the_disk_that_mean_nothing_are_no_trouble() {
        with_volume(1024 * 1024, |v| {
            v.set_clock(Some(test_clock));
            set_test_time(Some(DateTime::new(2031, 5, 6, 7, 8, 10)));
            write_file(v, "/A.TXT", b"x");
            let found = v.find_in_directory(v.root_directory(), &parse_name("A.TXT").unwrap());
            let found = found.unwrap().unwrap();
            v.load(found.sector).unwrap();
            // Month 13 and hour 31, in both.
            v.cache[found.offset + 14..found.offset + 18].fill(0xff);
            v.cache[found.offset + 22..found.offset + 26].fill(0xff);
            v.dirty = true;
            let meta = v.metadata("/A.TXT").unwrap();
            assert_eq!(meta.created, None);
            assert_eq!(meta.modified, None);
        });
    }
}
