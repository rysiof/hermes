//! Named partitions of flash, from the devicetree's `fixed-partitions`, as in Zephyr's `flash_map`.
//! Optional: `CONFIG_FLASH_MAP`.
//!
//! ```ignore
//! let mut part = hermes::flash_map::open("storage_partition")?;   // or by its `label`
//! part.write(0, b"only in here")?;                                // a Flash, of its own size
//! ```
//!
//! Each operation takes the device's lock, as a chip in the middle of a program or an erase doesn't
//! read as memory, so partitions of one device can be used by different threads.

#[cfg(CONFIG_MULTITHREADING)]
use crate::sync::Mutex;
#[cfg(CONFIG_MULTITHREADING)]
use crate::time::Timeout;
use hermes_dt::flash_map::PARTITIONS;
pub use hermes_kcore::storage::partition::Partition;
use hermes_kcore::storage::{Flash, FlashGeometry, StorageError};

/// What the devicetree says about a partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartitionInfo {
    /// Its node label.
    pub node_label: &'static str,
    /// Its `label`, or else its node label.
    pub name: &'static str,
    pub start: usize,
    pub size: usize,
    pub read_only: bool,
}

/// Every partition the devicetree has.
pub fn all() -> impl Iterator<Item = PartitionInfo> {
    PARTITIONS.iter().map(|row| PartitionInfo {
        node_label: row.0,
        name: row.1,
        start: row.3,
        size: row.4,
        read_only: row.5,
    })
}

/// A partition, by its node label or its name.
pub fn find(name: &str) -> Option<PartitionInfo> {
    all().find(|info| info.node_label == name || info.name == name)
}

/// A flash device that partitions are on.
pub enum FlashDevice {
    #[cfg(CONFIG_STORAGE_CFI_FLASH)]
    Cfi(hermes_drivers::storage::cfi_flash::CfiFlash),
    #[cfg(CONFIG_FLASH_SIMULATOR)]
    Sim(sim::SimDevice),
}

#[cfg(CONFIG_MULTITHREADING)]
static LOCK: Mutex = Mutex::new();

/// Set once a fatal error is being dealt with, by what writes a core dump to flash: whoever held the
/// lock then was stopped by the error and won't let go, and nothing else runs any more to need it.
#[cfg(all(CONFIG_MULTITHREADING, CONFIG_DEBUG_COREDUMP_BACKEND_FLASH_PARTITION))]
static FATAL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// From now on, flash is used without its lock. Only for the end of the image.
#[cfg(CONFIG_DEBUG_COREDUMP_BACKEND_FLASH_PARTITION)]
pub(crate) fn enter_fatal() {
    #[cfg(CONFIG_MULTITHREADING)]
    FATAL.store(true, core::sync::atomic::Ordering::SeqCst);
}

fn locked<R>(body: impl FnOnce() -> R) -> R {
    #[cfg(all(CONFIG_MULTITHREADING, CONFIG_DEBUG_COREDUMP_BACKEND_FLASH_PARTITION))]
    if FATAL.load(core::sync::atomic::Ordering::SeqCst) {
        return body();
    }
    #[cfg(CONFIG_MULTITHREADING)]
    LOCK.lock(Timeout::Forever).expect("waiting forever can't fail");
    let result = body();
    #[cfg(CONFIG_MULTITHREADING)]
    LOCK.unlock().expect("this thread just took the lock");
    result
}

impl Flash for FlashDevice {
    fn geometry(&self) -> FlashGeometry {
        match self {
            #[cfg(CONFIG_STORAGE_CFI_FLASH)]
            Self::Cfi(flash) => flash.geometry(),
            #[cfg(CONFIG_FLASH_SIMULATOR)]
            Self::Sim(flash) => flash.geometry(),
            #[cfg(not(any(CONFIG_STORAGE_CFI_FLASH, CONFIG_FLASH_SIMULATOR)))]
            _ => unreachable!("no flash device exists to be asked"),
        }
    }

    fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
        match self {
            #[cfg(CONFIG_STORAGE_CFI_FLASH)]
            Self::Cfi(flash) => locked(|| flash.read(offset, buffer)),
            #[cfg(CONFIG_FLASH_SIMULATOR)]
            Self::Sim(flash) => locked(|| flash.read(offset, buffer)),
            #[cfg(not(any(CONFIG_STORAGE_CFI_FLASH, CONFIG_FLASH_SIMULATOR)))]
            _ => {
                let _ = (offset, buffer);
                locked(|| Err(StorageError::NoDevice))
            }
        }
    }

    fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        match self {
            #[cfg(CONFIG_STORAGE_CFI_FLASH)]
            Self::Cfi(flash) => locked(|| flash.write(offset, data)),
            #[cfg(CONFIG_FLASH_SIMULATOR)]
            Self::Sim(flash) => locked(|| flash.write(offset, data)),
            #[cfg(not(any(CONFIG_STORAGE_CFI_FLASH, CONFIG_FLASH_SIMULATOR)))]
            _ => {
                let _ = (offset, data);
                Err(StorageError::NoDevice)
            }
        }
    }

    fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
        match self {
            #[cfg(CONFIG_STORAGE_CFI_FLASH)]
            Self::Cfi(flash) => locked(|| flash.erase(offset, length)),
            #[cfg(CONFIG_FLASH_SIMULATOR)]
            Self::Sim(flash) => locked(|| flash.erase(offset, length)),
            #[cfg(not(any(CONFIG_STORAGE_CFI_FLASH, CONFIG_FLASH_SIMULATOR)))]
            _ => {
                let _ = (offset, length);
                Err(StorageError::NoDevice)
            }
        }
    }
}

