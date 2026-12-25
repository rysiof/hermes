//! What the drivers of shared buses ask of the kernel, which they sit below and can't call directly.

/// Waits a little for a bus somebody else has. In an interrupt handler or anywhere else that can't
/// sleep, it says so, and the driver reports the bus as busy instead.
#[unsafe(no_mangle)]
fn hermes_bus_wait() -> bool {
    #[cfg(CONFIG_MULTITHREADING)]
    {
        if crate::irq::in_isr() {
            return false;
        }
        crate::thread::sleep(1);
        true
    }
    // With no threads, whoever has it interrupted this or is this, so it never comes free.
    #[cfg(not(CONFIG_MULTITHREADING))]
    false
}

/// `k_busy_wait`, for drivers.
#[unsafe(no_mangle)]
fn hermes_driver_busy_wait_us(us: u32) {
    crate::time::busy_wait_us(u64::from(us));
}

/// Milliseconds since boot, for a mouse's driver to tell a packet's bytes from the next one's by.
#[cfg(CONFIG_INPUT_PS2_MOUSE)]
#[unsafe(no_mangle)]
fn hermes_driver_uptime_ms() -> u64 {
    crate::time::uptime_millis()
}

/// Whether the caller's an interrupt handler, for a driver whose every request waits too long for one.
#[cfg(CONFIG_TPM_TIS)]
#[unsafe(no_mangle)]
fn hermes_driver_in_isr() -> bool {
    crate::irq::in_isr()
}

/// Whether the caller can sleep until an interrupt wakes it, which a handler can't, nor anything with
/// no threads.
#[cfg(CONFIG_SPI_PL022_INTERRUPT)]
#[unsafe(no_mangle)]
fn hermes_bus_can_block() -> bool {
    cfg!(CONFIG_MULTITHREADING) && !crate::irq::in_isr()
}

/// Sleeps while `word` holds `value`, for up to `ms`, or until [`hermes_bus_wake`]. Only called where
/// [`hermes_bus_can_block`] said so.
#[cfg(CONFIG_SPI_PL022_INTERRUPT)]
#[unsafe(no_mangle)]
fn hermes_bus_block(word: &core::sync::atomic::AtomicU32, value: u32, ms: u32) {
    #[cfg(CONFIG_MULTITHREADING)]
    let _ = crate::sync::wait_word(word, value, crate::time::Timeout::from_millis(u64::from(ms)));
    #[cfg(not(CONFIG_MULTITHREADING))]
    let _ = (word, value, ms);
}

/// Wakes whoever's waiting on `word`, from the interrupt that's changed it.
#[cfg(CONFIG_SPI_PL022_INTERRUPT)]
#[unsafe(no_mangle)]
fn hermes_bus_wake(word: &core::sync::atomic::AtomicU32) {
    #[cfg(CONFIG_MULTITHREADING)]
    crate::sync::wake_word(word);
    #[cfg(not(CONFIG_MULTITHREADING))]
    let _ = word;
}

/// Holds off switching to another thread on this CPU while the caller hands things on, and lets
/// it go, switching then to whoever was woken meanwhile. Nests. A handler doesn't switch anyway.
#[unsafe(no_mangle)]
fn hermes_bus_hold_switches(hold: bool) {
    #[cfg(CONFIG_MULTITHREADING)]
    if !crate::irq::in_isr() {
        if hold {
            crate::thread::sched_lock();
        } else {
            crate::thread::sched_unlock();
        }
    }
    #[cfg(not(CONFIG_MULTITHREADING))]
    let _ = hold;
}

#[unsafe(no_mangle)]
fn hermes_device_at_path(path: &str) -> Option<&'static hermes_kcore::device::Device> {
    crate::device::get(path)
}

/// Writes back what a driver's written to memory for a device to read: what `hermes_drivers` can't
/// reach `hermes::cache` to say.
#[cfg(any(
    CONFIG_DMA,
    CONFIG_VIRTIO,
    CONFIG_MBOX_BCM2835,
    CONFIG_UHC_XHCI,
    CONFIG_ETH_E1000,
    CONFIG_ETH_E1000E,
    CONFIG_ETH_IGB,
    CONFIG_ETH_XLNX_GEM,
    CONFIG_NVME,
    CONFIG_AHCI,
    CONFIG_QEMU_RAMFB_DISPLAY
))]
#[unsafe(no_mangle)]
fn hermes_dma_clean(_address: usize, _size: usize) {
    #[cfg(CONFIG_CACHE_MANAGEMENT)]
    // It's only ever the device reading it, so there's no reason for this to fail.
    let _ = crate::cache::dma_sync_for_device(_address as *const u8, _size, crate::cache::DmaDirection::ToDevice);
}

/// Makes the next read of this come from memory, whatever a cache has of it, keeping what's dirty. Every line of this
/// is either the device's or the caller's, at this moment. So nothing dirty's in the way of anything.
#[cfg(any(
    CONFIG_VIRTIO,
    CONFIG_MBOX_BCM2835,
    CONFIG_UHC_XHCI,
    CONFIG_ETH_E1000,
    CONFIG_ETH_E1000E,
    CONFIG_ETH_IGB,
    CONFIG_ETH_XLNX_GEM,
    CONFIG_NVME,
    CONFIG_AHCI,
    CONFIG_QEMU_RAMFB_DISPLAY
))]
#[unsafe(no_mangle)]
fn hermes_dma_forget(_address: usize, _size: usize) {
    #[cfg(CONFIG_CACHE_MANAGEMENT)]
    if crate::cache::dma_needs_maintenance() {
        crate::cache::data_flush_and_invalidate_range(_address as *const u8, _size);
    }
}
