//! QEMU's inter-VM shared memory, `ivshmem-plain` and `ivshmem-doorbell`, after Zephyr's `virt_ivshmem`: finds the
//! function, places its regions in the devicetree's window, and for a doorbell routes each of its vectors. What's
//! decided about it is `hermes_kcore::ivshmem`'s. See docs/DESIGN.md §7.65.
//!
//! A doorbell interrupts only by MSI-X, and drops what it can't send. On x86 each vector's message goes to the
//! local APIC, at the vector for the node's line and the ones after it; elsewhere nothing here takes a message, so
//! each vector's goes to a word of a [`Mailbox`] in RAM, which the kernel looks at instead. Whichever it is, the
//! kernel calls [`Ivshmem::dispatch`] with the vectors that rang, which calls their handlers.

use crate::bus::{IrqCell, Mmio};
use crate::pcie;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicUsize, Ordering};
use hermes_kcore::ivshmem::{self as logic, IvshmemError, Mailbox};

/// How many vectors are routed, at most: Zephyr's `IVSHMEM_MSI_X_VECTORS`.
#[cfg(CONFIG_IVSHMEM_DOORBELL)]
pub const VECTORS: usize = hermes_config::IVSHMEM_MSI_X_VECTORS as usize;
#[cfg(not(CONFIG_IVSHMEM_DOORBELL))]
pub const VECTORS: usize = 0;
const ENODEV: i32 = -19;
/// An MSI-X entry's vector control word, and its mask bit.
const MSIX_CONTROL: usize = 12;
const MSIX_MASKED: u32 = 1;
const EIO: i32 = -5;

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
mod message {
    /// The local APIC's address for messages, with the destination's ID in bits 12 and up.
    pub const ADDRESS: u64 = 0xfee0_0000;
    /// A line's vector, as the local APIC's interrupt controller numbers them.
    pub const FIRST_VECTOR: u32 = 32;
}

/// Whether vectors are looked at in memory rather than taken as interrupts: everywhere but x86.
pub const POLLED: bool = !cfg!(any(target_arch = "x86_64", target_arch = "x86"));

/// What's called for a vector that rang, with the argument it was registered with.
pub type Handler = (fn(usize, u16), usize);

pub struct Ivshmem {
    instance: usize,
    window: usize,
    window_size: usize,
    /// The line of vector 0; vector `n` is at the `n`th after it.
    line: u32,
    shared: AtomicUsize,
    shared_size: AtomicUsize,
    registers: AtomicUsize,
    /// Where the MSI-X table's first entry is, once it's placed.
    msix: AtomicUsize,
    vectors: AtomicU16,
    started: AtomicBool,
    rung: AtomicU32,
    handlers: IrqCell<[Option<Handler>; VECTORS]>,
    mailbox: Mailbox<VECTORS>,
}

impl Ivshmem {
    pub const fn new(instance: usize, window: usize, window_size: usize, line: u32) -> Self {
        Self {
            instance,
            window,
            window_size,
            line,
            shared: AtomicUsize::new(0),
            shared_size: AtomicUsize::new(0),
            registers: AtomicUsize::new(0),
            msix: AtomicUsize::new(0),
            vectors: AtomicU16::new(0),
            started: AtomicBool::new(false),
            rung: AtomicU32::new(0),
            handlers: IrqCell::new([None; VECTORS]),
            mailbox: Mailbox::new(),
        }
    }

    /// Finds it, places its regions and, for a doorbell, routes its vectors.
    pub fn init(&self) -> Result<(), i32> {
        let function = pcie::find(logic::VENDOR, logic::DEVICE, self.instance).ok_or(ENODEV)?;
        let bdf = function.bdf;
        let shared = pcie::bar(bdf, logic::BAR_SHARED).map_err(|_| EIO)?.ok_or(ENODEV)?;
        let placement =
            logic::place(self.window as u64, self.window_size as u64, shared.size).map_err(|error| error.errno())?;
        pcie::place_bar(bdf, logic::BAR_SHARED, placement.shared).map_err(|_| EIO)?;
        pcie::place_bar(bdf, logic::BAR_REGISTERS, placement.registers).map_err(|_| EIO)?;
        let table = if cfg!(CONFIG_IVSHMEM_DOORBELL) {
            pcie::msix_table(bdf)
        } else {
            None
        };
        if let Some(table) = table {
            pcie::place_bar(bdf, table.bar, placement.msix).map_err(|_| EIO)?;
        }
        // Bus mastering, for MSI-X's messages, which are writes of the device's.
        pcie::enable(bdf, pcie::COMMAND_MEMORY | pcie::COMMAND_BUS_MASTER);
        self.shared.store(placement.shared as usize, Ordering::Relaxed);
        self.shared_size.store(shared.size as usize, Ordering::Relaxed);
        self.registers.store(placement.registers as usize, Ordering::Relaxed);
        if let Some(table) = table {
            // Without the doorbell's Kconfig it's none, and there's no table either, but this is still built.
            #[allow(clippy::unnecessary_min_or_max)]
            let vectors = usize::from(table.entries).min(VECTORS);
            pcie::enable_msix(bdf).map_err(|_| EIO)?;
            let first = placement.msix as usize + table.offset as usize;
            for vector in 0..vectors {
                let (address, data) = self.message(vector);
                let mut entry = Mmio(first + 16 * vector);
                for (index, word) in hermes_kcore::pcie::msix_entry(address, data).iter().enumerate() {
                    hermes_kcore::regs::Regs::write(&mut entry, 4 * index, *word);
                }
                // Masked until there's a handler: a peer can ring as soon as it's connected, and a masked vector's
                // ring waits, pending, where an unmasked one with nothing to take it would be lost or unclaimed.
                hermes_kcore::regs::Regs::write(&mut entry, MSIX_CONTROL, MSIX_MASKED);
            }
            self.msix.store(first, Ordering::Relaxed);
            self.vectors.store(vectors as u16, Ordering::Relaxed);
        }
        self.started.store(true, Ordering::Release);
        Ok(())
    }

