//! DFU, `USBD_DFU`: USB's Device Firmware Upgrade class, as Zephyr's `usbd_dfu`, with its flash backend,
//! `USBD_DFU_FLASH`: the secondary slot, `image-1`, written as Zephyr's `flash_img` writes it, erased a
//! sector at a time as the blocks come and the image's hash checked when they've all come. Asking the
//! bootloader for it is the application's, as in Zephyr, once [`wait_downloaded`] says it's there:
//!
//! ```ignore
//! hermes::usbd::dfu::start_in_dfu_mode();
//! hermes::usbd::enable(identity, hermes::usbd::Speed::High)?;
//! if let Some(image) = hermes::usbd::dfu::wait_downloaded(60_000) {
//!     hermes::dfu::mcuboot::request_upgrade(false)?;
//! }
//! ```
//!
//! The device starts in DFU's run-time mode, where DFU_DETACH and a bus reset after it start the DFU mode,
//! or with [`start_in_dfu_mode`] in the DFU mode, as a bootloader's would. The primary slot, Zephyr's
//! `USBD_DFU_FLASH_SLOT0`, isn't offered: it's what's running, and MCUboot swaps the slots rather than have
//! the running image overwritten.

use super::{lock, wait_until};
use hermes_dfu::image::Checked;
use hermes_kcore::usbd::dfu::{Config, Dfu, Images, Status};
pub use hermes_kcore::usbd::dfu::{Counts, State};

#[cfg(CONFIG_USBD_DFU_FLASH_SLOT1)]
use crate::dfu::flash_img::{FlashImg, FlashImgError};
#[cfg(CONFIG_USBD_DFU_FLASH_SLOT1)]
use hermes_kcore::storage::Flash;

const CONFIG: Config = Config {
    transfer_size: hermes_config::USBD_DFU_TRANSFER_SIZE as u16,
    can_upload: cfg!(CONFIG_USBD_DFU_ENABLE_UPLOAD),
    manifestation_tolerant: cfg!(CONFIG_USBD_DFU_MANIFESTATION_TOLERANT),
    poll_timeout_ms: hermes_config::USBD_DFU_POLLTIMEOUT,
    detach_timeout_ms: 1000,
};

/// The images there are: the secondary slot, with `USBD_DFU_FLASH_SLOT1`.
pub(crate) struct FlashImages {
    #[cfg(CONFIG_USBD_DFU_FLASH_SLOT1)]
    writing: Option<FlashImg>,
    checked: Option<Checked>,
}

pub(crate) type Class = Dfu<FlashImages>;

pub(crate) const fn new() -> Class {
    Dfu::new(
        FlashImages {
            #[cfg(CONFIG_USBD_DFU_FLASH_SLOT1)]
            writing: None,
            checked: None,
        },
        CONFIG,
        false,
    )
}

#[cfg(CONFIG_USBD_DFU_FLASH_SLOT1)]
fn status(error: FlashImgError) -> Status {
    match error {
        FlashImgError::Flash(_) => Status::Write,
        FlashImgError::Image(_) => Status::Verify,
    }
}

#[cfg(CONFIG_USBD_DFU_FLASH_SLOT1)]
impl Images for FlashImages {
    fn count(&self) -> usize {
        1
    }

    fn name(&self, _image: usize) -> &str {
        "slot1_image"
    }

    fn begin(&mut self, _image: usize) -> Result<(), Status> {
        self.checked = None;
        self.writing = Some(FlashImg::init().map_err(|_| Status::Erase)?);
        Ok(())
    }

    fn write(&mut self, _image: usize, _offset: usize, data: &[u8]) -> Result<(), Status> {
        let writing = self.writing.as_mut().ok_or(Status::NotDone)?;
        writing.buffered_write(data, false).map(|_| ()).map_err(status)
    }

    fn finish(&mut self, _image: usize) -> Result<(), Status> {
        let mut writing = self.writing.take().ok_or(Status::NotDone)?;
        match writing.buffered_write(&[], true).map_err(status)? {
            Some(checked) => {
                self.checked = Some(checked);
                Ok(())
            }
            None => Err(Status::Verify),
        }
    }

    fn read(&mut self, _image: usize, offset: usize, out: &mut [u8]) -> Result<usize, Status> {
        let mut slot = crate::flash_map::open(crate::dfu::SECONDARY).map_err(|_| Status::Target)?;
        let size = slot.geometry().size;
        let length = size.saturating_sub(offset).min(out.len());
        slot.read(offset, &mut out[..length]).map_err(|_| Status::Unknown)?;
        Ok(length)
    }
}

#[cfg(not(CONFIG_USBD_DFU_FLASH_SLOT1))]
impl Images for FlashImages {
    fn count(&self) -> usize {
        0
    }
    fn name(&self, _image: usize) -> &str {
        ""
    }
    fn begin(&mut self, _image: usize) -> Result<(), Status> {
        Err(Status::Target)
    }
    fn write(&mut self, _image: usize, _offset: usize, _data: &[u8]) -> Result<(), Status> {
        Err(Status::Target)
    }
    fn finish(&mut self, _image: usize) -> Result<(), Status> {
        Err(Status::Target)
    }
    fn read(&mut self, _image: usize, _offset: usize, _out: &mut [u8]) -> Result<usize, Status> {
        Err(Status::Target)
    }
}

/// The device starts in the DFU mode rather than the run-time mode: before [`super::enable`].
pub fn start_in_dfu_mode() {
    lock().functions.dfu.set_dfu_mode();
}

pub fn state() -> State {
    lock().functions.dfu.state()
}

pub fn is_dfu_mode() -> bool {
    lock().functions.dfu.is_dfu_mode()
}

pub fn counts() -> Counts {
    lock().functions.dfu.counts()
}

/// Waits up to `millis` for a download to have finished, its image checked, and says what it was.
pub fn wait_downloaded(millis: u64) -> Option<Checked> {
    let mut found = None;
    wait_until(millis, |stack| {
        found = stack.functions.dfu.images().checked;
        found.is_some()
    });
    found
}
