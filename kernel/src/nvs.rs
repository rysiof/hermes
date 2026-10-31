//! A key-to-value store on flash that survives losing power at any moment. Optional: `CONFIG_NVS`.
//!
//! ```ignore
//! let mut store = Nvs::new(hermes::flash_map::open("storage_partition")?, [0; 32])?;
//! store.mount_or_format()?;                // [0; 32] keeps track of keys up to 255
//! store.write(7, b"a value")?;             // once this returns, it's there
//! let length = store.read(7, &mut buffer)?;
//! ```
//!
//! All of it is in `hermes_kcore::storage::nvs`, and its documentation says what it does about the
//! power going, and what it does about damage. It has no lock of its own: a store belongs to whoever
//! has it, and `settings` is an example of sharing one.

pub use hermes_kcore::storage::nvs::{Found, Id, LiveCursor, Nvs, NvsError};
