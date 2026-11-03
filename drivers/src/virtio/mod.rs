//! Virtio's hardware: the registers and the memory its rings sit in, and finding devices on either
//! transport. Everything that decides anything is in `hermes_kcore::virtio`, which gets checked on
//! the host against a device model that lies.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use hermes_kcore::virtio::transport::{AnyTransport, Registers};
use hermes_kcore::virtio::{SharedMemory, VirtioError};

/// How many times to look for a device to have finished before giving up. About 30 seconds under
/// QEMU, which handles requests on a thread of its own: a busy host can stall that for a second or
/// more, which a limit near that would report as a dead device.
const POLLS: u32 = 3_000_000_000;

/// A virtio device on either transport.
pub type Transport = AnyTransport<Window>;

/// A device's registers, wherever they turn out to be.
#[derive(Clone, Copy)]
pub struct Window {
    base: usize,
    size: usize,
}

impl Window {
    fn at(&self, offset: usize, width: usize) -> usize {
        assert!(offset + width <= self.size, "register {offset:#x} outside its window");
        self.base + offset
    }
}

impl Registers for Window {
    const POLLS: u32 = POLLS;

    fn read8(&self, offset: usize) -> u8 {
        // SAFETY: in the window of registers the devicetree or PCI says is there, in device memory,
        // and `at` has checked that the offset is. This goes for all of these below.
        unsafe { (self.at(offset, 1) as *const u8).read_volatile() }
    }

    fn read16(&self, offset: usize) -> u16 {
        // SAFETY: as in `read8`.
        unsafe { (self.at(offset, 2) as *const u16).read_volatile() }
    }

    fn read32(&self, offset: usize) -> u32 {
        // SAFETY: as in `read8`.
        unsafe { (self.at(offset, 4) as *const u32).read_volatile() }
    }

    fn write8(&mut self, offset: usize, value: u8) {
        // SAFETY: as in `read8`.
        unsafe { (self.at(offset, 1) as *mut u8).write_volatile(value) }
    }

    fn write16(&mut self, offset: usize, value: u16) {
        // SAFETY: as in `read8`.
        unsafe { (self.at(offset, 2) as *mut u16).write_volatile(value) }
    }

    fn write32(&mut self, offset: usize, value: u32) {
        // SAFETY: as in `read8`.
        unsafe { (self.at(offset, 4) as *mut u32).write_volatile(value) }
    }
}

/// Orders everything a device can see, in memory and registers, against everything after it. It's
/// also a fence to the compiler, as assembly with no `nomem` might read or write any memory.
fn barrier() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: changes nothing but the order of memory accesses.
    unsafe {
        asm!("dsb sy", options(nostack, preserves_flags))
    };
    #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
    // SAFETY: as above.
    unsafe {
        asm!("fence iorw, iorw", options(nostack, preserves_flags))
    };
    #[cfg(target_arch = "x86_64")]
    // SAFETY: as above.
    unsafe {
        asm!("mfence", options(nostack, preserves_flags))
    };
}

unsafe extern "Rust" {
    /// Puts what's been written where a device can see it.
    safe fn hermes_dma_clean(address: usize, size: usize);
    /// Has the next read of this come from where a device can have written it.
    safe fn hermes_dma_forget(address: usize, size: usize);
}

/// Memory for rings and buffers, aligned to a page so that everything in it can be as aligned as
/// it has to be. A static is one contiguous stretch of RAM, and addresses here are the physical ones.
/// It's ordinary, cacheable memory. Where a device can't see into a cache, `Memory` does what's needed,
/// on each access, as what's in here is laid out so that each line's only ever written by one side.
#[repr(C, align(4096))]
pub struct DmaBlock<const SIZE: usize>(UnsafeCell<[u8; SIZE]>);

// SAFETY: only reached through a `Memory`, whose owner has it alone. See `memory`.
unsafe impl<const SIZE: usize> Sync for DmaBlock<SIZE> {}

impl<const SIZE: usize> DmaBlock<SIZE> {
    pub const fn new() -> Self {
        Self(UnsafeCell::new([0; SIZE]))
    }

