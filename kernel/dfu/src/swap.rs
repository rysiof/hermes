//! What the bootloader does at each boot: decide from the trailers whether to swap the slots' images, do it
//! through a scratch sector, finish one that was cut short, and say which image is to run.
//!
//! **The swap**, as MCUboot's swap-using-scratch does it, a sector at a time. For each sector `i` of the
//! images, in three steps, each of which starts by erasing where it's about to write:
//!
//! 1. the secondary's sector `i` into the scratch sector;
//! 2. the primary's sector `i` into the secondary's;
//! 3. the scratch sector into the primary's sector `i`.
//!
//! Each step only reads what no step since its own has written, so any step can be done again from the top,
//! as often as power fails during it. Then two more: the secondary's trailer is erased, and the primary's is
//! erased and written to say what's there now (see `trailer`).
//!
//! **Where it's got to** is a log in the scratch partition, not the slots' trailers as in MCUboot: a header
//! saying which swap and how many sectors, and then an entry for each step once it's done. Every record
//! has a CRC and the swap's sequence number, and is programmed once onto erased flash. A record cut short
//! is passed over, and the next one goes after it. There are two sectors for logs, used in turn: a new swap
//! erases the one not holding the latest log. So the latest complete log is never what's being erased, and
//! an erase cut short, which can leave anything, can only leave an older log behind, or noise.
//!
//! ```text
//! scratch partition: [ data sector ][ log sector A ][ log sector B ]
//! log sector:        [ header, 32 ][ entry, 16 ][ entry, 16 ] ...
//! header:            "HSWP" seq:u32 type:u8 version:u8 sectors:u16 0xff... crc32:u32
//! entry:             "STEP" seq:u32 step:u32 crc32:u32
//! ```
//!
//! The slots' last sector is the trailer's alone, and isn't swapped: an image may take all the others.

use crate::image::{self, Body, Checked, Header, ImageError, Version};
use crate::trailer::{self, SwapType};
use hermes_kcore::crc::crc32_ieee;
use hermes_kcore::storage::{Flash, StorageError};

/// The three partitions, as Zephyr's devicetrees name them: `image-0`, `image-1` and `image-scratch`.
pub struct Slots<P: Flash, S: Flash, X: Flash> {
    pub primary: P,
    pub secondary: S,
    pub scratch: X,
}

/// Sizes, in the flash's erase sectors.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Geometry {
    pub sector: usize,
    pub slot_sectors: usize,
}

impl Geometry {
    /// How much an image may take: all but the trailer's sector.
    pub fn capacity(&self) -> usize {
        (self.slot_sectors - 1) * self.sector
    }

    fn trailer_sector(&self) -> usize {
        self.capacity()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BootError {
    /// The partitions don't fit together: different sizes or sectors, too little scratch, writes too wide.
    Layout,
    /// The flash failed, which is also what losing power looks like here.
    Flash(StorageError),
    /// After everything, there's nothing to run in the primary slot.
    NoImage(ImageError),
}

impl From<StorageError> for BootError {
    fn from(error: StorageError) -> Self {
        Self::Flash(error)
    }
}

/// What happened, for a bootloader to say.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// What the trailers ask for.
    Requested(SwapType),
    /// The secondary's image wasn't taken, and it's been erased so as not to be asked again.
    Rejected(ImageError),
    /// There's nothing good to go back to, so the primary's image stays.
    RevertImpossible(ImageError),
    Started {
        kind: SwapType,
        sectors: usize,
        seq: u32,
    },
    /// A swap that was under way when the power went.
    Resumed {
        kind: SwapType,
        sectors: usize,
        seq: u32,
        step: usize,
        steps: usize,
    },
    /// About to do this step, of this many.
    Step {
        step: usize,
        steps: usize,
    },
    Finished(SwapType),
}

/// Anything that wants to hear the events. A closure will do.
pub trait Observer {
    fn event(&mut self, event: Event);
}

impl<F: FnMut(Event)> Observer for F {
    fn event(&mut self, event: Event) {
        self(event)
    }
}

/// What boots.
#[derive(Clone, Copy, Debug)]
pub struct Config<'a> {
    /// The Ed25519 key images must be signed with.
    pub public_key: &'a [u8; 32],
    /// Refuse a secondary image older than the primary's, as `MCUBOOT_DOWNGRADE_PREVENTION`.
    pub downgrade_prevention: bool,
}

/// What `boot_go` found to run, not yet checked: that's for whoever loads it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Decision {
    pub header: Header,
    /// The swap this boot did, or finished, if any.
    pub swapped: Option<SwapType>,
}

