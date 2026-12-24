//! A model of an 8042 with a keyboard and a mouse on it, written from how the parts behave: the controller's
//! one output buffer that everything comes through, with the status saying whose each byte is, its input
//! buffer that's full for a while after each write, its configuration byte, and the commands that test it and
//! hold its ports off. It can be told to have one port, to fail its tests, to put its configuration back when
//! it tests itself, to never take what it's given, and to damage a byte; the devices to want a byte again, to
//! say nothing, or to start in another scan code set: what QEMU's never do.

use super::i8042::{self, I8042, Port, config, reg};
use super::{Ps2, Ps2Callback, Ps2Error};
use crate::regs::Regs;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    Controller,
    First,
    Second,
}

/// What a controller's configuration is at power on, for the first PCs' software: translating, and interrupting.
pub const POWER_ON_CONFIG: u8 = config::TRANSLATE | config::FIRST_INTERRUPT | 1 << 2;

pub struct Keyboard {
    pub scanning: bool,
    pub set: u8,
    /// The set it's in after a reset, and whether it can be told to use another.
    pub power_on_set: u8,
    pub fixed_set: bool,
    /// Whether a reset leaves it scanning, as most do.
    pub scans_after_reset: bool,
    /// What it says of its own test after a reset.
    pub self_test: u8,
    expecting: Option<u8>,
    queue: VecDeque<u8>,
    /// How many of the next bytes it asks for again.
    pub resends: u32,
    pub silent: bool,
    /// Every byte it was sent.
    pub commands: Vec<u8>,
}

impl Keyboard {
    fn new() -> Self {
        Self {
            scanning: true,
            set: 2,
            power_on_set: 2,
            fixed_set: false,
            scans_after_reset: false,
            self_test: 0xaa,
            expecting: None,
            queue: VecDeque::new(),
            resends: 0,
            silent: false,
            commands: Vec::new(),
        }
    }

    fn take(&mut self, value: u8) {
        self.commands.push(value);
        if self.silent {
            return;
        }
        if self.resends > 0 {
            self.resends -= 1;
            self.queue.push_back(0xfe);
            return;
        }
        if let Some(command) = self.expecting.take() {
            self.queue.push_back(0xfa);
            if command == 0xf0 {
                if value == 0 {
                    self.queue.push_back(self.set);
                } else if !self.fixed_set {
                    self.set = value;
                }
            }
            return;
        }
        match value {
            0xff => {
                self.scanning = self.scans_after_reset;
                self.set = self.power_on_set;
                self.queue.clear();
                self.queue.extend([0xfa, self.self_test]);
            }
            0xf0 | 0xed | 0xf3 => {
                self.expecting = Some(value);
                self.queue.push_back(0xfa);
            }
            0xf4 => {
                self.scanning = true;
                self.queue.push_back(0xfa);
            }
            0xf5 => {
                self.scanning = false;
                self.queue.push_back(0xfa);
            }
            0xf2 => self.queue.extend([0xfa, 0xab, 0x83]),
            0xee => self.queue.push_back(0xee),
            _ => self.queue.push_back(0xfe),
        }
    }

    /// A key going down or up, by its codes in set 2 and in set 1: it sends whichever it's in, if it's scanning.
    pub fn key(&mut self, set2: &[u8], set1: &[u8]) {
        if self.scanning {
            self.queue.extend(if self.set == 2 { set2 } else { set1 });
        }
    }

    /// Bytes as they are, scanning or not.
    pub fn say(&mut self, bytes: &[u8]) {
        self.queue.extend(bytes);
    }
}

pub struct Mouse {
    pub reporting: bool,
    pub kind: u8,
    /// What it says it is after a reset, if it's a device that says.
    pub reset_kind: Option<u8>,
    pub has_wheel: bool,
    rates: Vec<u8>,
    expecting: Option<u8>,
    queue: VecDeque<u8>,
    pub resends: u32,
    pub silent: bool,
    pub commands: Vec<u8>,
}

