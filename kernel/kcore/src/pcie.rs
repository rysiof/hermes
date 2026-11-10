//! PCI Express with no hardware in sight: walking a hierarchy, giving bridges bus numbers, sizing a
//! function's regions and placing them. A driver only has to open the configuration space.
//!
//! What a function reports isn't believed further than it has to be: capability lists can loop and point
//! anywhere, and a hierarchy deeper than [`MAX_DEPTH`] or wider than the buses there are stops being
//! walked rather than running on.

const ID: u16 = 0x00;
const COMMAND: u16 = 0x04;
const CLASS: u16 = 0x08;
const HEADER: u16 = 0x0c;
const BAR0: u16 = 0x10;
const CAPABILITY_POINTER: u16 = 0x34;
const INTERRUPT: u16 = 0x3c;
const STATUS_HAS_CAPABILITIES: u32 = 1 << 20;
const BUS_NUMBERS: u16 = 0x18;
const BRIDGE_IO: u16 = 0x1c;
const BRIDGE_MEMORY: u16 = 0x20;
const BRIDGE_PREFETCH: u16 = 0x24;
const BRIDGE_PREFETCH_BASE_HIGH: u16 = 0x28;
const BRIDGE_PREFETCH_LIMIT_HIGH: u16 = 0x2c;
const BRIDGE_IO_HIGH: u16 = 0x30;

const HEADER_TYPE_MASK: u32 = 0x7f << 16;
const HEADER_BRIDGE: u32 = 1 << 16;
const HEADER_MULTIFUNCTION: u32 = 0x80 << 16;
const NORMAL_BARS: u8 = 6;
const BRIDGE_BARS: u8 = 2;

pub const COMMAND_IO: u16 = 1 << 0;
pub const COMMAND_MEMORY: u16 = 1 << 1;
pub const COMMAND_BUS_MASTER: u16 = 1 << 2;
pub const COMMAND_INTX_DISABLE: u16 = 1 << 10;

const BAR_IO: u32 = 1;
const BAR_64_BIT: u32 = 0b100;
const BAR_PREFETCHABLE: u32 = 0b1000;

/// A memory region behind a bridge is placed in units of this, and I/O in units of the other.
const BRIDGE_MEMORY_GRAIN: u64 = 1 << 20;
const BRIDGE_IO_GRAIN: u64 = 1 << 12;

/// How many bridges deep this goes. The bus numbers run out soon enough anyway, but only on a sane tree.
pub const MAX_DEPTH: u8 = 8;
/// Each capability is at least 4 bytes long, in 192 bytes that can have them.
const MAX_CAPABILITIES: usize = 48;

pub const SLOTS: u8 = 32;
pub const FUNCTIONS: u8 = 8;

/// A function's place, as PCI's configuration cycles address it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bdf {
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
}

impl Bdf {
    pub const fn new(bus: u8, slot: u8, function: u8) -> Self {
        Self { bus, slot, function }
    }

    /// Where its 4 KiB of registers are from the start of an ECAM region.
    pub const fn ecam_offset(self) -> usize {
        (self.bus as usize) << 20 | (self.slot as usize) << 15 | (self.function as usize) << 12
    }
}

/// The way into every function's configuration registers. Offsets are always aligned to 4.
pub trait ConfigSpace {
    fn read32(&mut self, bdf: Bdf, register: u16) -> u32;
    fn write32(&mut self, bdf: Bdf, register: u16, value: u32);
}

/// Why something couldn't be placed or found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PcieError {
    /// There's no such function, or no such region on it.
    NotFound,
    /// A region doesn't fit in what's left of its window.
    NoSpace,
    /// A region says something a region can't, like a size that isn't a power of two.
    Malformed,
    /// There are more buses than the configuration space has room for, or too many bridges in a row.
    TooManyBuses,
}

/// One of a function's regions, as it asks for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bar {
    pub index: u8,
    pub kind: BarKind,
    pub size: u64,
    /// Where it is now. Zero can mean nobody placed it, so it's only worth anything if this
    /// software or firmware it trusts did.
    pub address: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarKind {
    Io,
    Memory32 { prefetchable: bool },
    Memory64 { prefetchable: bool },
}

impl BarKind {
    fn is_64(self) -> bool {
        matches!(self, BarKind::Memory64 { .. })
    }
}

/// A function that answered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Function {
    pub bdf: Bdf,
    pub vendor: u16,
    pub device: u16,
    /// Base class, subclass and programming interface.
    pub class: u32,
    pub is_bridge: bool,
}

fn function_at(config: &mut impl ConfigSpace, bdf: Bdf) -> Option<Function> {
    let id = config.read32(bdf, ID);
    if id as u16 == u16::MAX || id as u16 == 0 {
        return None;
    }
    let header = config.read32(bdf, HEADER);
    Some(Function {
        bdf,
        vendor: id as u16,
        device: (id >> 16) as u16,
        class: config.read32(bdf, CLASS) >> 8,
        is_bridge: header & HEADER_TYPE_MASK == HEADER_BRIDGE,
    })
}

/// Every function on one bus, in order, as a real scan does: function 0 has to answer for a slot to be
/// there, and the others are only looked at if it says it has any.
pub fn scan_bus(config: &mut impl ConfigSpace, bus: u8, visit: &mut impl FnMut(&mut dyn ReadConfig, Function)) {
    for slot in 0..SLOTS {
        let first = Bdf::new(bus, slot, 0);
        if function_at(config, first).is_none() {
            continue;
        }
        let functions = if config.read32(first, HEADER) & HEADER_MULTIFUNCTION != 0 {
            FUNCTIONS
        } else {
            1
        };
        for function in 0..functions {
            let bdf = Bdf::new(bus, slot, function);
            if let Some(found) = function_at(config, bdf) {
                visit(&mut Reader(&mut *config), found);
            }
        }
    }
}

/// Looking without touching, for what a walk over the tree visits.
pub trait ReadConfig {
    fn read(&mut self, bdf: Bdf, register: u16) -> u32;
}

struct Reader<'a, C>(&'a mut C);

impl<C: ConfigSpace> ReadConfig for Reader<'_, C> {
    fn read(&mut self, bdf: Bdf, register: u16) -> u32 {
        self.0.read32(bdf, register)
    }
}