const HEADER_MAGIC: [u8; 4] = *b"HSWP";
const ENTRY_MAGIC: [u8; 4] = *b"STEP";
const LOG_VERSION: u8 = 1;
const HEADER_LEN: usize = 32;
const ENTRY_LEN: usize = 16;
/// Room past the steps for entries cut short, one per loss of power.
const SPARE_ENTRIES: usize = 16;
const CHUNK: usize = 512;

/// The geometry the three partitions have between them, if they fit together.
pub fn geometry<P: Flash, S: Flash, X: Flash>(slots: &Slots<P, S, X>) -> Result<Geometry, BootError> {
    let primary = slots.primary.geometry();
    let secondary = slots.secondary.geometry();
    let scratch = slots.scratch.geometry();
    let sector = primary.erase_size;
    if primary.size != secondary.size
        || secondary.erase_size != sector
        || scratch.erase_size != sector
        || scratch.size < 3 * sector
        || !primary.size.is_multiple_of(sector)
        || primary.size < 2 * sector
        || [primary.write_size, secondary.write_size, scratch.write_size]
            .iter()
            .any(|write| !ENTRY_LEN.is_multiple_of(*write) || !trailer::MAX_ALIGN.is_multiple_of(*write))
    {
        return Err(BootError::Layout);
    }
    let geometry = Geometry {
        sector,
        slot_sectors: primary.size / sector,
    };
    if steps(geometry.slot_sectors - 1) + SPARE_ENTRIES > (sector - HEADER_LEN) / ENTRY_LEN {
        return Err(BootError::Layout);
    }
    Ok(geometry)
}

fn steps(sectors: usize) -> usize {
    3 * sectors + 2
}

/// Where a log is: the scratch partition's second sector, or its third.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LogSector {
    A = 1,
    B = 2,
}

