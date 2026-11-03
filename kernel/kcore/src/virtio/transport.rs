//! The two ways of reaching a virtio device: registers in memory, and PCI's capabilities pointing
//! at registers in one of its memory windows. Only the modern forms of each: QEMU's MMIO transport
//! is legacy unless told otherwise, with `-global virtio-mmio.force-legacy=false`.

use super::queue::RingAddresses;
use super::{Transport, VirtioError};

/// A window of device registers, with volatile access of exactly the width asked for.
pub trait Registers {
    /// How many times to look for a device to have finished before giving up.
    const POLLS: u32;
    fn read8(&self, offset: usize) -> u8;
    fn read16(&self, offset: usize) -> u16;
    fn read32(&self, offset: usize) -> u32;
    fn write8(&mut self, offset: usize, value: u8);
    fn write16(&mut self, offset: usize, value: u16);
    fn write32(&mut self, offset: usize, value: u32);
}

const MMIO_MAGIC: usize = 0x000;
const MMIO_VERSION: usize = 0x004;
const MMIO_DEVICE_ID: usize = 0x008;
const MMIO_DEVICE_FEATURES: usize = 0x010;
const MMIO_DEVICE_FEATURES_SEL: usize = 0x014;
const MMIO_DRIVER_FEATURES: usize = 0x020;
const MMIO_DRIVER_FEATURES_SEL: usize = 0x024;
const MMIO_QUEUE_SEL: usize = 0x030;
const MMIO_QUEUE_NUM_MAX: usize = 0x034;
const MMIO_QUEUE_NUM: usize = 0x038;
const MMIO_QUEUE_READY: usize = 0x044;
const MMIO_QUEUE_NOTIFY: usize = 0x050;
const MMIO_INTERRUPT_STATUS: usize = 0x060;
const MMIO_INTERRUPT_ACK: usize = 0x064;
const MMIO_STATUS: usize = 0x070;
const MMIO_QUEUE_DESC: usize = 0x080;
const MMIO_QUEUE_AVAIL: usize = 0x090;
const MMIO_QUEUE_USED: usize = 0x0a0;
const MMIO_GENERATION: usize = 0x0fc;
const MMIO_CONFIG: usize = 0x100;

/// "virt", as the first register reads.
const MMIO_MAGIC_VALUE: u32 = 0x7472_6976;
const MMIO_MODERN: u32 = 2;

/// What's in a slot of the MMIO transport.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MmioProbe {
    /// Nothing that's virtio, or a transport with no device behind it.
    Absent,
    /// A device of this type, that only does the old interface.
    Legacy(u32),
    /// A device of this type that can be used.
    Modern(u32),
}

/// Looks at what's in an MMIO slot, without changing anything.
pub fn mmio_probe<R: Registers>(registers: &R) -> MmioProbe {
    if registers.read32(MMIO_MAGIC) != MMIO_MAGIC_VALUE {
        return MmioProbe::Absent;
    }
    let id = registers.read32(MMIO_DEVICE_ID);
    if id == 0 {
        return MmioProbe::Absent;
    }
    if registers.read32(MMIO_VERSION) == MMIO_MODERN {
        MmioProbe::Modern(id)
    } else {
        MmioProbe::Legacy(id)
    }
}

/// A device on the MMIO transport.
#[derive(Clone, Copy)]
pub struct MmioTransport<R> {
    registers: R,
}

impl<R: Registers> MmioTransport<R> {
    /// For a slot `mmio_probe` has found a modern device in.
    pub fn new(registers: R) -> Self {
        Self { registers }
    }

    fn write_address(&mut self, register: usize, address: u64) {
        self.registers.write32(register, address as u32);
        self.registers.write32(register + 4, (address >> 32) as u32);
    }
}

impl<R: Registers> Transport for MmioTransport<R> {
    const POLLS: u32 = R::POLLS;

    fn device_id(&self) -> u32 {
        self.registers.read32(MMIO_DEVICE_ID)
    }

    fn status(&self) -> u8 {
        self.registers.read32(MMIO_STATUS) as u8
    }

    fn set_status(&mut self, status: u8) {
        self.registers.write32(MMIO_STATUS, u32::from(status));
    }

    fn device_features(&mut self) -> u64 {
        self.registers.write32(MMIO_DEVICE_FEATURES_SEL, 0);
        let low = self.registers.read32(MMIO_DEVICE_FEATURES);
        self.registers.write32(MMIO_DEVICE_FEATURES_SEL, 1);
        let high = self.registers.read32(MMIO_DEVICE_FEATURES);
        u64::from(high) << 32 | u64::from(low)
    }