/// Gets a partition ready for use, by its node label or its name. Nothing of what's in it is looked at.
// With no flash device in the image there's nothing to match, and the last line can't be reached.
#[cfg_attr(not(any(CONFIG_STORAGE_CFI_FLASH, CONFIG_FLASH_SIMULATOR)), allow(unreachable_code))]
pub fn open(name: &str) -> Result<Partition<FlashDevice>, StorageError> {
    let row = PARTITIONS
        .iter()
        .find(|row| row.0 == name || row.1 == name)
        .ok_or(StorageError::NoDevice)?;
    let device = match row.2 {
        #[cfg(CONFIG_STORAGE_CFI_FLASH)]
        "cfi-flash" => FlashDevice::Cfi(locked(hermes_drivers::storage::cfi_flash::CfiFlash::probe)?),
        #[cfg(CONFIG_FLASH_SIMULATOR)]
        "hermes,sim-flash" => FlashDevice::Sim(sim::SimDevice),
        _ => return Err(StorageError::Unsupported),
    };
    Partition::new(device, row.3, row.4, row.5)
}

/// Flash in RAM, as the devicetree's `hermes,sim-flash` says, in a static or in retained RAM.
///
/// A byte is kept with its bits flipped, so that memory that's zero, which is what a static starts as
/// and what a cold boot leaves in retained RAM, is flash that's been erased.
#[cfg(CONFIG_FLASH_SIMULATOR)]
pub mod sim {
    use crate::lock::{KCell, KernelGuard};
    use hermes_dt::labels::sim_flash as node;
    use hermes_kcore::storage::{Flash, FlashGeometry, StorageError, check_range};

    const SIZE: usize = node::REG_SIZE;
    const ERASE_SIZE: usize = node::ERASE_BLOCK_SIZE as usize;
    const WRITE_SIZE: usize = node::WRITE_BLOCK_SIZE as usize;
    const IN_STATIC: usize = if node::RETAINED { 0 } else { SIZE };
    const _: () = assert!(
        !node::RETAINED || SIZE < hermes_config::RETAINED_RAM_SIZE as usize,
        "CONFIG_RETAINED_RAM_SIZE has to have room for the simulated flash"
    );
    const _: () = assert!(
        !node::RETAINED || cfg!(CONFIG_RETAINED_MEM),
        "flash in retained RAM needs CONFIG_RETAINED_MEM"
    );

    static MEMORY: KCell<[u8; IN_STATIC]> = KCell::new([0; IN_STATIC]);

    /// How much is moved with interrupts masked at a time.
    const STEP: usize = 64;

    fn stored_read(offset: usize, out: &mut [u8]) {
        if node::RETAINED {
            #[cfg(CONFIG_RETAINED_MEM)]
            crate::boot::retained_mem::read(offset, out).expect("checked as fitting at build time");
        } else {
            let mut guard = KernelGuard::lock();
            out.copy_from_slice(&MEMORY.get(&mut guard.token)[offset..offset + out.len()]);
        }
    }

    fn stored_write(offset: usize, bytes: &[u8]) {
        if node::RETAINED {
            #[cfg(CONFIG_RETAINED_MEM)]
            crate::boot::retained_mem::write(offset, bytes).expect("checked as fitting at build time");
        } else {
            let mut guard = KernelGuard::lock();
            MEMORY.get(&mut guard.token)[offset..offset + bytes.len()].copy_from_slice(bytes);
        }
    }

    /// The simulated flash. It's all in the one place, so as many of these as you like are the same one.
    pub struct SimDevice;

    impl Flash for SimDevice {
        fn geometry(&self) -> FlashGeometry {
            FlashGeometry {
                size: SIZE,
                erase_size: ERASE_SIZE,
                write_size: WRITE_SIZE,
            }
        }

        fn read(&mut self, offset: usize, buffer: &mut [u8]) -> Result<(), StorageError> {
            check_range(offset, buffer.len(), SIZE)?;
            for (index, piece) in buffer.chunks_mut(STEP).enumerate() {
                stored_read(offset + index * STEP, piece);
                piece.iter_mut().for_each(|byte| *byte = !*byte);
            }
            Ok(())
        }

        fn write(&mut self, offset: usize, data: &[u8]) -> Result<(), StorageError> {
            check_range(offset, data.len(), SIZE)?;
            if !offset.is_multiple_of(WRITE_SIZE) || !data.len().is_multiple_of(WRITE_SIZE) {
                return Err(StorageError::Misaligned);
            }
            let mut old = [0; STEP];
            let mut flipped = [0; STEP];
            for (index, piece) in data.chunks(STEP).enumerate() {
                let at = offset + index * STEP;
                stored_read(at, &mut old[..piece.len()]);
                for ((new, was), out) in piece.iter().zip(&old).zip(&mut flipped) {
                    // What's stored is flipped, so a one there is a zero in the flash, which stays zero.
                    if new & was != 0 {
                        return Err(StorageError::NotErased);
                    }
                    *out = !*new;
                }
                stored_write(at, &flipped[..piece.len()]);
            }
            Ok(())
        }

        fn erase(&mut self, offset: usize, length: usize) -> Result<(), StorageError> {
            check_range(offset, length, SIZE)?;
            if !offset.is_multiple_of(ERASE_SIZE) || !length.is_multiple_of(ERASE_SIZE) {
                return Err(StorageError::Misaligned);
            }
            let zeroes = [0; STEP];
            let mut at = offset;
            while at < offset + length {
                let step = STEP.min(offset + length - at);
                stored_write(at, &zeroes[..step]);
                at += step;
            }
            Ok(())
        }
    }
}
