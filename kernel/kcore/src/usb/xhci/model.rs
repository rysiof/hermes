//! A model of an xHCI controller on the host, with one device on port 1, for what QEMU's controller and
//! devices never do: a device that NAKs for longer than anyone waits, so that a transfer has to be taken back,
//! and events that come for a TD that's gone. It follows the rings by their cycle bits and link TRBs, as a
//! controller does, keeps an event ring that fills up if ERDP isn't moved, and halts an endpoint on a STALL.

use super::ring::tests::Ram;
use super::trb::{self, Trb, code};
use super::{MEMORY, Xhci};
use crate::regs::Regs;
use crate::usb::{Setup, Speed, UsbError};
use crate::virtio::SharedMemory;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::vec;
use std::vec::Vec;

const BASE: u64 = 0x4000_0000;
const CAPLENGTH: usize = 0x20;
const RUNTIME: usize = 0x1000;
const DOORBELLS: usize = 0x2000;
const PORTS: usize = 2;

const RUNNING: u32 = 1;
const HALTED: u32 = 2;
const STOPPED: u32 = 3;

/// What the device on port 1 has to say.
#[derive(Default)]
pub struct Device {
    /// Bytes for its bulk IN endpoint, 0x81, a packet each; with none it NAKs.
    pub bulk_in: VecDeque<Vec<u8>>,
    /// Whether the next control transfer STALLs.
    pub stall_next: bool,
    /// Whether a TD that's stopped says so only when its endpoint's next rung, as a controller that's
    /// slow about it might.
    pub late_stopped: bool,
    pub requests: Vec<Setup>,
}

#[derive(Clone, Copy, Default)]
struct Endpoint {
    dequeue: u64,
    cycle: bool,
    state: u32,
}

#[derive(Default)]
struct State {
    halted: bool,
    command_dequeue: u64,
    command_cycle: bool,
    dcbaa: u64,
    erst: u64,
    event_base: u64,
    event_size: usize,
    event_index: usize,
    event_cycle: bool,
    erdp: u64,
    iman: u32,
    usbsts: u32,
    lost_events: usize,
    ports: [u32; PORTS],
    erstba_low: u32,
    dcbaa_low: u32,
    crcr_low: u32,
    erdp_low: u32,
    /// By slot and DCI.
    endpoints: [[Endpoint; 32]; 9],
    late: Option<Trb>,
    slots: [bool; 9],
}

pub struct Model {
    ram: Rc<RefCell<Ram>>,
    state: State,
    pub device: Device,
}

/// The controller's registers, and its memory, from the CPU's side.
#[derive(Clone)]
pub struct Handle(pub Rc<RefCell<Model>>);

pub struct Memory(Rc<RefCell<Ram>>);

impl SharedMemory for Memory {
    fn base(&self) -> u64 {
        BASE
    }
    fn size(&self) -> usize {
        MEMORY
    }
    fn load16(&self, offset: usize) -> u16 {
        self.0.borrow().load16(offset)
    }
    fn load32(&self, offset: usize) -> u32 {
        self.0.borrow().load32(offset)
    }
    fn store16(&mut self, offset: usize, value: u16) {
        self.0.borrow_mut().store16(offset, value)
    }
    fn store32(&mut self, offset: usize, value: u32) {
        self.0.borrow_mut().store32(offset, value)
    }
    fn read(&self, offset: usize, out: &mut [u8]) {
        self.0.borrow().read(offset, out)
    }
    fn write(&mut self, offset: usize, data: &[u8]) {
        self.0.borrow_mut().write(offset, data)
    }
    fn barrier(&self) {}
}

/// A controller started, with its model, and the device on port 1 connected at high speed.
pub fn controller() -> (Xhci<Handle, Memory>, Handle) {
    let mut ram = Ram::new(MEMORY);
    ram.base = BASE;
    let ram = Rc::new(RefCell::new(ram));
    let mut state = State {
        halted: true,
        ..Default::default()
    };
    state.ports[0] = 1 << 0 | 1 << 9 | 3 << 10 | 1 << 17;
    let model = Handle(Rc::new(RefCell::new(Model {
        ram: ram.clone(),
        state,
        device: Device::default(),
    })));
    let mut xhci = Xhci::new(model.clone(), Memory(ram)).unwrap();
    xhci.start(false, &mut patience(1000)).unwrap();
    (xhci, model)
}