    fn set_driver_features(&mut self, features: u64) {
        self.registers.write32(MMIO_DRIVER_FEATURES_SEL, 0);
        self.registers.write32(MMIO_DRIVER_FEATURES, features as u32);
        self.registers.write32(MMIO_DRIVER_FEATURES_SEL, 1);
        self.registers.write32(MMIO_DRIVER_FEATURES, (features >> 32) as u32);
    }

    fn queue_max(&mut self, queue: u16) -> u16 {
        self.registers.write32(MMIO_QUEUE_SEL, u32::from(queue));
        self.registers.read32(MMIO_QUEUE_NUM_MAX).min(u32::from(u16::MAX)) as u16
    }

    fn enable_queue(&mut self, queue: u16, size: u16, rings: RingAddresses) -> Result<(), VirtioError> {
        self.registers.write32(MMIO_QUEUE_SEL, u32::from(queue));
        self.registers.write32(MMIO_QUEUE_NUM, u32::from(size));
        self.write_address(MMIO_QUEUE_DESC, rings.desc);
        self.write_address(MMIO_QUEUE_AVAIL, rings.avail);
        self.write_address(MMIO_QUEUE_USED, rings.used);
        self.registers.write32(MMIO_QUEUE_READY, 1);
        Ok(())
    }

    fn notify(&mut self, queue: u16) {
        self.registers.write32(MMIO_QUEUE_NOTIFY, u32::from(queue));
    }

    fn take_interrupt(&mut self) -> u32 {
        let status = self.registers.read32(MMIO_INTERRUPT_STATUS);
        if status != 0 {
            self.registers.write32(MMIO_INTERRUPT_ACK, status);
        }
        status
    }

    fn config_generation(&self) -> u32 {
        self.registers.read32(MMIO_GENERATION)
    }

    fn config8(&self, offset: usize) -> u8 {
        self.registers.read8(MMIO_CONFIG + offset)
    }

    fn config16(&self, offset: usize) -> u16 {
        self.registers.read16(MMIO_CONFIG + offset)
    }

    fn config32(&self, offset: usize) -> u32 {
        self.registers.read32(MMIO_CONFIG + offset)
    }

    fn set_config8(&mut self, offset: usize, value: u8) {
        self.registers.write8(MMIO_CONFIG + offset, value);
    }
}

/// A device's PCI configuration space, which is only ever read here.
pub trait ConfigSpace {
    fn read8(&self, offset: usize) -> u8;
    fn read32(&self, offset: usize) -> u32;
}

const PCI_STATUS: usize = 0x06;
const PCI_STATUS_HAS_CAPABILITIES: u8 = 1 << 4;
const PCI_CAPABILITIES: usize = 0x34;
const PCI_CAP_VENDOR: u8 = 0x09;
/// The first offset after the standard header.
const PCI_CAP_MIN: usize = 0x40;
/// Past this a capability's fields would no longer fit in a function's old 256 bytes.
const PCI_CAP_MAX: usize = 0x100 - VIRTIO_CAP_SIZE;
/// More than this and the list has gone round in a circle.
const PCI_CAP_LIMIT: usize = (0x100 - PCI_CAP_MIN) / 4;

const VIRTIO_CAP_SIZE: usize = 16;
const VIRTIO_NOTIFY_CAP_SIZE: usize = 20;
const CAP_LEN: usize = 2;
const CAP_TYPE: usize = 3;
const CAP_BAR: usize = 4;
const CAP_OFFSET: usize = 8;
const CAP_LENGTH: usize = 12;
const CAP_NOTIFY_MULTIPLIER: usize = 16;
const CAP_COMMON: u8 = 1;
const CAP_NOTIFY: u8 = 2;
const CAP_ISR: u8 = 3;
const CAP_DEVICE: u8 = 4;
/// A window is at most this many, of six in a function.
const BAR_COUNT: u8 = 6;

/// The registers a function's common structure has to hold.
const COMMON_SIZE: u32 = 0x38;

/// A window of a memory region, as a capability describes it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Area {
    pub offset: u32,
    pub length: u32,
}

/// What a modern function's capabilities say about where its registers are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PciLayout {
    /// The one memory region they're all in.
    pub bar: u8,
    pub common: Area,
    pub notify: Area,
    pub notify_multiplier: u32,
    /// Empty for a device with no configuration.
    pub device: Area,
    /// The byte that says why it interrupted, and reading clears. Empty if there's none in the same region,
    /// which only a driver that waits for interrupts needs.
    pub isr: Area,
}

