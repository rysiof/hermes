//! No controller on the bus, as this image's machine has none attached. It's reported, not hung on.
#![no_std]
#![no_main]

use hermes::storage::{self, StorageError};

hermes::ktest! {
    fn nothing_there_is_an_error() {
        assert_eq!(storage::sd_card().err(), Some(StorageError::NoDevice));
    }
}

hermes::ktest_main!("no_card");
