//! An xHCI host controller, as Intel's eXtensible Host Controller Interface 1.2 has it: its registers, a
//! command ring, an event ring on interrupter 0, a slot and contexts for each device, and a transfer ring for
//! each endpoint. Everything waits through a caller's function, which says whether to go on waiting, so
//! that the kernel can sleep or take an interrupt there, and nothing here needs a clock.
//!
//! Memory is one block that both sides see, aligned to 64 KiB so that nothing in it crosses the boundary
//! a TRB's buffer mustn't, laid out once at [`MEMORY`]'s size. A device's slot has its output context, its
//! endpoints' rings and a buffer each that transfers go through, so that what a caller hands over can be
//! anywhere.

pub mod context;
pub mod ring;
pub mod trb;

use self::context::{SlotContext, dci, endpoint_words, speed_from_id, speed_id};
use self::ring::{EventRing, ProducerRing};
use self::trb::{Trb, code};
use super::desc::Endpoint;
use super::{Setup, Speed, UsbError};
use crate::regs::Regs;
use crate::virtio::SharedMemory;

const CAPLENGTH: usize = 0x00;
const HCSPARAMS1: usize = 0x04;
const HCSPARAMS2: usize = 0x08;
const HCCPARAMS1: usize = 0x10;
const DBOFF: usize = 0x14;
const RTSOFF: usize = 0x18;

const USBCMD: usize = 0x00;
const USBSTS: usize = 0x04;
const PAGESIZE: usize = 0x08;
const CRCR: usize = 0x18;
const DCBAAP: usize = 0x30;
const CONFIG: usize = 0x38;
const PORTSC: usize = 0x400;

const CMD_RUN: u32 = 1 << 0;
const CMD_RESET: u32 = 1 << 1;
const CMD_INTERRUPTS: u32 = 1 << 2;
const STS_HALTED: u32 = 1 << 0;
const STS_HOST_SYSTEM_ERROR: u32 = 1 << 2;
const STS_EVENT_INTERRUPT: u32 = 1 << 3;
const STS_NOT_READY: u32 = 1 << 11;
const STS_HOST_CONTROLLER_ERROR: u32 = 1 << 12;

pub const PORT_CONNECTED: u32 = 1 << 0;
pub const PORT_ENABLED: u32 = 1 << 1;
const PORT_RESET: u32 = 1 << 4;
const PORT_POWER: u32 = 1 << 9;
const PORT_SPEED_SHIFT: u32 = 10;
const PORT_INDICATOR: u32 = 3 << 14;
const PORT_CONNECT_CHANGE: u32 = 1 << 17;
const PORT_RESET_CHANGE: u32 = 1 << 21;
/// Every change bit, which are all written with a one to clear them.
const PORT_CHANGES: u32 = 0x7f << 17;
const PORT_WAKE: u32 = 7 << 25;
/// What a write has to put back as it was: everything else is either cleared by a one, like the change
/// bits and PED, or does something when written.
const PORT_PRESERVE: u32 = PORT_POWER | PORT_INDICATOR | PORT_WAKE;

const INTERRUPTER0: usize = 0x20;
const IMAN: usize = 0x00;
const IMOD: usize = 0x04;
const ERSTSZ: usize = 0x08;
const ERSTBA: usize = 0x10;
const ERDP: usize = 0x18;
const IMAN_PENDING: u32 = 1 << 0;
const IMAN_ENABLE: u32 = 1 << 1;
const ERDP_BUSY: u64 = 1 << 3;

const ENDPOINT_HALTED: u32 = 2;
const ENDPOINT_STOPPED: u32 = 3;
const ENDPOINT_ERROR: u32 = 4;

/// Devices at once.
pub const SLOTS: usize = 8;
/// Endpoints of a device with rings, EP0 first.
pub const PIPES: usize = 4;
pub const ALIGNMENT: u64 = 0x1_0000;

const DCBAA: usize = 0x0000;
const ERST: usize = 0x0800;
const SCRATCHPAD_ARRAY: usize = 0x0840;
const MOST_SCRATCHPADS: usize = 4;
const COMMAND_RING: usize = 0x1000;
const COMMAND_TRBS: usize = 256;
const EVENT_RING: usize = 0x2000;
const EVENT_TRBS: usize = 256;
const INPUT_CONTEXT: usize = 0x3000;
const SCRATCHPADS: usize = 0x4000;
const PAGE: usize = 0x1000;
const SLOT_AREAS: usize = 0x8000;
const SLOT_AREA: usize = 0x8000;
// Within a slot's area.
const OUTPUT_CONTEXT: usize = 0x0000;
const EP0_BUFFER: usize = 0x0800;
/// The most a control transfer moves.
pub const EP0_BUFFER_SIZE: usize = 0x0800;
const RINGS: usize = 0x1000;
const RING_SIZE: usize = 0x0400;
const RING_TRBS: usize = RING_SIZE / trb::SIZE;
const BUFFERS: usize = 0x2000;
/// The most one TD of a bulk or interrupt endpoint moves. A bigger transfer is several.
pub const BUFFER_SIZE: usize = 0x2000;

