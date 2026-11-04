//! What the bootloader does, as MCUboot's `boot_go` and then its RAM loading: finishes a swap that was cut
//! short or starts one the trailers ask for, copies the primary's image into RAM where it was linked, checks
//! its hash and signature there, so that what's checked is what runs, and starts it.
//!
//! ```ignore
//! let failure = hermes::dfu::bootloader::boot(&mut |event| println!("{event:?}"));
//! println!("nothing to boot: {failure:?}");      // boot only returns if there's nothing it may run
//! ```
//!
//! The image has to be for RAM (`IMAGE_F_RAM_LOAD`), entered where it's loaded, and inside the devicetree's
//! `mcuboot_load`, which the bootloader's overlay enables, and which has to be clear of its own RAM.

use super::{PRIMARY, SCRATCH, SECONDARY};
use crate::flash_map::{self, FlashDevice, Partition};
use hermes_crypto::module_sig::public_key_from_hex;
use hermes_dfu::image::{self, Body, Checked, Header, ImageError};
use hermes_dfu::swap::{self, BootError, Config, Decision, Observer, Slots};
use hermes_kcore::storage::{Flash, StorageError};

/// `CONFIG_BOOT_SIGNATURE_PUBLIC_KEY`, checked when this is compiled.
pub const PUBLIC_KEY: [u8; 32] = public_key_from_hex(hermes_config::BOOT_SIGNATURE_PUBLIC_KEY);

/// Why nothing was started.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Failure {
    /// A partition isn't there, or its flash isn't.
    Partition(StorageError),
    /// The swap couldn't be done, or there's no image in the primary slot.
    Boot(BootError),
    /// The primary's image isn't one to run.
    Image(ImageError),
    /// It would be loaded over this image, or outside RAM.
    LoadAddress(u32, u32),
}

/// What happened, from the swap and then the loading.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Swap(swap::Event),
    /// Loaded and checked, and about to start.
    Booting {
        header: Header,
        hash: [u8; 32],
    },
}

type BootSlots = Slots<Partition<FlashDevice>, Partition<FlashDevice>, Partition<FlashDevice>>;

fn open() -> Result<BootSlots, Failure> {
    Ok(Slots {
        primary: flash_map::open(PRIMARY).map_err(Failure::Partition)?,
        secondary: flash_map::open(SECONDARY).map_err(Failure::Partition)?,
        scratch: flash_map::open(SCRATCH).map_err(Failure::Partition)?,
    })
}

use hermes_dt::chosen::sram as own;
use hermes_dt::labels::mcuboot_load as load_region;

const _: () = assert!(
    load_region::OKAY
        && (load_region::REG_ADDR + load_region::REG_SIZE <= own::REG_ADDR
            || load_region::REG_ADDR >= own::REG_ADDR + own::REG_SIZE),
    "the bootloader needs mcuboot_load enabled, and clear of its own RAM"
);

/// Where an image may go: inside `mcuboot_load`.
fn load_region_ok(header: &Header) -> bool {
    let start = header.load_addr as usize;
    let Some(end) = start.checked_add(header.img_size as usize) else {
        return false;
    };
    let inside = start >= load_region::REG_ADDR && end <= load_region::REG_ADDR + load_region::REG_SIZE;
    inside && header.flags & image::flags::RAM_LOAD != 0
}

/// Copies the primary's image to where it's to run, and checks it there.
fn load(slots: &mut BootSlots, decision: &Decision) -> Result<Checked, Failure> {
    let header = decision.header;
    if !load_region_ok(&header) {
        return Err(Failure::LoadAddress(header.load_addr, header.img_size));
    }
    let capacity = swap::geometry(slots).map_err(Failure::Boot)?.capacity();
    // SAFETY: inside RAM, and clear of everything this image uses, as just checked; nothing else runs.
    let destination =
        unsafe { core::slice::from_raw_parts_mut(header.load_addr as usize as *mut u8, header.img_size as usize) };
    slots
        .primary
        .read(header.body_offset(), destination)
        .map_err(|error| Failure::Boot(BootError::Flash(error)))?;
    image::validate(&mut slots.primary, capacity, &PUBLIC_KEY, Body::Loaded(destination)).map_err(Failure::Image)
}

/// Everything the bootloader does at a boot. Starts the image, or returns why it can't.
pub fn boot(observer: &mut impl FnMut(Event)) -> Failure {
    let mut slots = match open() {
        Ok(slots) => slots,
        Err(failure) => return failure,
    };
    let config = Config {
        public_key: &PUBLIC_KEY,
        downgrade_prevention: cfg!(CONFIG_MCUBOOT_DOWNGRADE_PREVENTION),
    };
    struct Forward<'a, F: FnMut(Event)>(&'a mut F);
    impl<F: FnMut(Event)> Observer for Forward<'_, F> {
        fn event(&mut self, event: swap::Event) {
            (self.0)(Event::Swap(event))
        }
    }
    let decision = match swap::boot_go(&mut slots, &config, &mut Forward(observer)) {
        Ok(decision) => decision,
        Err(error) => return Failure::Boot(error),
    };
    match load(&mut slots, &decision) {
        Ok(checked) => {
            observer(Event::Booting {
                header: checked.header,
                hash: checked.hash,
            });
            // SAFETY: a whole image, signed by the key, is where it was linked to run, and starts at its first byte.
            unsafe { crate::boot::chain_load(checked.header.load_addr as usize) }
        }
        Err(failure) => failure,
    }
}
