//! x86 I/O APIC: what brings outside devices' interrupts to the local APIC. All pins start masked,
//! and a line's pin is the line's number. Pins are set up as an ISA device's: edge triggered and
//! active high, delivered to this CPU. PCI's shared, level-triggered ones aren't routed.

use hermes_dt::labels::ioapic as node;

const IOREGSEL: usize = node::REG_ADDR;
const IOWIN: usize = node::REG_ADDR + 0x10;
const IOAPICVER: u32 = 1;
const REDIRECTION_TABLE: u32 = 0x10;
const MASKED: u32 = 1 << 16;

fn read(register: u32) -> u32 {
    // SAFETY: registers from the devicetree. Interrupts are masked, so nothing gets between
    // choosing a register and using it.
    unsafe {
        (IOREGSEL as *mut u32).write_volatile(register);
        (IOWIN as *const u32).read_volatile()
    }
}

fn write(register: u32, value: u32) {
    // SAFETY: as in `read`.
    unsafe {
        (IOREGSEL as *mut u32).write_volatile(register);
        (IOWIN as *mut u32).write_volatile(value);
    }
}

fn pin_count() -> u32 {
    (read(IOAPICVER) >> 16 & 0xff) + 1
}

fn write_entry(pin: u32, destination_apic: u32, low: u32) {
    let register = REDIRECTION_TABLE + pin * 2;
    // Mask first, so that the pin is never live with half an entry.
    write(register, MASKED);
    write(register + 1, destination_apic << 24);
    write(register, low);
}

pub fn init() {
    for pin in 0..pin_count() {
        write_entry(pin, 0, MASKED);
    }
}

pub fn unmask(pin: u32, vector: u32, destination_apic: u32) {
    if pin < pin_count() {
        write_entry(pin, destination_apic, vector);
    }
}

pub fn mask(pin: u32) {
    if pin < pin_count() {
        write_entry(pin, 0, MASKED);
    }
}
