//! Devices of a machine that's a guest, as Zephyr's `drivers/virtualization`: QEMU's ivshmem.

#[cfg(CONFIG_IVSHMEM)]
pub mod ivshmem;
