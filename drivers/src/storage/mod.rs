//! Storage hardware. The protocols themselves are in `hermes_kcore::storage`, with no hardware
//! in them; what's here moves bytes to and from particular controllers.

#[cfg(CONFIG_AHCI)]
pub mod ahci;
#[cfg(CONFIG_STORAGE_CFI_FLASH)]
pub mod cfi_flash;
#[cfg(CONFIG_NVME)]
pub mod nvme;
#[cfg(CONFIG_PCI_ECAM)]
pub mod pci;
#[cfg(CONFIG_SPI_SDHC)]
pub mod sd_spi;
#[cfg(any(CONFIG_STORAGE_SDHCI, CONFIG_XLNX_SDHC))]
pub mod sdhci;
#[cfg(CONFIG_SDHC_BCM2835_SDHOST)]
pub mod sdhost;
#[cfg(CONFIG_VIRTIO_BLK)]
pub mod virtio_blk;
