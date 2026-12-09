//! Intel's 82540EM, 82574L and 82576 on PCI, as QEMU's `e1000`, `e1000e` and `igb`, after Zephyr's `eth_e1000`,
//! which is for the 82540EM. What the parts do is `hermes_kcore::ethernet::intel`'s; this finds the function,
//! places its registers where the devicetree says, lets it reach memory and routes its interrupt: by MSI-X, MSI
//! or INTx, as the node's `interrupt-mode` says, falling back to INTx where there's nothing to send a message
//! to, which on the 82540EM, with neither, is always.
//!
//! Its interrupt only says that frames may have come, and wakes whoever's been given to [`Ethernet::set_wake`]:
//! everything else is done by whoever takes frames, with the controller locked.
//!
//! The 82574L and 82576 have SYSTIM, which is a PTP hardware clock here, with `CONFIG_ETH_E1000E_PTP_CLOCK` or
//! `CONFIG_ETH_IGB_PTP_CLOCK`; the 82576's frames are timestamped by it too. The 82540EM has no clock.

use super::dma::{DmaBlock, Memory};
use super::{Arrival, Ethernet, EthernetError};
use crate::bus::{BusLock, IrqCell, Mmio, SetOnce};
use crate::pcie;
use crate::ptp_clock::{PtpClock, PtpClockError};
use core::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering::Relaxed};
use hermes_kcore::ethernet::intel::{self as logic, INTEL, Intel, InterruptMode, MEMORY, Part, Systim};
use hermes_kcore::irq::IrqClaim;
use hermes_kcore::regs::Regs;

/// Where each region goes, from the node's `bar-address`: the registers, the flash window, which nothing uses
/// but which mustn't be left where firmware put it, and the MSI-X table.
const REGISTERS: usize = 0;
const FLASH: usize = 0x2_0000;
const MSIX: usize = 0x4_0000;
const BAR_REGISTERS: u8 = 0;
const BAR_FLASH: u8 = 1;
/// How far to look for a timestamp to be latched for a frame sent, which on QEMU is at once.
const TX_STAMP_POLLS: u32 = 1000;

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
mod message {
    /// The local APIC's address for messages, with the destination's ID in bits 12 and up.
    const ADDRESS: u64 = 0xfee0_0000;
    /// A line's vector, as the local APIC's interrupt controller numbers them.
    pub const FIRST_VECTOR: u32 = 32;

    /// This CPU's local APIC.
    pub fn address() -> u64 {
        ADDRESS | u64::from(crate::timer::lapic::id()) << 12
    }
}

/// With RISC-V's AIA: the first hart's interrupt file, where the identity is the line's own number. §7.72.
#[cfg(CONFIG_RISCV_AIA)]
mod message {
    /// A line's message is an identity of its own, past the wired lines'.
    pub const FIRST_VECTOR: u32 = crate::intc::aia::MSI_BASE;

    pub fn address() -> u64 {
        crate::intc::aia::FILE as u64
    }
}

/// A controller, or nothing if it isn't there.
pub struct Card {
    part: Part,
    instance: usize,
    bar_address: usize,
    /// The line its interrupt comes in at, which only a message needs to be told.
    #[cfg_attr(
        not(any(target_arch = "x86_64", target_arch = "x86", CONFIG_RISCV_AIA)),
        allow(dead_code)
    )]
    line: u32,
    mode: InterruptMode,
    timinca_jumps: bool,
    /// Whether its clock's built, so that frames are to be timestamped.
    timestamps: bool,
    nic: BusLock<Option<Intel<Mmio, Memory>>>,
    /// Where its registers are, once it's running, for the interrupt handler and the clock, which mustn't
    /// wait for whoever has the controller.
    registers: AtomicUsize,
    mac_low: AtomicU32,
    mac_high: AtomicU32,
    /// What the link last was: 0 unknown, or down, 1 up.
    link: AtomicU8,
    interrupts: AtomicU32,
    wake: SetOnce<fn()>,
    clock: IrqCell<Systim>,
}