    /// The block as shared memory. There must only be one at a time, which each driver sees to.
    pub fn memory(&'static self) -> Memory {
        Memory {
            base: self.0.get() as usize,
            size: SIZE,
        }
    }
}

impl<const SIZE: usize> Default for DmaBlock<SIZE> {
    fn default() -> Self {
        Self::new()
    }
}

/// A `DmaBlock` in use. Holds an address rather than a reference, as a device writes to it too.
pub struct Memory {
    base: usize,
    size: usize,
}

impl Memory {
    fn at(&self, offset: usize, length: usize) -> usize {
        assert!(offset + length <= self.size, "{offset:#x} outside shared memory");
        self.base + offset
    }
}

impl SharedMemory for Memory {
    fn base(&self) -> u64 {
        self.base as u64
    }

    fn size(&self) -> usize {
        self.size
    }

    fn load16(&self, offset: usize) -> u16 {
        hermes_dma_forget(self.at(offset, 2), 2);
        // SAFETY: inside the block, which `at` checks, and a device writes to this behind the
        // compiler's back, hence volatile. Rings are aligned by `SplitQueue`, as this needs.
        unsafe { (self.at(offset, 2) as *const u16).read_volatile() }.to_le()
    }

    fn load32(&self, offset: usize) -> u32 {
        hermes_dma_forget(self.at(offset, 4), 4);
        // SAFETY: as in `load16`.
        unsafe { (self.at(offset, 4) as *const u32).read_volatile() }.to_le()
    }

    fn store16(&mut self, offset: usize, value: u16) {
        // SAFETY: as in `load16`.
        unsafe { (self.at(offset, 2) as *mut u16).write_volatile(value.to_le()) }
        hermes_dma_clean(self.at(offset, 2), 2);
    }

    fn store32(&mut self, offset: usize, value: u32) {
        // SAFETY: as in `load16`.
        unsafe { (self.at(offset, 4) as *mut u32).write_volatile(value.to_le()) }
        hermes_dma_clean(self.at(offset, 4), 4);
    }

    fn read(&self, offset: usize, out: &mut [u8]) {
        hermes_dma_forget(self.at(offset, out.len()), out.len());
        // SAFETY: inside the block, and it's not `out`. Buffers belong to a device only between
        // `add` and the barrier after seeing them used, which keep this copy on the right side.
        unsafe { core::ptr::copy_nonoverlapping(self.at(offset, out.len()) as *const u8, out.as_mut_ptr(), out.len()) }
    }

    fn write(&mut self, offset: usize, data: &[u8]) {
        // SAFETY: as in `read`.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.at(offset, data.len()) as *mut u8, data.len()) }
        hermes_dma_clean(self.at(offset, data.len()), data.len());
    }

    fn barrier(&self) {
        barrier();
    }
}

/// Something only one thread can have at a time, with no way to wait for it. Nothing below the
/// kernel can block, and spinning could wait for ever on a thread of lower priority that this one
/// is keeping from running, so one that finds it taken gets told so.
pub struct TryLock<T> {
    taken: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `taken` lets one thread at a time reach the value, and `T` can be sent between them.
unsafe impl<T: Send> Sync for TryLock<T> {}

impl<T> TryLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            taken: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    pub fn try_lock(&self) -> Option<Guard<'_, T>> {
        (!self.taken.swap(true, Ordering::Acquire)).then_some(Guard { lock: self })
    }
}

/// Having the lock.
pub struct Guard<'a, T> {
    lock: &'a TryLock<T>,
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: this guard is the only one, until it's dropped.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as in `deref`.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.lock.taken.store(false, Ordering::Release);
    }
}

/// Which slots of each transport have been taken by a driver, as a bit for each.
static MMIO_CLAIMS: AtomicU32 = AtomicU32::new(0);
static PCI_CLAIMS: AtomicU32 = AtomicU32::new(0);

