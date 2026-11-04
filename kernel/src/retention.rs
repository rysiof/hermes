//! Retention areas from the devicetree, as Zephyr's `subsys/retention` has them, in the application's
//! share of retained RAM. Optional: `CONFIG_RETENTION`, and `CONFIG_RETENTION_BOOT_MODE` for
//! [`boot_mode`].
//!
//! ```ignore
//! // retainedmem { compatible = "zephyr,retained-ram"; #address-cells = <1>; #size-cells = <1>;
//! //     state: retention@40 { compatible = "zephyr,retention"; reg = <0x40 0x20>;
//! //                           prefix = [08 04]; checksum = <4>; }; };
//! let state = hermes::retention::get("state").unwrap();
//! if state.is_valid() == Ok(true) { state.read(0, &mut buffer)?; }   // what the last boot left
//! state.write(0, b"for the next boot")?;
//! ```
//!
//! Everything about the layout is in `hermes_kcore::retention`. Offsets are in the application's share
//! of retained RAM, which `boot::retained_mem` reaches, and which flash simulated in retained RAM uses
//! from its start: areas go after that.

use crate::boot::retained_mem;
pub use hermes_kcore::retention::RetentionError;
use hermes_kcore::retention::{Area, Retained};

/// The application's share of retained RAM, as the retention layout reads and writes it.
struct Memory;

impl Retained for Memory {
    fn size(&self) -> usize {
        retained_mem::capacity()
    }

    fn read(&mut self, offset: usize, out: &mut [u8]) {
        retained_mem::read(offset, out).expect("areas are checked as fitting when they're found");
    }

    fn write(&mut self, offset: usize, bytes: &[u8]) {
        retained_mem::write(offset, bytes).expect("areas are checked as fitting when they're found");
    }
}

/// A retention area, a `zephyr,retention` node.
#[derive(Clone, Copy, Debug)]
pub struct Retention {
    area: Area,
}

impl Retention {
    /// How many bytes of data it holds. Zephyr's `retention_size`.
    pub fn size(&self) -> usize {
        self.area.data_size()
    }

    /// Whether its prefix is there and its checksum matches. Zephyr's `retention_is_valid`.
    pub fn is_valid(&self) -> Result<bool, RetentionError> {
        self.area.is_valid(&mut Memory)
    }

    /// Zephyr's `retention_read`.
    pub fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), RetentionError> {
        self.area.read(&mut Memory, offset, out)
    }

    /// Writes data, and then the prefix and checksum that make it valid. Zephyr's `retention_write`.
    pub fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), RetentionError> {
        self.area.write(&mut Memory, offset, bytes)
    }

    /// Zeroes all of it. Zephyr's `retention_clear`.
    pub fn clear(&self) {
        self.area.clear(&mut Memory)
    }
}

/// Makes the area a node describes, with its prefix as bytes.
macro_rules! area_of {
    ($node:path) => {{
        use $node as node;
        const LENGTH: usize = node::PREFIX.len();
        const PREFIX: [u8; LENGTH] = {
            let mut bytes = [0; LENGTH];
            let mut index = 0;
            while index < LENGTH {
                bytes[index] = node::PREFIX[index] as u8;
                index += 1;
            }
            bytes
        };
        const AREA: Option<Area> = Area::new(node::REG_ADDR, node::REG_SIZE, &PREFIX, node::CHECKSUM as usize);
        const _: () = assert!(AREA.is_some(), "a retention area with no room for data");
        AREA
    }};
}

fn fits(area: Area) -> Option<Retention> {
    (area.offset + area.size <= retained_mem::capacity()).then_some(Retention { area })
}

/// The area with this node label, or `None` if there's none, or it doesn't fit in retained RAM as
/// `CONFIG_RETAINED_RAM_SIZE` has it.
pub fn get(label: &str) -> Option<Retention> {
    macro_rules! check {
        ($node:ident) => {
            if hermes_dt::nodes::$node::LABELS.contains(&label) {
                return area_of!(hermes_dt::nodes::$node).and_then(fits);
            }
        };
    }
    hermes_dt::dt_foreach_okay_zephyr_retention!(check);
    None
}

/// The boot mode, kept in the area the devicetree's `zephyr,boot-mode` chooses, as Zephyr's
/// `subsys/retention/bootmode.c` keeps it: the first byte of its data. A bootloader or an application
/// sets it before a warm reset, and the next boot looks.
#[cfg(CONFIG_RETENTION_BOOT_MODE)]
pub mod boot_mode {
    use super::*;
    pub use hermes_kcore::retention::boot_mode::{BOOTLOADER, NORMAL};

    fn area() -> Result<Area, RetentionError> {
        area_of!(hermes_dt::chosen::zephyr_boot_mode)
            .and_then(fits)
            .map(|retention| retention.area)
            .ok_or(RetentionError::OutOfRange)
    }

    /// Whether the boot mode is `mode`. Zephyr's `bootmode_check`.
    pub fn check(mode: u8) -> Result<bool, RetentionError> {
        Ok(hermes_kcore::retention::boot_mode_is(&area()?, &mut Memory, mode))
    }

    /// Zephyr's `bootmode_set`.
    pub fn set(mode: u8) -> Result<(), RetentionError> {
        area()?.write(&mut Memory, 0, &[mode])
    }

    /// Zephyr's `bootmode_clear`.
    pub fn clear() -> Result<(), RetentionError> {
        area()?.clear(&mut Memory);
        Ok(())
    }
}