impl PciLayout {
    /// Checks that everything is inside a memory region of this size, as it has been told.
    pub fn check(&self, bar_size: u64) -> Result<(), VirtioError> {
        for area in [self.common, self.notify, self.device, self.isr] {
            if u64::from(area.offset) + u64::from(area.length) > bar_size {
                return Err(VirtioError::Corrupt);
            }
        }
        if self.common.length < COMMON_SIZE {
            return Err(VirtioError::Corrupt);
        }
        Ok(())
    }
}

/// Walks a function's capability list. The list is in the device's hands, and it could be a loop,
/// or point out of bounds, or describe a window that isn't there, none of which is taken on trust.
///
/// `Unsupported` means a function that doesn't do the modern interface, or that splits its
/// registers between memory regions, which this doesn't do. QEMU's don't, by default.
pub fn pci_parse<C: ConfigSpace>(config: &C) -> Result<PciLayout, VirtioError> {
    if config.read8(PCI_STATUS) & PCI_STATUS_HAS_CAPABILITIES == 0 {
        return Err(VirtioError::Unsupported);
    }
    let mut common = None;
    let mut notify = None;
    let mut device = None;
    let mut isr = None;
    let mut at = usize::from(config.read8(PCI_CAPABILITIES));
    for _ in 0..PCI_CAP_LIMIT {
        at &= !3;
        if at == 0 {
            break;
        }
        if !(PCI_CAP_MIN..=PCI_CAP_MAX).contains(&at) {
            return Err(VirtioError::Corrupt);
        }
        if config.read8(at) == PCI_CAP_VENDOR {
            let length = usize::from(config.read8(at + CAP_LEN));
            let kind = config.read8(at + CAP_TYPE);
            let bar = config.read8(at + CAP_BAR);
            let area = Area {
                offset: config.read32(at + CAP_OFFSET),
                length: config.read32(at + CAP_LENGTH),
            };
            // Capabilities for other things, or other BARs, are simply passed over: there can be
            // several of a kind, and a driver is to use the first it understands.
            if length >= VIRTIO_CAP_SIZE && bar < BAR_COUNT {
                match kind {
                    CAP_COMMON if common.is_none() => common = Some((bar, area)),
                    CAP_DEVICE if device.is_none() => device = Some((bar, area)),
                    CAP_ISR if isr.is_none() => isr = Some((bar, area)),
                    CAP_NOTIFY
                        if notify.is_none()
                            && length >= VIRTIO_NOTIFY_CAP_SIZE
                            && at + VIRTIO_NOTIFY_CAP_SIZE <= 0x100 =>
                    {
                        notify = Some((bar, area, config.read32(at + CAP_NOTIFY_MULTIPLIER)));
                    }
                    _ => {}
                }
            }
        }
        at = usize::from(config.read8(at + 1));
    }
    let ((bar, common), (notify_bar, notify, notify_multiplier)) = match (common, notify) {
        (Some(common), Some(notify)) => (common, notify),
        _ => return Err(VirtioError::Unsupported),
    };
    let device = match device {
        Some((device_bar, _)) if device_bar != bar => return Err(VirtioError::Unsupported),
        Some((_, area)) => area,
        None => Area::default(),
    };
    if notify_bar != bar {
        return Err(VirtioError::Unsupported);
    }
    let isr = match isr {
        Some((isr_bar, area)) if isr_bar == bar => area,
        _ => Area::default(),
    };
    Ok(PciLayout {
        bar,
        common,
        notify,
        notify_multiplier,
        device,
        isr,
    })
}

const COMMON_DEVICE_FEATURE_SELECT: usize = 0x00;
const COMMON_DEVICE_FEATURE: usize = 0x04;
const COMMON_DRIVER_FEATURE_SELECT: usize = 0x08;
const COMMON_DRIVER_FEATURE: usize = 0x0c;
const COMMON_NUM_QUEUES: usize = 0x12;
const COMMON_STATUS: usize = 0x14;
const COMMON_GENERATION: usize = 0x15;
const COMMON_QUEUE_SELECT: usize = 0x16;
const COMMON_QUEUE_SIZE: usize = 0x18;
const COMMON_QUEUE_ENABLE: usize = 0x1c;
const COMMON_QUEUE_NOTIFY_OFF: usize = 0x1e;
const COMMON_QUEUE_DESC: usize = 0x20;
const COMMON_QUEUE_AVAIL: usize = 0x28;
const COMMON_QUEUE_USED: usize = 0x30;

/// No driver here uses more queues than this: a sound device has four.
const PCI_QUEUES: usize = 4;

/// A device on PCI, with its memory region mapped by whoever made this.
#[derive(Clone, Copy)]
pub struct PciTransport<R> {
    registers: R,
    layout: PciLayout,
    id: u32,
    notify_offsets: [u32; PCI_QUEUES],
}

