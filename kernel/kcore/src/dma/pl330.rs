//! ARM's PL330: a DMA controller that runs programs. Each channel is a little thread with
//! its source, destination and control registers, loop counters, and a read and a write queue, doing
//! what it finds in memory. This is an assembler for what it runs, and a program for a chain of blocks made
//! with it. It's checked here by a small machine that runs them by what the TRM says instructions mean,
//! and on QEMU's model, by `tests/dma`.

use super::{Adjust, Block, Capabilities, Direction, Setup};

/// The most in one loop.
const MAX_LOOP: usize = 256;

/// A program didn't fit, or a loop in it can't reach back that far.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AsmError {
    TooLong,
    LoopTooLong,
    TooManyLoops,
    /// A loop's end with no start, or a count that can't be.
    BadLoop,
    /// An event, peripheral or channel number that doesn't exist on any PL330.
    BadOperand,
}

/// The registers `DMAMOV` can write.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reg {
    Source = 0,
    Control = 1,
    Dest = 2,
}

/// Which way a `DMAADDH` or `DMAADNH` goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AddTo {
    Source = 0,
    Dest = 1,
}

/// `S` and `B`: what an instruction wants a peripheral to have asked for, or nothing, for always.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Condition {
    Always,
    Single,
    Burst,
}

impl Condition {
    const fn bits(self) -> u8 {
        match self {
            Condition::Always => 0b00,
            Condition::Single => 0b01,
            Condition::Burst => 0b11,
        }
    }
}

/// What `DMAWFP` waits for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wait {
    Single = 0,
    Periph = 1,
    Burst = 2,
}

/// Writes instructions to a piece of memory, or just counts them, with no memory at all.
pub struct Assembler<'a> {
    out: &'a mut [u8],
    at: usize,
    /// Where each loop started, by which counter.
    loops: [Option<usize>; 2],
}

impl<'a> Assembler<'a> {
    pub fn new(out: &'a mut [u8]) -> Self {
        Self {
            out,
            at: 0,
            loops: [None; 2],
        }
    }

    /// How many bytes so far.
    pub fn len(&self) -> usize {
        self.at
    }

    pub fn is_empty(&self) -> bool {
        self.at == 0
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), AsmError> {
        let end = self.at + bytes.len();
        self.out
            .get_mut(self.at..end)
            .ok_or(AsmError::TooLong)?
            .copy_from_slice(bytes);
        self.at = end;
        Ok(())
    }

    /// `DMAMOV`
    pub fn mov(&mut self, reg: Reg, value: u32) -> Result<(), AsmError> {
        let v = value.to_le_bytes();
        self.put(&[0xbc, reg as u8, v[0], v[1], v[2], v[3]])
    }

    /// `DMALD`, `DMALDS` or `DMALDB`
    pub fn load(&mut self, condition: Condition) -> Result<(), AsmError> {
        self.put(&[0x04 | condition.bits()])
    }

    /// `DMAST`, `DMASTS` or `DMASTB`
    pub fn store(&mut self, condition: Condition) -> Result<(), AsmError> {
        self.put(&[0x08 | condition.bits()])
    }

    /// `DMASTZ`: writes zeros, with nothing read for it.
    pub fn store_zero(&mut self) -> Result<(), AsmError> {
        self.put(&[0x0c])
    }

    /// `DMALDP`: as `DMALD`, and tells a peripheral it's done. `condition` isn't `Always` here.
    pub fn load_peripheral(&mut self, condition: Condition, peripheral: u8) -> Result<(), AsmError> {
        let operand = peripheral_operand(peripheral)?;
        self.put(&[0x25 | if condition == Condition::Burst { 2 } else { 0 }, operand])
    }

    /// `DMASTP`: likewise.
    pub fn store_peripheral(&mut self, condition: Condition, peripheral: u8) -> Result<(), AsmError> {
        let operand = peripheral_operand(peripheral)?;
        self.put(&[0x29 | if condition == Condition::Burst { 2 } else { 0 }, operand])
    }