/// Every function that's reachable, through whatever bus numbers bridges have now, and changing nothing.
/// A bridge pointing back at or above its own bus isn't followed, so a tree can't make this go round.
pub fn visit_tree(config: &mut impl ConfigSpace, visit: &mut impl FnMut(Function)) {
    visit_bus(config, 0, 0, visit);
}

fn visit_bus(config: &mut impl ConfigSpace, bus: u8, depth: u8, visit: &mut impl FnMut(Function)) {
    let mut behind = [0u8; 8];
    let mut count = 0;
    scan_bus(config, bus, &mut |reader, function| {
        visit(function);
        if function.is_bridge && count < behind.len() {
            let secondary = (reader.read(function.bdf, BUS_NUMBERS) >> 8) as u8;
            if secondary > bus {
                behind[count] = secondary;
                count += 1;
            }
        }
    });
    if depth + 1 < MAX_DEPTH {
        for secondary in &behind[..count] {
            visit_bus(config, *secondary, depth + 1, visit);
        }
    }
}

/// A piece of address space to place regions in, handed out upwards with each aligned to its own size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Window {
    next: u64,
    end: u64,
}

impl Window {
    pub const fn new(start: u64, size: u64) -> Self {
        Self {
            next: start,
            end: start + size,
        }
    }

    pub const fn empty() -> Self {
        Self { next: 0, end: 0 }
    }

    pub fn take(&mut self, size: u64) -> Result<u64, PcieError> {
        if !size.is_power_of_two() {
            return Err(PcieError::Malformed);
        }
        let start = self.next.checked_next_multiple_of(size).ok_or(PcieError::NoSpace)?;
        let end = start.checked_add(size).ok_or(PcieError::NoSpace)?;
        if end > self.end {
            return Err(PcieError::NoSpace);
        }
        self.next = end;
        Ok(start)
    }

    fn align(&mut self, grain: u64) -> Result<(), PcieError> {
        // Past the end isn't a problem until something wants to go there.
        self.next = self.next.checked_next_multiple_of(grain).ok_or(PcieError::NoSpace)?;
        Ok(())
    }

    pub fn next(&self) -> u64 {
        self.next
    }
}

/// Finds out what a region is by what address bits it lets be written, with the function's decoding off
/// so that it doesn't answer somewhere silly meanwhile. It's left as it was. The next index to look
/// at comes back with it, as a 64-bit region takes two.
pub fn read_bar(config: &mut impl ConfigSpace, bdf: Bdf, index: u8) -> Result<(Option<Bar>, u8), PcieError> {
    let register = BAR0 + 4 * u16::from(index);
    let command = config.read32(bdf, COMMAND);
    config.write32(bdf, COMMAND, command & !u32::from(COMMAND_IO | COMMAND_MEMORY));
    let original = config.read32(bdf, register);
    config.write32(bdf, register, u32::MAX);
    let written = config.read32(bdf, register);
    config.write32(bdf, register, original);
    let result = if original & BAR_IO != 0 {
        // The top half of an I/O region's register doesn't have to exist.
        let mask = written & !3;
        let mask = if mask & 0xffff_0000 == 0 {
            mask | 0xffff_0000
        } else {
            mask
        };
        if mask == 0xffff_0000 {
            (None, index + 1)
        } else {
            let bar = Bar {
                index,
                kind: BarKind::Io,
                size: u64::from(!mask) + 1,
                address: u64::from(original & !3),
            };
            (Some(bar), index + 1)
        }
    } else {
        let prefetchable = original & BAR_PREFETCHABLE != 0;
        let low = written & !0xf;
        if original & BAR_64_BIT != 0 {
            let high_register = register + 4;
            let high_original = config.read32(bdf, high_register);
            config.write32(bdf, high_register, u32::MAX);
            let high = config.read32(bdf, high_register);
            config.write32(bdf, high_register, high_original);
            let mask = u64::from(high) << 32 | u64::from(low);
            if mask == 0 {
                (None, index + 2)
            } else {
                let bar = Bar {
                    index,
                    kind: BarKind::Memory64 { prefetchable },
                    size: (!mask).wrapping_add(1),
                    address: u64::from(high_original) << 32 | u64::from(original & !0xf),
                };
                (Some(bar), index + 2)
            }
        } else if low == 0 {
            (None, index + 1)
        } else {
            let bar = Bar {
                index,
                kind: BarKind::Memory32 { prefetchable },
                size: u64::from(!low) + 1,
                address: u64::from(original & !0xf),
            };
            (Some(bar), index + 1)
        }
    };
    config.write32(bdf, COMMAND, command);
    match result {
        (Some(bar), _) if !bar.size.is_power_of_two() => Err(PcieError::Malformed),
        result => Ok(result),
    }
}

fn set_bar(config: &mut impl ConfigSpace, bdf: Bdf, bar: &Bar, address: u64) {
    let register = BAR0 + 4 * u16::from(bar.index);
    let flags = config.read32(bdf, register) & 0xf;
    let flags = if bar.kind == BarKind::Io { flags & 3 } else { flags };
    config.write32(bdf, register, address as u32 | flags);
    if bar.kind.is_64() {
        config.write32(bdf, register + 4, (address >> 32) as u32);
    }
}

/// Where a capability is in the function's configuration registers, by its ID. It walks a list the
/// function wrote, so one that loops or leaves the 256 bytes of registers just ends.
pub fn capability(config: &mut impl ConfigSpace, bdf: Bdf, id: u8) -> Option<u16> {
    if config.read32(bdf, COMMAND) & STATUS_HAS_CAPABILITIES == 0 {
        return None;
    }
    let mut at = config.read32(bdf, CAPABILITY_POINTER) as u16 & 0xfc;
    for _ in 0..MAX_CAPABILITIES {
        if at < 0x40 {
            return None;
        }
        let word = config.read32(bdf, at);
        if word as u8 == id {
            return Some(at);
        }
        at = (word >> 8) as u16 & 0xfc;
    }
    None
}

/// The windows regions come from, and what's been handed out so far.
#[derive(Clone, Copy, Debug)]
pub struct Resources {
    pub memory: Window,
    /// Prefetchable or not makes no difference to anything this places them on.
    pub io: Window,
}