impl<R: Registers> PciTransport<R> {
    /// `layout` has to have passed `check` against the size of the region `registers` shows.
    pub fn new(registers: R, layout: PciLayout, id: u32) -> Self {
        Self {
            registers,
            layout,
            id,
            notify_offsets: [0; PCI_QUEUES],
        }
    }

    fn common(&self) -> usize {
        self.layout.common.offset as usize
    }

    fn write_address(&mut self, register: usize, address: u64) {
        let at = self.common() + register;
        self.registers.write32(at, address as u32);
        self.registers.write32(at + 4, (address >> 32) as u32);
    }

    /// Past the end of the structure a device described, configuration just reads as zero.
    fn config_at(&self, offset: usize, width: usize) -> Option<usize> {
        (offset + width <= self.layout.device.length as usize).then_some(self.layout.device.offset as usize + offset)
    }
}

impl<R: Registers> Transport for PciTransport<R> {
    const POLLS: u32 = R::POLLS;

    fn device_id(&self) -> u32 {
        self.id
    }

    fn status(&self) -> u8 {
        self.registers.read8(self.common() + COMMON_STATUS)
    }

    fn set_status(&mut self, status: u8) {
        let at = self.common() + COMMON_STATUS;
        self.registers.write8(at, status);
    }

    fn device_features(&mut self) -> u64 {
        let common = self.common();
        self.registers.write32(common + COMMON_DEVICE_FEATURE_SELECT, 0);
        let low = self.registers.read32(common + COMMON_DEVICE_FEATURE);
        self.registers.write32(common + COMMON_DEVICE_FEATURE_SELECT, 1);
        let high = self.registers.read32(common + COMMON_DEVICE_FEATURE);
        u64::from(high) << 32 | u64::from(low)
    }

    fn set_driver_features(&mut self, features: u64) {
        let common = self.common();
        self.registers.write32(common + COMMON_DRIVER_FEATURE_SELECT, 0);
        self.registers.write32(common + COMMON_DRIVER_FEATURE, features as u32);
        self.registers.write32(common + COMMON_DRIVER_FEATURE_SELECT, 1);
        self.registers
            .write32(common + COMMON_DRIVER_FEATURE, (features >> 32) as u32);
    }

    fn queue_max(&mut self, queue: u16) -> u16 {
        let common = self.common();
        if queue >= self.registers.read16(common + COMMON_NUM_QUEUES) {
            return 0;
        }
        self.registers.write16(common + COMMON_QUEUE_SELECT, queue);
        self.registers.read16(common + COMMON_QUEUE_SIZE)
    }

    fn enable_queue(&mut self, queue: u16, size: u16, rings: RingAddresses) -> Result<(), VirtioError> {
        let common = self.common();
        let index = usize::from(queue);
        if index >= PCI_QUEUES {
            return Err(VirtioError::Unsupported);
        }
        self.registers.write16(common + COMMON_QUEUE_SELECT, queue);
        // Where to write a notification is the device's word against what it said was its window.
        let off = u64::from(self.registers.read16(common + COMMON_QUEUE_NOTIFY_OFF));
        let at = off * u64::from(self.layout.notify_multiplier);
        if at + 2 > u64::from(self.layout.notify.length) {
            return Err(VirtioError::Corrupt);
        }
        self.notify_offsets[index] = at as u32;
        self.registers.write16(common + COMMON_QUEUE_SIZE, size);
        self.write_address(COMMON_QUEUE_DESC, rings.desc);
        self.write_address(COMMON_QUEUE_AVAIL, rings.avail);
        self.write_address(COMMON_QUEUE_USED, rings.used);
        self.registers.write16(common + COMMON_QUEUE_ENABLE, 1);
        Ok(())
    }

    fn notify(&mut self, queue: u16) {
        let index = usize::from(queue);
        if let Some(&offset) = self.notify_offsets.get(index) {
            let at = self.layout.notify.offset as usize + offset as usize;
            self.registers.write16(at, queue);
        }
    }

    fn take_interrupt(&mut self) -> u32 {
        // Reading it is what clears it, and lowers INTx.
        if self.layout.isr.length == 0 {
            return 0;
        }
        u32::from(self.registers.read8(self.layout.isr.offset as usize))
    }

    fn config_generation(&self) -> u32 {
        u32::from(self.registers.read8(self.common() + COMMON_GENERATION))
    }

    fn config8(&self, offset: usize) -> u8 {
        self.config_at(offset, 1).map_or(0, |at| self.registers.read8(at))
    }

    fn config16(&self, offset: usize) -> u16 {
        self.config_at(offset, 2).map_or(0, |at| self.registers.read16(at))
    }

