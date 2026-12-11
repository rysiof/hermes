//! Firmware updates, as MCUboot and MCUmgr do them: the image format and its signature, the slots' trailers,
//! swapping two images through a scratch sector so that losing power anywhere can be recovered from, writing an
//! image as it arrives, and the SMP protocol and its handlers for images and resets.
//!
//! None of it sees Kconfig or hardware, so all of it runs on the host: the bootloader in `boot/mcuboot`, the
//! kernel's `hermes::dfu` and `hermes::mcumgr`, and `tools/image_sign` are each a little glue over this. See
//! DESIGN.md §7.38.
#![no_std]
#![forbid(unsafe_code)]

pub mod cbor;
pub mod groups;
pub mod image;
pub mod mgmt;
pub mod smp;
pub mod stream_flash;
pub mod swap;
pub mod trailer;
