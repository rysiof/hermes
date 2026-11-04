//! Firmware updates, as MCUboot and Zephyr's DFU subsystem do them. The logic is `hermes_dfu`'s; this is
//! it on the board's flash, by the devicetree's partitions `image-0`, `image-1` and `image-scratch`.
//!
//! - `bootloader` (`CONFIG_MCUBOOT`): what the bootloader image does at each boot.
//! - `mcuboot` (`CONFIG_BOOTLOADER_MCUBOOT`): an application's side of it, as Zephyr's `dfu/mcuboot.h`.
//! - `flash_img` (`CONFIG_IMG_MANAGER`): writing an image into the secondary slot as it arrives.
//! - `stream_flash` (`CONFIG_STREAM_FLASH`): writing any stream into flash as it arrives.
//!
//! See DESIGN.md §7.38.

pub use hermes_dfu::image::{Header, ImageError, Version};
pub use hermes_dfu::trailer::SwapType;

#[cfg(CONFIG_MCUBOOT)]
pub mod bootloader;
#[cfg(CONFIG_IMG_MANAGER)]
pub mod flash_img;
#[cfg(CONFIG_BOOTLOADER_MCUBOOT)]
pub mod mcuboot;
#[cfg(CONFIG_STREAM_FLASH)]
pub use hermes_dfu::stream_flash;

/// The primary slot: what runs.
pub const PRIMARY: &str = "image-0";
/// The secondary slot: what's to come, or what was.
pub const SECONDARY: &str = "image-1";
/// Where a swap goes through, and keeps its log.
pub const SCRATCH: &str = "image-scratch";