    /// Lets every vector's messages through, once whatever takes them is there: those that rang while they were
    /// masked come now.
    pub fn unmask(&self) {
        let first = self.msix.load(Ordering::Relaxed);
        if first == 0 {
            return;
        }
        for vector in 0..usize::from(self.vectors()) {
            hermes_kcore::regs::Regs::write(&mut Mmio(first + 16 * vector), MSIX_CONTROL, 0);
        }
    }

    /// Where a vector's message goes, and what it says.
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    fn message(&self, vector: usize) -> (u64, u32) {
        let address = message::ADDRESS | u64::from(crate::timer::lapic::id()) << 12;
        (address, self.line + vector as u32 + message::FIRST_VECTOR)
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "x86")))]
    fn message(&self, vector: usize) -> (u64, u32) {
        let _ = self.line;
        // Identity mapped, so the word's address is where the device writes.
        (self.mailbox.address(vector).unwrap_or(0) as u64, logic::MESSAGE)
    }

    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    /// The shared memory: where it is, and how big. Zephyr's `ivshmem_get_mem`.
    pub fn mem(&self) -> (usize, usize) {
        (
            self.shared.load(Ordering::Relaxed),
            self.shared_size.load(Ordering::Relaxed),
        )
    }

    /// A word of the shared memory, at an aligned offset in it: nothing else, as on Arm it's device memory.
    pub fn read32(&self, offset: usize) -> Option<u32> {
        let (base, size) = self.mem();
        (base != 0 && offset.is_multiple_of(4) && offset + 4 <= size)
            .then(|| hermes_kcore::regs::Regs::read(&mut Mmio(base), offset))
    }

    pub fn write32(&self, offset: usize, value: u32) -> bool {
        let (base, size) = self.mem();
        let fits = base != 0 && offset.is_multiple_of(4) && offset + 4 <= size;
        if fits {
            hermes_kcore::regs::Regs::write(&mut Mmio(base), offset, value);
        }
        fits
    }

    /// This machine's ID among the peers, which is 0 for `ivshmem-plain`. Zephyr's `ivshmem_get_id`.
    pub fn id(&self) -> u32 {
        match self.registers.load(Ordering::Relaxed) {
            0 => 0,
            base => logic::position(&mut Mmio(base)),
        }
    }

    /// How many vectors are routed: 0 for `ivshmem-plain`. Zephyr's `ivshmem_get_vectors`.
    pub fn vectors(&self) -> u16 {
        self.vectors.load(Ordering::Relaxed)
    }

    /// Rings `peer` on `vector`. Zephyr's `ivshmem_int_peer`.
    pub fn int_peer(&self, peer: u32, vector: u16) -> Result<(), IvshmemError> {
        let base = self.registers.load(Ordering::Relaxed);
        if base == 0 {
            return Err(IvshmemError::NotStarted);
        }
        logic::ring(&mut Mmio(base), peer, vector, self.vectors())
    }

    /// Has `handler` called for each ring of `vector`, in the interrupt handler or the thread that looks at
    /// the mailbox. A vector has one.
    pub fn set_handler(&self, vector: u16, handler: Option<Handler>) -> Result<(), IvshmemError> {
        if vector >= self.vectors() {
            return Err(IvshmemError::NoSuchVector);
        }
        self.handlers.with(|handlers| handlers[usize::from(vector)] = handler);
        Ok(())
    }

    /// The vectors that rang, a bit each: their handlers are called.
    pub fn dispatch(&self, rung: u32) {
        for vector in 0..self.vectors() {
            if rung & 1 << vector == 0 {
                continue;
            }
            self.rung.fetch_add(1, Ordering::Relaxed);
            if let Some((handler, arg)) = self.handlers.with(|handlers| handlers[usize::from(vector)]) {
                handler(arg, vector);
            }
        }
    }

    /// For the interrupt on a vector's line.
    pub fn on_vector(&self, vector: u16) {
        self.dispatch(1 << vector);
    }

    /// Looks at the mailbox, where messages go when nothing takes them: whether any vector rang.
    pub fn poll(&self) -> bool {
        let rung = self.mailbox.take();
        self.dispatch(rung);
        rung != 0
    }

    /// The line vector 0 interrupts on.
    pub fn line(&self) -> u32 {
        self.line
    }

    /// How many times a vector's rung here.
    pub fn rings(&self) -> u32 {
        self.rung.load(Ordering::Relaxed)
    }
}

macro_rules! define_ivshmem {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            pub static IVSHMEM: Ivshmem = Ivshmem::new(
                node::INSTANCE as usize,
                node::BAR_ADDRESS as usize,
                node::WINDOW_SIZE as usize,
                node::IRQ,
            );
            static API: &'static Ivshmem = &IVSHMEM;

            fn init(_device: &'static Device) -> Result<(), i32> {
                IVSHMEM.init()
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PostKernel,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_qemu_ivshmem!(define_ivshmem);