/// How big the shared memory has to be.
pub const MEMORY: usize = SLOT_AREAS + SLOTS * SLOT_AREA;

/// A TD on an endpoint: where its TRBs are, and how it ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Td {
    busy: bool,
    done: bool,
    trbs: [u64; 3],
    count: usize,
    requested: u32,
    residue: u32,
    code: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Pipe {
    /// Its Device Context Index, or 0 if there isn't one.
    dci: u8,
    ring: ProducerRing,
    td: Td,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Slot {
    /// The controller's number for it, or 0 if it's free.
    id: u8,
    context: SlotContext,
    pipes: [Pipe; PIPES],
}

/// A controller, with what it's been told.
pub struct Xhci<R: Regs, M: SharedMemory> {
    regs: R,
    memory: M,
    operational: usize,
    runtime: usize,
    doorbells: usize,
    context_size: usize,
    ports: u8,
    commands: ProducerRing,
    events: EventRing,
    command_at: u64,
    command_done: Option<Trb>,
    port_changes: u32,
    slots: [Slot; SLOTS],
    interrupts: bool,
}

/// Where a controller's registers are, from its capability registers, for an interrupt handler that
/// can't reach the controller itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct InterruptRegisters {
    pub operational: usize,
    pub runtime: usize,
}

impl InterruptRegisters {
    pub fn read<R: Regs>(regs: &mut R) -> Self {
        Self {
            operational: (regs.read(CAPLENGTH) & 0xff) as usize,
            runtime: (regs.read(RTSOFF) & !0x1f) as usize,
        }
    }

    /// Clears interrupter 0's pending interrupt, which takes a level-triggered line down, and says whether
    /// there was one.
    pub fn acknowledge<R: Regs>(&self, regs: &mut R) -> bool {
        let iman = regs.read(self.runtime + INTERRUPTER0 + IMAN);
        if iman & IMAN_PENDING == 0 {
            return false;
        }
        regs.write(self.runtime + INTERRUPTER0 + IMAN, iman | IMAN_PENDING);
        regs.write(self.operational + USBSTS, STS_EVENT_INTERRUPT);
        true
    }
}

impl<R: Regs, M: SharedMemory> Xhci<R, M> {
    /// Reads what the controller is, and takes the memory. Nothing's changed until [`Xhci::start`].
    pub fn new(mut regs: R, memory: M) -> Result<Self, UsbError> {
        if memory.size() < MEMORY || !memory.base().is_multiple_of(ALIGNMENT) {
            return Err(UsbError::NoResources);
        }
        let operational = (regs.read(CAPLENGTH) & 0xff) as usize;
        let ports = (regs.read(HCSPARAMS1) >> 24) as u8;
        let context_size = if regs.read(HCCPARAMS1) & 1 << 2 != 0 { 64 } else { 32 };
        // Only 64-bit addresses are written, so a controller that can't take them can't have this memory
        // anywhere but low down.
        if regs.read(HCCPARAMS1) & 1 == 0 && memory.base() + MEMORY as u64 > u64::from(u32::MAX) {
            return Err(UsbError::Unsupported);
        }
        if operational == 0 || ports == 0 {
            return Err(UsbError::Controller);
        }
        Ok(Self {
            operational,
            runtime: (regs.read(RTSOFF) & !0x1f) as usize,
            doorbells: (regs.read(DBOFF) & !0x3) as usize,
            context_size,
            ports,
            regs,
            memory,
            commands: ProducerRing::default(),
            events: EventRing::default(),
            command_at: 0,
            command_done: None,
            port_changes: 0,
            slots: [Slot::default(); SLOTS],
            interrupts: false,
        })
    }

    pub const fn ports(&self) -> u8 {
        self.ports
    }

    pub const fn context_size(&self) -> usize {
        self.context_size
    }

    fn op_read(&mut self, register: usize) -> u32 {
        self.regs.read(self.operational + register)
    }

    fn op_write(&mut self, register: usize, value: u32) {
        self.regs.write(self.operational + register, value);
    }

