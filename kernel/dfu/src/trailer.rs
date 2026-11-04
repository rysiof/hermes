//! The end of a slot, where MCUboot keeps what's to happen to the image in it, laid out as MCUboot's
//! `bootutil_public.c` has it with `BOOT_MAX_ALIGN` of 8:
//!
//! ```text
//! ... [ swap_size, 8 ][ swap_info, 8 ][ copy_done, 8 ][ image_ok, 8 ][ magic, 16 ]  <- end of the slot
//! ```
//!
//! A flag is set when its first byte is 1, unset when it's erased, and bad otherwise. The magic is the
//! sixteen bytes below, or erased. imgtool's `--pad` writes the magic, and `--confirm` the image's
//! `image_ok` too, so its images can be put in a slot as they are. Zephyr's `boot_request_upgrade` and
//! `boot_write_img_confirmed` write the same things, and so does `hermes::dfu::mcuboot`.
//!
//! MCUboot keeps the progress of a swap here too. Hermes keeps that in the scratch partition instead
//! (see `swap`), and keeps the slot's last sector for the trailer alone, so no image may reach it.

use hermes_kcore::storage::{Flash, StorageError};

/// imgtool's and MCUboot's, for an alignment of 8.
pub const MAGIC: [u8; 16] = [
    0x77, 0xc2, 0x95, 0xf3, 0x60, 0xd2, 0xef, 0x7f, 0x35, 0x52, 0x50, 0x0f, 0x2c, 0xb6, 0x79, 0x80,
];
pub const MAX_ALIGN: usize = 8;
/// From the end of the slot.
pub const MAGIC_FROM_END: usize = 16;
pub const IMAGE_OK_FROM_END: usize = MAGIC_FROM_END + MAX_ALIGN;
pub const COPY_DONE_FROM_END: usize = IMAGE_OK_FROM_END + MAX_ALIGN;
pub const SWAP_INFO_FROM_END: usize = COPY_DONE_FROM_END + MAX_ALIGN;
/// All of it.
pub const SIZE: usize = SWAP_INFO_FROM_END + MAX_ALIGN * 2;

const FLAG_SET: u8 = 1;
const ERASED: u8 = 0xff;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Magic {
    Good,
    Unset,
    Bad,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flag {
    Set,
    Unset,
    Bad,
}

impl Flag {
    fn from_byte(byte: u8) -> Self {
        match byte {
            FLAG_SET => Self::Set,
            ERASED => Self::Unset,
            _ => Self::Bad,
        }
    }
}

/// What a slot's trailer says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct State {
    pub magic: Magic,
    pub image_ok: Flag,
    pub copy_done: Flag,
}

/// What the bootloader will do at the next boot, as MCUboot's `BOOT_SWAP_TYPE_*`, with the same numbers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SwapType {
    None = 1,
    /// Run the secondary's image once, and go back unless it's confirmed.
    Test = 2,
    /// Run the secondary's image from now on.
    Perm = 3,
    /// Go back to the image before, as the one running wasn't confirmed.
    Revert = 4,
}

impl SwapType {
    pub fn from_number(number: u8) -> Option<Self> {
        match number {
            1 => Some(Self::None),
            2 => Some(Self::Test),
            3 => Some(Self::Perm),
            4 => Some(Self::Revert),
            _ => None,
        }
    }
}

fn check_slot<F: Flash>(slot: &F) -> Result<usize, StorageError> {
    let geometry = slot.geometry();
    if geometry.size < SIZE || !MAX_ALIGN.is_multiple_of(geometry.write_size) {
        return Err(StorageError::Unsupported);
    }
    Ok(geometry.size)
}

/// Reads a slot's trailer.
pub fn read<F: Flash>(slot: &mut F) -> Result<State, StorageError> {
    let size = check_slot(slot)?;
    let mut magic = [0; 16];
    slot.read(size - MAGIC_FROM_END, &mut magic)?;
    let mut flag = [0; 1];
    slot.read(size - IMAGE_OK_FROM_END, &mut flag)?;
    let image_ok = Flag::from_byte(flag[0]);
    slot.read(size - COPY_DONE_FROM_END, &mut flag)?;
    let copy_done = Flag::from_byte(flag[0]);
    let magic = if magic == MAGIC {
        Magic::Good
    } else if magic == [ERASED; 16] {
        Magic::Unset
    } else {
        Magic::Bad
    };
    Ok(State {
        magic,
        image_ok,
        copy_done,
    })
}

/// Sets the flag `from_end` bytes before the end, in one unit of the flash's writes, the rest of it erased.
fn write_flag<F: Flash>(slot: &mut F, from_end: usize) -> Result<(), StorageError> {
    let size = check_slot(slot)?;
    let mut unit = [ERASED; MAX_ALIGN];
    unit[0] = FLAG_SET;
    slot.write(size - from_end, &unit[..slot.geometry().write_size])
}

