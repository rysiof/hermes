//! Writing an image into the secondary slot as it arrives, as Zephyr's `flash_img`: in pieces of any size,
//! erasing each sector just before it's written, with its hash checked once it's all there.
//!
//! ```ignore
//! let mut img = hermes::dfu::flash_img::FlashImg::init()?;
//! img.buffered_write(&piece, false)?;   // as often as there's more
//! img.buffered_write(&[], true)?;       // the end: flushed, and the image's hash checked
//! hermes::dfu::mcuboot::request_upgrade(false)?;
//! ```

use super::SECONDARY;
use crate::flash_map::{self, FlashDevice, Partition};
use hermes_dfu::image::{self, Checked, ImageError};
use hermes_dfu::mgmt;
use hermes_dfu::stream_flash::StreamFlash;
use hermes_kcore::storage::{Flash, StorageError};

const BUFFER: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FlashImgError {
    Flash(StorageError),
    /// What arrived isn't an image whose hash is right.
    Image(ImageError),
}

impl From<StorageError> for FlashImgError {
    fn from(error: StorageError) -> Self {
        Self::Flash(error)
    }
}

/// An image on its way into the secondary slot.
pub struct FlashImg {
    slot: Partition<FlashDevice>,
    stream: StreamFlash<BUFFER>,
}

impl FlashImg {
    /// Starts writing at the beginning of the secondary slot, having erased its trailer, so that nothing
    /// asks for what's there until it's all arrived.
    pub fn init() -> Result<Self, FlashImgError> {
        let mut slot = flash_map::open(SECONDARY)?;
        let geometry = slot.geometry();
        slot.erase(geometry.size - geometry.erase_size, geometry.erase_size)?;
        let stream = StreamFlash::new(&slot, mgmt::capacity(&slot))?;
        Ok(Self { slot, stream })
    }

    /// Bytes taken so far.
    pub fn bytes_written(&self) -> usize {
        self.stream.written()
    }

    /// Takes more of the image; with `flush`, it's the end, and the image is checked.
    pub fn buffered_write(&mut self, data: &[u8], flush: bool) -> Result<Option<Checked>, FlashImgError> {
        self.stream.write(&mut self.slot, data)?;
        if !flush {
            return Ok(None);
        }
        self.stream.flush(&mut self.slot)?;
        let capacity = mgmt::capacity(&self.slot);
        image::check_hash(&mut self.slot, capacity)
            .map(Some)
            .map_err(FlashImgError::Image)
    }
}