impl Model {
    fn offset(&self, address: u64) -> usize {
        assert!(
            address >= BASE && address < BASE + MEMORY as u64,
            "{address:#x} isn't the controller's memory"
        );
        (address - BASE) as usize
    }

    fn load32(&self, address: u64) -> u32 {
        self.ram.borrow().load32(self.offset(address))
    }

    fn store32(&self, address: u64, value: u32) {
        let offset = self.offset(address);
        self.ram.borrow_mut().store32(offset, value);
    }

    fn load64(&self, address: u64) -> u64 {
        u64::from(self.load32(address + 4)) << 32 | u64::from(self.load32(address))
    }

    fn trb(&self, address: u64) -> Trb {
        Trb::from_words([0, 4, 8, 12].map(|at| self.load32(address + at)))
    }

    /// An event, if there's room: one fewer than the ring, as a full ring would look empty.
    fn event(&mut self, entry: Trb) {
        let next = (self.state.event_index + 1) % self.state.event_size;
        let dequeue = ((self.state.erdp & !0xf) - self.state.event_base) as usize / trb::SIZE;
        if next == dequeue {
            self.state.lost_events += 1;
            return;
        }
        let at = self.state.event_base + (self.state.event_index * trb::SIZE) as u64;
        let cycle = if self.state.event_cycle { trb::CYCLE } else { 0 };
        let words = Trb {
            control: entry.control & !trb::CYCLE | cycle,
            ..entry
        }
        .words();
        for (index, word) in words.iter().enumerate() {
            self.store32(at + 4 * index as u64, *word);
        }
        self.state.event_index = next;
        if next == 0 {
            self.state.event_cycle = !self.state.event_cycle;
        }
        self.state.iman |= 1;
        self.state.usbsts |= 1 << 3;
    }

    /// The next TRB a consumer at `dequeue` with `cycle` would take, following links.
    fn fetch(&self, dequeue: &mut u64, cycle: &mut bool) -> Option<(u64, Trb)> {
        loop {
            let entry = self.trb(*dequeue);
            if entry.cycle() != *cycle {
                return None;
            }
            if entry.kind() == trb::LINK {
                *dequeue = entry.parameter & !0xf;
                if entry.control & trb::TOGGLE_CYCLE != 0 {
                    *cycle = !*cycle;
                }
                continue;
            }
            let at = *dequeue;
            *dequeue += trb::SIZE as u64;
            return Some((at, entry));
        }
    }

    fn output_context(&self, slot: u8) -> u64 {
        self.load64(self.state.dcbaa + 8 * u64::from(slot))
    }

    fn set_state(&mut self, slot: u8, dci: u8, value: u32) {
        self.state.endpoints[usize::from(slot)][usize::from(dci)].state = value;
        let at = self.output_context(slot) + 32 * u64::from(dci);
        let word = self.load32(at);
        self.store32(at, word & !7 | value);
    }

    fn complete(&mut self, at: u64, code: u8, slot: u8) {
        self.event(Trb::new(trb::COMMAND_COMPLETION, at, u32::from(code) << 24, 0).with_slot(slot));
    }

    fn take_endpoint(&mut self, slot: u8, input: u64, dci: u8) {
        let at = input + 32 * (u64::from(dci) + 1);
        let dequeue = self.load64(at + 8);
        self.state.endpoints[usize::from(slot)][usize::from(dci)] = Endpoint {
            dequeue: dequeue & !0xf,
            cycle: dequeue & 1 != 0,
            state: RUNNING,
        };
        self.set_state(slot, dci, RUNNING);
    }

