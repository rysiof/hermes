//! The two controllers of the BCM2836 and BCM2837, as one, for one CPU. There's no GIC here. Each
//! CPU has a local controller for its own lines, among them its generic timer's and its mailboxes',
//! and one of those lines is the summary of the older BCM2835 controller, for all the peripherals.
//!
//! Line numbers: 0-11 are the local lines, as in the local controller's source register, and from
//! 32 up the peripherals', as `32 + n` for what the BCM2835 calls GPU interrupt `n`. Line 4, this
//! CPU's first mailbox, is the soft line. Neither controller has priorities: `priority` is ignored,
//! and the lowest line goes first. Interrupts can't preempt each other anyway.

use super::Controller;
use hermes_dt::labels::intc as node;

const LOCAL: usize = node::REG_ADDR;
const GPU_ROUTE: usize = LOCAL + 0x0c;
const TIMER_CONTROL: usize = LOCAL + 0x40;
const MAILBOX_CONTROL: usize = LOCAL + 0x50;
const IRQ_SOURCE: usize = LOCAL + 0x60;
const MAILBOX_SET: usize = LOCAL + 0x80;
const MAILBOX_CLEAR: usize = LOCAL + 0xc0;

const PERIPHERAL: usize = node::REG_ADDR_1;
const PENDING_1: usize = PERIPHERAL + 0x04;
const PENDING_2: usize = PERIPHERAL + 0x08;
const ENABLE_1: usize = PERIPHERAL + 0x10;
const ENABLE_2: usize = PERIPHERAL + 0x14;
const DISABLE_1: usize = PERIPHERAL + 0x1c;
const DISABLE_2: usize = PERIPHERAL + 0x20;
const DISABLE_BASIC: usize = PERIPHERAL + 0x24;

const SOFT: u32 = 4;
const FIRST_MAILBOX: u32 = 4;
const FIRST_NOT_MAILBOX: u32 = 8;
/// The line for everything the BCM2835's controller has pending.
const SOURCE_PERIPHERALS: u32 = 1 << 8;
const FIRST_PERIPHERAL: u32 = 32;
const PERIPHERALS_PER_BANK: u32 = 32;

fn read(addr: usize) -> u32 {
    // SAFETY: only called with these controllers' register addresses, from the devicetree.
    unsafe { (addr as *const u32).read_volatile() }
}

fn write(addr: usize, value: u32) {
    // SAFETY: only called with these controllers' register addresses, from the devicetree.
    unsafe { (addr as *mut u32).write_volatile(value) }
}

fn lowest_bit(bits: u32) -> Option<u32> {
    (bits != 0).then(|| bits.trailing_zeros())
}

/// The local control register a line's in, and its bit there. Lines the local controller
/// has but no way to turn on or off (the other sources) have none.
fn local_control(line: u32) -> Option<(usize, u32)> {
    match line {
        0..FIRST_MAILBOX => Some((TIMER_CONTROL, 1 << line)),
        FIRST_MAILBOX..FIRST_NOT_MAILBOX => Some((MAILBOX_CONTROL, 1 << (line - FIRST_MAILBOX))),
        _ => None,
    }
}

/// The peripheral bank a line's in, as the first or second, and its bit there.
fn peripheral_bank(line: u32) -> (bool, u32) {
    let index = line - FIRST_PERIPHERAL;
    (index < PERIPHERALS_PER_BANK, 1 << (index % PERIPHERALS_PER_BANK))
}

pub struct Bcm2836;

impl Controller for Bcm2836 {
    const SOFT_LINE: u32 = SOFT;

    fn init() {
        // Nothing left on by whatever ran before, and peripherals' lines come to this CPU.
        write(TIMER_CONTROL, 0);
        write(MAILBOX_CONTROL, 0);
        write(MAILBOX_CLEAR, !0);
        write(GPU_ROUTE, 0);
        write(DISABLE_1, !0);
        write(DISABLE_2, !0);
        write(DISABLE_BASIC, !0);
    }

    fn enable(line: u32, _priority: u8) {
        if line >= FIRST_PERIPHERAL {
            let (first, bit) = peripheral_bank(line);
            write(if first { ENABLE_1 } else { ENABLE_2 }, bit);
        } else if let Some((control, bit)) = local_control(line) {
            write(control, read(control) | bit);
        }
    }

    fn disable(line: u32) {
        if line >= FIRST_PERIPHERAL {
            let (first, bit) = peripheral_bank(line);
            write(if first { DISABLE_1 } else { DISABLE_2 }, bit);
        } else if let Some((control, bit)) = local_control(line) {
            write(control, read(control) & !bit);
        }
    }

    fn claim(_cause: usize) -> Option<u32> {
        let sources = read(IRQ_SOURCE);
        if let Some(line) = lowest_bit(sources & !SOURCE_PERIPHERALS) {
            if line == SOFT {
                // A mailbox stays pending until it's cleared, so this is its acknowledgement.
                write(MAILBOX_CLEAR, !0);
            }
            return Some(line);
        }
        if sources & SOURCE_PERIPHERALS == 0 {
            return None;
        }
        // The rest are level sensitive at the device: the handler is what clears those.
        lowest_bit(read(PENDING_1))
            .map(|bit| FIRST_PERIPHERAL + bit)
            .or_else(|| lowest_bit(read(PENDING_2)).map(|bit| FIRST_PERIPHERAL + PERIPHERALS_PER_BANK + bit))
    }

    fn complete(_line: u32) {}

    fn raise_soft() {
        write(MAILBOX_SET, 1);
    }
}