    /// 64-bit registers, low half first, as a controller takes the whole of one when its high half's written.
    fn write64(&mut self, register: usize, value: u64) {
        self.regs.write(register, value as u32);
        self.regs.write(register + 4, (value >> 32) as u32);
    }

    fn until(
        &mut self,
        mut done: impl FnMut(&mut Self) -> bool,
        wait: &mut dyn FnMut() -> bool,
    ) -> Result<(), UsbError> {
        while !done(self) {
            if !wait() {
                return Err(UsbError::Timeout);
            }
        }
        Ok(())
    }

    /// Resets the controller and starts it, with its rings and interrupter 0, which raises its interrupt if
    /// `interrupts` says to.
    pub fn start(&mut self, interrupts: bool, wait: &mut dyn FnMut() -> bool) -> Result<(), UsbError> {
        self.until(|xhci| xhci.op_read(USBSTS) & STS_NOT_READY == 0, wait)?;
        if self.op_read(USBSTS) & STS_HALTED == 0 {
            let command = self.op_read(USBCMD);
            self.op_write(USBCMD, command & !CMD_RUN);
            self.until(|xhci| xhci.op_read(USBSTS) & STS_HALTED != 0, wait)?;
        }
        self.op_write(USBCMD, CMD_RESET);
        self.until(
            |xhci| xhci.op_read(USBCMD) & CMD_RESET == 0 && xhci.op_read(USBSTS) & STS_NOT_READY == 0,
            wait,
        )?;
        if self.op_read(PAGESIZE) & 1 == 0 {
            return Err(UsbError::Unsupported);
        }
        let slots = (self.regs.read(HCSPARAMS1) & 0xff).min(SLOTS as u32);
        self.op_write(CONFIG, slots);
        self.slots = [Slot::default(); SLOTS];

        for at in (0..SLOT_AREAS).step_by(4) {
            self.memory.store32(at, 0);
        }
        let parameters = self.regs.read(HCSPARAMS2);
        let scratchpads = ((parameters >> 21 & 0x1f) << 5 | parameters >> 27) as usize;
        if scratchpads > MOST_SCRATCHPADS {
            return Err(UsbError::NoResources);
        }
        if scratchpads > 0 {
            for index in 0..scratchpads {
                let page = SCRATCHPADS + index * PAGE;
                self.store64(SCRATCHPAD_ARRAY + index * 8, self.memory.base() + page as u64);
            }
            self.store64(DCBAA, self.memory.base() + SCRATCHPAD_ARRAY as u64);
        }
        let dcbaa = self.memory.base() + DCBAA as u64;
        self.write64(self.operational + DCBAAP, dcbaa);

        self.commands = ProducerRing::new(&mut self.memory, COMMAND_RING, COMMAND_TRBS);
        let commands = self.commands.dequeue_pointer(&self.memory);
        self.write64(self.operational + CRCR, commands);

        self.events = EventRing::new(&mut self.memory, EVENT_RING, EVENT_TRBS);
        let events = self.events.start(&self.memory);
        self.store64(ERST, events);
        self.memory.store32(ERST + 8, EVENT_TRBS as u32);
        self.memory.store32(ERST + 12, 0);
        let interrupter = self.runtime + INTERRUPTER0;
        self.regs.write(interrupter + ERSTSZ, 1);
        self.write64(interrupter + ERDP, events);
        let erst = self.memory.base() + ERST as u64;
        self.write64(interrupter + ERSTBA, erst);
        self.regs.write(interrupter + IMOD, 0);
        self.interrupts = interrupts;
        self.regs.write(
            interrupter + IMAN,
            IMAN_PENDING | if interrupts { IMAN_ENABLE } else { 0 },
        );
        self.memory.barrier();
        self.op_write(USBCMD, CMD_RUN | if interrupts { CMD_INTERRUPTS } else { 0 });
        self.until(|xhci| xhci.op_read(USBSTS) & STS_HALTED == 0, wait)
    }

    fn store64(&mut self, offset: usize, value: u64) {
        self.memory.store32(offset, value as u32);
        self.memory.store32(offset + 4, (value >> 32) as u32);
    }

    fn doorbell(&mut self, slot: u8, target: u8) {
        self.memory.barrier();
        self.regs
            .write(self.doorbells + 4 * usize::from(slot), u32::from(target));
    }

    /// Whether it's stopped by an error of its own, after which nothing it says can be believed.
    pub fn is_dead(&mut self) -> bool {
        self.op_read(USBSTS) & (STS_HOST_SYSTEM_ERROR | STS_HOST_CONTROLLER_ERROR | STS_HALTED) != 0
    }

