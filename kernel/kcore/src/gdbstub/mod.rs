//! The target's end of GDB's remote serial protocol, after Zephyr's `subsys/debug/gdbstub`: packets with
//! their checksums and acknowledgements, and the commands GDB needs to stop, look, change and go on.
//!
//! A port's trap path saves every register it has into a frame, in its own order, and the kernel runs
//! [`Stub::trap`] on it with the CPU stopped, interrupts masked, over a [`Link`] that waits for each byte.
//! It returns when GDB says to continue or to step, with the frame as GDB left it. What it knows of the
//! CPU is a [`Machine`]: which word of the frame is which of GDB's registers, memory, and how a
//! breakpoint and a step are made.
//!
//! Commands: `?`, `g`, `G`, `p`, `P`, `m`, `M`, `c`, `s`, `vCont` with `c` and `s`, `Z0`, `z0`, `D`, `k`,
//! `H`, `qSupported` and `qAttached`. Everything else is answered empty, which tells GDB it isn't there:
//! `X`, and hardware breakpoints and watchpoints among them, so GDB falls back on `M`. GDB 17 steps an Arm
//! by breakpoints of its own (`Z0` where the instruction goes, then `c`) even when `vCont?` says `s` is
//! there, so on Arm the stub's own step is for other clients.
//!
//! A step is the hardware's, where it has one (x86's trap flag), or else breakpoints where the instruction
//! can go next, which [`Machine::next_pcs`] says, lifted again at the next trap, wherever that is: see
//! [`arm`] for Arm's.

pub mod arm;

use crate::hex::{digit, digit_value};

/// The only reason a stop is given: SIGTRAP.
pub const SIGTRAP: u8 = 5;

/// Most bytes a breakpoint instruction has.
pub const MAX_BREAKPOINT: usize = 4;

/// A byte link to GDB.
pub trait Link {
    /// The next byte from GDB, waiting until there is one.
    fn read(&mut self) -> u8;
    /// Sends a byte, waiting until the link takes it.
    fn write(&mut self, byte: u8);
}

/// One of GDB's registers, in the order GDB numbers them, which is also their order in a `g` packet.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    /// 32 bits, from the frame's word at this index.
    Word(usize),
    /// One the port doesn't save, of this many bytes: sent as `x`s, which GDB takes as unavailable,
    /// and passed over in a `G`.
    Absent(usize),
}

/// What the stub knows of the CPU it's stopped.
pub trait Machine {
    /// GDB's registers, by number.
    fn layout(&self) -> &'static [Slot];
    /// The registers as the trap saved them, and as they'll be restored.
    fn frame(&mut self) -> &mut [u32];
    /// Copies memory out, or says it can't be read.
    fn read_memory(&mut self, address: usize, out: &mut [u8]) -> bool;
    /// Writes data, or says it can't be written.
    fn write_memory(&mut self, address: usize, data: &[u8]) -> bool;
    /// Writes instructions, whatever the memory protection says of them, and makes them what the CPU
    /// runs from then on.
    fn write_code(&mut self, address: usize, data: &[u8]) -> bool;
    /// The instruction a software breakpoint of GDB's `kind` is, as it is in memory.
    fn breakpoint(&self, kind: usize) -> Option<&'static [u8]>;
    /// Where to go on from: for `c` and `s` with an address.
    fn set_pc(&mut self, pc: usize);
    /// Turns the hardware's single step on or off, saying false if there's none.
    fn hardware_step(&mut self, on: bool) -> bool;
    /// Where the instruction at the PC can go next, each with the kind of breakpoint to put there.
    fn next_pcs(&mut self) -> [Option<(usize, usize)>; 2];
}

/// An instruction the stub has replaced with a breakpoint, and what was there.
#[derive(Clone, Copy, Debug)]
struct Patch {
    address: usize,
    len: usize,
    saved: [u8; MAX_BREAKPOINT],
}

