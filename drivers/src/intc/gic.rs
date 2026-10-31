//! What GICv2 and GICv3 have in common: their distributors, as far as both use them.

/// GICD_CTLR, whose low bits enable groups, differently on each version.
pub const GICD_CTLR: usize = 0;
pub const GICD_ISENABLER: usize = 0x100;
pub const GICD_ICENABLER: usize = 0x180;
pub const GICD_IPRIORITYR: usize = 0x400;

/// IDs from here up are special, and mean nothing's really pending.
pub const SPURIOUS_FIRST: u32 = 1020;
/// SGIs and PPIs are below this, and belong to each CPU.
pub const FIRST_SPI: u32 = 32;
/// The SGI that's the soft line, on both.
pub const SOFT_LINE: u32 = 0;

pub fn read(addr: usize) -> u32 {
    // SAFETY: only called with GIC register addresses from the devicetree.
    unsafe { (addr as *const u32).read_volatile() }
}

pub fn write(addr: usize, value: u32) {
    // SAFETY: only called with GIC register addresses from the devicetree.
    unsafe { (addr as *mut u32).write_volatile(value) }
}

pub fn write_byte(addr: usize, value: u8) {
    // SAFETY: only called with GIC registers that allow byte access: priorities and targets.
    unsafe { (addr as *mut u8).write_volatile(value) }
}

/// GIC priorities run from 0 (most urgent), and the mask at 0xff lets through only what's below it.
/// A GIC may have as few as 16 levels, whose low bits read as zero, so this stops one level clear of
/// the top: 0xf0 there would be equal to the mask, and so never be delivered.
pub fn gic_priority(priority: u8) -> u8 {
    priority.saturating_mul(16).min(0xe0)
}

/// Sets a line's priority and enables it, in a block of registers laid out as a distributor's are:
/// a distributor's own, or for a GICv3's SGIs and PPIs, a redistributor's.
pub fn enable_in(block: usize, line: u32, priority: u8) {
    write_byte(block + GICD_IPRIORITYR + line as usize, gic_priority(priority));
    write(block + GICD_ISENABLER + (line / 32) as usize * 4, 1 << (line % 32));
}

/// Disables a line, in a block of registers as for [`enable_in`].
pub fn disable_in(block: usize, line: u32) {
    write(block + GICD_ICENABLER + (line / 32) as usize * 4, 1 << (line % 32));
}