    /// Takes every event the controller's written, and tells it where it's got to.
    pub fn process_events(&mut self) {
        let mut any = false;
        while let Some(event) = self.events.next(&self.memory) {
            any = true;
            match event.kind() {
                trb::COMMAND_COMPLETION if event.parameter == self.command_at => self.command_done = Some(event),
                trb::TRANSFER_EVENT => self.on_transfer(event),
                trb::PORT_STATUS_CHANGE => {
                    let port = event.port();
                    if (1..=32).contains(&port) {
                        self.port_changes |= 1 << (port - 1);
                    }
                }
                _ => {}
            }
        }
        if any {
            let dequeue = self.events.dequeue_pointer(&self.memory);
            self.write64(self.runtime + INTERRUPTER0 + ERDP, dequeue | ERDP_BUSY);
        }
    }

    fn on_transfer(&mut self, event: Trb) {
        let Some(index) = self.slot_index(event.slot()) else {
            return;
        };
        let Some(pipe) = self.slots[index]
            .pipes
            .iter_mut()
            .find(|pipe| pipe.dci != 0 && pipe.dci == event.endpoint())
        else {
            return;
        };
        let td = &mut pipe.td;
        // An event for a TD that's been taken back, or anything else that isn't this TD's, is no news.
        if !td.busy || td.done || !td.trbs[..td.count].contains(&event.parameter) {
            return;
        }
        let last = event.parameter == td.trbs[td.count - 1];
        match event.code() {
            code::SUCCESS => {
                if last {
                    td.done = true;
                    td.code = code::SUCCESS;
                }
            }
            code::SHORT_PACKET => {
                td.residue = event.residue();
                if last {
                    td.done = true;
                    td.code = code::SUCCESS;
                }
            }
            other => {
                td.done = true;
                td.code = other;
            }
        }
    }

    /// Runs a command and waits for its completion, which is returned whatever its code.
    fn command(&mut self, entry: Trb, wait: &mut dyn FnMut() -> bool) -> Result<Trb, UsbError> {
        self.command_done = None;
        self.command_at = self.commands.push(&mut self.memory, entry);
        self.doorbell(0, 0);
        loop {
            self.process_events();
            if let Some(done) = self.command_done.take() {
                return Ok(done);
            }
            if !wait() {
                return Err(UsbError::Timeout);
            }
        }
    }

    fn command_ok(&mut self, entry: Trb, wait: &mut dyn FnMut() -> bool) -> Result<Trb, UsbError> {
        let done = self.command(entry, wait)?;
        match done.code() {
            code::SUCCESS => Ok(done),
            code::NO_SLOTS => Err(UsbError::NoResources),
            code::TRANSACTION => Err(UsbError::Transaction),
            code::STALL => Err(UsbError::Stall),
            _ => Err(UsbError::Controller),
        }
    }

    /// A no-op through the command ring, to see that it goes round.
    pub fn no_op(&mut self, wait: &mut dyn FnMut() -> bool) -> Result<(), UsbError> {
        self.command_ok(Trb::new(trb::NO_OP_COMMAND, 0, 0, 0), wait).map(|_| ())
    }

    /// The ports whose status has changed since this was last asked, a bit each from port 1.
    pub fn take_port_changes(&mut self) -> u32 {
        self.process_events();
        core::mem::take(&mut self.port_changes)
    }

    pub fn port_status(&mut self, port: u8) -> u32 {
        self.op_read(PORTSC + 0x10 * usize::from(port - 1))
    }

    fn write_port(&mut self, port: u8, bits: u32) {
        let now = self.port_status(port);
        self.op_write(PORTSC + 0x10 * usize::from(port - 1), now & PORT_PRESERVE | bits);
    }

    /// Clears what's changed on a port, so that the next change is news.
    pub fn acknowledge_port(&mut self, port: u8) {
        let changes = self.port_status(port) & PORT_CHANGES;
        self.write_port(port, changes);
    }

    /// Resets a USB 2 port to enable it, which a USB 3 port has done for itself, and says how fast the device
    /// on it is.
    pub fn reset_port(&mut self, port: u8, wait: &mut dyn FnMut() -> bool) -> Result<Speed, UsbError> {
        if port == 0 || port > self.ports {
            return Err(UsbError::Unsupported);
        }
        let status = self.port_status(port);
        if status & PORT_CONNECTED == 0 {
            return Err(UsbError::Disconnected);
        }
        if status & PORT_ENABLED == 0 {
            self.write_port(port, status & PORT_CHANGES | PORT_RESET);
            self.until(
                |xhci| {
                    let status = xhci.port_status(port);
                    status & PORT_RESET == 0 && status & PORT_RESET_CHANGE != 0 || status & PORT_CONNECTED == 0
                },
                wait,
            )?;
        }
        self.acknowledge_port(port);
        let status = self.port_status(port);
        if status & PORT_CONNECTED == 0 {
            return Err(UsbError::Disconnected);
        }
        if status & PORT_ENABLED == 0 {
            return Err(UsbError::Transaction);
        }
        speed_from_id(status >> PORT_SPEED_SHIFT & 0xf).ok_or(UsbError::Unsupported)
    }