const fn mode_of(name: &str) -> InterruptMode {
    let mode = match name.as_bytes() {
        b"msix" => InterruptMode::MsiX,
        b"msi" => InterruptMode::Msi,
        b"none" => InterruptMode::None,
        _ => InterruptMode::Intx,
    };
    // A message needs something to send it to: x86's local APIC, or RISC-V's IMSIC.
    match mode {
        InterruptMode::MsiX | InterruptMode::Msi
            if !cfg!(any(target_arch = "x86_64", target_arch = "x86", CONFIG_RISCV_AIA)) =>
        {
            InterruptMode::Intx
        }
        mode => mode,
    }
}

impl Card {
    pub const fn new(
        part: Part,
        instance: usize,
        bar_address: usize,
        line: u32,
        mode: InterruptMode,
        timinca_jumps: bool,
        timestamps: bool,
    ) -> Self {
        Self {
            part,
            instance,
            bar_address,
            line,
            mode,
            timinca_jumps,
            timestamps,
            nic: BusLock::new(None),
            registers: AtomicUsize::new(0),
            mac_low: AtomicU32::new(0),
            mac_high: AtomicU32::new(0),
            link: AtomicU8::new(0),
            interrupts: AtomicU32::new(0),
            wake: SetOnce::new(),
            clock: IrqCell::new(Systim::new()),
        }
    }

    pub fn mode(name: &str) -> InterruptMode {
        mode_of(name)
    }