/// How far a walk got. Nothing was left half-done before `error`, on the function it says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Walked {
    pub functions: u32,
    pub bridges: u32,
    /// The highest bus number that's been given out.
    pub last_bus: u8,
    /// The first thing that couldn't be done. Everything else that could was.
    pub problem: Option<(Bdf, PcieError)>,
}

struct Walk<'a, C, V> {
    config: &'a mut C,
    resources: Resources,
    max_bus: u8,
    next_bus: u16,
    visit: &'a mut V,
    walked: Walked,
}

/// Walks the whole hierarchy from bus 0 down, as firmware would. Every bridge gets its bus numbers and a
/// window onto what's behind it, and each function its regions, with decoding and bus mastering on
/// for any it has. Nothing that firmware did is taken as given: what was there before is written
/// over, so this isn't for a function something is already using.
///
/// `max_bus` is the last one the configuration space has room for.
pub fn enumerate<C: ConfigSpace, V: FnMut(&mut C, Function)>(
    config: &mut C,
    resources: Resources,
    max_bus: u8,
    visit: &mut V,
) -> (Walked, Resources) {
    let mut walk = Walk {
        config,
        resources,
        max_bus,
        next_bus: 1,
        visit,
        walked: Walked {
            functions: 0,
            bridges: 0,
            last_bus: 0,
            problem: None,
        },
    };
    walk.bus(0, 0);
    (walk.walked, walk.resources)
}

impl<C: ConfigSpace, V: FnMut(&mut C, Function)> Walk<'_, C, V> {
    fn problem(&mut self, bdf: Bdf, error: PcieError) {
        self.walked.problem.get_or_insert((bdf, error));
    }

    fn bus(&mut self, bus: u8, depth: u8) {
        for slot in 0..SLOTS {
            let first = Bdf::new(bus, slot, 0);
            if function_at(self.config, first).is_none() {
                continue;
            }
            let many = self.config.read32(first, HEADER) & HEADER_MULTIFUNCTION != 0;
            for function in 0..(if many { FUNCTIONS } else { 1 }) {
                let bdf = Bdf::new(bus, slot, function);
                if let Some(found) = function_at(self.config, bdf) {
                    self.function(found, depth);
                }
            }
        }
    }

    fn function(&mut self, found: Function, depth: u8) {
        self.walked.functions += 1;
        let bars = if found.is_bridge { BRIDGE_BARS } else { NORMAL_BARS };
        let mut command = self.config.read32(found.bdf, COMMAND) as u16 & !(COMMAND_IO | COMMAND_MEMORY);
        // Off, so that a region isn't answering at an address on its way to being another one.
        self.config.write32(found.bdf, COMMAND, u32::from(command));
        let mut index = 0;
        while index < bars {
            match read_bar(self.config, found.bdf, index) {
                Ok((Some(bar), next)) => {
                    index = next;
                    let window = if bar.kind == BarKind::Io {
                        command |= COMMAND_IO;
                        &mut self.resources.io
                    } else {
                        command |= COMMAND_MEMORY;
                        &mut self.resources.memory
                    };
                    match window.take(bar.size) {
                        Ok(address) => set_bar(self.config, found.bdf, &bar, address),
                        Err(error) => self.problem(found.bdf, error),
                    }
                }
                Ok((None, next)) => index = next,
                Err(error) => {
                    self.problem(found.bdf, error);
                    index += 1;
                }
            }
        }
        if found.is_bridge {
            self.walked.bridges += 1;
            self.bridge(found.bdf, depth);
            command |= COMMAND_IO | COMMAND_MEMORY;
        }
        self.config
            .write32(found.bdf, COMMAND, u32::from(command | COMMAND_BUS_MASTER));
        (self.visit)(self.config, found);
    }

    fn bridge(&mut self, bdf: Bdf, depth: u8) {
        if depth + 1 >= MAX_DEPTH || self.next_bus > u16::from(self.max_bus) {
            self.problem(bdf, PcieError::TooManyBuses);
            // Forwarding nothing: secondary and subordinate left at zero, which no bus behind it uses.
            let numbers = self.config.read32(bdf, BUS_NUMBERS) & 0xff00_0000;
            self.config.write32(bdf, BUS_NUMBERS, numbers | u32::from(bdf.bus));
            return;
        }
        let secondary = self.next_bus as u8;
        self.next_bus += 1;
        self.walked.last_bus = self.walked.last_bus.max(secondary);
        let latency = self.config.read32(bdf, BUS_NUMBERS) & 0xff00_0000;
        let numbers = latency | u32::from(bdf.bus) | u32::from(secondary) << 8;
        // Everything may be behind it while it's being looked through, and only that afterwards.
        self.config
            .write32(bdf, BUS_NUMBERS, numbers | u32::from(self.max_bus) << 16);

        if self.resources.memory.align(BRIDGE_MEMORY_GRAIN).is_err()
            || self.resources.io.align(BRIDGE_IO_GRAIN).is_err()
        {
            self.problem(bdf, PcieError::NoSpace);
        }
        let memory_start = self.resources.memory.next;
        let io_start = self.resources.io.next;

        self.bus(secondary, depth + 1);

        let subordinate = (self.next_bus - 1) as u8;
        self.config
            .write32(bdf, BUS_NUMBERS, numbers | u32::from(subordinate) << 16);

        // A bridge's window is in big units, so what comes next goes after the rest of its last one.
        if self.resources.memory.align(BRIDGE_MEMORY_GRAIN).is_err()
            || self.resources.io.align(BRIDGE_IO_GRAIN).is_err()
        {
            self.problem(bdf, PcieError::NoSpace);
        }
        let memory_end = self.resources.memory.next;
        let io_end = self.resources.io.next;

        // A base above its limit is how to say that nothing's forwarded.
        let memory = if memory_end > memory_start {
            ((memory_start >> 16) as u32 & 0xfff0) | (((memory_end - 1) >> 16) as u32 & 0xfff0) << 16
        } else {
            0x0000_fff0
        };
        self.config.write32(bdf, BRIDGE_MEMORY, memory);
        // Nothing here's prefetchable as far as a bridge goes.
        self.config.write32(bdf, BRIDGE_PREFETCH, 0x0000_fff0);
        self.config.write32(bdf, BRIDGE_PREFETCH_BASE_HIGH, u32::MAX);
        self.config.write32(bdf, BRIDGE_PREFETCH_LIMIT_HIGH, 0);
        let status = self.config.read32(bdf, BRIDGE_IO) & 0xffff_0000;
        let io = if io_end > io_start {
            ((io_start >> 8) as u32 & 0xf0) | (((io_end - 1) >> 8) as u32 & 0xf0) << 8
        } else {
            0x00f0
        };
        self.config.write32(bdf, BRIDGE_IO, status | io);
        self.config.write32(bdf, BRIDGE_IO_HIGH, 0);
    }
}

