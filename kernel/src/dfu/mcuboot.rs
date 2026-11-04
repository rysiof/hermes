//! An application's side of the bootloader, as Zephyr's `dfu/mcuboot.h`: what's in the slots, asking for the
//! secondary's image at the next boot, and confirming the running image, so that it isn't reverted.
//!
//! ```ignore
//! use hermes::dfu::mcuboot;
//! let running = mcuboot::read_bank_header(hermes::dfu::PRIMARY)?;   // the version that's running
//! if !mcuboot::is_img_confirmed()? && self_test_passes() {
//!     mcuboot::write_img_confirmed()?;                             // or the next boot goes back
//! }
//! mcuboot::request_upgrade(false)?;                                // test the secondary's next boot
//! ```

use super::{PRIMARY, SECONDARY};
use crate::flash_map::{self, FlashDevice, Partition};
use hermes_dfu::image::{self, Header, ImageError};
use hermes_dfu::mgmt::{self, Pair, SlotState};
use hermes_dfu::smp::Rc;
use hermes_dfu::swap;
use hermes_dfu::trailer::{self, SwapType};
use hermes_kcore::storage::{Flash, StorageError};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DfuError {
    /// A partition isn't there, or its flash failed.
    Flash(StorageError),
    /// There's no image there, or not one that adds up.
    Image(ImageError),
    /// The secondary's image isn't what its hash says.
    Corrupt,
    /// A trailer has something in it that only erasing would clear.
    BadState,
}

impl From<StorageError> for DfuError {
    fn from(error: StorageError) -> Self {
        Self::Flash(error)
    }
}

impl From<Rc> for DfuError {
    fn from(rc: Rc) -> Self {
        match rc {
            Rc::Corrupt => Self::Corrupt,
            Rc::BadState => Self::BadState,
            _ => Self::Flash(StorageError::Device),
        }
    }
}

/// The two slots, opened.
pub(crate) fn pair() -> Result<Pair<Partition<FlashDevice>, Partition<FlashDevice>>, DfuError> {
    Ok(Pair {
        primary: flash_map::open(PRIMARY)?,
        secondary: flash_map::open(SECONDARY)?,
    })
}

/// The header of the image in a slot, by its partition's name, as `boot_read_bank_header`.
pub fn read_bank_header(slot: &str) -> Result<Header, DfuError> {
    image::read_header(&mut flash_map::open(slot)?).map_err(DfuError::Image)
}

/// What the next boot will do, as `mcuboot_swap_type`.
pub fn swap_type() -> Result<SwapType, DfuError> {
    let mut pair = pair()?;
    Ok(swap::next_swap_type(&mut pair.primary, &mut pair.secondary)?)
}

/// Asks for the secondary's image at the next boot: once, to be confirmed or reverted, or for good with
/// `permanent`, as `boot_request_upgrade`. Its hash is checked first.
pub fn request_upgrade(permanent: bool) -> Result<(), DfuError> {
    Ok(mgmt::request_upgrade(&mut pair()?, permanent)?)
}

/// Whether the running image stays: it does unless a test put it there and it's not been confirmed.
pub fn is_img_confirmed() -> Result<bool, DfuError> {
    Ok(trailer::is_confirmed(&trailer::read(&mut flash_map::open(PRIMARY)?)?))
}

/// Says the running image is good, so that it stays, as `boot_write_img_confirmed`.
pub fn write_img_confirmed() -> Result<(), DfuError> {
    Ok(mgmt::confirm(&mut pair()?)?)
}

/// Erases a slot, as `boot_erase_img_bank`.
pub fn erase_img_bank(slot: &str) -> Result<(), DfuError> {
    let mut partition = flash_map::open(slot)?;
    let size = partition.geometry().size;
    Ok(partition.erase(0, size)?)
}

/// Both slots' images, as MCUmgr lists them.
pub fn images() -> Result<[Option<SlotState>; 2], DfuError> {
    Ok(mgmt::slot_states(&mut pair()?)?)
}