    pub fn port_connect_changed(status: u32) -> bool {
        status & PORT_CONNECT_CHANGE != 0
    }

    fn slot_index(&self, id: u8) -> Option<usize> {
        let index = usize::from(id).checked_sub(1)?;
        (index < SLOTS && self.slots[index].id == id).then_some(index)
    }

    fn slot_area(index: usize) -> usize {
        SLOT_AREAS + index * SLOT_AREA
    }

    fn ring_offset(index: usize, pipe: usize) -> usize {
        Self::slot_area(index) + RINGS + pipe * RING_SIZE
    }

    fn buffer_offset(index: usize, pipe: usize) -> usize {
        if pipe == 0 {
            Self::slot_area(index) + EP0_BUFFER
        } else {
            Self::slot_area(index) + BUFFERS + (pipe - 1) * BUFFER_SIZE
        }
    }

    /// Asks for a slot for a new device.
    pub fn enable_slot(&mut self, wait: &mut dyn FnMut() -> bool) -> Result<u8, UsbError> {
        let done = self.command_ok(Trb::new(trb::ENABLE_SLOT, 0, 0, 0), wait)?;
        let id = done.slot();
        let Some(index) = usize::from(id).checked_sub(1).filter(|index| *index < SLOTS) else {
            // One this can't keep, given back.
            let _ = self.command(Trb::new(trb::DISABLE_SLOT, 0, 0, 0).with_slot(id), wait);
            return Err(UsbError::NoResources);
        };
        let area = Self::slot_area(index);
        for at in (area..area + RINGS).step_by(4) {
            self.memory.store32(at, 0);
        }
        self.store64(
            DCBAA + 8 * usize::from(id),
            self.memory.base() + (area + OUTPUT_CONTEXT) as u64,
        );
        self.slots[index] = Slot {
            id,
            ..Default::default()
        };
        Ok(id)
    }

    /// Gives a slot back, with whatever its device was doing.
    pub fn disable_slot(&mut self, id: u8, wait: &mut dyn FnMut() -> bool) -> Result<(), UsbError> {
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        self.slots[index] = Slot::default();
        self.store64(DCBAA + 8 * usize::from(id), 0);
        self.command_ok(Trb::new(trb::DISABLE_SLOT, 0, 0, 0).with_slot(id), wait)
            .map(|_| ())
    }

    fn clear_input(&mut self) {
        for at in (INPUT_CONTEXT..INPUT_CONTEXT + 33 * self.context_size).step_by(4) {
            self.memory.store32(at, 0);
        }
    }

    fn put_words(&mut self, offset: usize, words: &[u32]) {
        for (index, word) in words.iter().enumerate() {
            self.memory.store32(offset + 4 * index, *word);
        }
    }

    /// Gives the device in a slot its address, with EP0 ready at the packet size its speed starts with.
    pub fn address_device(
        &mut self,
        id: u8,
        root_port: u8,
        route: u32,
        speed: Speed,
        wait: &mut dyn FnMut() -> bool,
    ) -> Result<(), UsbError> {
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        let ring = ProducerRing::new(&mut self.memory, Self::ring_offset(index, 0), RING_TRBS);
        let context = SlotContext {
            route,
            speed: speed_id(speed),
            hub: false,
            entries: 1,
            root_port,
            ports: 0,
        };
        self.slots[index].context = context;
        self.slots[index].pipes[0] = Pipe {
            dci: 1,
            ring,
            td: Td::default(),
        };
        self.clear_input();
        let size = self.context_size;
        self.memory.store32(INPUT_CONTEXT + 4, 1 << 0 | 1 << 1);
        self.put_words(INPUT_CONTEXT + size, &context.words());
        let ep0 = endpoint_words(
            &context::control_endpoint(speed.initial_max_packet0()),
            speed,
            ring.dequeue_pointer(&self.memory),
        );
        self.put_words(INPUT_CONTEXT + 2 * size, &ep0);
        let input = self.memory.base() + INPUT_CONTEXT as u64;
        self.command_ok(Trb::new(trb::ADDRESS_DEVICE, input, 0, 0).with_slot(id), wait)
            .map(|_| ())
    }

