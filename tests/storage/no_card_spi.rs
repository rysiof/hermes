//! `sifive_u`'s SPI slot with no `-drive if=sd`: QEMU's card isn't inserted, so nothing answers on the bus,
//! which has to be reported as no card rather than hang.
#![no_std]
#![no_main]

use hermes::storage::{self, StorageError};

hermes::ktest! {
    fn an_empty_spi_slot_is_reported() {
        assert_eq!(storage::spi_sd_card().err(), Some(StorageError::NoDevice));
    }
}

hermes::ktest_main!("no_card_spi");
