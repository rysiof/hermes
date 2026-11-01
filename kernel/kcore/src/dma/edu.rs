//! QEMU's `edu` device, which isn't a real part: it's for teaching how to write a driver. Its DMA engine moves
//! bytes between memory and a buffer of 4 KiB inside itself, one at a time after a wait of 100 ms, and it can't
//! be stopped once it's told to go.

use super::{Block, Capabilities, DeviceAddress, Direction, Invalid};

/// Where its buffer is, in the addresses it takes for this.
pub const BUFFER_START: DeviceAddress = 0x40000;
pub const BUFFER_SIZE: usize = 4096;
/// It masks the addresses it's given for memory to this many bits.
pub const ADDRESS_BITS: u32 = 28;

pub const COMMAND_RUN: u64 = 1 << 0;
pub const COMMAND_TO_MEMORY: u64 = 1 << 1;
pub const COMMAND_INTERRUPT: u64 = 1 << 2;

/// In its interrupt status, which is what it raises for finishing.
pub const INTERRUPT_DMA: u32 = 0x100;

pub const IDENTIFICATION_MASK: u32 = 0xff;
pub const IDENTIFICATION: u32 = 0xed;

/// What goes in the source, destination, count and command registers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Registers {
    pub source: u64,
    pub dest: u64,
    pub count: u64,
    pub command: u64,
}

fn in_buffer(address: DeviceAddress, size: usize) -> bool {
    address >= BUFFER_START && address + size as u64 <= BUFFER_START + BUFFER_SIZE as u64
}

/// What to tell it, if it can do it. Its own buffer is the peripheral side. The address on that
/// side has to be in it, or the device would read or write its own memory out of bounds, for
/// QEMU only logs that.
pub fn registers(direction: Direction, block: &Block) -> Result<Registers, Invalid> {
    let (peripheral, command) = match direction {
        Direction::MemoryToPeripheral => (block.dest, 0),
        Direction::PeripheralToMemory => (block.source, COMMAND_TO_MEMORY),
        Direction::MemoryToMemory => return Err(Invalid::Direction),
    };
    if !in_buffer(peripheral, block.size) {
        return Err(Invalid::AddressRange);
    }
    Ok(Registers {
        source: block.source,
        dest: block.dest,
        count: block.size as u64,
        command: command | COMMAND_RUN | COMMAND_INTERRUPT,
    })
}

pub const fn capabilities(max_blocks: usize) -> Capabilities {
    Capabilities {
        channels: 1,
        max_blocks,
        max_block_size: BUFFER_SIZE as u64,
        data_sizes: 0b1,
        max_burst: 1,
        burst_powers_of_two: true,
        directions: Capabilities::TO_AND_FROM_PERIPHERAL,
        fixed: false,
        decrement: false,
        equal_sizes: true,
        address_limit: 1 << ADDRESS_BITS,
        slots: 1,
        hardware_chain: false,
        suspends_chain: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_its_buffer_and_back() {
        let block = Block::new(0x10_0000, BUFFER_START + 16, 32);
        let to = registers(Direction::MemoryToPeripheral, &block).unwrap();
        assert_eq!((to.source, to.dest, to.count), (0x10_0000, BUFFER_START + 16, 32));
        assert_eq!(to.command, COMMAND_RUN | COMMAND_INTERRUPT);
        let block = Block::new(BUFFER_START, 0x10_0000, 32);
        let back = registers(Direction::PeripheralToMemory, &block).unwrap();
        assert_eq!(back.command, COMMAND_RUN | COMMAND_TO_MEMORY | COMMAND_INTERRUPT);
    }

    #[test]
    fn it_cannot_copy_memory_to_memory() {
        let block = Block::new(BUFFER_START, BUFFER_START, 4);
        assert_eq!(registers(Direction::MemoryToMemory, &block), Err(Invalid::Direction));
    }

    #[test]
    fn its_side_has_to_be_in_its_buffer() {
        let full = Block::new(0x10_0000, BUFFER_START, BUFFER_SIZE);
        assert!(registers(Direction::MemoryToPeripheral, &full).is_ok());
        let over = Block::new(0x10_0000, BUFFER_START + 1, BUFFER_SIZE);
        assert_eq!(
            registers(Direction::MemoryToPeripheral, &over),
            Err(Invalid::AddressRange)
        );
        let under = Block::new(0x10_0000, BUFFER_START - 1, 4);
        assert_eq!(
            registers(Direction::MemoryToPeripheral, &under),
            Err(Invalid::AddressRange)
        );
        let wrong_side = Block::new(0x10_0000, BUFFER_START, 4);
        assert_eq!(
            registers(Direction::PeripheralToMemory, &wrong_side),
            Err(Invalid::AddressRange)
        );
    }
}