/// How many devices have been found on each of the transports, MMIO then PCI, which is how a test
/// knows which it's really running on.
pub fn claims() -> (u32, u32) {
    (
        MMIO_CLAIMS.load(Ordering::Relaxed).count_ones(),
        PCI_CLAIMS.load(Ordering::Relaxed).count_ones(),
    )
}

fn claim(claims: &AtomicU32, slot: usize) -> bool {
    claims.fetch_or(1 << slot, Ordering::Relaxed) & 1 << slot == 0
}

/// What a search found short of a device to use, for the error if nothing better turns up.
#[derive(Default)]
struct Search {
    unsupported: bool,
}

/// Takes the next device of this type that no driver has yet, from whichever transport has it.
pub fn find(device_id: u32) -> Result<Transport, VirtioError> {
    let mut search = Search::default();
    #[cfg(CONFIG_VIRTIO_MMIO)]
    if let Some(transport) = mmio::find(device_id, &mut search) {
        return Ok(transport);
    }
    #[cfg(CONFIG_VIRTIO_PCI)]
    if let Some(transport) = pci::find(device_id, &mut search) {
        return Ok(transport);
    }
    Err(if search.unsupported {
        VirtioError::Unsupported
    } else {
        VirtioError::NotFound
    })
}

/// A line and its priority, as the devicetree gives them.
pub type Interrupt = (u32, u8);

/// As `find`, with the interrupt the device comes in on, for a driver that waits for one: an MMIO slot's
/// own, or on PCI, what a `hermes,virtio-pci-intx` node says for its slot, as INTx is routed by the machine.
/// `None` where the devicetree doesn't say.
pub fn find_with_interrupt(device_id: u32) -> Result<(Transport, Option<Interrupt>), VirtioError> {
    let mut search = Search::default();
    #[cfg(CONFIG_VIRTIO_MMIO)]
    if let Some((transport, slot)) = mmio::find_slot(device_id, &mut search) {
        return Ok((transport, mmio::interrupt(slot)));
    }
    #[cfg(CONFIG_VIRTIO_PCI)]
    if let Some((transport, slot)) = pci::find_slot(device_id, &mut search) {
        return Ok((transport, pci::interrupt(slot)));
    }
    Err(if search.unsupported {
        VirtioError::Unsupported
    } else {
        VirtioError::NotFound
    })
}

#[cfg(CONFIG_VIRTIO_MMIO)]
mod mmio {
    use super::{MMIO_CLAIMS, Search, Transport, Window, claim};
    use hermes_kcore::virtio::transport::{AnyTransport, MmioProbe, MmioTransport, mmio_probe};

    fn try_slot(slot: usize, base: usize, size: usize, device_id: u32, search: &mut Search) -> Option<Transport> {
        let window = Window { base, size };
        match mmio_probe(&window) {
            MmioProbe::Modern(id) if id == device_id && claim(&MMIO_CLAIMS, slot) => {
                Some(AnyTransport::Mmio(MmioTransport::new(window)))
            }
            MmioProbe::Legacy(id) if id == device_id => {
                search.unsupported = true;
                None
            }
            _ => None,
        }
    }

    pub(super) fn find(device_id: u32, search: &mut Search) -> Option<Transport> {
        find_slot(device_id, search).map(|(transport, _)| transport)
    }

    pub(super) fn find_slot(device_id: u32, search: &mut Search) -> Option<(Transport, usize)> {
        let mut slot = 0;
        macro_rules! try_node {
            ($node:ident) => {
                if let Some(found) = try_slot(
                    slot,
                    hermes_dt::nodes::$node::REG_ADDR,
                    hermes_dt::nodes::$node::REG_SIZE,
                    device_id,
                    search,
                ) {
                    return Some((found, slot));
                }
                slot += 1;
            };
        }
        hermes_dt::dt_foreach_okay_virtio_mmio!(try_node);
        let _ = slot;
        None
    }