pub fn write_magic<F: Flash>(slot: &mut F) -> Result<(), StorageError> {
    let size = check_slot(slot)?;
    slot.write(size - MAGIC_FROM_END, &MAGIC)
}

pub fn write_image_ok<F: Flash>(slot: &mut F) -> Result<(), StorageError> {
    write_flag(slot, IMAGE_OK_FROM_END)
}

pub fn write_copy_done<F: Flash>(slot: &mut F) -> Result<(), StorageError> {
    write_flag(slot, COPY_DONE_FROM_END)
}

/// What MCUboot's `boot_swap_type` makes of the two trailers, in the order of its table: the secondary's
/// request first, then the primary's revert.
pub fn swap_type(primary: &State, secondary: &State) -> SwapType {
    if secondary.magic == Magic::Good {
        return match secondary.image_ok {
            Flag::Set => SwapType::Perm,
            // MCUboot's table has TEST for an unset flag; a bad one matches nothing, and is no swap.
            Flag::Unset => SwapType::Test,
            Flag::Bad => SwapType::None,
        };
    }
    if primary.magic == Magic::Good && primary.image_ok == Flag::Unset && primary.copy_done == Flag::Set {
        return SwapType::Revert;
    }
    SwapType::None
}

/// Whether the image in the primary slot is confirmed: it is unless a test swap put it there and nobody's
/// said it's good since. An image put there by hand, with nothing in its trailer, is.
pub fn is_confirmed(primary: &State) -> bool {
    primary.magic != Magic::Good || primary.image_ok == Flag::Set
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use hermes_kcore::storage::sim::SimFlash;
    use std::vec;

    const UNSET: State = State {
        magic: Magic::Unset,
        image_ok: Flag::Unset,
        copy_done: Flag::Unset,
    };

    #[test]
    fn mcuboot_s_table() {
        let good = |image_ok, copy_done| State {
            magic: Magic::Good,
            image_ok,
            copy_done,
        };
        assert_eq!(swap_type(&UNSET, &UNSET), SwapType::None);
        assert_eq!(swap_type(&UNSET, &good(Flag::Unset, Flag::Unset)), SwapType::Test);
        assert_eq!(swap_type(&UNSET, &good(Flag::Set, Flag::Unset)), SwapType::Perm);
        assert_eq!(swap_type(&good(Flag::Unset, Flag::Set), &UNSET), SwapType::Revert);
        assert_eq!(swap_type(&good(Flag::Set, Flag::Set), &UNSET), SwapType::None);
        assert_eq!(swap_type(&good(Flag::Unset, Flag::Unset), &UNSET), SwapType::None);
        // A request in the secondary comes first.
        assert_eq!(
            swap_type(&good(Flag::Unset, Flag::Set), &good(Flag::Unset, Flag::Unset)),
            SwapType::Test
        );
        let bad_magic = State {
            magic: Magic::Bad,
            ..good(Flag::Unset, Flag::Unset)
        };
        assert_eq!(swap_type(&UNSET, &bad_magic), SwapType::None);
        assert!(is_confirmed(&UNSET));
        assert!(!is_confirmed(&good(Flag::Unset, Flag::Set)));
        assert!(is_confirmed(&good(Flag::Set, Flag::Set)));
    }

    #[test]
    fn written_where_imgtool_puts_them() {
        for write_size in [1, 4, 8] {
            let mut slot = SimFlash::new(vec![0; 4096], 1024, write_size);
            assert_eq!(read(&mut slot).unwrap(), UNSET);
            write_magic(&mut slot).unwrap();
            write_image_ok(&mut slot).unwrap();
            let mut end = [0; 32];
            slot.read(4096 - 32, &mut end).unwrap();
            assert_eq!(end[16..], MAGIC);
            assert_eq!(end[8], 1);
            assert!(end[..8].iter().chain(&end[9..16]).all(|byte| *byte == 0xff));
            write_copy_done(&mut slot).unwrap();
            assert_eq!(
                read(&mut slot).unwrap(),
                State {
                    magic: Magic::Good,
                    image_ok: Flag::Set,
                    copy_done: Flag::Set
                }
            );
            let mut byte = [0];
            slot.read(4096 - 32, &mut byte).unwrap();
            assert_eq!(byte[0], 1);
        }
    }

    #[test]
    fn half_a_magic_is_bad() {
        let mut slot = SimFlash::new(vec![0; 4096], 1024, 4);
        slot.write(4096 - 8, &MAGIC[8..]).unwrap();
        assert_eq!(read(&mut slot).unwrap().magic, Magic::Bad);
        slot.write(4096 - IMAGE_OK_FROM_END, &[2, 0xff, 0xff, 0xff]).unwrap();
        assert_eq!(read(&mut slot).unwrap().image_ok, Flag::Bad);
    }
}