    fn commands(&mut self) {
        let (mut dequeue, mut cycle) = (self.state.command_dequeue, self.state.command_cycle);
        while let Some((at, command)) = self.fetch(&mut dequeue, &mut cycle) {
            let slot = command.slot();
            let dci = command.endpoint();
            let s = usize::from(slot);
            match command.kind() {
                trb::NO_OP_COMMAND => self.complete(at, code::SUCCESS, 0),
                trb::ENABLE_SLOT => match (1..9).find(|slot| !self.state.slots[*slot]) {
                    Some(free) => {
                        self.state.slots[free] = true;
                        self.complete(at, code::SUCCESS, free as u8);
                    }
                    None => self.complete(at, code::NO_SLOTS, 0),
                },
                trb::DISABLE_SLOT => {
                    self.state.slots[s] = false;
                    self.complete(at, code::SUCCESS, slot);
                }
                trb::ADDRESS_DEVICE | trb::CONFIGURE_ENDPOINT | trb::EVALUATE_CONTEXT => {
                    let input = command.parameter;
                    let add = self.load32(input + 4);
                    if command.kind() != trb::EVALUATE_CONTEXT {
                        for dci in 1..32 {
                            if add & 1 << dci != 0 {
                                self.take_endpoint(slot, input, dci);
                            }
                        }
                    }
                    self.complete(at, code::SUCCESS, slot);
                }
                trb::RESET_ENDPOINT => {
                    if self.state.endpoints[s][usize::from(dci)].state == HALTED {
                        self.set_state(slot, dci, STOPPED);
                        self.complete(at, code::SUCCESS, slot);
                    } else {
                        self.complete(at, code::CONTEXT_STATE, slot);
                    }
                }
                trb::STOP_ENDPOINT => {
                    let endpoint = self.state.endpoints[s][usize::from(dci)];
                    if endpoint.state == RUNNING {
                        // What it was waiting on is said to have stopped, as a controller does.
                        let mut look = (endpoint.dequeue, endpoint.cycle);
                        if let Some((trb_at, _)) = self.fetch(&mut look.0, &mut look.1) {
                            let event = Trb::new(trb::TRANSFER_EVENT, trb_at, u32::from(code::STOPPED) << 24, 0)
                                .with_slot(slot)
                                .with_endpoint(dci);
                            if self.device.late_stopped {
                                self.state.late = Some(event);
                            } else {
                                self.event(event);
                            }
                        }
                        self.set_state(slot, dci, STOPPED);
                        self.complete(at, code::SUCCESS, slot);
                    } else {
                        self.complete(at, code::CONTEXT_STATE, slot);
                    }
                }
                trb::SET_TR_DEQUEUE => {
                    let endpoint = &mut self.state.endpoints[s][usize::from(dci)];
                    if endpoint.state == STOPPED {
                        endpoint.dequeue = command.parameter & !0xf;
                        endpoint.cycle = command.parameter & 1 != 0;
                        self.complete(at, code::SUCCESS, slot);
                    } else {
                        self.complete(at, code::CONTEXT_STATE, slot);
                    }
                }
                _ => self.complete(at, code::TRB, slot),
            }
        }
        self.state.command_dequeue = dequeue;
        self.state.command_cycle = cycle;
    }

    fn transfer_event(&mut self, slot: u8, dci: u8, at: u64, code: u8, residue: u32) {
        let event = Trb::new(trb::TRANSFER_EVENT, at, u32::from(code) << 24 | residue, 0);
        self.event(event.with_slot(slot).with_endpoint(dci));
    }

