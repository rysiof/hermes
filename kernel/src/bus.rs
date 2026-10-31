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

#[unsafe(no_mangle)]
fn hermes_device_at_path(path: &str) -> Option<&'static hermes_kcore::device::Device> {
    crate::device::get(path)
}