    fn config32(&self, offset: usize) -> u32 {
        self.config_at(offset, 4).map_or(0, |at| self.registers.read32(at))
    }

    fn set_config8(&mut self, offset: usize, value: u8) {
        if let Some(at) = self.config_at(offset, 1) {
            self.registers.write8(at, value);
        }
    }
}

/// A device on either transport, for a driver that takes whichever it finds.
#[derive(Clone, Copy)]
pub enum AnyTransport<R> {
    Mmio(MmioTransport<R>),
    Pci(PciTransport<R>),
}

macro_rules! either {
    ($self:expr, $transport:ident => $body:expr) => {
        match $self {
            AnyTransport::Mmio($transport) => $body,
            AnyTransport::Pci($transport) => $body,
        }
    };
}

impl<R: Registers> Transport for AnyTransport<R> {
    const POLLS: u32 = R::POLLS;

    fn device_id(&self) -> u32 {
        either!(self, t => t.device_id())
    }

    fn status(&self) -> u8 {
        either!(self, t => t.status())
    }

    fn set_status(&mut self, status: u8) {
        either!(self, t => t.set_status(status))
    }

    fn device_features(&mut self) -> u64 {
        either!(self, t => t.device_features())
    }

    fn set_driver_features(&mut self, features: u64) {
        either!(self, t => t.set_driver_features(features))
    }

    fn queue_max(&mut self, queue: u16) -> u16 {
        either!(self, t => t.queue_max(queue))
    }

    fn enable_queue(&mut self, queue: u16, size: u16, rings: RingAddresses) -> Result<(), VirtioError> {
        either!(self, t => t.enable_queue(queue, size, rings))
    }

    fn notify(&mut self, queue: u16) {
        either!(self, t => t.notify(queue))
    }

    fn take_interrupt(&mut self) -> u32 {
        either!(self, t => t.take_interrupt())
    }

    fn config_generation(&self) -> u32 {
        either!(self, t => t.config_generation())
    }

    fn config8(&self, offset: usize) -> u8 {
        either!(self, t => t.config8(offset))
    }

    fn config16(&self, offset: usize) -> u16 {
        either!(self, t => t.config16(offset))
    }

    fn config32(&self, offset: usize) -> u32 {
        either!(self, t => t.config32(offset))
    }