impl Mouse {
    fn new() -> Self {
        Self {
            reporting: false,
            kind: 0,
            reset_kind: Some(0),
            has_wheel: true,
            rates: Vec::new(),
            expecting: None,
            queue: VecDeque::new(),
            resends: 0,
            silent: false,
            commands: Vec::new(),
        }
    }

    fn take(&mut self, value: u8) {
        self.commands.push(value);
        if self.silent {
            return;
        }
        if self.resends > 0 {
            self.resends -= 1;
            self.queue.push_back(0xfe);
            return;
        }
        if let Some(command) = self.expecting.take() {
            if command == 0xf3 {
                self.rates.push(value);
                if self.has_wheel && self.rates.ends_with(&[200, 100, 80]) {
                    self.kind = 3;
                }
            }
            self.queue.push_back(0xfa);
            return;
        }
        match value {
            0xff => {
                self.reporting = false;
                self.kind = 0;
                self.rates.clear();
                self.queue.clear();
                self.queue.extend([0xfa, 0xaa]);
                self.queue.extend(self.reset_kind);
            }
            0xf3 | 0xe8 => {
                self.expecting = Some(value);
                self.queue.push_back(0xfa);
            }
            0xf2 => self.queue.extend([0xfa, self.kind]),
            0xf4 => {
                self.reporting = true;
                self.queue.push_back(0xfa);
            }
            0xf5 => {
                self.reporting = false;
                self.queue.push_back(0xfa);
            }
            0xe6 | 0xe7 | 0xf6 => self.queue.push_back(0xfa),
            _ => self.queue.push_back(0xfe),
        }
    }

    /// The mouse moved, with these buttons down: a packet, if it's reporting. Up is positive, as a mouse has it.
    pub fn moved(&mut self, dx: i16, dy: i16, dz: i8, buttons: u8) {
        if !self.reporting {
            return;
        }
        let first = 0x08 | buttons & 7 | u8::from(dx < 0) << 4 | u8::from(dy < 0) << 5;
        self.queue.extend([first, dx as u8, dy as u8]);
        if self.kind == 3 {
            self.queue.push_back(dz as u8);
        }
    }

    pub fn say(&mut self, bytes: &[u8]) {
        self.queue.extend(bytes);
    }
}

pub struct Model {
    pub config: u8,
    out: Option<(u8, Source, u32)>,
    replies: VecDeque<u8>,
    pending: Option<u8>,
    breaking: bool,
    busy: u32,
    /// How many reads of the status the input buffer stays full for after a write, and whether it never empties.
    pub busy_reads: u32,
    pub stuck: bool,
    /// Writes made while the input buffer was still full, which a real one loses.
    pub writes_while_busy: u32,
    pub second_port: bool,
    pub self_test: u8,
    pub self_test_resets: bool,
    pub first_test: u8,
    pub second_test: u8,
    /// Whether it answers its own commands at all.
    pub mute: bool,
    /// Status bits to set with the next byte from a device: a parity error, or a timeout.
    pub damage_next: u32,
    pub keyboard: Keyboard,
    pub mouse: Mouse,
}

impl Model {
    pub fn new() -> Self {
        Self {
            config: POWER_ON_CONFIG,
            out: None,
            replies: VecDeque::new(),
            pending: None,
            breaking: false,
            busy: 0,
            busy_reads: 2,
            stuck: false,
            writes_while_busy: 0,
            second_port: true,
            self_test: 0x55,
            self_test_resets: false,
            first_test: 0,
            second_test: 0,
            mute: false,
            damage_next: 0,
            keyboard: Keyboard::new(),
            mouse: Mouse::new(),
        }
    }

