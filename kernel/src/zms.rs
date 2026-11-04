//! Zephyr Memory Storage: a key-to-value store on flash, for 32-bit keys, in ZMS's own layout, that
//! survives losing power at any moment. Optional: `CONFIG_ZMS`.
//!
//! ```ignore
//! let mut store = Zms::new(hermes::flash_map::open("storage_partition")?)?;
//! store.mount()?;                          // flash that's blank or all zeroes starts empty
//! store.write(0x1234_5678, b"a value")?;   // once this returns, it's there
//! let length = store.read(0x1234_5678, &mut buffer)?;
//! ```
//!
//! All of it is in `hermes_kcore::storage::zms`, whose documentation has the layout, what losing power
//! leaves and what mounting does about it, and where it differs from Zephyr's. It has no lock of its
//! own: a store belongs to whoever has it.

pub use hermes_kcore::storage::zms::{DATA_IN_ATE, HEAD_ID, Id, LiveCursor, Options, Zms, ZmsError};