/// Breakpoints in memory, at most `N`.
struct Patches<const N: usize> {
    slots: [Option<Patch>; N],
}

impl<const N: usize> Patches<N> {
    const fn new() -> Self {
        Self { slots: [None; N] }
    }

    fn find(&self, address: usize) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| matches!(slot, Some(patch) if patch.address == address))
    }

    fn insert<M: Machine>(&mut self, machine: &mut M, address: usize, kind: usize) -> bool {
        if self.find(address).is_some() {
            return true;
        }
        let Some(instruction) = machine.breakpoint(kind) else {
            return false;
        };
        let Some(free) = self.slots.iter().position(Option::is_none) else {
            return false;
        };
        let mut saved = [0; MAX_BREAKPOINT];
        let len = instruction.len();
        if !machine.read_memory(address, &mut saved[..len]) || !machine.write_code(address, instruction) {
            return false;
        }
        self.slots[free] = Some(Patch { address, len, saved });
        true
    }

    fn remove<M: Machine>(&mut self, machine: &mut M, address: usize) -> bool {
        let Some(index) = self.find(address) else {
            return true;
        };
        let Some(patch) = self.slots[index].take() else {
            return true;
        };
        machine.write_code(patch.address, &patch.saved[..patch.len])
    }

    fn remove_all<M: Machine>(&mut self, machine: &mut M) {
        for slot in self.slots.iter_mut() {
            if let Some(patch) = slot.take() {
                machine.write_code(patch.address, &patch.saved[..patch.len]);
            }
        }
    }

    #[cfg(test)]
    fn count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }
}

/// A reply being made, as much of it as fits.
struct Reply<'a> {
    buffer: &'a mut [u8],
    len: usize,
}

impl Reply<'_> {
    fn byte(&mut self, byte: u8) {
        if let Some(to) = self.buffer.get_mut(self.len) {
            *to = byte;
            self.len += 1;
        }
    }

    fn text(&mut self, text: &[u8]) {
        for byte in text {
            self.byte(*byte);
        }
    }

    fn hex(&mut self, data: &[u8]) {
        for byte in data {
            self.byte(digit(byte >> 4));
            self.byte(digit(*byte));
        }
    }

    fn number(&mut self, value: usize) {
        let digits = (usize::BITS - value.leading_zeros()).div_ceil(4).max(1);
        for shift in (0..digits).rev() {
            self.byte(digit((value >> (shift * 4)) as u8));
        }
    }

    fn unavailable(&mut self, bytes: usize) {
        for _ in 0..bytes * 2 {
            self.byte(b'x');
        }
    }

    fn room(&self) -> usize {
        self.buffer.len() - self.len
    }
}

/// What a command leaves the stub to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Then {
    Reply,
    /// Nothing to reply, as with `k`, or a reply that's a stop to come.
    Resume {
        step: bool,
    },
    /// `D`: reply, and go on with no one waiting for a stop.
    Detach,
}

/// Reads a hexadecimal number, and how many digits it had.
fn number(text: &[u8]) -> Option<(usize, usize)> {
    let mut value: usize = 0;
    let mut digits = 0;
    for byte in text {
        let Some(d) = digit_value(*byte) else { break };
        value = value.checked_mul(16)?.checked_add(d as usize)?;
        digits += 1;
    }
    (digits > 0).then_some((value, digits))
}

/// Splits `text` at the first `separator`, reading a number before it.
fn number_then(text: &[u8], separator: u8) -> Option<(usize, &[u8])> {
    let (value, digits) = number(text)?;
    match text.get(digits) {
        Some(byte) if *byte == separator => Some((value, &text[digits + 1..])),
        _ => None,
    }
}

/// A whole hexadecimal number and nothing else.
fn only_number(text: &[u8]) -> Option<usize> {
    let (value, digits) = number(text)?;
    (digits == text.len()).then_some(value)
}