    /// Tells the controller EP0's packet size, once the device has said it.
    pub fn set_max_packet0(&mut self, id: u8, max_packet: u16, wait: &mut dyn FnMut() -> bool) -> Result<(), UsbError> {
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        let speed = speed_from_id(u32::from(self.slots[index].context.speed)).ok_or(UsbError::Controller)?;
        self.clear_input();
        self.memory.store32(INPUT_CONTEXT + 4, 1 << 1);
        let dequeue = self.slots[index].pipes[0].ring.dequeue_pointer(&self.memory);
        let ep0 = endpoint_words(&context::control_endpoint(max_packet), speed, dequeue);
        self.put_words(INPUT_CONTEXT + 2 * self.context_size, &ep0);
        let input = self.memory.base() + INPUT_CONTEXT as u64;
        self.command_ok(Trb::new(trb::EVALUATE_CONTEXT, input, 0, 0).with_slot(id), wait)
            .map(|_| ())
    }

    /// Adds a device's endpoints, a ring each, and says if it's a hub with this many ports. The device's
    /// own SET_CONFIGURATION is the caller's, after this.
    pub fn configure_endpoints(
        &mut self,
        id: u8,
        endpoints: &[Endpoint],
        hub_ports: Option<u8>,
        wait: &mut dyn FnMut() -> bool,
    ) -> Result<(), UsbError> {
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        if endpoints.len() >= PIPES {
            return Err(UsbError::NoResources);
        }
        let speed = speed_from_id(u32::from(self.slots[index].context.speed)).ok_or(UsbError::Controller)?;
        self.clear_input();
        let size = self.context_size;
        let mut add = 1u32;
        let mut last = 1u8;
        for (at, endpoint) in endpoints.iter().enumerate() {
            let pipe = at + 1;
            let dci = dci(endpoint.address);
            let ring = ProducerRing::new(&mut self.memory, Self::ring_offset(index, pipe), RING_TRBS);
            self.slots[index].pipes[pipe] = Pipe {
                dci,
                ring,
                td: Td::default(),
            };
            add |= 1 << dci;
            last = last.max(dci);
            let words = endpoint_words(endpoint, speed, ring.dequeue_pointer(&self.memory));
            self.put_words(INPUT_CONTEXT + (usize::from(dci) + 1) * size, &words);
        }
        let mut context = self.slots[index].context;
        context.entries = last;
        if let Some(ports) = hub_ports {
            context.hub = true;
            context.ports = ports;
        }
        self.slots[index].context = context;
        self.memory.store32(INPUT_CONTEXT + 4, add);
        self.put_words(INPUT_CONTEXT + size, &context.words());
        let input = self.memory.base() + INPUT_CONTEXT as u64;
        self.command_ok(Trb::new(trb::CONFIGURE_ENDPOINT, input, 0, 0).with_slot(id), wait)
            .map(|_| ())
    }

    fn pipe_index(&self, index: usize, endpoint: u8) -> Result<usize, UsbError> {
        let dci = dci(endpoint);
        self.slots[index]
            .pipes
            .iter()
            .position(|pipe| pipe.dci != 0 && pipe.dci == dci)
            .ok_or(UsbError::Unsupported)
    }

    fn start_td(&mut self, index: usize, pipe: usize, trbs: &[Trb], requested: u32) -> Result<(), UsbError> {
        if self.slots[index].pipes[pipe].td.busy {
            return Err(UsbError::NoResources);
        }
        let mut td = Td {
            busy: true,
            count: trbs.len(),
            requested,
            ..Default::default()
        };
        for (at, entry) in trbs.iter().enumerate() {
            td.trbs[at] = self.slots[index].pipes[pipe].ring.push(&mut self.memory, *entry);
        }
        self.slots[index].pipes[pipe].td = td;
        let (id, dci) = (self.slots[index].id, self.slots[index].pipes[pipe].dci);
        self.doorbell(id, dci);
        Ok(())
    }

    /// How a TD ended, if it has, which frees the endpoint for the next.
    fn finish_td(&mut self, index: usize, pipe: usize) -> Option<Result<usize, UsbError>> {
        let td = self.slots[index].pipes[pipe].td;
        if !td.done {
            return None;
        }
        self.slots[index].pipes[pipe].td = Td::default();
        Some(match td.code {
            code::SUCCESS => Ok(td.requested.saturating_sub(td.residue) as usize),
            code::STALL => Err(UsbError::Stall),
            code::TRANSACTION | code::BABBLE | code::DATA_BUFFER => Err(UsbError::Transaction),
            code::STOPPED | code::STOPPED_LENGTH_INVALID | code::STOPPED_SHORT_PACKET => Err(UsbError::Timeout),
            _ => Err(UsbError::Controller),
        })
    }