    /// Finds it, places it, routes its interrupt, and starts it.
    pub fn init(&self, block: &'static DmaBlock<MEMORY>) -> Result<(), i32> {
        const ENODEV: i32 = -19;
        const EIO: i32 = -5;
        let function = pcie::find(INTEL, self.part.device_id(), self.instance).ok_or(ENODEV)?;
        let bdf = function.bdf;
        pcie::place_bar(bdf, BAR_REGISTERS, (self.bar_address + REGISTERS) as u64).map_err(|_| EIO)?;
        // The 82540EM's second region is I/O ports, which `place_bar` leaves where they are.
        let _ = pcie::place_bar(bdf, BAR_FLASH, (self.bar_address + FLASH) as u64);
        let table = pcie::msix_table(bdf);
        if let Some(table) = table {
            pcie::place_bar(bdf, table.bar, (self.bar_address + MSIX) as u64).map_err(|_| EIO)?;
        }
        pcie::enable(bdf, pcie::COMMAND_MEMORY | pcie::COMMAND_BUS_MASTER);
        let mode = self.route(bdf, table)?;
        let memory = block.take().ok_or(EIO)?;
        let regs = Mmio(self.bar_address + REGISTERS);
        let mut nic = Intel::start(regs, memory, self.part, mode).map_err(|error| error.code())?;
        if self.timestamps {
            // gPTP's Sync to begin with, which is what a slave measures with; PTP changes it as it goes.
            nic.enable_timestamps(hermes_kcore::ptp::transport::ETHERTYPE_PTP, 0x10);
        }
        let mac = nic.mac();
        self.mac_low
            .store(u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]), Relaxed);
        self.mac_high.store(u32::from_le_bytes([mac[4], mac[5], 0, 0]), Relaxed);
        *self.nic.try_lock().ok_or(EIO)? = Some(nic);
        self.registers.store(self.bar_address + REGISTERS, Relaxed);
        self.start_clock();
        Ok(())
    }

    /// Sends its interrupt where the mode says, as far as it can.
    fn route(
        &self,
        bdf: hermes_kcore::pcie::Bdf,
        table: Option<hermes_kcore::pcie::MsixTable>,
    ) -> Result<InterruptMode, i32> {
        let _ = table;
        match self.mode {
            #[cfg(any(target_arch = "x86_64", target_arch = "x86", CONFIG_RISCV_AIA))]
            InterruptMode::MsiX => {
                let address = message::address();
                let vector = self.line + message::FIRST_VECTOR;
                if table.is_none() {
                    return self.fall_back(bdf, address, vector);
                }
                let table = pcie::enable_msix(bdf).map_err(|_| -5)?;
                let mut entry = Mmio(self.bar_address + MSIX + table.offset as usize);
                for (index, word) in hermes_kcore::pcie::msix_entry(address, vector).iter().enumerate() {
                    entry.write(4 * index, *word);
                }
                Ok(InterruptMode::MsiX)
            }
            #[cfg(any(target_arch = "x86_64", target_arch = "x86", CONFIG_RISCV_AIA))]
            InterruptMode::Msi => {
                let address = message::address();
                self.fall_back(bdf, address, self.line + message::FIRST_VECTOR)
            }
            InterruptMode::None => {
                pcie::enable_intx(bdf);
                pcie::enable(bdf, pcie::COMMAND_INTX_DISABLE);
                Ok(InterruptMode::None)
            }
            _ => {
                pcie::enable_intx(bdf);
                Ok(InterruptMode::Intx)
            }
        }
    }

    /// MSI if it has it, and INTx if not.
    #[cfg(any(target_arch = "x86_64", target_arch = "x86", CONFIG_RISCV_AIA))]
    fn fall_back(&self, bdf: hermes_kcore::pcie::Bdf, address: u64, vector: u32) -> Result<InterruptMode, i32> {
        match pcie::enable_msi(bdf, address, vector as u16) {
            Ok(()) => Ok(InterruptMode::Msi),
            Err(_) => {
                pcie::enable_intx(bdf);
                Ok(InterruptMode::Intx)
            }
        }
    }

    /// For its interrupt: whether it was this controller's, which on a shared INTx line it may not be.
    pub fn on_interrupt(&self) -> IrqClaim {
        let base = self.registers.load(Relaxed);
        if base == 0 {
            return IrqClaim::NotMine;
        }
        let mut regs = Mmio(base);
        let causes = logic::take_interrupt(&mut regs);
        if causes == 0 {
            return IrqClaim::NotMine;
        }
        // Reading clears them, but not always all of them by MSI-X: writing them back does.
        regs.write(logic::ICR, causes);
        self.interrupts.fetch_add(1, Relaxed);
        if let Some(wake) = self.wake.get() {
            wake();
        }
        IrqClaim::Handled
    }

    fn systim_raw(&self, regs: &mut Mmio) -> u64 {
        // Reading the low half latches the high one.
        let low = regs.read(logic::SYSTIML);
        let high = regs.read(logic::SYSTIMH);
        u64::from(high) << 32 | u64::from(low)
    }

    fn start_clock(&self) {
        let base = self.registers.load(Relaxed);
        if base == 0 || !self.part.has_systim() {
            return;
        }
        let mut regs = Mmio(base);
        self.clock.with(|clock| {
            let before = clock.read(self.systim_raw(&mut regs));
            regs.write(logic::TIMINCA, logic::TIMINCA_NOMINAL);
            // Its time starts at zero now, as the software clock's does at boot.
            let now = clock.read(self.systim_raw(&mut regs));
            let _ = before;
            clock.set(now, 0);
        });
    }

    fn stamp(&self, raw: u64) -> i64 {
        self.clock.with(|clock| clock.nanos_near(raw))
    }

    /// How many interrupts it's had.
    pub fn interrupt_count(&self) -> u32 {
        self.interrupts.load(Relaxed)
    }
}

impl Ethernet for Card {
    fn mac_address(&self) -> [u8; 6] {
        let low = self.mac_low.load(Relaxed).to_le_bytes();
        let high = self.mac_high.load(Relaxed).to_le_bytes();
        [low[0], low[1], low[2], low[3], high[0], high[1]]
    }

    fn link_up(&self) -> bool {
        if let Some(mut nic) = self.nic.try_lock() {
            let up = nic.as_mut().is_some_and(Intel::link_up);
            self.link.store(u8::from(up), Relaxed);
            return up;
        }
        self.link.load(Relaxed) != 0
    }