/// Reads hex pairs into `out`, all of it or nothing.
fn hex_bytes(text: &[u8], out: &mut [u8]) -> bool {
    if text.len() != out.len() * 2 {
        return false;
    }
    for (pair, to) in text.as_chunks::<2>().0.iter().zip(out.iter_mut()) {
        match (digit_value(pair[0]), digit_value(pair[1])) {
            (Some(high), Some(low)) => *to = high << 4 | low,
            _ => return false,
        }
    }
    true
}

const OK: &[u8] = b"OK";
const ERROR_ARGUMENT: &[u8] = b"E01";
const ERROR_MEMORY: &[u8] = b"E14";
const ERROR_BREAKPOINT: &[u8] = b"E0c";
/// Memory is copied through this, a piece at a time.
const CHUNK: usize = 64;

/// The stub: a packet buffer of `BUF` bytes, and room for `N` breakpoints of GDB's.
pub struct Stub<const BUF: usize, const N: usize> {
    input: [u8; BUF],
    output: [u8; BUF],
    breakpoints: Patches<N>,
    /// Where a step put breakpoints of its own, without hardware to step.
    stepping: Patches<2>,
    /// GDB has said to go on, and waits for the next stop.
    running: bool,
}

impl<const BUF: usize, const N: usize> Default for Stub<BUF, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const BUF: usize, const N: usize> Stub<BUF, N> {
    pub const fn new() -> Self {
        Self {
            input: [0; BUF],
            output: [0; BUF],
            breakpoints: Patches::new(),
            stepping: Patches::new(),
            running: false,
        }
    }

    /// The CPU has stopped, at a breakpoint or a step: talks to GDB until it says to go on. Only the
    /// stop of a `c` or `s` is reported, as until then GDB isn't waiting for one: the first stop is
    /// when GDB connects, and asks.
    pub fn trap<M: Machine, L: Link>(&mut self, machine: &mut M, link: &mut L) {
        self.stepping.remove_all(machine);
        machine.hardware_step(false);
        if self.running {
            self.running = false;
            send(link, &[b'S', digit(SIGTRAP >> 4), digit(SIGTRAP)]);
        }
        loop {
            let len = receive(link, &mut self.input);
            let mut reply = Reply {
                buffer: &mut self.output,
                len: 0,
            };
            let then = command(&self.input[..len], &mut reply, &mut self.breakpoints, machine);
            let len = reply.len;
            match then {
                Then::Reply => send(link, &self.output[..len]),
                Then::Detach => {
                    send(link, &self.output[..len]);
                    return;
                }
                Then::Resume { step } => {
                    if step && !machine.hardware_step(true) {
                        for (address, kind) in machine.next_pcs().into_iter().flatten() {
                            if self.breakpoints.find(address).is_none() {
                                self.stepping.insert(machine, address, kind);
                            }
                        }
                    }
                    self.running = true;
                    return;
                }
            }
        }
    }
}

/// Waits for a packet whose checksum is right, acknowledging it, and returns its length. One that's
/// wrong, or too long for `buffer`, is refused with `-`, for GDB to send again.
fn receive<L: Link>(link: &mut L, buffer: &mut [u8]) -> usize {
    loop {
        while link.read() != b'$' {}
        let mut len = 0;
        let mut sum: u8 = 0;
        let mut overflow = false;
        loop {
            let byte = link.read();
            match byte {
                b'#' => break,
                // A packet starting again: the last was lost.
                b'$' => {
                    len = 0;
                    sum = 0;
                    overflow = false;
                }
                _ => {
                    sum = sum.wrapping_add(byte);
                    match buffer.get_mut(len) {
                        Some(to) => {
                            *to = byte;
                            len += 1;
                        }
                        None => overflow = true,
                    }
                }
            }
        }
        let high = digit_value(link.read());
        let low = digit_value(link.read());
        let good = matches!((high, low), (Some(high), Some(low)) if high << 4 | low == sum);
        if good && !overflow {
            link.write(b'+');
            return len;
        }
        link.write(b'-');
    }
}