    /// Set 2 rewritten as set 1, for the few codes the tests use: a break code's `F0` is swallowed and becomes the
    /// top bit of the code after it, and the answer "set 2" famously reads as 0x41.
    fn translate(&mut self, byte: u8) -> Option<u8> {
        if byte == 0xf0 {
            self.breaking = true;
            return None;
        }
        let code = match byte {
            0x1c => 0x1e,
            0x32 => 0x30,
            0x02 => 0x41,
            other => other,
        };
        Some(if core::mem::take(&mut self.breaking) {
            code | 0x80
        } else {
            code
        })
    }

    /// Whether there's a byte nobody's taken yet, in the output buffer or waiting to go into it.
    pub fn unread(&self) -> bool {
        self.out.is_some() || !self.keyboard.queue.is_empty()
    }

    fn refill(&mut self) {
        if self.out.is_some() {
            return;
        }
        if let Some(byte) = self.replies.pop_front() {
            self.out = Some((byte, Source::Controller, 0));
            return;
        }
        if self.config & config::FIRST_HELD == 0 {
            while let Some(byte) = self.keyboard.queue.pop_front() {
                let byte = if self.config & config::TRANSLATE != 0 {
                    self.translate(byte)
                } else {
                    Some(byte)
                };
                if let Some(byte) = byte {
                    self.out = Some((byte, Source::First, core::mem::take(&mut self.damage_next)));
                    return;
                }
            }
        }
        if self.second_port
            && self.config & config::SECOND_HELD == 0
            && let Some(byte) = self.mouse.queue.pop_front()
        {
            self.out = Some((byte, Source::Second, core::mem::take(&mut self.damage_next)));
        }
    }

    /// The two interrupt lines, as they are now.
    pub fn irqs(&mut self) -> (bool, bool) {
        self.refill();
        match self.out {
            Some((_, Source::Second, _)) => (false, self.config & config::SECOND_INTERRUPT != 0),
            Some(_) => (self.config & config::FIRST_INTERRUPT != 0, false),
            None => (false, false),
        }
    }

    fn written(&mut self) {
        if self.busy > 0 || self.stuck {
            self.writes_while_busy += 1;
        }
        self.busy = self.busy_reads;
    }

    fn reply(&mut self, byte: u8) {
        if !self.mute {
            self.replies.push_back(byte);
        }
    }

    fn command(&mut self, command: u8) {
        self.written();
        match command {
            0x20 => self.reply(self.config),
            0x60 | 0xd4 => self.pending = Some(command),
            0xa7 if self.second_port => self.config |= config::SECOND_HELD,
            0xa8 if self.second_port => self.config &= !config::SECOND_HELD,
            0xa9 => self.reply(self.second_test),
            0xaa => {
                if self.self_test_resets {
                    self.config = POWER_ON_CONFIG;
                    if !self.second_port {
                        self.config |= config::SECOND_HELD;
                    }
                }
                self.reply(self.self_test);
            }
            0xab => self.reply(self.first_test),
            0xad => self.config |= config::FIRST_HELD,
            0xae => self.config &= !config::FIRST_HELD,
            _ => {}
        }
    }

    fn data(&mut self, value: u8) {
        self.written();
        match self.pending.take() {
            Some(0x60) => {
                self.config = value;
                if !self.second_port {
                    self.config |= config::SECOND_HELD;
                }
            }
            Some(_) => {
                if self.second_port {
                    self.mouse.take(value);
                }
            }
            None => self.keyboard.take(value),
        }
    }
}

/// The model's two ports, as the controller's logic reaches them.
#[derive(Clone)]
pub struct Ports(pub Arc<Mutex<Model>>);

impl Regs for Ports {
    fn read(&mut self, offset: usize) -> u32 {
        let mut model = self.0.lock().unwrap();
        model.refill();
        match offset {
            reg::DATA => model.out.take().map_or(0, |(byte, _, _)| u32::from(byte)),
            reg::STATUS => {
                let mut status = 0;
                if let Some((_, source, damage)) = model.out {
                    status |= 1 | damage;
                    if source == Source::Second {
                        status |= 1 << 5;
                    }
                }
                if model.busy > 0 || model.stuck {
                    status |= 1 << 1;
                    model.busy = model.busy.saturating_sub(1);
                }
                status
            }
            _ => panic!("no such port: {offset}"),
        }
    }