impl LogSector {
    fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Log {
    sector: LogSector,
    seq: u32,
    kind: SwapType,
    sectors: usize,
    /// Steps done, from the first.
    done: usize,
    /// The next entry with nothing in it.
    next_entry: usize,
}

impl Log {
    fn complete(&self) -> bool {
        self.done >= steps(self.sectors)
    }
}

/// Whether a record's last four bytes are the CRC of the rest.
fn crc_ok(bytes: &[u8]) -> bool {
    let (body, crc) = bytes.split_at(bytes.len() - 4);
    crc32_ieee(body).to_le_bytes() == crc
}

fn header_bytes(seq: u32, kind: SwapType, sectors: usize) -> [u8; HEADER_LEN] {
    let mut out = [0xff; HEADER_LEN];
    out[0..4].copy_from_slice(&HEADER_MAGIC);
    out[4..8].copy_from_slice(&seq.to_le_bytes());
    out[8] = kind as u8;
    out[9] = LOG_VERSION;
    out[10..12].copy_from_slice(&(sectors as u16).to_le_bytes());
    let crc = crc32_ieee(&out[..HEADER_LEN - 4]);
    out[HEADER_LEN - 4..].copy_from_slice(&crc.to_le_bytes());
    out
}

fn entry_bytes(seq: u32, step: usize) -> [u8; ENTRY_LEN] {
    let mut out = [0; ENTRY_LEN];
    out[0..4].copy_from_slice(&ENTRY_MAGIC);
    out[4..8].copy_from_slice(&seq.to_le_bytes());
    out[8..12].copy_from_slice(&(step as u32).to_le_bytes());
    let crc = crc32_ieee(&out[..ENTRY_LEN - 4]);
    out[ENTRY_LEN - 4..].copy_from_slice(&crc.to_le_bytes());
    out
}

/// A log sector's header, if it has one that's whole and makes sense.
fn read_log_header<X: Flash>(scratch: &mut X, at: LogSector, geometry: &Geometry) -> Result<Option<Log>, BootError> {
    let mut bytes = [0; HEADER_LEN];
    scratch.read(at as usize * geometry.sector, &mut bytes)?;
    if bytes[0..4] != HEADER_MAGIC || !crc_ok(&bytes) || bytes[9] != LOG_VERSION {
        return Ok(None);
    }
    let sectors = u16::from_le_bytes([bytes[10], bytes[11]]) as usize;
    let kind = match SwapType::from_number(bytes[8]) {
        Some(kind @ (SwapType::Test | SwapType::Perm | SwapType::Revert)) => kind,
        _ => return Ok(None),
    };
    if sectors == 0 || sectors > geometry.slot_sectors - 1 {
        return Ok(None);
    }
    let seq = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    Ok(Some(Log {
        sector: at,
        seq,
        kind,
        sectors,
        done: 0,
        next_entry: 0,
    }))
}

/// Counts the steps a log says are done, and finds where its next entry goes.
fn read_entries<X: Flash>(scratch: &mut X, log: &mut Log, geometry: &Geometry) -> Result<(), BootError> {
    let base = log.sector as usize * geometry.sector + HEADER_LEN;
    let room = (geometry.sector - HEADER_LEN) / ENTRY_LEN;
    let mut bytes = [0; ENTRY_LEN];
    for index in 0..room {
        scratch.read(base + index * ENTRY_LEN, &mut bytes)?;
        if bytes == [0xff; ENTRY_LEN] {
            break;
        }
        log.next_entry = index + 1;
        let step = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let ours = bytes[0..4] == ENTRY_MAGIC && bytes[4..8] == log.seq.to_le_bytes() && crc_ok(&bytes);
        // Anything else is an entry cut short, which is passed over.
        if ours && step == log.done {
            log.done += 1;
        }
    }
    Ok(())
}

/// The latest log there is, with how far it got.
fn latest_log<X: Flash>(scratch: &mut X, geometry: &Geometry) -> Result<Option<Log>, BootError> {
    let a = read_log_header(scratch, LogSector::A, geometry)?;
    let b = read_log_header(scratch, LogSector::B, geometry)?;
    let mut latest = match (a, b) {
        (Some(a), Some(b)) => Some(if b.seq > a.seq { b } else { a }),
        (a, b) => a.or(b),
    };
    if let Some(log) = &mut latest {
        read_entries(scratch, log, geometry)?;
    }
    Ok(latest)
}

fn record<X: Flash>(scratch: &mut X, log: &mut Log, geometry: &Geometry, step: usize) -> Result<(), BootError> {
    let room = (geometry.sector - HEADER_LEN) / ENTRY_LEN;
    if log.next_entry >= room {
        return Err(BootError::Layout);
    }
    let at = log.sector as usize * geometry.sector + HEADER_LEN + log.next_entry * ENTRY_LEN;
    log.next_entry += 1;
    scratch.write(at, &entry_bytes(log.seq, step))?;
    log.done = step + 1;
    Ok(())
}

/// Copies `length` bytes between two flashes. What's erased needn't be written, as it's just been erased.
fn copy<A: Flash, B: Flash>(
    from: &mut A,
    from_at: usize,
    to: &mut B,
    to_at: usize,
    length: usize,
) -> Result<(), BootError> {
    let mut buffer = [0; CHUNK];
    let mut done = 0;
    while done < length {
        let piece = CHUNK.min(length - done);
        from.read(from_at + done, &mut buffer[..piece])?;
        if buffer[..piece].iter().any(|byte| *byte != 0xff) {
            to.write(to_at + done, &buffer[..piece])?;
        }
        done += piece;
    }
    Ok(())
}

fn do_step<P: Flash, S: Flash, X: Flash>(
    slots: &mut Slots<P, S, X>,
    geometry: &Geometry,
    log: &Log,
    step: usize,
) -> Result<(), BootError> {
    let size = geometry.sector;
    if step < 3 * log.sectors {
        let at = step / 3 * size;
        match step % 3 {
            0 => {
                slots.scratch.erase(0, size)?;
                copy(&mut slots.secondary, at, &mut slots.scratch, 0, size)
            }
            1 => {
                slots.secondary.erase(at, size)?;
                copy(&mut slots.primary, at, &mut slots.secondary, at, size)
            }
            _ => {
                slots.primary.erase(at, size)?;
                copy(&mut slots.scratch, 0, &mut slots.primary, at, size)
            }
        }
    } else if step == 3 * log.sectors {
        // The secondary asks for nothing any more.
        slots.secondary.erase(geometry.trailer_sector(), size)?;
        Ok(())
    } else {
        let primary = &mut slots.primary;
        primary.erase(geometry.trailer_sector(), size)?;
        trailer::write_magic(primary)?;
        if log.kind != SwapType::Test {
            trailer::write_image_ok(primary)?;
        }
        // Last, as it's what makes an image that's never confirmed go back.
        trailer::write_copy_done(primary)?;
        Ok(())
    }
}

fn run<P: Flash, S: Flash, X: Flash>(
    slots: &mut Slots<P, S, X>,
    geometry: &Geometry,
    log: &mut Log,
    observer: &mut impl Observer,
) -> Result<(), BootError> {
    let total = steps(log.sectors);
    while log.done < total {
        let step = log.done;
        observer.event(Event::Step { step, steps: total });
        do_step(slots, geometry, log, step)?;
        record(&mut slots.scratch, log, geometry, step)?;
    }
    observer.event(Event::Finished(log.kind));
    Ok(())
}

/// Takes an image out of the running, by its slot's trailer and first sector, as MCUboot erases a secondary
/// image that fails. The trailer first, so that a cut leaves no request behind.
fn reject_secondary<P: Flash, S: Flash, X: Flash>(
    slots: &mut Slots<P, S, X>,
    geometry: &Geometry,
) -> Result<(), BootError> {
    slots.secondary.erase(geometry.trailer_sector(), geometry.sector)?;
    slots.secondary.erase(0, geometry.sector)?;
    Ok(())
}

/// Whether the secondary's image may replace the primary's.
fn check_secondary<P: Flash, S: Flash, X: Flash>(
    slots: &mut Slots<P, S, X>,
    geometry: &Geometry,
    config: &Config,
    downgrade_check: bool,
) -> Result<Checked, ImageError> {
    let checked = image::validate(
        &mut slots.secondary,
        geometry.capacity(),
        config.public_key,
        Body::InSlot,
    )?;
    if downgrade_check
        && config.downgrade_prevention
        && let Ok(primary) = image::read_header(&mut slots.primary)
        && checked.header.version.release() < primary.version.release()
    {
        return Err(ImageError::Downgrade);
    }
    Ok(checked)
}

/// How much of the primary slot has to move for its image to be kept: all of it if there's something there
/// that can't be measured, and none if there's nothing.
fn primary_extent<P: Flash>(primary: &mut P, geometry: &Geometry) -> usize {
    match image::image_size(primary, geometry.capacity()) {
        Ok(size) => size,
        Err(ImageError::NoImage) => 0,
        Err(_) => geometry.capacity(),
    }
}

/// Everything a boot has to do with the slots, as MCUboot's `boot_go`: finishes a swap if one was cut short,
/// or starts one if a trailer asks and the image is good, and reads the header of what's to run.
pub fn boot_go<P: Flash, S: Flash, X: Flash>(
    slots: &mut Slots<P, S, X>,
    config: &Config,
    observer: &mut impl Observer,
) -> Result<Decision, BootError> {
    let geometry = geometry(slots)?;
    let latest = latest_log(&mut slots.scratch, &geometry)?;
    let mut swapped = None;
    if let Some(mut log) = latest.filter(|log| !log.complete()) {
        observer.event(Event::Resumed {
            kind: log.kind,
            sectors: log.sectors,
            seq: log.seq,
            step: log.done,
            steps: steps(log.sectors),
        });
        run(slots, &geometry, &mut log, observer)?;
        swapped = Some(log.kind);
    } else {
        let primary_state = trailer::read(&mut slots.primary)?;
        let secondary_state = trailer::read(&mut slots.secondary)?;
        let mut kind = trailer::swap_type(&primary_state, &secondary_state);
        observer.event(Event::Requested(kind));
        let mut secondary_size = 0;
        match kind {
            SwapType::Test | SwapType::Perm => match check_secondary(slots, &geometry, config, true) {
                Ok(checked) => secondary_size = checked.size,
                Err(error) => {
                    observer.event(Event::Rejected(error));
                    reject_secondary(slots, &geometry)?;
                    kind = SwapType::None;
                }
            },
            SwapType::Revert => match check_secondary(slots, &geometry, config, false) {
                Ok(checked) => secondary_size = checked.size,
                Err(error) => {
                    observer.event(Event::RevertImpossible(error));
                    kind = SwapType::None;
                }
            },
            SwapType::None => {}
        }
        if kind != SwapType::None {
            let extent = primary_extent(&mut slots.primary, &geometry).max(secondary_size);
            let sectors = extent.div_ceil(geometry.sector).clamp(1, geometry.slot_sectors - 1);
            let (sector, seq) = match latest {
                Some(log) => (log.sector.other(), log.seq.wrapping_add(1)),
                None => (LogSector::A, 1),
            };
            slots
                .scratch
                .erase(sector as usize * geometry.sector, geometry.sector)?;
            slots
                .scratch
                .write(sector as usize * geometry.sector, &header_bytes(seq, kind, sectors))?;
            observer.event(Event::Started { kind, sectors, seq });
            let mut log = Log {
                sector,
                seq,
                kind,
                sectors,
                done: 0,
                next_entry: 0,
            };
            run(slots, &geometry, &mut log, observer)?;
            swapped = Some(kind);
        }
    }
    let header = image::read_header(&mut slots.primary).map_err(BootError::NoImage)?;
    Ok(Decision { header, swapped })
}

/// What the next boot would do, from the trailers alone, as Zephyr's `mcuboot_swap_type`. A swap cut short
/// isn't seen, as nothing that runs after the bootloader could have cut one short.
pub fn next_swap_type<P: Flash, S: Flash>(primary: &mut P, secondary: &mut S) -> Result<SwapType, StorageError> {
    Ok(trailer::swap_type(&trailer::read(primary)?, &trailer::read(secondary)?))
}

/// The version of the image in a slot, if there's one there.
pub fn version<F: Flash>(slot: &mut F) -> Option<Version> {
    image::read_header(slot).ok().map(|header| header.version)
}

#[cfg(test)]
#[path = "swap_tests.rs"]
mod tests;