/// Sends a packet, again for as long as GDB says it came wrong.
fn send<L: Link>(link: &mut L, data: &[u8]) {
    let sum = data.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte));
    loop {
        link.write(b'$');
        for byte in data {
            link.write(*byte);
        }
        link.write(b'#');
        link.write(digit(sum >> 4));
        link.write(digit(sum));
        loop {
            match link.read() {
                b'+' => return,
                b'-' => break,
                _ => {}
            }
        }
    }
}

fn command<M: Machine, const N: usize>(
    packet: &[u8],
    reply: &mut Reply,
    breakpoints: &mut Patches<N>,
    machine: &mut M,
) -> Then {
    let Some((&first, rest)) = packet.split_first() else {
        return Then::Reply;
    };
    match first {
        b'?' => reply.text(&[b'S', digit(SIGTRAP >> 4), digit(SIGTRAP)]),
        b'g' => read_registers(reply, machine),
        b'G' => reply.text(if write_registers(rest, machine) {
            OK
        } else {
            ERROR_ARGUMENT
        }),
        b'p' => match only_number(rest) {
            Some(n) => read_register(reply, machine, n),
            None => reply.text(ERROR_ARGUMENT),
        },
        b'P' => reply.text(if write_register(rest, machine) {
            OK
        } else {
            ERROR_ARGUMENT
        }),
        b'm' => read_memory(rest, reply, machine),
        b'M' => reply.text(write_memory(rest, machine)),
        b'c' | b's' => {
            if !rest.is_empty() {
                match only_number(rest) {
                    Some(pc) => machine.set_pc(pc),
                    None => {
                        reply.text(ERROR_ARGUMENT);
                        return Then::Reply;
                    }
                }
            }
            return Then::Resume { step: first == b's' };
        }
        b'Z' | b'z' => {
            // Only software breakpoints, `Z0,address,kind`: other types are answered empty.
            let Some(arguments) = rest.strip_prefix(b"0,") else {
                return Then::Reply;
            };
            let parsed = number_then(arguments, b',').and_then(|(address, kind)| Some((address, only_number(kind)?)));
            let Some((address, kind)) = parsed else {
                reply.text(ERROR_ARGUMENT);
                return Then::Reply;
            };
            let done = if first == b'Z' {
                breakpoints.insert(machine, address, kind)
            } else {
                breakpoints.remove(machine, address)
            };
            reply.text(if done { OK } else { ERROR_BREAKPOINT });
        }
        b'D' => {
            breakpoints.remove_all(machine);
            reply.text(OK);
            return Then::Detach;
        }
        b'k' => {
            breakpoints.remove_all(machine);
            return Then::Resume { step: false };
        }
        b'H' => reply.text(OK),
        b'v' => {
            if rest == b"Cont?" {
                reply.text(b"vCont;c;C;s;S");
            } else if let Some(actions) = rest.strip_prefix(b"Cont;") {
                // One thread, so the first action is for it, whatever thread it names; a signal is dropped.
                match actions.first() {
                    Some(b'c' | b'C') => return Then::Resume { step: false },
                    Some(b's' | b'S') => return Then::Resume { step: true },
                    _ => reply.text(ERROR_ARGUMENT),
                }
            }
        }
        b'q' => {
            if rest.starts_with(b"Supported") {
                reply.text(b"PacketSize=");
                reply.number(reply.buffer.len());
            } else if rest.starts_with(b"Attached") {
                reply.text(b"1");
            }
        }
        _ => {}
    }
    Then::Reply
}

fn read_registers<M: Machine>(reply: &mut Reply, machine: &mut M) {
    let layout = machine.layout();
    let frame = machine.frame();
    for slot in layout {
        match *slot {
            Slot::Word(index) => reply.hex(&frame[index].to_le_bytes()),
            Slot::Absent(bytes) => reply.unavailable(bytes),
        }
    }
}