    fn set_config8(&mut self, offset: usize, value: u8) {
        either!(self, t => t.set_config8(offset, value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    /// A configuration space with a list of capabilities at chosen places.
    struct Config([u8; 256]);

    impl ConfigSpace for Config {
        fn read8(&self, offset: usize) -> u8 {
            self.0[offset]
        }
        fn read32(&self, offset: usize) -> u32 {
            u32::from_le_bytes(self.0[offset..offset + 4].try_into().unwrap())
        }
    }

    /// `(place, type, bar, offset, length, multiplier)`
    type Cap = (usize, u8, u8, u32, u32, u32);

    fn config(caps: &[Cap]) -> Config {
        let mut bytes = [0u8; 256];
        bytes[PCI_STATUS] = PCI_STATUS_HAS_CAPABILITIES;
        bytes[PCI_CAPABILITIES] = caps.first().map_or(0, |c| c.0 as u8);
        for (index, cap) in caps.iter().enumerate() {
            let &(at, kind, bar, offset, length, multiplier) = cap;
            bytes[at] = PCI_CAP_VENDOR;
            bytes[at + 1] = caps.get(index + 1).map_or(0, |c| c.0 as u8);
            bytes[at + CAP_LEN] = if kind == CAP_NOTIFY { 20 } else { 16 };
            bytes[at + CAP_TYPE] = kind;
            bytes[at + CAP_BAR] = bar;
            bytes[at + 8..at + 12].copy_from_slice(&offset.to_le_bytes());
            bytes[at + 12..at + 16].copy_from_slice(&length.to_le_bytes());
            if kind == CAP_NOTIFY {
                bytes[at + 16..at + 20].copy_from_slice(&multiplier.to_le_bytes());
            }
        }
        Config(bytes)
    }

    const GOOD: [Cap; 3] = [
        (0x40, CAP_COMMON, 4, 0x0000, 0x1000, 0),
        (0x50, CAP_DEVICE, 4, 0x2000, 0x1000, 0),
        (0x60, CAP_NOTIFY, 4, 0x3000, 0x1000, 4),
    ];

    #[test]
    fn a_normal_list_is_understood() {
        let layout = pci_parse(&config(&GOOD)).unwrap();
        assert_eq!(layout.bar, 4);
        assert_eq!(
            layout.common,
            Area {
                offset: 0,
                length: 0x1000
            }
        );
        assert_eq!(
            layout.device,
            Area {
                offset: 0x2000,
                length: 0x1000
            }
        );
        assert_eq!(
            layout.notify,
            Area {
                offset: 0x3000,
                length: 0x1000
            }
        );
        assert_eq!(layout.notify_multiplier, 4);
        assert_eq!(layout.check(0x4000), Ok(()));
    }

    #[test]
    fn other_capabilities_are_stepped_over() {
        let mut caps = config(&GOOD);
        // A power management capability in front, as real devices have.
        caps.0[0x80] = 0x01;
        caps.0[0x81] = 0x40;
        caps.0[PCI_CAPABILITIES] = 0x80;
        assert_eq!(pci_parse(&caps).unwrap().notify_multiplier, 4);
    }

    #[test]
    fn the_first_of_a_kind_wins() {
        let mut caps = GOOD.to_vec();
        caps.push((0x70, CAP_COMMON, 1, 0x9000, 0x1000, 0));
        assert_eq!(pci_parse(&config(&caps)).unwrap().common.offset, 0);
    }

    #[test]
    fn no_capability_list_means_no_modern_interface() {
        let mut caps = config(&GOOD);
        caps.0[PCI_STATUS] = 0;
        assert_eq!(pci_parse(&caps), Err(VirtioError::Unsupported));
        assert_eq!(pci_parse(&config(&[])), Err(VirtioError::Unsupported));
    }

    #[test]
    fn missing_structures_are_refused() {
        assert_eq!(pci_parse(&config(&GOOD[1..])), Err(VirtioError::Unsupported));
        assert_eq!(pci_parse(&config(&GOOD[..2])), Err(VirtioError::Unsupported));
    }

    #[test]
    fn a_device_structure_is_not_needed() {
        let caps = [GOOD[0], GOOD[2]];
        assert_eq!(pci_parse(&config(&caps)).unwrap().device, Area::default());
    }

    #[test]
    fn a_loop_in_the_list_ends() {
        let mut caps = config(&GOOD);
        caps.0[0x60 + 1] = 0x40;
        assert!(pci_parse(&caps).is_ok());
        let mut only = config(&[(0x40, 0x7f, 0, 0, 0, 0)]);
        only.0[0x41] = 0x40;
        assert_eq!(pci_parse(&only), Err(VirtioError::Unsupported));
    }

    #[test]
    fn pointers_out_of_range_are_refused() {
        for bad in [0x04, 0x3c, 0xf4, 0xfc] {
            let mut caps = config(&GOOD);
            caps.0[0x40 + 1] = bad;
            assert_eq!(pci_parse(&caps), Err(VirtioError::Corrupt), "{bad:#x}");
        }
    }

    #[test]
    fn a_bar_that_doesnt_exist_is_passed_over() {
        let caps = [(0x40, CAP_COMMON, 6, 0, 0x1000, 0), GOOD[1], GOOD[2]];
        assert_eq!(pci_parse(&config(&caps)), Err(VirtioError::Unsupported));
    }

    #[test]
    fn a_short_capability_is_passed_over() {
        let mut caps = config(&GOOD);
        caps.0[0x40 + CAP_LEN] = 15;
        assert_eq!(pci_parse(&caps), Err(VirtioError::Unsupported));
        let mut caps = config(&GOOD);
        caps.0[0x60 + CAP_LEN] = 19;
        assert_eq!(pci_parse(&caps), Err(VirtioError::Unsupported));
    }

    #[test]
    fn registers_split_across_regions_are_refused() {
        let caps = [GOOD[0], GOOD[1], (0x60, CAP_NOTIFY, 2, 0, 0x1000, 4)];
        assert_eq!(pci_parse(&config(&caps)), Err(VirtioError::Unsupported));
        let caps = [GOOD[0], (0x50, CAP_DEVICE, 2, 0, 0x1000, 0), GOOD[2]];
        assert_eq!(pci_parse(&config(&caps)), Err(VirtioError::Unsupported));
    }

    #[test]
    fn windows_outside_the_region_are_refused() {
        let good = pci_parse(&config(&GOOD)).unwrap();
        assert_eq!(good.check(0x3fff), Err(VirtioError::Corrupt));
        for area in [
            Area {
                offset: u32::MAX,
                length: 2,
            },
            Area {
                offset: 0x3fff,
                length: 2,
            },
            Area {
                offset: 0,
                length: u32::MAX,
            },
        ] {
            assert_eq!(
                PciLayout { common: area, ..good }.check(0x4000),
                Err(VirtioError::Corrupt),
                "{area:?}"
            );
            assert_eq!(
                PciLayout { notify: area, ..good }.check(0x4000),
                Err(VirtioError::Corrupt),
                "{area:?}"
            );
            assert_eq!(
                PciLayout { device: area, ..good }.check(0x4000),
                Err(VirtioError::Corrupt),
                "{area:?}"
            );
            assert_eq!(
                PciLayout { isr: area, ..good }.check(0x4000),
                Err(VirtioError::Corrupt),
                "{area:?}"
            );
        }
        let short = PciLayout {
            common: Area {
                offset: 0,
                length: COMMON_SIZE - 1,
            },
            ..good
        };
        assert_eq!(short.check(0x4000), Err(VirtioError::Corrupt));
    }

    /// A region of registers that remembers exactly what was done to it.
    #[derive(Default)]
    struct Recording {
        written: Vec<(usize, u32)>,
        reads: std::collections::BTreeMap<usize, u32>,
    }

    impl Registers for Recording {
        const POLLS: u32 = 10;

        fn read8(&self, offset: usize) -> u8 {
            self.reads.get(&offset).copied().unwrap_or(0) as u8
        }
        fn read16(&self, offset: usize) -> u16 {
            self.reads.get(&offset).copied().unwrap_or(0) as u16
        }
        fn read32(&self, offset: usize) -> u32 {
            self.reads.get(&offset).copied().unwrap_or(0)
        }
        fn write8(&mut self, offset: usize, value: u8) {
            self.written.push((offset, value.into()));
        }
        fn write16(&mut self, offset: usize, value: u16) {
            self.written.push((offset, value.into()));
        }
        fn write32(&mut self, offset: usize, value: u32) {
            self.written.push((offset, value));
        }
    }

    const RINGS: RingAddresses = RingAddresses {
        desc: 0x1_2345_0000,
        avail: 0x1_2345_1000,
        used: 0x1_2345_2000,
    };

    fn layout() -> PciLayout {
        pci_parse(&config(&GOOD)).unwrap()
    }

    #[test]
    fn the_interrupt_status_is_found_only_in_the_same_region() {
        let mut caps = GOOD.to_vec();
        caps.push((0x74, CAP_ISR, 4, 0x1000, 4, 0));
        let layout = pci_parse(&config(&caps)).unwrap();
        assert_eq!(
            layout.isr,
            Area {
                offset: 0x1000,
                length: 4
            }
        );
        let mut registers = Recording::default();
        registers.reads.insert(0x1000, 3);
        let mut transport = PciTransport::new(registers, layout, 25);
        assert_eq!(transport.take_interrupt(), 3);
        // Without one, nothing's claimed.
        caps[3].2 = 2;
        let layout = pci_parse(&config(&caps)).unwrap();
        assert_eq!(layout.isr, Area::default());
        let mut registers = Recording::default();
        registers.reads.insert(0, 3);
        assert_eq!(PciTransport::new(registers, layout, 25).take_interrupt(), 0);
    }

    #[test]
    fn an_interrupt_on_mmio_is_acknowledged_with_what_it_was_for() {
        let mut registers = Recording::default();
        registers.reads.insert(MMIO_INTERRUPT_STATUS, 1);
        let mut transport = MmioTransport::new(registers);
        assert_eq!(transport.take_interrupt(), 1);
        assert_eq!(transport.registers.written, vec![(MMIO_INTERRUPT_ACK, 1)]);
        // Nothing to acknowledge is left alone, as the line may be someone else's.
        transport.registers.reads.insert(MMIO_INTERRUPT_STATUS, 0);
        transport.registers.written.clear();
        assert_eq!(transport.take_interrupt(), 0);
        assert!(transport.registers.written.is_empty());
    }

    #[test]
    fn a_notification_goes_where_the_device_said_for_that_queue() {
        let mut registers = Recording::default();
        registers.reads.insert(COMMON_NUM_QUEUES, 2);
        // Both queues read the same register here, as nothing models selecting.
        registers.reads.insert(COMMON_QUEUE_NOTIFY_OFF, 3);
        let mut transport = PciTransport::new(registers, layout(), 2);
        transport.enable_queue(1, 8, RINGS).unwrap();
        transport.registers.written.clear();
        transport.notify(1);
        assert_eq!(transport.registers.written, vec![(0x3000 + 3 * 4, 1)]);
    }

    #[test]
    fn a_notification_outside_its_window_is_refused() {
        let mut registers = Recording::default();
        registers.reads.insert(COMMON_NUM_QUEUES, 2);
        registers.reads.insert(COMMON_QUEUE_NOTIFY_OFF, 0xffff);
        let mut hostile = layout();
        hostile.notify_multiplier = u32::MAX;
        let mut transport = PciTransport::new(registers, hostile, 2);
        assert_eq!(transport.enable_queue(0, 8, RINGS), Err(VirtioError::Corrupt));
        // Right at the end is still fine, for a two-byte write, but not one past it.
        let mut registers = Recording::default();
        registers.reads.insert(COMMON_QUEUE_NOTIFY_OFF, 1);
        let mut edge = layout();
        edge.notify.length = 6;
        assert!(PciTransport::new(registers, edge, 2).enable_queue(0, 8, RINGS).is_ok());
        let mut registers = Recording::default();
        registers.reads.insert(COMMON_QUEUE_NOTIFY_OFF, 1);
        let mut edge = layout();
        edge.notify.length = 5;
        assert_eq!(
            PciTransport::new(registers, edge, 2).enable_queue(0, 8, RINGS),
            Err(VirtioError::Corrupt)
        );
    }

    #[test]
    fn a_queue_the_device_doesnt_have_is_size_zero() {
        let mut registers = Recording::default();
        registers.reads.insert(COMMON_NUM_QUEUES, 1);
        registers.reads.insert(COMMON_QUEUE_SIZE, 64);
        let mut transport = PciTransport::new(registers, layout(), 2);
        assert_eq!(transport.queue_max(0), 64);
        assert_eq!(transport.queue_max(1), 0);
    }

    #[test]
    fn configuration_outside_the_device_structure_reads_as_zero() {
        let mut registers = Recording::default();
        registers.reads.insert(0x2000 + 8, 0xdead_beef);
        registers.reads.insert(0x2000 + 0x1000, 0x1234);
        let transport = PciTransport::new(registers, layout(), 2);
        assert_eq!(transport.config32(8), 0xdead_beef);
        assert_eq!(transport.config32(0x1000), 0);
        assert_eq!(transport.config8(0xffff_ffff), 0);
    }

    #[test]
    fn addresses_are_written_in_two_halves_mmio() {
        let mut transport = MmioTransport::new(Recording::default());
        transport.enable_queue(1, 8, RINGS).unwrap();
        let written = &transport.registers.written;
        for (register, value) in [
            (MMIO_QUEUE_SEL, 1),
            (MMIO_QUEUE_NUM, 8),
            (MMIO_QUEUE_DESC, 0x2345_0000),
            (MMIO_QUEUE_DESC + 4, 1),
            (MMIO_QUEUE_AVAIL, 0x2345_1000),
            (MMIO_QUEUE_AVAIL + 4, 1),
            (MMIO_QUEUE_USED, 0x2345_2000),
            (MMIO_QUEUE_USED + 4, 1),
        ] {
            assert!(written.contains(&(register, value)), "{register:#x}");
        }
        // Ready is last, as the device can start using it from then on.
        assert_eq!(written.last(), Some(&(MMIO_QUEUE_READY, 1)));
    }

    #[test]
    fn addresses_are_written_in_two_halves_pci() {
        let mut registers = Recording::default();
        registers.reads.insert(COMMON_NUM_QUEUES, 1);
        let mut transport = PciTransport::new(registers, layout(), 2);
        transport.enable_queue(0, 8, RINGS).unwrap();
        let written = &transport.registers.written;
        for (register, value) in [
            (COMMON_QUEUE_SIZE, 8),
            (COMMON_QUEUE_DESC, 0x2345_0000),
            (COMMON_QUEUE_DESC + 4, 1),
            (COMMON_QUEUE_AVAIL, 0x2345_1000),
            (COMMON_QUEUE_AVAIL + 4, 1),
            (COMMON_QUEUE_USED, 0x2345_2000),
            (COMMON_QUEUE_USED + 4, 1),
        ] {
            assert!(written.contains(&(register, value)), "{register:#x}");
        }
        assert_eq!(written.last(), Some(&(COMMON_QUEUE_ENABLE, 1)));
    }

    #[test]
    fn a_slot_is_told_apart_by_what_it_reads() {
        let mut absent = Recording::default();
        assert_eq!(mmio_probe(&absent), MmioProbe::Absent);
        absent.reads.insert(MMIO_MAGIC, MMIO_MAGIC_VALUE);
        absent.reads.insert(MMIO_VERSION, MMIO_MODERN);
        assert_eq!(mmio_probe(&absent), MmioProbe::Absent);
        let mut present = absent;
        present.reads.insert(MMIO_DEVICE_ID, 4);
        assert_eq!(mmio_probe(&present), MmioProbe::Modern(4));
        present.reads.insert(MMIO_VERSION, 1);
        assert_eq!(mmio_probe(&present), MmioProbe::Legacy(4));
    }
}