/// Places a memory region at `address`, which has to be aligned to its size and, for a 32-bit region, below
/// 4 GiB. Decoding is left as it was. Returns the region as it now is.
pub fn place_bar(config: &mut impl ConfigSpace, bdf: Bdf, index: u8, address: u64) -> Result<Bar, PcieError> {
    let (bar, _) = read_bar(config, bdf, index)?;
    let bar = bar.ok_or(PcieError::NotFound)?;
    let fits = match bar.kind {
        BarKind::Io => false,
        BarKind::Memory32 { .. } => address + bar.size <= 1 << 32,
        BarKind::Memory64 { .. } => true,
    };
    if !fits || !address.is_multiple_of(bar.size) {
        return Err(PcieError::Malformed);
    }
    set_bar(config, bdf, &bar, address);
    Ok(Bar { address, ..bar })
}

pub const CAPABILITY_MSI: u8 = 0x05;
pub const CAPABILITY_MSIX: u8 = 0x11;
const MSI_ENABLE: u32 = 1 << 16;
const MSI_64_BIT: u32 = 1 << 23;
const MSI_MULTIPLE_ENABLE: u32 = 0x7 << 20;
const MSIX_ENABLE: u32 = 1 << 31;
const MSIX_FUNCTION_MASK: u32 = 1 << 30;

/// Where a function's MSI-X table is: in which of its regions, how far in, and how many entries it has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MsixTable {
    pub bar: u8,
    pub offset: u32,
    pub entries: u16,
}

/// A function's MSI-X table, if it has the capability.
pub fn msix_table(config: &mut impl ConfigSpace, bdf: Bdf) -> Option<MsixTable> {
    let at = capability(config, bdf, CAPABILITY_MSIX)?;
    let control = config.read32(bdf, at);
    let table = config.read32(bdf, at + 4);
    Some(MsixTable {
        bar: (table & 7) as u8,
        offset: table & !7,
        entries: ((control >> 16) & 0x7ff) as u16 + 1,
    })
}

/// The four words of an MSI-X table entry that sends `data` to `address`, unmasked.
pub const fn msix_entry(address: u64, data: u32) -> [u32; 4] {
    [address as u32, (address >> 32) as u32, data, 0]
}

fn set_command_bit(config: &mut impl ConfigSpace, bdf: Bdf, bit: u16, on: bool) {
    // Status is the top half, whose error bits clear by being written with ones: none are written.
    let command = config.read32(bdf, COMMAND) & 0xffff;
    let command = if on {
        command | u32::from(bit)
    } else {
        command & !u32::from(bit)
    };
    config.write32(bdf, COMMAND, command);
}

fn set_msi(config: &mut impl ConfigSpace, bdf: Bdf, on: bool) {
    if let Some(at) = capability(config, bdf, CAPABILITY_MSI) {
        let word = config.read32(bdf, at) & !MSI_MULTIPLE_ENABLE;
        config.write32(bdf, at, if on { word | MSI_ENABLE } else { word & !MSI_ENABLE });
    }
}

fn set_msix(config: &mut impl ConfigSpace, bdf: Bdf, on: bool) {
    if let Some(at) = capability(config, bdf, CAPABILITY_MSIX) {
        let word = config.read32(bdf, at) & !MSIX_FUNCTION_MASK;
        config.write32(bdf, at, if on { word | MSIX_ENABLE } else { word & !MSIX_ENABLE });
    }
}

/// Has the function interrupt by MSI, one message of `data` to `address`, with MSI-X and INTx off.
pub fn enable_msi(config: &mut impl ConfigSpace, bdf: Bdf, address: u64, data: u16) -> Result<(), PcieError> {
    let at = capability(config, bdf, CAPABILITY_MSI).ok_or(PcieError::NotFound)?;
    set_msix(config, bdf, false);
    let control = config.read32(bdf, at);
    config.write32(bdf, at + 4, address as u32);
    if control & MSI_64_BIT != 0 {
        config.write32(bdf, at + 8, (address >> 32) as u32);
        config.write32(bdf, at + 12, u32::from(data));
    } else if address >> 32 != 0 {
        return Err(PcieError::Malformed);
    } else {
        config.write32(bdf, at + 8, u32::from(data));
    }
    set_msi(config, bdf, true);
    set_command_bit(config, bdf, COMMAND_INTX_DISABLE, true);
    Ok(())
}

/// Turns MSI-X on, with MSI and INTx off. Its table's entries are the driver's to fill, in the region the
/// table says; each starts masked, as an entry's own bit says until it's written.
pub fn enable_msix(config: &mut impl ConfigSpace, bdf: Bdf) -> Result<MsixTable, PcieError> {
    let table = msix_table(config, bdf).ok_or(PcieError::NotFound)?;
    set_msi(config, bdf, false);
    set_msix(config, bdf, true);
    set_command_bit(config, bdf, COMMAND_INTX_DISABLE, true);
    Ok(table)
}

/// Has the function interrupt by its INTx pin, with MSI and MSI-X off.
pub fn enable_intx(config: &mut impl ConfigSpace, bdf: Bdf) {
    set_msi(config, bdf, false);
    set_msix(config, bdf, false);
    set_command_bit(config, bdf, COMMAND_INTX_DISABLE, false);
}