/// As many registers as there are, in GDB's order, each one's `x`s passing it over.
fn write_registers<M: Machine>(mut text: &[u8], machine: &mut M) -> bool {
    let layout = machine.layout();
    let frame = machine.frame();
    for slot in layout {
        if text.is_empty() {
            break;
        }
        match *slot {
            Slot::Word(index) => {
                let Some(digits) = text.get(..8) else { return false };
                if !digits.iter().all(|d| *d == b'x') {
                    let mut bytes = [0; 4];
                    if !hex_bytes(digits, &mut bytes) {
                        return false;
                    }
                    frame[index] = u32::from_le_bytes(bytes);
                }
                text = &text[8..];
            }
            Slot::Absent(bytes) => text = text.get(bytes * 2..).unwrap_or(&[]),
        }
    }
    true
}

fn read_register<M: Machine>(reply: &mut Reply, machine: &mut M, n: usize) {
    match machine.layout().get(n) {
        Some(Slot::Word(index)) => {
            let index = *index;
            reply.hex(&machine.frame()[index].to_le_bytes())
        }
        Some(Slot::Absent(bytes)) => reply.unavailable(*bytes),
        // One GDB knows of and the port has never heard of.
        None => reply.unavailable(4),
    }
}

fn write_register<M: Machine>(text: &[u8], machine: &mut M) -> bool {
    let Some((n, value)) = number_then(text, b'=') else {
        return false;
    };
    let mut bytes = [0; 4];
    match machine.layout().get(n) {
        Some(Slot::Word(index)) if hex_bytes(value, &mut bytes) => {
            let index = *index;
            machine.frame()[index] = u32::from_le_bytes(bytes);
            true
        }
        Some(Slot::Word(_)) => false,
        // One the port doesn't save, such as the orig_eax GDB writes on resuming an i386 it takes for
        // Linux, which it won't resume without: taken, as Zephyr's x86 stub takes that one, and
        // dropped.
        Some(Slot::Absent(_)) | None => !value.is_empty() && value.iter().all(|d| digit_value(*d).is_some()),
    }
}

fn read_memory<M: Machine>(text: &[u8], reply: &mut Reply, machine: &mut M) {
    let Some((address, length)) = number_then(text, b',').and_then(|(a, l)| Some((a, only_number(l)?))) else {
        reply.text(ERROR_ARGUMENT);
        return;
    };
    // GDB asks for no more than the packet size allows, and gets what fits if it does.
    let length = length.min(reply.room() / 2);
    let mut done = 0;
    while done < length {
        let mut chunk = [0; CHUNK];
        let piece = (length - done).min(CHUNK);
        let Some(at) = address.checked_add(done) else {
            reply.len = 0;
            reply.text(ERROR_MEMORY);
            return;
        };
        if !machine.read_memory(at, &mut chunk[..piece]) {
            reply.len = 0;
            reply.text(ERROR_MEMORY);
            return;
        }
        reply.hex(&chunk[..piece]);
        done += piece;
    }
}

fn write_memory<M: Machine>(text: &[u8], machine: &mut M) -> &'static [u8] {
    let Some((address, rest)) = number_then(text, b',') else {
        return ERROR_ARGUMENT;
    };
    let Some((length, data)) = number_then(rest, b':') else {
        return ERROR_ARGUMENT;
    };
    if data.len() != length * 2 {
        return ERROR_ARGUMENT;
    }
    let mut chunk = [0; CHUNK];
    for (index, digits) in data.chunks(CHUNK * 2).enumerate() {
        let piece = digits.len() / 2;
        if !hex_bytes(digits, &mut chunk[..piece]) {
            return ERROR_ARGUMENT;
        }
        let Some(at) = address.checked_add(index * CHUNK) else {
            return ERROR_MEMORY;
        };
        if !machine.write_memory(at, &chunk[..piece]) {
            return ERROR_MEMORY;
        }
    }
    OK
}

#[cfg(test)]
mod tests;