    /// `DMAWFP`
    pub fn wait_for_peripheral(&mut self, wait: Wait, peripheral: u8) -> Result<(), AsmError> {
        let operand = peripheral_operand(peripheral)?;
        self.put(&[0x30 | wait as u8, operand])
    }

    /// `DMAFLUSHP`
    pub fn flush_peripheral(&mut self, peripheral: u8) -> Result<(), AsmError> {
        let operand = peripheral_operand(peripheral)?;
        self.put(&[0x35, operand])
    }

    /// `DMALP`: the start of a loop run `count` times, which can't be zero, on a counter of two.
    /// A loop on the same counter that's still open is a mistake.
    pub fn loop_start(&mut self, counter: usize, count: usize) -> Result<(), AsmError> {
        if counter > 1 || count == 0 || count > MAX_LOOP || self.loops[counter].is_some() {
            return Err(AsmError::BadLoop);
        }
        self.put(&[0x20 | (counter as u8) << 1, (count - 1) as u8])?;
        self.loops[counter] = Some(self.at);
        Ok(())
    }

    /// `DMALPEND`: back to the last `DMALP` on this counter, until that's done.
    pub fn loop_end(&mut self, counter: usize) -> Result<(), AsmError> {
        if counter > 1 {
            return Err(AsmError::BadLoop);
        }
        let start = self.loops[counter].take().ok_or(AsmError::BadLoop)?;
        let back = self.at - start;
        if back > 255 {
            return Err(AsmError::LoopTooLong);
        }
        self.put(&[0x38 | (counter as u8) << 2, back as u8])
    }

    /// `DMARMB`: wait for what's been read.
    pub fn read_barrier(&mut self) -> Result<(), AsmError> {
        self.put(&[0x12])
    }

    /// `DMAWMB`: wait for what's been written.
    pub fn write_barrier(&mut self) -> Result<(), AsmError> {
        self.put(&[0x13])
    }

    /// `DMASEV`: signals an event, which with its interrupt enabled is an interrupt.
    pub fn event(&mut self, event: u8) -> Result<(), AsmError> {
        if event >= 32 {
            return Err(AsmError::BadOperand);
        }
        self.put(&[0x34, event << 3])
    }

    /// `DMAWFE`
    pub fn wait_for_event(&mut self, event: u8) -> Result<(), AsmError> {
        if event >= 32 {
            return Err(AsmError::BadOperand);
        }
        self.put(&[0x36, event << 3])
    }

    /// `DMAADDH`
    pub fn add(&mut self, to: AddTo, by: u16) -> Result<(), AsmError> {
        let v = by.to_le_bytes();
        self.put(&[0x54 | (to as u8) << 1, v[0], v[1]])
    }

    /// `DMAADNH`: subtracts. It's a negative number that's written.
    pub fn subtract(&mut self, to: AddTo, by: u16) -> Result<(), AsmError> {
        let v = by.wrapping_neg().to_le_bytes();
        self.put(&[0x5c | (to as u8) << 1, v[0], v[1]])
    }

    /// `DMANOP`
    pub fn nop(&mut self) -> Result<(), AsmError> {
        self.put(&[0x18])
    }

    /// `DMAKILL`
    pub fn kill(&mut self) -> Result<(), AsmError> {
        self.put(&[0x01])
    }

    /// `DMAEND`: it's over, once everything's gone. Every loop has to be closed by now.
    pub fn end(&mut self) -> Result<(), AsmError> {
        if self.loops != [None, None] {
            return Err(AsmError::BadLoop);
        }
        self.put(&[0x00])
    }
}

fn peripheral_operand(peripheral: u8) -> Result<u8, AsmError> {
    if peripheral >= 32 {
        return Err(AsmError::BadOperand);
    }
    Ok(peripheral << 3)
}

/// `DMAGO` for the debug registers, as the two words that say to have the manager run it.
pub fn dmago_words(channel: u32, address: u32) -> (u32, u32) {
    (0xa0 << 16 | channel << 24, address)
}