    fn endpoint_state(&mut self, index: usize, dci: u8) -> u32 {
        let at = Self::slot_area(index) + OUTPUT_CONTEXT + usize::from(dci) * self.context_size;
        self.memory.load32(at) & 7
    }

    /// After an error, gets an endpoint going again from the next TRB on its ring: Reset Endpoint if it's
    /// halted, then the dequeue pointer moved past what it was doing.
    fn recover(&mut self, index: usize, pipe: usize, wait: &mut dyn FnMut() -> bool) -> Result<(), UsbError> {
        let (id, dci) = (self.slots[index].id, self.slots[index].pipes[pipe].dci);
        let mut state = self.endpoint_state(index, dci);
        if state == ENDPOINT_HALTED {
            self.command_ok(
                Trb::new(trb::RESET_ENDPOINT, 0, 0, 0).with_slot(id).with_endpoint(dci),
                wait,
            )?;
            state = self.endpoint_state(index, dci);
        }
        if state == ENDPOINT_STOPPED || state == ENDPOINT_ERROR {
            let dequeue = self.slots[index].pipes[pipe].ring.dequeue_pointer(&self.memory);
            self.command_ok(
                Trb::new(trb::SET_TR_DEQUEUE, dequeue, 0, 0)
                    .with_slot(id)
                    .with_endpoint(dci),
                wait,
            )?;
        }
        self.slots[index].pipes[pipe].td = Td::default();
        Ok(())
    }

    /// Takes back a TD that's taking too long: Stop Endpoint, then on from the next TRB.
    fn cancel(&mut self, index: usize, pipe: usize, wait: &mut dyn FnMut() -> bool) -> Result<(), UsbError> {
        let (id, dci) = (self.slots[index].id, self.slots[index].pipes[pipe].dci);
        // An endpoint that's halted or stopped already says so, and is recovered the same either way.
        let _ = self.command(
            Trb::new(trb::STOP_ENDPOINT, 0, 0, 0).with_slot(id).with_endpoint(dci),
            wait,
        )?;
        self.recover(index, pipe, wait)
    }

    fn wait_td(&mut self, index: usize, pipe: usize, wait: &mut dyn FnMut() -> bool) -> Result<usize, UsbError> {
        loop {
            self.process_events();
            if let Some(result) = self.finish_td(index, pipe) {
                if result.is_err() {
                    self.recover(index, pipe, wait)?;
                }
                return result;
            }
            if !wait() {
                self.cancel(index, pipe, wait)?;
                return Err(UsbError::Timeout);
            }
        }
    }

    fn control(
        &mut self,
        id: u8,
        setup: Setup,
        length: usize,
        out: Option<&[u8]>,
        wait: &mut dyn FnMut() -> bool,
    ) -> Result<usize, UsbError> {
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        if length > EP0_BUFFER_SIZE || length != usize::from(setup.length) {
            return Err(UsbError::Unsupported);
        }
        let buffer = Self::buffer_offset(index, 0);
        if let Some(data) = out {
            self.memory.write(buffer, data);
        }
        let is_in = setup.is_in();
        let transfer = match (length, is_in) {
            (0, _) => trb::TRANSFER_NO_DATA,
            (_, true) => trb::TRANSFER_IN,
            (_, false) => trb::TRANSFER_OUT,
        };
        let mut trbs = [Trb::setup(setup.to_bytes(), transfer), Trb::default(), Trb::default()];
        let count = if length == 0 {
            trbs[1] = Trb::status_stage(true);
            2
        } else {
            let address = self.memory.base() + buffer as u64;
            trbs[1] = Trb::data(address, length as u32, is_in);
            trbs[2] = Trb::status_stage(!is_in);
            3
        };
        self.start_td(index, 0, &trbs[..count], length as u32)?;
        self.wait_td(index, 0, wait)
    }

    pub fn control_in(
        &mut self,
        id: u8,
        setup: Setup,
        buffer: &mut [u8],
        wait: &mut dyn FnMut() -> bool,
    ) -> Result<usize, UsbError> {
        let length = usize::from(setup.length).min(buffer.len());
        let setup = Setup {
            length: length as u16,
            ..setup
        };
        let moved = self.control(id, setup, length, None, wait)?.min(length);
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        self.memory.read(Self::buffer_offset(index, 0), &mut buffer[..moved]);
        Ok(moved)
    }