    /// Runs what's on an endpoint's ring, until it's empty or the device NAKs.
    fn transfers(&mut self, slot: u8, dci: u8) {
        let (s, d) = (usize::from(slot), usize::from(dci));
        if let Some(late) = self.state.late.take() {
            self.event(late);
        }
        if self.state.endpoints[s][d].state == STOPPED {
            self.set_state(slot, dci, RUNNING);
        }
        loop {
            let endpoint = self.state.endpoints[s][d];
            if endpoint.state != RUNNING {
                return;
            }
            let (mut dequeue, mut cycle) = (endpoint.dequeue, endpoint.cycle);
            let Some((at, first)) = self.fetch(&mut dequeue, &mut cycle) else {
                return;
            };
            if first.kind() == trb::SETUP {
                let setup = Setup::from_bytes(first.parameter.to_le_bytes());
                self.device.requests.push(setup);
                let mut stages = Vec::new();
                while let Some(stage) = self.fetch(&mut dequeue, &mut cycle) {
                    let last = stage.1.kind() == trb::STATUS;
                    stages.push(stage);
                    if last {
                        break;
                    }
                }
                if core::mem::take(&mut self.device.stall_next) {
                    self.transfer_event(slot, dci, at, code::STALL, 0);
                    self.state.endpoints[s][d].dequeue = dequeue;
                    self.state.endpoints[s][d].cycle = cycle;
                    self.set_state(slot, dci, HALTED);
                    return;
                }
                for (stage_at, stage) in stages {
                    if stage.kind() == trb::DATA && setup.is_in() {
                        // A device descriptor, 18 bytes, whatever's asked.
                        let reply = [18u8, 1, 0, 2, 0, 0, 0, 64, 0x34, 0x12, 0x78, 0x56, 0, 1, 0, 0, 0, 1];
                        let length = (stage.status & 0x1ffff) as usize;
                        let moved = reply.len().min(length);
                        let offset = self.offset(stage.parameter);
                        self.ram.borrow_mut().write(offset, &reply[..moved]);
                        if moved < length {
                            self.transfer_event(slot, dci, stage_at, code::SHORT_PACKET, (length - moved) as u32);
                        }
                    }
                    if stage.control & trb::INTERRUPT_ON_COMPLETION != 0 {
                        self.transfer_event(slot, dci, stage_at, code::SUCCESS, 0);
                    }
                }
            } else {
                // A bulk IN TD of one TRB, which waits on the ring while the device NAKs.
                let Some(packet) = self.device.bulk_in.pop_front() else {
                    return;
                };
                let length = (first.status & 0x1ffff) as usize;
                let moved = packet.len().min(length);
                let offset = self.offset(first.parameter);
                self.ram.borrow_mut().write(offset, &packet[..moved]);
                let code = if moved < length {
                    code::SHORT_PACKET
                } else {
                    code::SUCCESS
                };
                self.transfer_event(slot, dci, at, code, (length - moved) as u32);
            }
            self.state.endpoints[s][d].dequeue = dequeue;
            self.state.endpoints[s][d].cycle = cycle;
        }
    }

    /// Whatever's waiting on a bulk endpoint, once the device has something to say.
    pub fn kick(&mut self, slot: u8, dci: u8) {
        self.transfers(slot, dci);
    }

    pub fn lost_events(&self) -> usize {
        self.state.lost_events
    }
}

impl Regs for Handle {
    fn read(&mut self, offset: usize) -> u32 {
        let model = self.0.borrow();
        let state = &model.state;
        match offset {
            0x00 => CAPLENGTH as u32 | 0x0100 << 16,
            0x04 => (PORTS as u32) << 24 | 1 << 8 | 8,
            0x08 => 0,
            0x10 => 1,
            0x14 => DOORBELLS as u32,
            0x18 => RUNTIME as u32,
            0x20 => 0,
            0x24 => state.usbsts | u32::from(state.halted),
            0x28 => 1,
            0x420 | 0x430 => state.ports[(offset - 0x420) / 0x10],
            0x1020 => state.iman,
            _ => 0,
        }
    }