    /// The interrupt of the slot this many okay nodes in.
    pub(super) fn interrupt(slot: usize) -> Option<super::Interrupt> {
        let mut at = 0;
        let mut found = None;
        macro_rules! look {
            ($node:ident) => {
                if at == slot {
                    found = Some((
                        hermes_dt::nodes::$node::IRQ,
                        hermes_dt::nodes::$node::IRQ_PRIORITY,
                    ));
                }
                at += 1;
            };
        }
        hermes_dt::dt_foreach_okay_virtio_mmio!(look);
        let _ = at;
        found
    }
}

#[cfg(CONFIG_VIRTIO_PCI)]
mod pci {
    use super::{PCI_CLAIMS, Search, Transport, Window, claim};
    use crate::storage::pci::{self, Device};
    use hermes_dt::labels::virtio_pci as node;
    use hermes_kcore::virtio::VirtioError;
    use hermes_kcore::virtio::transport::{AnyTransport, ConfigSpace, PciTransport, pci_parse};

    const VENDOR: u16 = 0x1af4;
    const TRANSITIONAL: core::ops::RangeInclusive<u16> = 0x1000..=0x103f;
    const MODERN_BASE: u16 = 0x1040;
    const MODERN: core::ops::RangeInclusive<u16> = MODERN_BASE..=0x107f;
    /// Enough for what QEMU gives each, with all 32 slots fitting in 2 MiB.
    const SLOT_WINDOW: usize = 64 * 1024;

    struct Config(Device);

    impl ConfigSpace for Config {
        fn read8(&self, offset: usize) -> u8 {
            self.0.read8(offset)
        }

        fn read32(&self, offset: usize) -> u32 {
            self.0.read32(offset)
        }
    }

    /// The virtio type of a PCI function, if it's virtio. A transitional one, which also does the
    /// legacy interface, has its type in the subsystem ID rather than the device ID.
    fn device_type(device: &Device) -> Option<u32> {
        let (vendor, id) = device.id();
        if vendor != VENDOR {
            return None;
        }
        if TRANSITIONAL.contains(&id) {
            Some(u32::from(device.subsystem_device()))
        } else if MODERN.contains(&id) {
            Some(u32::from(id - MODERN_BASE))
        } else {
            None
        }
    }

    fn take(slot: usize, device: Device, device_id: u32) -> Result<Transport, VirtioError> {
        let layout = pci_parse(&Config(device))?;
        let base = node::BAR_ADDRESS as usize + slot * SLOT_WINDOW;
        let size = device.map_bar(layout.bar, base).ok_or(VirtioError::Unsupported)?;
        if size > SLOT_WINDOW as u64 {
            return Err(VirtioError::Unsupported);
        }
        layout.check(size)?;
        let window = Window {
            base,
            size: size as usize,
        };
        Ok(AnyTransport::Pci(PciTransport::new(window, layout, device_id)))
    }

    pub(super) fn find(device_id: u32, search: &mut Search) -> Option<Transport> {
        find_slot(device_id, search).map(|(transport, _)| transport)
    }

    /// Where an image says the slot's INTA comes in.
    pub(super) fn interrupt(slot: usize) -> Option<super::Interrupt> {
        // Most images say nothing, and then this is never used.
        #[allow(unused_macros)]
        macro_rules! look {
            ($node:ident) => {
                if hermes_dt::nodes::$node::SLOT as usize == slot {
                    return Some((
                        hermes_dt::nodes::$node::IRQ,
                        hermes_dt::nodes::$node::IRQ_PRIORITY,
                    ));
                }
            };
        }
        hermes_dt::dt_foreach_okay_hermes_virtio_pci_intx!(look);
        let _ = slot;
        None
    }

    pub(super) fn find_slot(device_id: u32, search: &mut Search) -> Option<(Transport, usize)> {
        for (slot, device) in pci::devices() {
            if device_type(&device) != Some(device_id)
                || PCI_CLAIMS.load(core::sync::atomic::Ordering::Relaxed) & 1 << slot != 0
            {
                continue;
            }
            match take(slot, device, device_id) {
                Ok(transport) => {
                    claim(&PCI_CLAIMS, slot);
                    return Some((transport, slot));
                }
                Err(_) => search.unsupported = true,
            }
        }
        None
    }
}