    fn write(&mut self, offset: usize, value: u32) {
        let mut model = self.0.lock().unwrap();
        match offset {
            reg::DATA => model.data(value as u8),
            reg::COMMAND => model.command(value as u8),
            _ => panic!("no such port: {offset}"),
        }
    }
}

/// How many times anything's waited for: the model answers at once or never.
const PATIENCE: u32 = 500;

pub fn patience() -> impl FnMut() -> bool {
    let mut left = PATIENCE;
    move || {
        left -= 1;
        left > 0
    }
}

/// The controller on the model, shared as a driver shares it between its two ports and its interrupt.
pub type Shared = Arc<Mutex<I8042<Ports>>>;

/// Does what the controller's interrupt does: takes everything from the output buffer, and hands each byte
/// that's for a callback to it with the controller let go of.
pub fn pump(controller: &Shared) {
    i8042::deliver(0, |turn| controller.lock().unwrap().take(turn));
}

/// As [`pump`], by a thread that's interrupted each time it's taken a byte and not yet handed it over: the
/// interrupt, as the driver's does, pumps.
pub fn pump_interrupted(controller: &Shared) {
    i8042::deliver(0, |turn| {
        let delivery = controller.lock().unwrap().take(turn);
        pump(controller);
        delivery
    });
}

/// One port of it, as a driver's port is.
pub struct Channel {
    pub controller: Shared,
    pub port: Port,
}

impl Ps2 for Channel {
    fn config(&self, callback: Option<(Ps2Callback, usize)>) -> Result<(), Ps2Error> {
        self.controller
            .lock()
            .unwrap()
            .configure(self.port, callback, &mut patience())?;
        if callback.is_some() {
            pump(&self.controller);
        }
        Ok(())
    }

    fn write(&self, value: u8) -> Result<(), Ps2Error> {
        self.controller.lock().unwrap().write(self.port, value, &mut patience())
    }

    fn read(&self) -> Result<u8, Ps2Error> {
        pump(&self.controller);
        self.controller
            .lock()
            .unwrap()
            .pop(self.port, 0)?
            .ok_or(Ps2Error::Timeout)
    }

    fn enable_callback(&self) -> Result<(), Ps2Error> {
        self.controller.lock().unwrap().allow(self.port, true, &mut patience())
    }

    fn disable_callback(&self) -> Result<(), Ps2Error> {
        self.controller.lock().unwrap().allow(self.port, false, &mut patience())
    }

    fn damaged(&self) -> u32 {
        self.controller.lock().unwrap().damaged(self.port)
    }
}

/// A model, the controller on it, and its two ports.
pub struct Bench {
    pub model: Arc<Mutex<Model>>,
    pub controller: Shared,
    pub first: Channel,
    pub second: Channel,
}

impl Bench {
    pub fn new(prepare: impl FnOnce(&mut Model)) -> Self {
        let mut model = Model::new();
        prepare(&mut model);
        let model = Arc::new(Mutex::new(model));
        let controller = Arc::new(Mutex::new(I8042::new(Ports(model.clone()))));
        Self {
            first: Channel {
                controller: controller.clone(),
                port: Port::First,
            },
            second: Channel {
                controller: controller.clone(),
                port: Port::Second,
            },
            model,
            controller,
        }
    }

    pub fn start(&self) -> Result<(), Ps2Error> {
        self.controller.lock().unwrap().start(&mut patience())
    }

    pub fn started(prepare: impl FnOnce(&mut Model)) -> Self {
        let bench = Self::new(prepare);
        bench.start().expect("the controller should have started");
        bench
    }

    pub fn model<T>(&self, f: impl FnOnce(&mut Model) -> T) -> T {
        f(&mut self.model.lock().unwrap())
    }
}
