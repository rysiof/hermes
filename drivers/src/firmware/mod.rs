//! Firmware interfaces: QEMU's `fw_cfg`.

#[cfg(CONFIG_QEMU_FWCFG)]
pub mod fw_cfg;