    fn write(&mut self, offset: usize, value: u32) {
        let mut model = self.0.borrow_mut();
        match offset {
            0x20 => {
                if value & 2 != 0 {
                    let ports = model.state.ports;
                    model.state = State {
                        halted: true,
                        ports,
                        ..Default::default()
                    };
                } else {
                    model.state.halted = value & 1 == 0;
                }
            }
            0x24 => model.state.usbsts &= !(value & 1 << 3),
            0x38 => model.state.crcr_low = value,
            0x3c => {
                let crcr = u64::from(value) << 32 | u64::from(model.state.crcr_low);
                model.state.command_dequeue = crcr & !0x3f;
                model.state.command_cycle = crcr & 1 != 0;
            }
            0x50 => model.state.dcbaa_low = value,
            0x54 => model.state.dcbaa = u64::from(value) << 32 | u64::from(model.state.dcbaa_low),
            0x420 | 0x430 => {
                let port = &mut model.state.ports[(offset - 0x420) / 0x10];
                // Writing PED disables the port, as on hardware.
                if value & 1 << 1 != 0 {
                    *port &= !(1 << 1);
                }
                *port &= !(value & 0x7f << 17);
                if value & 1 << 4 != 0 && *port & 1 != 0 {
                    *port |= 1 << 1 | 1 << 21;
                    model.event(Trb::new(trb::PORT_STATUS_CHANGE, 1 << 24, 0, 0));
                }
            }
            0x1020 => {
                let iman = &mut model.state.iman;
                *iman = value & 2 | *iman & 1 & !(value & 1);
            }
            0x1030 => model.state.erstba_low = value,
            0x1034 => {
                let erst = u64::from(value) << 32 | u64::from(model.state.erstba_low);
                model.state.erst = erst;
                model.state.event_base = model.load64(erst);
                model.state.event_size = model.load32(erst + 8) as usize;
                model.state.event_index = 0;
                model.state.event_cycle = true;
                model.state.erdp = model.state.event_base;
            }
            0x1038 => model.state.erdp_low = value,
            0x103c => model.state.erdp = u64::from(value) << 32 | u64::from(model.state.erdp_low),
            DOORBELLS => model.commands(),
            _ if (DOORBELLS + 4..DOORBELLS + 4 * 9).contains(&offset) => {
                let slot = ((offset - DOORBELLS) / 4) as u8;
                model.transfers(slot, value as u8);
            }
            _ => {}
        }
    }
}

/// A device set up on port 1 with a bulk IN endpoint, 0x81.
fn device(xhci: &mut Xhci<Handle, Memory>) -> u8 {
    let speed = xhci.reset_port(1, &mut patience(1000)).unwrap();
    assert_eq!(speed, Speed::High);
    let slot = xhci.enable_slot(&mut patience(1000)).unwrap();
    xhci.address_device(slot, 1, 0, speed, &mut patience(1000)).unwrap();
    let bulk_in = crate::usb::desc::Endpoint {
        address: 0x81,
        kind: crate::usb::desc::TransferKind::Bulk,
        max_packet: 512,
        interval: 0,
    };
    xhci.configure_endpoints(slot, &[bulk_in], None, &mut patience(1000))
        .unwrap();
    slot
}

/// Gives up after this many looks.
fn patience(looks: usize) -> impl FnMut() -> bool {
    let mut left = looks;
    move || {
        left = left.saturating_sub(1);
        left > 0
    }
}

#[test]
fn the_command_and_event_rings_go_round_many_times() {
    let (mut xhci, model) = controller();
    for _ in 0..1000 {
        xhci.no_op(&mut patience(1000)).unwrap();
    }
    assert_eq!(model.0.borrow().lost_events(), 0);
}

#[test]
fn a_device_is_addressed_and_answers_on_ep0() {
    let (mut xhci, _model) = controller();
    let slot = device(&mut xhci);
    let mut descriptor = [0u8; 64];
    // Short: 18 of 64.
    let length = xhci
        .control_in(
            slot,
            Setup::get_descriptor(1, 0, 0, 64),
            &mut descriptor,
            &mut patience(1000),
        )
        .unwrap();
    assert_eq!(length, 18);
    assert_eq!(&descriptor[8..12], &[0x34, 0x12, 0x78, 0x56]);
}