/// Which of the four INTx lines a function raises, A to D as 1 to 4, and 0 for none.
pub fn interrupt_pin(config: &mut impl ConfigSpace, bdf: Bdf) -> u8 {
    (config.read32(bdf, INTERRUPT) >> 8) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device's registers, as a real one's behave: only the bits a region decodes can be written.
    #[derive(Clone, Copy)]
    struct ModelFunction {
        bdf: Bdf,
        id: u32,
        header: u32,
        class: u32,
        command: u32,
        /// For each register from 0x10: the bits that are read-only. All of them if it's not there.
        bar_mask: [u32; 6],
        bars: [u32; 6],
        numbers: u32,
        memory: u32,
        io: u32,
        capability_pointer: u32,
        capabilities: [(u16, u32); 8],
    }

    impl ModelFunction {
        const fn new(bus: u8, slot: u8, function: u8, id: u32) -> Self {
            Self {
                bdf: Bdf::new(bus, slot, function),
                id,
                header: 0,
                class: 0,
                command: 0,
                bar_mask: [u32::MAX; 6],
                bars: [0; 6],
                numbers: 0,
                memory: 0,
                io: 0,
                capability_pointer: 0,
                capabilities: [(0, 0); 8],
            }
        }

        const fn bridge(bus: u8, slot: u8) -> Self {
            let mut this = Self::new(bus, slot, 0, 0x1234_1b36);
            this.header = HEADER_BRIDGE;
            this.class = 0x0604_0000;
            this
        }

        fn bar32(mut self, index: usize, size: u32, flags: u32) -> Self {
            self.bar_mask[index] = (size - 1) | flags;
            self.bars[index] = flags;
            self
        }

        fn bar64(mut self, index: usize, size: u64) -> Self {
            self.bar_mask[index] = (size - 1) as u32 & !0xf | 0xf;
            self.bar_mask[index + 1] = ((size - 1) >> 32) as u32;
            self.bars[index] = BAR_64_BIT;
            self
        }
    }

    struct Model {
        functions: [Option<ModelFunction>; 12],
        /// When a function behind a bridge can be reached: what buses the bridges forward.
        strict_routing: bool,
    }

    impl Model {
        fn new(list: &[ModelFunction]) -> Self {
            let mut functions = [None; 12];
            for (slot, function) in functions.iter_mut().zip(list) {
                *slot = Some(*function);
            }
            Self {
                functions,
                strict_routing: true,
            }
        }

        fn get(&mut self, bdf: Bdf) -> Option<&mut ModelFunction> {
            self.functions.iter_mut().flatten().find(|function| function.bdf == bdf)
        }

        /// A configuration cycle gets to a bus only through bridges that forward it.
        fn reachable(&self, bus: u8) -> bool {
            if bus == 0 || !self.strict_routing {
                return true;
            }
            // Only one level of indirection is needed by these tests' trees, and more is handled by
            // going round: a bridge is only of use if it's reachable too.
            self.functions.iter().flatten().any(|function| {
                function.header & HEADER_BRIDGE != 0 && {
                    let secondary = (function.numbers >> 8) as u8;
                    let subordinate = (function.numbers >> 16) as u8;
                    secondary != 0 && secondary <= bus && bus <= subordinate && self.reachable(function.bdf.bus)
                }
            })
        }
    }

    impl ConfigSpace for Model {
        fn read32(&mut self, bdf: Bdf, register: u16) -> u32 {
            if !self.reachable(bdf.bus) {
                return u32::MAX;
            }
            let Some(function) = self.get(bdf) else {
                return u32::MAX;
            };
            match register {
                ID => function.id,
                COMMAND => {
                    function.command
                        | if function.capability_pointer != 0 {
                            STATUS_HAS_CAPABILITIES
                        } else {
                            0
                        }
                }
                CLASS => function.class,
                HEADER => function.header,
                CAPABILITY_POINTER => function.capability_pointer,
                INTERRUPT => 0x0100,
                0x10..=0x24 if function.header & HEADER_BRIDGE == 0 => function.bars[usize::from(register - BAR0) / 4],
                BUS_NUMBERS => function.numbers,
                BRIDGE_MEMORY => function.memory,
                BRIDGE_IO => function.io,
                other => function
                    .capabilities
                    .iter()
                    .find(|(at, _)| *at == other)
                    .map_or(0, |(_, value)| *value),
            }
        }

        fn write32(&mut self, bdf: Bdf, register: u16, value: u32) {
            if !self.reachable(bdf.bus) {
                return;
            }
            let Some(function) = self.get(bdf) else {
                return;
            };
            match register {
                COMMAND => function.command = value & 0xffff,
                0x10..=0x24 if function.header & HEADER_BRIDGE == 0 => {
                    let index = usize::from(register - BAR0) / 4;
                    let mask = function.bar_mask[index];
                    function.bars[index] = function.bars[index] & mask | value & !mask;
                }
                BUS_NUMBERS => function.numbers = value,
                BRIDGE_MEMORY => function.memory = value,
                BRIDGE_IO => function.io = value,
                other => {
                    // Only the control half of a capability's first word can be written.
                    let mut header = function.capability_pointer as u16;
                    let mut is_header = false;
                    for _ in 0..function.capabilities.len() {
                        if header == other {
                            is_header = true;
                        }
                        header = function
                            .capabilities
                            .iter()
                            .find(|(at, _)| *at == header)
                            .map_or(0, |(_, word)| (*word >> 8) as u16 & 0xfc);
                    }
                    if let Some((_, word)) = function.capabilities.iter_mut().find(|(at, _)| *at == other) {
                        *word = if is_header {
                            *word & 0xffff | value & 0xffff_0000
                        } else {
                            value
                        };
                    }
                }
            }
        }
    }

    fn resources() -> Resources {
        Resources {
            memory: Window::new(0x1000_0000, 0x1000_0000),
            io: Window::new(0xc000, 0x4000),
        }
    }

    fn walk(model: &mut Model) -> (Walked, [Option<Function>; 12]) {
        let mut seen = [None; 12];
        let mut count = 0;
        let (walked, _) = enumerate(model, resources(), 255, &mut |_, function| {
            seen[count] = Some(function);
            count += 1;
        });
        (walked, seen)
    }

    #[test]
    fn functions_only_count_if_the_first_says_there_are_others() {
        // Function 1 of slot 3 answers, but function 0 doesn't say so: a real device would alias.
        let mut multi = ModelFunction::new(0, 2, 0, 0x1000_8086);
        multi.header = HEADER_MULTIFUNCTION;
        let mut model = Model::new(&[
            multi,
            ModelFunction::new(0, 2, 5, 0x1001_8086),
            ModelFunction::new(0, 3, 0, 0x1002_8086),
            ModelFunction::new(0, 3, 1, 0x1003_8086),
            // And nothing in a slot with no function 0.
            ModelFunction::new(0, 4, 1, 0x1004_8086),
        ]);
        let (walked, seen) = walk(&mut model);
        assert_eq!(walked.functions, 3);
        let devices: [u16; 3] = core::array::from_fn(|index| seen[index].unwrap().device);
        assert_eq!(devices, [0x1000, 0x1001, 0x1002]);
    }

    #[test]
    fn a_vendor_of_zero_or_all_ones_is_nobody() {
        let mut model = Model::new(&[
            ModelFunction::new(0, 1, 0, 0x1000_0000),
            ModelFunction::new(0, 2, 0, 0x1000_ffff),
        ]);
        assert_eq!(walk(&mut model).0.functions, 0);
    }

    #[test]
    fn bridges_get_buses_depth_first_and_say_all_that_is_behind_them() {
        let mut model = Model::new(&[
            ModelFunction::bridge(0, 1),
            ModelFunction::bridge(1, 0),
            ModelFunction::new(2, 0, 0, 0x2222_8086),
            ModelFunction::bridge(1, 1),
            ModelFunction::new(3, 0, 0, 0x3333_8086),
            ModelFunction::bridge(0, 2),
            ModelFunction::new(4, 0, 0, 0x4444_8086),
        ]);
        let (walked, seen) = walk(&mut model);
        assert_eq!(walked.problem, None);
        assert_eq!((walked.functions, walked.bridges, walked.last_bus), (7, 4, 4));
        assert_eq!(
            model.get(Bdf::new(0, 1, 0)).unwrap().numbers & 0xff_ffff,
            3 << 16 | 1 << 8
        );
        assert_eq!(
            model.get(Bdf::new(1, 0, 0)).unwrap().numbers & 0xff_ffff,
            2 << 16 | 2 << 8 | 1
        );
        assert_eq!(
            model.get(Bdf::new(1, 1, 0)).unwrap().numbers & 0xff_ffff,
            3 << 16 | 3 << 8 | 1
        );
        assert_eq!(
            model.get(Bdf::new(0, 2, 0)).unwrap().numbers & 0xff_ffff,
            4 << 16 | 4 << 8
        );
        assert!(seen.iter().flatten().any(|function| function.bdf == Bdf::new(4, 0, 0)));
    }

    #[test]
    fn regions_are_sized_and_placed_each_at_its_own_alignment() {
        let device = ModelFunction::new(0, 1, 0, 0x1000_8086)
            .bar32(0, 0x100, 0)
            .bar64(1, 0x10_0000)
            .bar32(3, 0x80, BAR_IO)
            .bar32(4, 0x1000, BAR_PREFETCHABLE);
        let mut model = Model::new(&[device]);
        let bdf = Bdf::new(0, 1, 0);
        assert_eq!(
            read_bar(&mut model, bdf, 1),
            Ok((
                Some(Bar {
                    index: 1,
                    kind: BarKind::Memory64 { prefetchable: false },
                    size: 0x10_0000,
                    address: 0,
                }),
                3
            ))
        );
        assert_eq!(walk(&mut model).0.problem, None);
        let found = model.get(bdf).unwrap();
        assert_eq!(found.bars[0], 0x1000_0000);
        assert_eq!(found.bars[1], 0x1010_0000 | BAR_64_BIT);
        assert_eq!(found.bars[2], 0);
        assert_eq!(found.bars[3], 0xc000 | BAR_IO);
        assert_eq!(found.bars[4], 0x1020_0000 | BAR_PREFETCHABLE);
        assert_eq!(
            found.command,
            u32::from(COMMAND_IO | COMMAND_MEMORY | COMMAND_BUS_MASTER)
        );
    }

    #[test]
    fn asking_a_region_its_size_leaves_it_and_the_function_as_they_were() {
        let device = ModelFunction::new(0, 1, 0, 0x1000_8086).bar32(0, 0x100, 0);
        let mut model = Model::new(&[device]);
        let bdf = Bdf::new(0, 1, 0);
        model.write32(bdf, BAR0, 0x4000_0000);
        model.write32(bdf, COMMAND, u32::from(COMMAND_MEMORY));
        let (bar, _) = read_bar(&mut model, bdf, 0).unwrap();
        assert_eq!(bar.unwrap().address, 0x4000_0000);
        assert_eq!(model.read32(bdf, BAR0), 0x4000_0000);
        assert_eq!(model.read32(bdf, COMMAND), u32::from(COMMAND_MEMORY));
    }

    #[test]
    fn a_function_with_no_regions_gets_no_decoding() {
        let mut model = Model::new(&[ModelFunction::new(0, 1, 0, 0x1000_8086)]);
        walk(&mut model);
        assert_eq!(model.read32(Bdf::new(0, 1, 0), COMMAND), u32::from(COMMAND_BUS_MASTER));
    }

    #[test]
    fn a_bridge_window_covers_all_behind_it_and_nothing_else() {
        let before = ModelFunction::new(0, 1, 0, 0x1000_8086).bar32(0, 0x1000, 0);
        let behind = ModelFunction::new(1, 0, 0, 0x2000_8086)
            .bar32(0, 0x20_0000, 0)
            .bar32(1, 0x100, BAR_IO);
        let after = ModelFunction::new(0, 3, 0, 0x3000_8086)
            .bar32(0, 0x1000, 0)
            .bar32(1, 0x100, BAR_IO);
        let mut model = Model::new(&[before, ModelFunction::bridge(0, 2), behind, after]);
        assert_eq!(walk(&mut model).0.problem, None);
        let bridge = *model.get(Bdf::new(0, 2, 0)).unwrap();
        // Memory: from the next megabyte after what came first, to the end of the 2 MiB region, aligned to its size.
        assert_eq!(bridge.memory & 0xfff0, 0x1010);
        assert_eq!(bridge.memory >> 16, 0x1030);
        // I/O: its own 4 KiB, whose limit's low bits are implicitly all ones.
        assert_eq!(bridge.io & 0xff, 0xc0);
        assert_eq!(bridge.io >> 8 & 0xff, 0xc0);
        assert_eq!(model.get(Bdf::new(1, 0, 0)).unwrap().bars[0], 0x1020_0000);
        // What comes after isn't in the bridge's window.
        assert_eq!(model.get(Bdf::new(0, 3, 0)).unwrap().bars[0], 0x1040_0000);
        assert_eq!(model.get(Bdf::new(0, 3, 0)).unwrap().bars[1], 0xd000 | BAR_IO);
    }

    #[test]
    fn a_bridge_with_nothing_behind_it_forwards_nothing() {
        let mut model = Model::new(&[ModelFunction::bridge(0, 1)]);
        walk(&mut model);
        let bridge = *model.get(Bdf::new(0, 1, 0)).unwrap();
        assert!(bridge.memory & 0xfff0 > bridge.memory >> 16 & 0xfff0);
        assert!(bridge.io & 0xf0 > bridge.io >> 8 & 0xf0);
    }

    #[test]
    fn a_full_window_is_a_problem_for_that_region_and_not_the_walk() {
        let big = ModelFunction::new(0, 1, 0, 0x1000_8086).bar32(0, 0x4000_0000, 0);
        let small = ModelFunction::new(0, 2, 0, 0x2000_8086).bar32(0, 0x1000, 0);
        let mut model = Model::new(&[big, small]);
        let (walked, _) = walk(&mut model);
        assert_eq!(walked.problem, Some((Bdf::new(0, 1, 0), PcieError::NoSpace)));
        assert_eq!(walked.functions, 2);
        assert_eq!(model.get(Bdf::new(0, 2, 0)).unwrap().bars[0], 0x1000_0000);
    }

    #[test]
    fn a_region_of_a_size_that_cannot_be_is_refused() {
        let mut device = ModelFunction::new(0, 1, 0, 0x1000_8086);
        device.bar_mask[0] = 0x00f0_0fff;
        device.bars[0] = 0;
        let mut model = Model::new(&[device]);
        assert_eq!(read_bar(&mut model, Bdf::new(0, 1, 0), 0), Err(PcieError::Malformed));
    }

    #[test]
    fn buses_running_out_is_reported_and_nothing_is_forwarded() {
        let mut model = Model::new(&[
            ModelFunction::bridge(0, 1),
            ModelFunction::new(1, 0, 0, 0x1000_8086),
            ModelFunction::bridge(0, 2),
        ]);
        let (walked, _) = enumerate(&mut model, resources(), 1, &mut |_, _| {});
        assert_eq!(walked.problem, Some((Bdf::new(0, 2, 0), PcieError::TooManyBuses)));
        assert_eq!(model.get(Bdf::new(0, 2, 0)).unwrap().numbers & 0xff_ff00, 0);
    }

    #[test]
    fn a_tree_that_goes_on_for_ever_stops() {
        let mut list = [ModelFunction::new(0, 0, 0, 0); 12];
        for (depth, function) in list.iter_mut().enumerate() {
            *function = ModelFunction::bridge(depth as u8, 0);
        }
        let mut model = Model::new(&list);
        let (walked, _) = enumerate(&mut model, resources(), 255, &mut |_, _| {});
        assert_eq!(walked.bridges, u32::from(MAX_DEPTH));
        assert!(matches!(walked.problem, Some((_, PcieError::TooManyBuses))));
    }

    #[test]
    fn capabilities_are_found_and_a_list_that_loops_ends() {
        let mut device = ModelFunction::new(0, 1, 0, 0x1000_8086);
        device.capability_pointer = 0x40;
        device.capabilities = [
            (0x40, 0x5001),
            (0x50, 0x4005),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
        ];
        let mut model = Model::new(&[device]);
        let bdf = Bdf::new(0, 1, 0);
        assert_eq!(capability(&mut model, bdf, 0x01), Some(0x40));
        assert_eq!(capability(&mut model, bdf, 0x05), Some(0x50));
        // The second one points back at the first, and nothing's got this ID.
        assert_eq!(capability(&mut model, bdf, 0x10), None);
    }

    #[test]
    fn capabilities_point_only_to_where_they_can_be() {
        let mut device = ModelFunction::new(0, 1, 0, 0x1000_8086);
        device.capability_pointer = 0x10;
        let mut model = Model::new(&[device]);
        assert_eq!(capability(&mut model, Bdf::new(0, 1, 0), 0), None);
        // And nothing's looked at if the status register says there aren't any.
        let mut model = Model::new(&[ModelFunction::new(0, 1, 0, 0x1000_8086)]);
        assert_eq!(capability(&mut model, Bdf::new(0, 1, 0), 0), None);
    }

    #[test]
    fn a_walk_over_the_tree_follows_the_bridges_as_they_are() {
        let mut bridge = ModelFunction::bridge(0, 1);
        bridge.numbers = 1 << 16 | 1 << 8;
        let mut model = Model::new(&[
            bridge,
            ModelFunction::new(1, 4, 0, 0x2222_8086),
            ModelFunction::new(2, 0, 0, 0x3333_8086),
        ]);
        let mut seen = 0;
        visit_tree(&mut model, &mut |function| {
            assert_ne!(function.device, 0x3333, "nothing goes to that bus");
            seen += 1;
        });
        assert_eq!(seen, 2);
        // Back at itself, which is no way to reach anything.
        model.get(Bdf::new(0, 1, 0)).unwrap().numbers = 0;
        let mut seen = 0;
        visit_tree(&mut model, &mut |_| seen += 1);
        assert_eq!(seen, 1);
    }

    #[test]
    fn ecam_addresses_are_as_the_specification_has_them() {
        assert_eq!(Bdf::new(0, 0, 0).ecam_offset(), 0);
        assert_eq!(Bdf::new(1, 2, 3).ecam_offset(), 0x11_3000);
        assert_eq!(Bdf::new(255, 31, 7).ecam_offset(), 0xfff_f000);
    }

    #[test]
    fn a_window_refuses_what_does_not_fit_or_cannot_be() {
        let mut window = Window::new(0x1800, 0x1000);
        assert_eq!(window.take(0x100), Ok(0x1800));
        assert_eq!(window.take(0x1000), Err(PcieError::NoSpace));
        assert_eq!(window.take(0x300), Err(PcieError::Malformed));
        assert_eq!(window.take(0x800), Ok(0x2000));
        assert_eq!(Window::empty().take(1), Err(PcieError::NoSpace));
    }

    #[test]
    fn scanning_one_bus_alone_visits_what_is_there_and_nothing_is_changed() {
        let mut model = Model::new(&[ModelFunction::new(0, 7, 0, 0x1000_8086)]);
        let mut seen = 0;
        scan_bus(&mut model, 0, &mut |_, function| {
            assert_eq!(function.vendor, 0x8086);
            seen += 1;
        });
        assert_eq!(seen, 1);
        assert_eq!(model.read32(Bdf::new(0, 7, 0), COMMAND), 0);
    }

    /// A function with MSI, 64-bit, at 0x50, and MSI-X at 0x70 with 5 entries in region 3 at 0x2000.
    fn with_interrupts() -> (Model, Bdf) {
        let mut device = ModelFunction::new(0, 4, 0, 0x10d3_8086);
        device.capability_pointer = 0x50;
        device.capabilities = [
            (0x50, 0x0080_7005),
            (0x54, 0),
            (0x58, 0),
            (0x5c, 0),
            (0x70, 0x0004_0011),
            (0x74, 0x2003),
            (0, 0),
            (0, 0),
        ];
        (Model::new(&[device]), Bdf::new(0, 4, 0))
    }

    fn cap(model: &mut Model, bdf: Bdf, at: u16) -> u32 {
        model.read32(bdf, at)
    }

    #[test]
    fn msi_is_pointed_at_its_address_with_its_data_and_msix_and_intx_are_turned_off() {
        let (mut model, bdf) = with_interrupts();
        enable_msix(&mut model, bdf).unwrap();
        assert_ne!(cap(&mut model, bdf, 0x70) & MSIX_ENABLE, 0);
        enable_msi(&mut model, bdf, 0xfee0_1000, 74).unwrap();
        assert_eq!(cap(&mut model, bdf, 0x54), 0xfee0_1000);
        assert_eq!(cap(&mut model, bdf, 0x58), 0);
        assert_eq!(cap(&mut model, bdf, 0x5c), 74);
        assert_ne!(cap(&mut model, bdf, 0x50) & MSI_ENABLE, 0);
        // One message only.
        assert_eq!(cap(&mut model, bdf, 0x50) & MSI_MULTIPLE_ENABLE, 0);
        assert_eq!(cap(&mut model, bdf, 0x70) & MSIX_ENABLE, 0);
        assert_ne!(model.read32(bdf, COMMAND) & u32::from(COMMAND_INTX_DISABLE), 0);
        // The capability's ID and where the next is aren't touched.
        assert_eq!(cap(&mut model, bdf, 0x50) & 0xffff, 0x7005);
    }

    #[test]
    fn msix_says_where_its_table_is_and_turning_it_on_turns_msi_off_and_unmasks_the_function() {
        let (mut model, bdf) = with_interrupts();
        enable_msi(&mut model, bdf, 0xfee0_0000, 64).unwrap();
        model.write32(bdf, 0x70, 0x4004_0011);
        let table = enable_msix(&mut model, bdf).unwrap();
        assert_eq!(
            table,
            MsixTable {
                bar: 3,
                offset: 0x2000,
                entries: 5
            }
        );
        let control = cap(&mut model, bdf, 0x70);
        assert_ne!(control & MSIX_ENABLE, 0);
        assert_eq!(control & MSIX_FUNCTION_MASK, 0);
        assert_eq!(cap(&mut model, bdf, 0x50) & MSI_ENABLE, 0);
        assert_eq!(msix_entry(0x1_fee0_0000, 75), [0xfee0_0000, 1, 75, 0]);
    }

    #[test]
    fn intx_is_what_is_left_with_both_messages_off() {
        let (mut model, bdf) = with_interrupts();
        enable_msix(&mut model, bdf).unwrap();
        enable_intx(&mut model, bdf);
        assert_eq!(cap(&mut model, bdf, 0x70) & MSIX_ENABLE, 0);
        assert_eq!(cap(&mut model, bdf, 0x50) & MSI_ENABLE, 0);
        assert_eq!(model.read32(bdf, COMMAND) & u32::from(COMMAND_INTX_DISABLE), 0);
        // A function without them has nothing to do it with.
        let mut plain = Model::new(&[ModelFunction::new(0, 1, 0, 0x1000_8086)]);
        assert_eq!(
            enable_msi(&mut plain, Bdf::new(0, 1, 0), 0xfee0_0000, 64),
            Err(PcieError::NotFound)
        );
        assert_eq!(enable_msix(&mut plain, Bdf::new(0, 1, 0)), Err(PcieError::NotFound));
    }

    #[test]
    fn a_region_is_placed_only_where_its_alignment_and_width_allow() {
        let device = ModelFunction::new(0, 1, 0, 0x1000_8086)
            .bar32(0, 0x2_0000, 0)
            .bar64(2, 0x1000);
        let mut model = Model::new(&[device]);
        let bdf = Bdf::new(0, 1, 0);
        let bar = place_bar(&mut model, bdf, 0, 0xc0a0_0000).unwrap();
        assert_eq!((bar.address, bar.size), (0xc0a0_0000, 0x2_0000));
        assert_eq!(read_bar(&mut model, bdf, 0).unwrap().0.unwrap().address, 0xc0a0_0000);
        assert_eq!(place_bar(&mut model, bdf, 0, 0xc0a1_0000), Err(PcieError::Malformed));
        assert_eq!(place_bar(&mut model, bdf, 0, 0x1_0000_0000), Err(PcieError::Malformed));
        assert_eq!(
            place_bar(&mut model, bdf, 2, 0x8_0000_1000).unwrap().address,
            0x8_0000_1000
        );
        assert_eq!(place_bar(&mut model, bdf, 4, 0x1000), Err(PcieError::NotFound));
    }
}