    fn send(&self, frame: &[u8]) -> Result<(), EthernetError> {
        let mut nic = self.nic.try_lock().ok_or(EthernetError::Busy)?;
        let nic = nic.as_mut().ok_or(EthernetError::Failed)?;
        Ok(nic.send(frame)?)
    }

    fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
        Ok(self.receive_timestamped(buffer)?.map(|arrival| arrival.length))
    }

    fn ptp_clock(&self) -> Option<&'static dyn PtpClock> {
        None
    }

    fn send_timestamped(&self, frame: &[u8]) -> Result<Option<i64>, EthernetError> {
        if !self.part.has_timestamps() {
            return self.send(frame).map(|()| None);
        }
        let raw = {
            let mut nic = self.nic.try_lock().ok_or(EthernetError::Busy)?;
            let nic = nic.as_mut().ok_or(EthernetError::Failed)?;
            nic.send_stamped(frame)?;
            nic.take_tx_stamp(TX_STAMP_POLLS)
        };
        Ok(raw.map(|raw| self.stamp(raw)))
    }

    fn receive_timestamped(&self, buffer: &mut [u8]) -> Result<Option<Arrival>, EthernetError> {
        let received = {
            let mut nic = self.nic.try_lock().ok_or(EthernetError::Busy)?;
            let nic = nic.as_mut().ok_or(EthernetError::Failed)?;
            nic.receive(buffer)?
        };
        Ok(received.map(|received| Arrival {
            length: received.length,
            timestamp: received.timestamp.map(|raw| self.stamp(raw)),
        }))
    }

    fn set_multicast_filter(&self, groups: Option<&[[u8; 6]]>) -> Result<(), EthernetError> {
        let mut nic = self.nic.try_lock().ok_or(EthernetError::Busy)?;
        nic.as_mut().ok_or(EthernetError::Failed)?.set_multicast(groups);
        Ok(())
    }

    fn timestamp_kind(&self, first_byte: u8) {
        if let Some(mut nic) = self.nic.try_lock()
            && let Some(nic) = nic.as_mut()
        {
            nic.set_rx_stamp_kind(first_byte);
        }
    }

    fn set_wake(&self, wake: &'static fn()) {
        self.wake.set(wake);
    }

    fn interrupts(&self) -> u32 {
        self.interrupt_count()
    }
}

impl PtpClock for Card {
    fn set(&self, time: i64) {
        let local = self.local();
        self.set_at(local, time);
    }

    fn adjust(&self, offset: i64) {
        self.clock.with(|clock| clock.step(offset));
    }

    fn adjust_rate(&self, scaled_ppm: i64) -> Result<(), PtpClockError> {
        let timinca = Systim::timinca(scaled_ppm).ok_or(PtpClockError::OutOfRange)?;
        let base = self.registers.load(Relaxed);
        if base == 0 {
            return Err(PtpClockError::Busy);
        }
        let mut regs = Mmio(base);
        self.clock.with(|clock| {
            let before = clock.read(self.systim_raw(&mut regs));
            regs.write(logic::TIMINCA, timinca);
            if self.timinca_jumps {
                let after = clock.read(self.systim_raw(&mut regs));
                let again = clock.read(self.systim_raw(&mut regs));
                clock.take_out_jump(before, after, again);
            }
            clock.set_scaled_ppm(scaled_ppm);
        });
        Ok(())
    }

    fn rate(&self) -> i64 {
        self.clock.with(|clock| clock.scaled_ppm())
    }

    fn local(&self) -> i64 {
        let base = self.registers.load(Relaxed);
        if base == 0 {
            return 0;
        }
        let mut regs = Mmio(base);
        self.clock.with(|clock| clock.read(self.systim_raw(&mut regs)))
    }

    fn time_at(&self, local: i64) -> i64 {
        self.clock.with(|clock| clock.time(local))
    }

    fn set_at(&self, local: i64, time: i64) {
        self.clock.with(|clock| clock.set(local, time));
    }
}