#[test]
fn ep0_goes_on_after_a_stall() {
    let (mut xhci, model) = controller();
    let slot = device(&mut xhci);
    let mut buffer = [0u8; 18];
    model.0.borrow_mut().device.stall_next = true;
    assert_eq!(
        xhci.control_in(
            slot,
            Setup::get_descriptor(1, 0, 0, 18),
            &mut buffer,
            &mut patience(1000)
        ),
        Err(UsbError::Stall)
    );
    for _ in 0..100 {
        assert_eq!(
            xhci.control_in(
                slot,
                Setup::get_descriptor(1, 0, 0, 18),
                &mut buffer,
                &mut patience(1000)
            ),
            Ok(18)
        );
    }
}

#[test]
fn a_transfer_that_takes_too_long_is_taken_back_and_the_next_still_works() {
    let (mut xhci, model) = controller();
    let slot = device(&mut xhci);
    let mut buffer = [0u8; 512];
    // Nothing to say: the device NAKs, for longer than anyone waits.
    assert_eq!(
        xhci.bulk_in(slot, 0x81, &mut buffer, &mut patience(10)),
        Err(UsbError::Timeout)
    );
    // Now it has something, which the TD that was taken back mustn't have, nor its stopped event end the next.
    model.0.borrow_mut().device.bulk_in.push_back(b"after".to_vec());
    assert_eq!(xhci.bulk_in(slot, 0x81, &mut buffer, &mut patience(1000)), Ok(5));
    assert_eq!(&buffer[..5], b"after");
    for round in 0..100u8 {
        model.0.borrow_mut().device.bulk_in.push_back(vec![round; 3]);
        assert_eq!(xhci.bulk_in(slot, 0x81, &mut buffer, &mut patience(1000)), Ok(3));
        assert_eq!(buffer[..3], [round; 3]);
    }
}

#[test]
fn a_late_event_for_a_td_taken_back_does_not_end_the_next() {
    let (mut xhci, model) = controller();
    let slot = device(&mut xhci);
    model.0.borrow_mut().device.late_stopped = true;
    let mut buffer = [0u8; 512];
    assert_eq!(
        xhci.bulk_in(slot, 0x81, &mut buffer, &mut patience(10)),
        Err(UsbError::Timeout)
    );
    model.0.borrow_mut().device.bulk_in.push_back(b"next".to_vec());
    assert_eq!(xhci.bulk_in(slot, 0x81, &mut buffer, &mut patience(1000)), Ok(4));
    assert_eq!(&buffer[..4], b"next");
}

#[test]
fn a_read_left_waiting_finishes_whenever_the_device_says_something() {
    let (mut xhci, model) = controller();
    let slot = device(&mut xhci);
    let mut buffer = [0u8; 64];
    xhci.start_in(slot, 0x81, 64).unwrap();
    assert_eq!(xhci.poll_in(slot, 0x81, &mut buffer, &mut patience(1000)), None);
    model.0.borrow_mut().device.bulk_in.push_back(b"key".to_vec());
    model.0.borrow_mut().kick(slot, 3);
    assert_eq!(xhci.poll_in(slot, 0x81, &mut buffer, &mut patience(1000)), Some(Ok(3)));
    // Taken back while it waits, it says nothing more.
    xhci.start_in(slot, 0x81, 64).unwrap();
    xhci.cancel_in(slot, 0x81, &mut patience(1000)).unwrap();
    assert_eq!(xhci.poll_in(slot, 0x81, &mut buffer, &mut patience(1000)), None);
}

#[test]
fn a_port_is_reset_without_being_disabled() {
    let (mut xhci, model) = controller();
    assert_eq!(xhci.reset_port(1, &mut patience(1000)), Ok(Speed::High));
    let mut registers = model.clone();
    assert!(registers.read(0x420) & 1 << 1 != 0);
    // Its change bits cleared, and PED left as it is.
    xhci.acknowledge_port(1);
    let status = registers.read(0x420);
    assert_eq!(status & 0x7f << 17, 0);
    assert!(status & 1 << 1 != 0);
    assert_eq!(xhci.reset_port(2, &mut patience(1000)), Err(UsbError::Disconnected));
}