    pub fn control_out(
        &mut self,
        id: u8,
        setup: Setup,
        data: &[u8],
        wait: &mut dyn FnMut() -> bool,
    ) -> Result<(), UsbError> {
        let setup = Setup {
            length: data.len() as u16,
            ..setup
        };
        self.control(id, setup, data.len(), Some(data), wait).map(|_| ())
    }

    /// Reads a bulk or interrupt endpoint until `buffer` is full or a packet comes short.
    pub fn bulk_in(
        &mut self,
        id: u8,
        endpoint: u8,
        buffer: &mut [u8],
        wait: &mut dyn FnMut() -> bool,
    ) -> Result<usize, UsbError> {
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        let pipe = self.pipe_index(index, endpoint)?;
        let bounce = Self::buffer_offset(index, pipe);
        let mut total = 0;
        for chunk in buffer.chunks_mut(BUFFER_SIZE) {
            let address = self.memory.base() + bounce as u64;
            self.start_td(
                index,
                pipe,
                &[Trb::normal(address, chunk.len() as u32)],
                chunk.len() as u32,
            )?;
            let moved = self.wait_td(index, pipe, wait)?.min(chunk.len());
            self.memory.read(bounce, &mut chunk[..moved]);
            total += moved;
            if moved < chunk.len() {
                break;
            }
        }
        Ok(total)
    }

    pub fn bulk_out(
        &mut self,
        id: u8,
        endpoint: u8,
        data: &[u8],
        wait: &mut dyn FnMut() -> bool,
    ) -> Result<(), UsbError> {
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        let pipe = self.pipe_index(index, endpoint)?;
        let bounce = Self::buffer_offset(index, pipe);
        for chunk in data.chunks(BUFFER_SIZE) {
            self.memory.write(bounce, chunk);
            let address = self.memory.base() + bounce as u64;
            self.start_td(
                index,
                pipe,
                &[Trb::normal(address, chunk.len() as u32)],
                chunk.len() as u32,
            )?;
            if self.wait_td(index, pipe, wait)? != chunk.len() {
                return Err(UsbError::Transaction);
            }
        }
        Ok(())
    }

    /// Starts a read of up to `length` that's left to finish whenever the device has something, as a
    /// keyboard's reports are. Nothing's done if one's already waiting.
    pub fn start_in(&mut self, id: u8, endpoint: u8, length: usize) -> Result<(), UsbError> {
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        let pipe = self.pipe_index(index, endpoint)?;
        if self.slots[index].pipes[pipe].td.busy {
            return Ok(());
        }
        let length = length.min(BUFFER_SIZE);
        let address = self.memory.base() + Self::buffer_offset(index, pipe) as u64;
        self.start_td(index, pipe, &[Trb::normal(address, length as u32)], length as u32)
    }

    /// What a read [`Xhci::start_in`] started has brought, if it's finished, into `buffer`.
    pub fn poll_in(
        &mut self,
        id: u8,
        endpoint: u8,
        buffer: &mut [u8],
        wait: &mut dyn FnMut() -> bool,
    ) -> Option<Result<usize, UsbError>> {
        let index = self.slot_index(id)?;
        let pipe = self.pipe_index(index, endpoint).ok()?;
        self.process_events();
        let result = self.finish_td(index, pipe)?;
        Some(match result {
            Ok(moved) => {
                let moved = moved.min(buffer.len());
                self.memory.read(Self::buffer_offset(index, pipe), &mut buffer[..moved]);
                Ok(moved)
            }
            Err(error) => self.recover(index, pipe, wait).and(Err(error)),
        })
    }

    /// Takes back a read [`Xhci::start_in`] started.
    pub fn cancel_in(&mut self, id: u8, endpoint: u8, wait: &mut dyn FnMut() -> bool) -> Result<(), UsbError> {
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        let pipe = self.pipe_index(index, endpoint)?;
        if !self.slots[index].pipes[pipe].td.busy {
            return Ok(());
        }
        self.cancel(index, pipe, wait)
    }

    /// Clears the controller's side of a halt, as the device's is cleared by CLEAR_FEATURE: an endpoint
    /// that isn't halted is left as it is.
    pub fn reset_endpoint(&mut self, id: u8, endpoint: u8, wait: &mut dyn FnMut() -> bool) -> Result<(), UsbError> {
        let index = self.slot_index(id).ok_or(UsbError::Disconnected)?;
        let pipe = self.pipe_index(index, endpoint)?;
        self.recover(index, pipe, wait)
    }

    /// Whether interrupter 0 interrupts.
    pub const fn interrupts(&self) -> bool {
        self.interrupts
    }
}

#[cfg(test)]
mod model;