macro_rules! define_card {
    ($node:ident, $part:expr, $clock:expr, $jumps:expr) => {
        pub mod $node {
            use super::*;
            use hermes_dt::nodes::$node as node;
            use hermes_kcore::device::Device;

            static BLOCK: DmaBlock<MEMORY> = DmaBlock::new();
            pub static CARD: Card = Card::new(
                $part,
                node::INSTANCE as usize,
                node::BAR_ADDRESS as usize,
                node::IRQ,
                mode_of(node::INTERRUPT_MODE),
                $jumps,
                $clock,
            );
            static API: &'static dyn Ethernet = &Clocked(&CARD);

            fn init(_device: &'static Device) -> Result<(), i32> {
                CARD.init(&BLOCK)
            }

            /// Whether or not it was this controller: the line may be shared.
            pub fn on_interrupt(_arg: usize) -> IrqClaim {
                CARD.on_interrupt()
            }

            /// The card, with its clock if that's built.
            struct Clocked(&'static Card);

            impl Ethernet for Clocked {
                fn mac_address(&self) -> [u8; 6] {
                    self.0.mac_address()
                }
                fn link_up(&self) -> bool {
                    self.0.link_up()
                }
                fn send(&self, frame: &[u8]) -> Result<(), EthernetError> {
                    self.0.send(frame)
                }
                fn receive(&self, buffer: &mut [u8]) -> Result<Option<usize>, EthernetError> {
                    self.0.receive(buffer)
                }
                fn ptp_clock(&self) -> Option<&'static dyn PtpClock> {
                    if $clock { Some(self.0) } else { None }
                }
                fn send_timestamped(&self, frame: &[u8]) -> Result<Option<i64>, EthernetError> {
                    if $clock { self.0.send_timestamped(frame) } else { self.0.send(frame).map(|()| None) }
                }
                fn receive_timestamped(&self, buffer: &mut [u8]) -> Result<Option<Arrival>, EthernetError> {
                    let arrival = self.0.receive_timestamped(buffer)?;
                    Ok(if $clock { arrival } else { arrival.map(|a| Arrival { timestamp: None, ..a }) })
                }
                fn timestamp_kind(&self, first_byte: u8) {
                    self.0.timestamp_kind(first_byte)
                }
                fn set_multicast_filter(&self, groups: Option<&[[u8; 6]]>) -> Result<(), EthernetError> {
                    self.0.set_multicast_filter(groups)
                }
                fn set_wake(&self, wake: &'static fn()) {
                    self.0.set_wake(wake)
                }
                fn interrupts(&self) -> u32 {
                    self.0.interrupts()
                }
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

#[cfg(CONFIG_ETH_E1000E)]
macro_rules! define_e1000e {
    ($node:ident) => {
        define_card!(
            $node,
            Part::I82574,
            cfg!(CONFIG_ETH_E1000E_PTP_CLOCK),
            hermes_dt::nodes::$node::HERMES_SYSTIM_JUMPS_ON_TIMINCA
        );
    };
}

#[cfg(CONFIG_ETH_E1000E)]
hermes_dt::dt_foreach_okay_intel_e1000e!(define_e1000e);

#[cfg(CONFIG_ETH_IGB)]
macro_rules! define_igb {
    ($node:ident) => {
        define_card!(
            $node,
            Part::I82576,
            cfg!(CONFIG_ETH_IGB_PTP_CLOCK),
            hermes_dt::nodes::$node::HERMES_SYSTIM_JUMPS_ON_TIMINCA
        );
    };
}

#[cfg(CONFIG_ETH_IGB)]
hermes_dt::dt_foreach_okay_intel_igb!(define_igb);

#[cfg(CONFIG_ETH_E1000)]
macro_rules! define_e1000 {
    ($node:ident) => {
        define_card!($node, Part::I82540, false, false);
    };
}

#[cfg(CONFIG_ETH_E1000)]
hermes_dt::dt_foreach_okay_intel_e1000!(define_e1000);