/// `DMAKILL` for the debug registers, on a channel.
pub fn dmakill_word(channel: u32) -> u32 {
    0x01 << 16 | channel << 8 | 1
}

/// `DMAKILL` for the debug registers, on the manager.
pub fn dmakill_word_manager() -> u32 {
    0x01 << 16
}

const CCR_SRC_INC: u32 = 1 << 0;
const CCR_SRC_SIZE_SHIFT: u32 = 1;
const CCR_SRC_BURST_SHIFT: u32 = 4;
const CCR_DST_INC: u32 = 1 << 14;
const CCR_DST_SIZE_SHIFT: u32 = 15;
const CCR_DST_BURST_SHIFT: u32 = 18;

fn control(setup: &Setup, block: &Block, burst: u16) -> u32 {
    let log2 = |size: u8| u32::from(size).trailing_zeros();
    let increment = |adjust: Adjust, bit: u32| if adjust == Adjust::Increment { bit } else { 0 };
    increment(block.source_adjust, CCR_SRC_INC)
        | increment(block.dest_adjust, CCR_DST_INC)
        | log2(setup.source_data_size) << CCR_SRC_SIZE_SHIFT
        | log2(setup.dest_data_size) << CCR_DST_SIZE_SHIFT
        | u32::from(burst - 1) << CCR_SRC_BURST_SHIFT
        | u32::from(burst - 1) << CCR_DST_BURST_SHIFT
}

/// One data movement as a body of a loop: a burst, the way a direction wants it.
fn movement(asm: &mut Assembler, setup: &Setup) -> Result<(), AsmError> {
    match setup.direction {
        Direction::MemoryToMemory => {
            asm.load(Condition::Always)?;
            asm.store(Condition::Always)
        }
        Direction::MemoryToPeripheral => {
            asm.wait_for_peripheral(Wait::Burst, setup.slot)?;
            asm.load(Condition::Always)?;
            asm.store_peripheral(Condition::Burst, setup.slot)
        }
        Direction::PeripheralToMemory => {
            asm.wait_for_peripheral(Wait::Burst, setup.slot)?;
            asm.load_peripheral(Condition::Burst, setup.slot)?;
            asm.store(Condition::Always)
        }
    }
}

/// `count` movements, by as many loops as that needs, none empty: two counters make 65536 of them
/// at a time, so that a bigger number has that one or more times, one after another.
fn movements(asm: &mut Assembler, setup: &Setup, mut count: usize) -> Result<(), AsmError> {
    while count > 0 {
        if count <= MAX_LOOP {
            asm.loop_start(0, count)?;
            movement(asm, setup)?;
            asm.loop_end(0)?;
            return Ok(());
        }
        let outer = (count / MAX_LOOP).min(MAX_LOOP);
        asm.loop_start(1, outer)?;
        asm.loop_start(0, MAX_LOOP)?;
        movement(asm, setup)?;
        asm.loop_end(0)?;
        asm.loop_end(1)?;
        count -= outer * MAX_LOOP;
    }
    Ok(())
}

/// A program that moves one block: as many whole bursts as it takes, and then the units left over one at a time.
fn block_program(asm: &mut Assembler, setup: &Setup, block: &Block) -> Result<(), AsmError> {
    asm.mov(Reg::Source, block.source as u32)?;
    asm.mov(Reg::Dest, block.dest as u32)?;
    let unit = usize::from(setup.source_data_size);
    let burst = usize::from(setup.source_burst);
    let units = block.size / unit;
    let bursts = units / burst;
    if bursts > 0 {
        asm.mov(Reg::Control, control(setup, block, setup.source_burst))?;
        movements(asm, setup, bursts)?;
    }
    let left = units % burst;
    if left > 0 {
        asm.mov(Reg::Control, control(setup, block, 1))?;
        movements(asm, setup, left)?;
    }
    asm.read_barrier()?;
    asm.write_barrier()
}

/// The whole program for a channel: its blocks in order, and an event when they're done.
pub fn program(out: &mut [u8], setup: &Setup, blocks: &[Block], event: u8) -> Result<usize, AsmError> {
    let mut asm = Assembler::new(out);
    for block in blocks {
        block_program(&mut asm, setup, block)?;
    }
    if setup.direction != Direction::MemoryToMemory {
        asm.flush_peripheral(setup.slot)?;
    }
    asm.event(event)?;
    asm.end()?;
    Ok(asm.len())
}

pub const fn capabilities(channels: u32, max_blocks: usize, slots: u8) -> Capabilities {
    Capabilities {
        channels,
        max_blocks,
        // What a program of the size allowed for has room for is what's really the limit, for any size.
        max_block_size: 1 << 31,
        data_sizes: 0b1111,
        max_burst: 16,
        burst_powers_of_two: false,
        directions: Capabilities::ALL_DIRECTIONS,
        fixed: true,
        decrement: false,
        equal_sizes: true,
        address_limit: 1 << 32,
        slots,
        hardware_chain: true,
        suspends_chain: false,
    }
}

/// Runs a program as the TRM says a channel does, moving bytes in memory it's given.
#[cfg(test)]
pub mod machine {
    use super::*;

    /// What an instruction couldn't do.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Fault {
        Undefined(u8),
        /// A program that's run off its end, or memory out of what it was given.
        OutOfBounds,
        /// More than was ever meant to happen.
        TooManySteps,
    }

    /// A channel's state after a program.
    pub struct Machine<'a> {
        /// Whatever the addresses mean, as one flat memory.
        pub memory: &'a mut [u8],
        pub source: u32,
        pub dest: u32,
        pub control: u32,
        pub counters: [u8; 2],
        pub events: u32,
        /// Bytes between a load and a store, as the data FIFO.
        fifo: [u8; 4096],
        fifo_len: usize,
        /// How many peripheral requests were waited for and flushed.
        pub waits: u32,
        pub flushes: u32,
        pub steps: usize,
    }

    impl<'a> Machine<'a> {
        pub fn new(memory: &'a mut [u8]) -> Self {
            Self {
                memory,
                source: 0,
                dest: 0,
                control: 0,
                counters: [0; 2],
                events: 0,
                fifo: [0; 4096],
                fifo_len: 0,
                waits: 0,
                flushes: 0,
                steps: 0,
            }
        }

        fn source_inc(&self) -> bool {
            self.control & CCR_SRC_INC != 0
        }

        fn dest_inc(&self) -> bool {
            self.control & CCR_DST_INC != 0
        }

        fn load(&mut self) -> Result<(), Fault> {
            let size = 1usize << (self.control >> CCR_SRC_SIZE_SHIFT & 7);
            let beats = (self.control >> CCR_SRC_BURST_SHIFT & 0xf) as usize + 1;
            for _ in 0..beats {
                let from = self.source as usize;
                let bytes = self.memory.get(from..from + size).ok_or(Fault::OutOfBounds)?;
                self.fifo[self.fifo_len..self.fifo_len + size].copy_from_slice(bytes);
                self.fifo_len += size;
                if self.source_inc() {
                    self.source += size as u32;
                }
            }
            Ok(())
        }

        fn store(&mut self) -> Result<(), Fault> {
            let size = 1usize << (self.control >> CCR_DST_SIZE_SHIFT & 7);
            let beats = (self.control >> CCR_DST_BURST_SHIFT & 0xf) as usize + 1;
            for _ in 0..beats {
                let to = self.dest as usize;
                let mut data = [0u8; 16];
                data[..size].copy_from_slice(&self.fifo[..size]);
                self.fifo.copy_within(size..self.fifo_len, 0);
                self.fifo_len -= size;
                self.memory
                    .get_mut(to..to + size)
                    .ok_or(Fault::OutOfBounds)?
                    .copy_from_slice(&data[..size]);
                if self.dest_inc() {
                    self.dest += size as u32;
                }
            }
            Ok(())
        }

        /// Runs this until `DMAEND`.
        pub fn run(&mut self, program: &[u8]) -> Result<(), Fault> {
            let mut pc = 0;
            let byte = |at: usize| program.get(at).copied().ok_or(Fault::OutOfBounds);
            loop {
                self.steps += 1;
                if self.steps > 10_000_000 {
                    return Err(Fault::TooManySteps);
                }
                let op = byte(pc)?;
                match op {
                    0x00 => return Ok(()),
                    0x18 | 0x12 | 0x13 => pc += 1,
                    0xbc => {
                        let reg = byte(pc + 1)?;
                        let value = u32::from_le_bytes([byte(pc + 2)?, byte(pc + 3)?, byte(pc + 4)?, byte(pc + 5)?]);
                        match reg {
                            0 => self.source = value,
                            1 => self.control = value,
                            2 => self.dest = value,
                            _ => return Err(Fault::Undefined(reg)),
                        }
                        pc += 6;
                    }
                    0x04 | 0x05 | 0x07 => {
                        self.load()?;
                        pc += 1;
                    }
                    0x08 | 0x09 | 0x0b => {
                        self.store()?;
                        pc += 1;
                    }
                    0x20 | 0x22 => {
                        self.counters[usize::from(op >> 1 & 1)] = byte(pc + 1)?;
                        pc += 2;
                    }
                    0x38 | 0x3c => {
                        let counter = usize::from(op >> 2 & 1);
                        if self.counters[counter] > 0 {
                            self.counters[counter] -= 1;
                            pc -= usize::from(byte(pc + 1)?);
                        } else {
                            pc += 2;
                        }
                    }
                    0x34 => {
                        self.events |= 1 << (byte(pc + 1)? >> 3);
                        pc += 2;
                    }
                    0x30..=0x32 => {
                        self.waits += 1;
                        pc += 2;
                    }
                    0x35 => {
                        self.flushes += 1;
                        pc += 2;
                    }
                    0x25 | 0x27 => {
                        self.load()?;
                        pc += 2;
                    }
                    0x29 | 0x2b => {
                        self.store()?;
                        pc += 2;
                    }
                    0x54 | 0x56 | 0x5c | 0x5e => {
                        let by = u16::from_le_bytes([byte(pc + 1)?, byte(pc + 2)?]);
                        let value = if op & 2 != 0 { &mut self.dest } else { &mut self.source };
                        if op & 8 != 0 {
                            *value = value.wrapping_add(0xffff_0000 | u32::from(by));
                        } else {
                            *value = value.wrapping_add(u32::from(by));
                        }
                        pc += 3;
                    }
                    other => return Err(Fault::Undefined(other)),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::machine::{Fault, Machine};
    use super::*;

    fn asm_of(f: impl FnOnce(&mut Assembler) -> Result<(), AsmError>) -> std::vec::Vec<u8> {
        let mut out = [0u8; 64];
        let mut asm = Assembler::new(&mut out);
        f(&mut asm).unwrap();
        let len = asm.len();
        out[..len].to_vec()
    }

    #[test]
    fn each_instruction_is_as_the_trm_encodes_it() {
        assert_eq!(
            asm_of(|a| a.mov(Reg::Source, 0x1234_5678)),
            [0xbc, 0, 0x78, 0x56, 0x34, 0x12]
        );
        assert_eq!(asm_of(|a| a.mov(Reg::Control, 1)), [0xbc, 1, 1, 0, 0, 0]);
        assert_eq!(asm_of(|a| a.mov(Reg::Dest, 2)), [0xbc, 2, 2, 0, 0, 0]);
        assert_eq!(asm_of(|a| a.load(Condition::Always)), [0x04]);
        assert_eq!(asm_of(|a| a.load(Condition::Single)), [0x05]);
        assert_eq!(asm_of(|a| a.load(Condition::Burst)), [0x07]);
        assert_eq!(asm_of(|a| a.store(Condition::Always)), [0x08]);
        assert_eq!(asm_of(|a| a.store(Condition::Single)), [0x09]);
        assert_eq!(asm_of(|a| a.store(Condition::Burst)), [0x0b]);
        assert_eq!(asm_of(|a| a.store_zero()), [0x0c]);
        assert_eq!(asm_of(|a| a.load_peripheral(Condition::Single, 3)), [0x25, 3 << 3]);
        assert_eq!(asm_of(|a| a.load_peripheral(Condition::Burst, 3)), [0x27, 3 << 3]);
        assert_eq!(asm_of(|a| a.store_peripheral(Condition::Single, 31)), [0x29, 31 << 3]);
        assert_eq!(asm_of(|a| a.store_peripheral(Condition::Burst, 1)), [0x2b, 1 << 3]);
        assert_eq!(asm_of(|a| a.wait_for_peripheral(Wait::Single, 2)), [0x30, 2 << 3]);
        assert_eq!(asm_of(|a| a.wait_for_peripheral(Wait::Periph, 2)), [0x31, 2 << 3]);
        assert_eq!(asm_of(|a| a.wait_for_peripheral(Wait::Burst, 2)), [0x32, 2 << 3]);
        assert_eq!(asm_of(|a| a.flush_peripheral(4)), [0x35, 4 << 3]);
        assert_eq!(asm_of(|a| a.read_barrier()), [0x12]);
        assert_eq!(asm_of(|a| a.write_barrier()), [0x13]);
        assert_eq!(asm_of(|a| a.event(7)), [0x34, 7 << 3]);
        assert_eq!(asm_of(|a| a.wait_for_event(9)), [0x36, 9 << 3]);
        assert_eq!(asm_of(|a| a.add(AddTo::Source, 0x1234)), [0x54, 0x34, 0x12]);
        assert_eq!(asm_of(|a| a.add(AddTo::Dest, 0x1234)), [0x56, 0x34, 0x12]);
        assert_eq!(asm_of(|a| a.subtract(AddTo::Source, 4)), [0x5c, 0xfc, 0xff]);
        assert_eq!(asm_of(|a| a.subtract(AddTo::Dest, 4)), [0x5e, 0xfc, 0xff]);
        assert_eq!(asm_of(|a| a.nop()), [0x18]);
        assert_eq!(asm_of(|a| a.kill()), [0x01]);
        assert_eq!(asm_of(|a| a.end()), [0x00]);
    }

    #[test]
    fn a_loop_counts_from_one_less_and_jumps_back_to_its_body() {
        let program = asm_of(|a| {
            a.loop_start(0, 10)?;
            a.nop()?;
            a.nop()?;
            a.loop_end(0)
        });
        assert_eq!(program, [0x20, 9, 0x18, 0x18, 0x38, 2]);
        let program = asm_of(|a| {
            a.loop_start(1, 256)?;
            a.nop()?;
            a.loop_end(1)
        });
        assert_eq!(program, [0x22, 255, 0x18, 0x3c, 1]);
    }

    #[test]
    fn loops_have_to_make_sense() {
        let mut out = [0u8; 16];
        let mut asm = Assembler::new(&mut out);
        assert_eq!(asm.loop_end(0), Err(AsmError::BadLoop));
        assert_eq!(asm.loop_start(0, 0), Err(AsmError::BadLoop));
        assert_eq!(asm.loop_start(0, 257), Err(AsmError::BadLoop));
        assert_eq!(asm.loop_start(2, 1), Err(AsmError::BadLoop));
        asm.loop_start(0, 1).unwrap();
        assert_eq!(asm.loop_start(0, 1), Err(AsmError::BadLoop), "that counter's in use");
        assert_eq!(asm.end(), Err(AsmError::BadLoop), "it's still open");
        asm.loop_end(0).unwrap();
        asm.end().unwrap();
    }

    #[test]
    fn a_loop_can_only_reach_back_255_bytes() {
        let mut out = [0u8; 512];
        let mut asm = Assembler::new(&mut out);
        asm.loop_start(0, 2).unwrap();
        for _ in 0..255 {
            asm.nop().unwrap();
        }
        asm.loop_end(0).unwrap();
        let mut asm = Assembler::new(&mut out);
        asm.loop_start(0, 2).unwrap();
        for _ in 0..256 {
            asm.nop().unwrap();
        }
        assert_eq!(asm.loop_end(0), Err(AsmError::LoopTooLong));
    }

    #[test]
    fn running_out_of_room_is_an_error_and_writes_nothing_past_it() {
        let mut out = [0xaau8; 8];
        let mut asm = Assembler::new(&mut out[..5]);
        assert_eq!(asm.mov(Reg::Source, 0), Err(AsmError::TooLong));
        assert_eq!(asm.len(), 0);
        assert_eq!(out, [0xaa; 8]);
    }

    #[test]
    fn numbers_that_cannot_be_are_refused() {
        let mut out = [0u8; 8];
        let mut asm = Assembler::new(&mut out);
        assert_eq!(asm.event(32), Err(AsmError::BadOperand));
        assert_eq!(asm.wait_for_event(32), Err(AsmError::BadOperand));
        assert_eq!(asm.flush_peripheral(32), Err(AsmError::BadOperand));
        assert_eq!(asm.wait_for_peripheral(Wait::Single, 32), Err(AsmError::BadOperand));
        assert_eq!(asm.load_peripheral(Condition::Burst, 32), Err(AsmError::BadOperand));
        assert_eq!(asm.store_peripheral(Condition::Burst, 32), Err(AsmError::BadOperand));
    }

    #[test]
    fn dmago_is_in_the_debug_registers_as_the_trm_has_it() {
        assert_eq!(dmago_words(3, 0x1234_5678), (0x03a0_0000, 0x1234_5678));
        assert_eq!(dmakill_word(5), 0x0001_0501);
    }

    const fn setup(direction: Direction, size: u8, burst: u16) -> Setup {
        Setup {
            direction,
            source_data_size: size,
            dest_data_size: size,
            source_burst: burst,
            dest_burst: burst,
            slot: 2,
        }
    }

    const SETUP: Setup = setup(Direction::MemoryToMemory, 1, 1);

    fn memory() -> std::vec::Vec<u8> {
        (0..0x8000u32).map(|i| (i ^ i >> 8) as u8).collect()
    }

    fn run_program(setup: &Setup, blocks: &[Block], memory: &mut [u8]) -> u32 {
        let mut out = std::vec![0u8; 16384];
        let len = program(&mut out, setup, blocks, 5).unwrap();
        let mut machine = Machine::new(memory);
        machine.run(&out[..len]).unwrap();
        assert_eq!(machine.events, 1 << 5);
        machine.flushes
    }

    fn check_copy(setup: &Setup, block: Block) {
        let original = memory();
        let mut after = original.clone();
        run_program(setup, &[block], &mut after);
        let (s, d, n) = (block.source as usize, block.dest as usize, block.size);
        assert_eq!(after[d..d + n], original[s..s + n], "{setup:?} {block:?}");
        assert_eq!(after[..d], original[..d], "before it");
        assert_eq!(after[d + n..], original[d + n..], "after it");
    }

    #[test]
    fn a_program_moves_every_size_of_every_shape() {
        for size in [1u8, 2, 4, 8] {
            for burst in [1u16, 2, 3, 4, 8, 15, 16] {
                let setup = setup(Direction::MemoryToMemory, size, burst);
                for units in [1usize, 2, 3, 15, 16, 17, 31, 32, 33, 100, 255, 256, 257, 300] {
                    check_copy(&setup, Block::new(0x100, 0x4000, units * usize::from(size)));
                }
            }
        }
    }

    #[test]
    fn a_big_block_takes_nested_loops_and_still_adds_up() {
        let bytes = 256 * 3 + 7;
        check_copy(&SETUP, Block::new(0x100, 0x4000, bytes));
        let bytes = 256 * 100;
        let original = std::vec![0x5au8; bytes * 2];
        let mut after = original.clone();
        after[..bytes].iter_mut().enumerate().for_each(|(i, b)| *b = i as u8);
        let source = after[..bytes].to_vec();
        run_program(&SETUP, &[Block::new(0, bytes as u64, bytes)], &mut after);
        assert_eq!(after[bytes..], source[..]);
    }

    /// It's how it counts rather than what it moves: more than 65536 units takes more loops than two counters can nest.
    #[test]
    fn more_than_two_counters_can_count_takes_more_than_one_pair() {
        let bytes = 65536 * 2 + 300;
        let mut after = std::vec![0u8; bytes * 2];
        after[..bytes]
            .iter_mut()
            .enumerate()
            .for_each(|(i, b)| *b = (i ^ i >> 9) as u8);
        let source = after[..bytes].to_vec();
        run_program(&SETUP, &[Block::new(0, bytes as u64, bytes)], &mut after);
        assert_eq!(after[bytes..], source[..]);
    }

    #[test]
    fn a_chain_is_each_block_in_order() {
        let original = memory();
        let mut after = original.clone();
        let blocks = [
            Block::new(0x100, 0x4000, 16),
            Block::new(0x200, 0x4100, 300),
            Block::new(0x300, 0x5000, 1),
        ];
        run_program(&SETUP, &blocks, &mut after);
        assert_eq!(after[0x4000..0x4010], original[0x100..0x110]);
        assert_eq!(after[0x4100..0x4100 + 300], original[0x200..0x200 + 300]);
        assert_eq!(after[0x5000], original[0x300]);
        assert_eq!(after[0x5001], original[0x5001]);
    }

    #[test]
    fn a_fixed_address_stays_put() {
        let original = memory();
        let mut after = original.clone();
        let block = Block::new(0x100, 0x4000, 16).adjust(Adjust::Increment, Adjust::Fixed);
        run_program(&SETUP, &[block], &mut after);
        assert_eq!(after[0x4000], original[0x10f], "the last one that went there");
        assert_eq!(after[0x4001], original[0x4001]);
    }

    #[test]
    fn a_peripheral_is_waited_for_and_told() {
        let mut out = [0u8; 256];
        let setup = setup(Direction::MemoryToPeripheral, 1, 1);
        let len = program(
            &mut out,
            &setup,
            &[Block::new(0x100, 0x4000, 4).adjust(Adjust::Increment, Adjust::Fixed)],
            0,
        )
        .unwrap();
        let mut memory = memory();
        let mut machine = Machine::new(&mut memory);
        machine.run(&out[..len]).unwrap();
        assert_eq!(machine.waits, 4);
        assert_eq!(machine.flushes, 1);
        let setup = self::setup(Direction::PeripheralToMemory, 1, 1);
        let len = program(
            &mut out,
            &setup,
            &[Block::new(0x100, 0x4000, 4).adjust(Adjust::Fixed, Adjust::Increment)],
            0,
        )
        .unwrap();
        let mut memory = self::memory();
        let mut machine = Machine::new(&mut memory);
        machine.run(&out[..len]).unwrap();
        assert_eq!(machine.waits, 4);
    }

    #[test]
    fn a_program_that_does_not_fit_says_so() {
        let mut out = [0u8; 16];
        assert_eq!(
            program(&mut out, &SETUP, &[Block::new(0, 0, 4)], 0),
            Err(AsmError::TooLong)
        );
    }

    #[test]
    fn what_the_machine_cannot_run_is_a_fault() {
        let mut memory = [0u8; 16];
        assert_eq!(Machine::new(&mut memory).run(&[0xff]), Err(Fault::Undefined(0xff)));
        assert_eq!(Machine::new(&mut memory).run(&[0x18]), Err(Fault::OutOfBounds));
    }

    #[test]
    fn control_is_in_its_fields() {
        let word = control(&setup(Direction::MemoryToMemory, 4, 8), &Block::new(0, 0, 4), 8);
        assert_eq!(word & 1, 1);
        assert_eq!(word >> 1 & 7, 2);
        assert_eq!(word >> 4 & 0xf, 7);
        assert_eq!(word >> 14 & 1, 1);
        assert_eq!(word >> 15 & 7, 2);
        assert_eq!(word >> 18 & 0xf, 7);
    }
}
