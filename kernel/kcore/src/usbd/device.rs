//! The device: chapter 9's states and standard requests, the control pipe's stages, and the routing of
//! endpoints and interfaces to the classes they belong to.
//!
//! Every call that a class might answer is given the device's classes, in the order they were bound in,
//! as `&mut [&mut dyn Class]`: the device owns none of them, so they can live beside it, each where its
//! own users reach it.

use super::desc::{
    BOS, CONFIGURATION_HEADER, DEVICE_CAPABILITY, DEVICE_QUALIFIER, OTHER_SPEED_CONFIGURATION, USB_20_EXTENSION, Writer,
};
use super::{
    Class, ENDPOINTS, In, MAX_CLASS_ENDPOINTS, MAX_CLASSES, MAX_INTERFACES, Out, Setup, Speed, Stall, TransferKind,
    string_descriptor,
};
use crate::usb::desc::{CONFIGURATION, DEVICE, STRING};
use crate::usb::request_type::{CLASS, DEVICE as TO_DEVICE, ENDPOINT, INTERFACE, STANDARD, VENDOR};

pub const GET_STATUS: u8 = 0;
pub const CLEAR_FEATURE: u8 = 1;
pub const SET_FEATURE: u8 = 3;
pub const SET_ADDRESS: u8 = 5;
pub const GET_DESCRIPTOR: u8 = 6;
pub const SET_DESCRIPTOR: u8 = 7;
pub const GET_CONFIGURATION: u8 = 8;
pub const SET_CONFIGURATION: u8 = 9;
pub const GET_INTERFACE: u8 = 10;
pub const SET_INTERFACE: u8 = 11;

pub const ENDPOINT_HALT: u16 = 0;
pub const DEVICE_REMOTE_WAKEUP: u16 = 1;

/// EP0's packets, at full and high speed alike.
pub const MAX_PACKET0: u16 = 64;
/// The most a control transfer carries either way.
pub const CONTROL_BUFFER: usize = 512;
/// The configuration's bConfigurationValue: there's one.
pub const CONFIGURATION_VALUE: u8 = 1;
/// The language of the strings: English (United States).
pub const LANGUAGE: u16 = 0x0409;
const MANUFACTURER_STRING: u8 = 1;
const PRODUCT_STRING: u8 = 2;
const SERIAL_STRING: u8 = 3;
const FIRST_CLASS_STRING: u8 = 4;
/// The most strings one class has.
const MAX_CLASS_STRINGS: u8 = 8;

/// What a device says it is.
#[derive(Clone, Copy, Debug)]
pub struct Identity {
    pub vendor: u16,
    pub product: u16,
    /// bcdDevice.
    pub release: u16,
    pub manufacturer: &'static str,
    pub product_name: &'static str,
    pub serial: &'static str,
    pub self_powered: bool,
    /// Whether it may wake the host, which the host then has to enable.
    pub remote_wakeup: bool,
    pub max_power_ma: u16,
    /// A BOS descriptor, with bcdUSB 2.01: Zephyr's `USBD_BOS_SUPPORT`.
    pub bos: bool,
    /// Whether it can go at high speed, and so has a device qualifier.
    pub high_speed: bool,
}

impl Identity {
    /// Zephyr's own test IDs, as its samples have them.
    pub const fn zephyr(product: u16, product_name: &'static str) -> Self {
        Self {
            vendor: 0x2fe3,
            product,
            release: 0x0100,
            manufacturer: "Hermes",
            product_name,
            serial: "0123456789ABCDEF",
            self_powered: true,
            remote_wakeup: true,
            max_power_ma: 100,
            bos: true,
            high_speed: true,
        }
    }
}

/// Chapter 9's device states, once powered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Default,
    Address,
    Configured,
}

/// Why classes couldn't be put on a device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BindError {
    TooManyClasses,
    TooManyInterfaces,
    TooManyEndpoints,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Route {
    class: u8,
    endpoint: u8,
}

/// Where the control pipe is in a transfer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Idle,
    /// Sending the answer: `at` of `total` bytes sent, and whether a short packet has to end it because it's
    /// less than asked for and a whole number of packets.
    DataIn {
        at: usize,
        total: usize,
        zero_length: bool,
    },
    /// Taking an OUT request's data.
    DataOut {
        received: usize,
    },
    /// The device's zero-length packet ends it.
    StatusIn,
    /// The host's zero-length packet ends it.
    StatusOut,
    /// Refused until the next SETUP.
    Stalled,
}

pub struct Device {
    identity: Identity,
    speed: Speed,
    state: State,
    address: u8,
    /// SET_ADDRESS takes effect once its status stage is done.
    pending_address: Option<u8>,
    configuration: u8,
    alternates: [u8; MAX_INTERFACES],
    remote_wakeup_enabled: bool,
    suspended: bool,
    /// By endpoint number, OUT then IN.
    halted: [u16; 2],
    /// Whether the next packet is DATA1, by endpoint number, OUT then IN.
    toggles: [u16; 2],
    routes: [[Option<Route>; ENDPOINTS]; 2],
    interface_owner: [Option<(u8, u8)>; MAX_INTERFACES],
    interfaces: u8,
    first_interface: [u8; MAX_CLASSES],
    addresses: [[u8; MAX_CLASS_ENDPOINTS]; MAX_CLASSES],
    first_string: [u8; MAX_CLASSES],
    classes: usize,
    associated: bool,
    setup: Setup,
    stage: Stage,
    received: [u8; CONTROL_BUFFER],
    reply: [u8; CONTROL_BUFFER],
}

fn direction(address: u8) -> usize {
    usize::from(address >> 7)
}

fn number(address: u8) -> usize {
    usize::from(address & 0x0f)
}

impl Device {
    /// A device of these classes, at a speed, numbering their interfaces and endpoints in order.
    pub fn new(identity: Identity, speed: Speed, classes: &mut [&mut dyn Class]) -> Result<Self, BindError> {
        if classes.len() > MAX_CLASSES {
            return Err(BindError::TooManyClasses);
        }
        let mut device = Self {
            identity,
            speed,
            state: State::Default,
            address: 0,
            pending_address: None,
            configuration: 0,
            alternates: [0; MAX_INTERFACES],
            remote_wakeup_enabled: false,
            suspended: false,
            halted: [0; 2],
            toggles: [0; 2],
            routes: [[None; ENDPOINTS]; 2],
            interface_owner: [None; MAX_INTERFACES],
            interfaces: 0,
            first_interface: [0; MAX_CLASSES],
            addresses: [[0; MAX_CLASS_ENDPOINTS]; MAX_CLASSES],
            first_string: [0; MAX_CLASSES],
            classes: classes.len(),
            associated: false,
            setup: Setup::new(0, 0, 0, 0, 0),
            stage: Stage::Idle,
            received: [0; CONTROL_BUFFER],
            reply: [0; CONTROL_BUFFER],
        };
        let mut next = [1usize; 2];
        let mut next_string = FIRST_CLASS_STRING;
        for (index, class) in classes.iter_mut().enumerate() {
            let count = class.interfaces();
            class.bound(device.interfaces);
            class.at_speed(speed);
            if usize::from(device.interfaces) + usize::from(count) > MAX_INTERFACES {
                return Err(BindError::TooManyInterfaces);
            }
            device.first_interface[index] = device.interfaces;
            for local in 0..count {
                device.interface_owner[usize::from(device.interfaces + local)] = Some((index as u8, local));
            }
            device.interfaces += count;
            device.associated |= count > 1;
            let specs = class.endpoints();
            if specs.len() > MAX_CLASS_ENDPOINTS {
                return Err(BindError::TooManyEndpoints);
            }
            for (endpoint, spec) in specs.iter().enumerate() {
                let way = usize::from(spec.is_in);
                if next[way] >= ENDPOINTS {
                    return Err(BindError::TooManyEndpoints);
                }
                let at = next[way];
                next[way] += 1;
                device.routes[way][at] = Some(Route {
                    class: index as u8,
                    endpoint: endpoint as u8,
                });
                device.addresses[index][endpoint] = at as u8 | if spec.is_in { 0x80 } else { 0 };
            }
            device.first_string[index] = next_string;
            let mut strings = 0;
            while strings < MAX_CLASS_STRINGS && class.string(strings).is_some() {
                strings += 1;
            }
            next_string += strings;
        }
        Ok(device)
    }

    pub fn speed(&self) -> Speed {
        self.speed
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn address(&self) -> u8 {
        self.address
    }

    pub fn configuration(&self) -> u8 {
        self.configuration
    }

    pub fn is_configured(&self) -> bool {
        self.state == State::Configured
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// An interface's alternate setting now.
    pub fn alternate(&self, interface: u8) -> u8 {
        self.alternates.get(usize::from(interface)).copied().unwrap_or(0)
    }

    /// The bus's address of a class's endpoint, by the class's place and the endpoint's index.
    pub fn endpoint_address(&self, class: usize, endpoint: usize) -> u8 {
        self.addresses[class][endpoint]
    }

    /// The bus's number of a class's first interface.
    pub fn first_interface(&self, class: usize) -> u8 {
        self.first_interface[class]
    }

    /// The most a packet on an endpoint holds, or `None` if there's no such endpoint.
    pub fn packet_size(&self, classes: &[&mut dyn Class], address: u8) -> Option<u16> {
        if number(address) == 0 {
            return Some(MAX_PACKET0);
        }
        let route = self.routes[direction(address)]
            .get(number(address))
            .copied()
            .flatten()?;
        let spec = classes[usize::from(route.class)].endpoints()[usize::from(route.endpoint)];
        Some(spec.packet_size(self.speed))
    }

    /// How an endpoint moves data, or `None` if there's no such endpoint.
    pub fn endpoint_kind(&self, classes: &[&mut dyn Class], address: u8) -> Option<TransferKind> {
        if number(address) == 0 {
            return Some(TransferKind::Control);
        }
        let route = self.routes[direction(address)]
            .get(number(address))
            .copied()
            .flatten()?;
        Some(classes[usize::from(route.class)].endpoints()[usize::from(route.endpoint)].kind)
    }

    pub fn is_halted(&self, address: u8) -> bool {
        self.halted[direction(address)] & 1 << number(address) != 0
    }

    /// Whether the next packet on an endpoint is DATA1.
    pub fn data1(&self, address: u8) -> bool {
        self.toggles[direction(address)] & 1 << number(address) != 0
    }

    fn flip(&mut self, address: u8) {
        self.toggles[direction(address)] ^= 1 << number(address);
    }

    /// Halts an endpoint, or lets it go, from the device's side, as Zephyr's `usbd_ep_set_halt`.
    pub fn set_halt(&mut self, address: u8, halted: bool) {
        let bit = 1 << number(address);
        if halted {
            self.halted[direction(address)] |= bit;
        } else {
            self.halted[direction(address)] &= !bit;
            self.toggles[direction(address)] &= !bit;
        }
    }

    /// A bus reset: back to the default state at address 0, with no configuration.
    pub fn reset(&mut self, classes: &mut [&mut dyn Class]) {
        self.deconfigure(classes);
        for class in classes.iter_mut() {
            class.reset();
        }
        self.state = State::Default;
        self.address = 0;
        self.pending_address = None;
        self.remote_wakeup_enabled = false;
        self.suspended = false;
        self.stage = Stage::Idle;
    }

    pub fn suspend(&mut self) {
        self.suspended = true;
    }

    pub fn resume(&mut self) {
        self.suspended = false;
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// Whether the device may signal resume now, as a class with something to say would have it do: only
    /// when it's suspended and the host enabled remote wakeup. It's then resumed.
    pub fn remote_wakeup(&mut self) -> bool {
        if self.suspended && self.remote_wakeup_enabled {
            self.suspended = false;
            return true;
        }
        false
    }

    pub fn remote_wakeup_enabled(&self) -> bool {
        self.remote_wakeup_enabled
    }

    fn deconfigure(&mut self, classes: &mut [&mut dyn Class]) {
        if self.state == State::Configured {
            for class in classes.iter_mut() {
                class.configured(false);
            }
        }
        if self.state == State::Configured {
            self.state = State::Address;
        }
        self.configuration = 0;
        self.alternates = [0; MAX_INTERFACES];
        self.halted = [0; 2];
        self.toggles = [0; 2];
    }

    // The control pipe.

    /// A SETUP packet, which always starts a new transfer, whatever the last was doing.
    pub fn setup(&mut self, classes: &mut [&mut dyn Class], bytes: [u8; 8]) {
        let setup = Setup::from_bytes(bytes);
        self.setup = setup;
        // SETUP is always DATA0, and so the next packet each way is DATA1.
        self.toggles[0] |= 1;
        self.toggles[1] |= 1;
        if setup.is_in() {
            self.stage = match self.request(classes, &setup, 0) {
                Ok(length) => {
                    let total = length.min(usize::from(setup.length));
                    if setup.length == 0 {
                        Stage::StatusOut
                    } else {
                        Stage::DataIn {
                            at: 0,
                            total,
                            zero_length: total < usize::from(setup.length) && total % usize::from(MAX_PACKET0) == 0,
                        }
                    }
                }
                Err(Stall) => Stage::Stalled,
            };
        } else if setup.length == 0 {
            self.stage = match self.request(classes, &setup, 0) {
                Ok(_) => Stage::StatusIn,
                Err(Stall) => Stage::Stalled,
            };
        } else if usize::from(setup.length) > CONTROL_BUFFER {
            self.stage = Stage::Stalled;
            // The class it was for is told, if it's to one of a class's interfaces.
            if setup.request_type & 0x1f == INTERFACE
                && setup.request_type & 0x60 != STANDARD
                && self.state == State::Configured
                && let Ok((class, local)) = self.owner(setup.index as u8)
            {
                let local = Setup {
                    index: setup.index & 0xff00 | u16::from(local),
                    ..setup
                };
                classes[usize::from(class)].control_refused(&local);
            }
        } else {
            self.stage = Stage::DataOut { received: 0 };
        }
    }

    /// An IN token on EP0: the next of the answer, or the status stage of an OUT request.
    pub fn control_in(&mut self, buffer: &mut [u8]) -> In {
        match self.stage {
            Stage::DataIn { at, total, zero_length } => {
                let size = usize::from(MAX_PACKET0).min(buffer.len());
                let length = (total - at).min(size);
                buffer[..length].copy_from_slice(&self.reply[at..at + length]);
                let at = at + length;
                let done = if at < total {
                    false
                } else {
                    // A short packet ends it; a full one only if it's all that was asked for.
                    length < size || !zero_length
                };
                self.stage = if done {
                    Stage::StatusOut
                } else {
                    Stage::DataIn {
                        at,
                        total,
                        zero_length: zero_length && length == size,
                    }
                };
                self.flip(0x80);
                In::Packet(length)
            }
            Stage::StatusIn => {
                self.stage = Stage::Idle;
                if let Some(address) = self.pending_address.take() {
                    self.address = address;
                    self.state = if address == 0 { State::Default } else { State::Address };
                }
                In::Packet(0)
            }
            // The host has to finish the data stage first, and never asks for more of an OUT request.
            Stage::DataOut { .. } | Stage::Stalled | Stage::Idle => In::Stall,
            Stage::StatusOut => In::Stall,
        }
    }

    /// An OUT packet on EP0: more of an OUT request's data, or the status stage of an IN request.
    pub fn control_out(&mut self, classes: &mut [&mut dyn Class], data: &[u8]) -> Out {
        match self.stage {
            Stage::DataOut { received } => {
                let wanted = usize::from(self.setup.length);
                if data.len() > usize::from(MAX_PACKET0) || received + data.len() > wanted {
                    self.stage = Stage::Stalled;
                    return Out::Stall;
                }
                self.received[received..received + data.len()].copy_from_slice(data);
                let received = received + data.len();
                self.flip(0);
                if received == wanted || data.len() < usize::from(MAX_PACKET0) {
                    let setup = self.setup;
                    self.stage = match self.request(classes, &setup, received) {
                        Ok(_) => Stage::StatusIn,
                        Err(Stall) => Stage::Stalled,
                    };
                } else {
                    self.stage = Stage::DataOut { received };
                }
                Out::Ack
            }
            // The host may end an IN request's data stage early, by going on to its status.
            Stage::StatusOut | Stage::DataIn { .. } if data.is_empty() => {
                self.stage = Stage::Idle;
                Out::Ack
            }
            _ => {
                self.stage = Stage::Stalled;
                Out::Stall
            }
        }
    }

    // Other endpoints.

    /// An IN token on an endpoint other than EP0.
    pub fn in_packet(&mut self, classes: &mut [&mut dyn Class], address: u8, buffer: &mut [u8]) -> In {
        let Some(route) = self.route(address | 0x80) else {
            return In::Stall;
        };
        if self.is_halted(address | 0x80) {
            return In::Stall;
        }
        let size = usize::from(self.packet_size(classes, address | 0x80).unwrap_or(0)).min(buffer.len());
        match classes[usize::from(route.class)].in_packet(usize::from(route.endpoint), &mut buffer[..size]) {
            In::Packet(length) => {
                self.flip(address | 0x80);
                In::Packet(length.min(size))
            }
            In::Nak => In::Nak,
            In::Stall => {
                self.set_halt(address | 0x80, true);
                In::Stall
            }
        }
    }

    /// An OUT packet for an endpoint other than EP0. With `data1`, a packet whose toggle isn't the one
    /// expected is one sent again because its ACK was lost: it's ACKed and dropped.
    pub fn out_packet(&mut self, classes: &mut [&mut dyn Class], address: u8, data: &[u8], data1: Option<bool>) -> Out {
        let address = address & 0x0f;
        let Some(route) = self.route(address) else {
            return Out::Stall;
        };
        if self.is_halted(address) {
            return Out::Stall;
        }
        let size = usize::from(self.packet_size(classes, address).unwrap_or(0));
        if data.len() > size {
            // Babble: more than a packet holds.
            self.set_halt(address, true);
            return Out::Stall;
        }
        if let Some(data1) = data1
            && data1 != self.data1(address)
        {
            return Out::Ack;
        }
        match classes[usize::from(route.class)].out_packet(usize::from(route.endpoint), data) {
            Out::Ack => {
                self.flip(address);
                Out::Ack
            }
            Out::Nak => Out::Nak,
            Out::Stall => {
                self.set_halt(address, true);
                Out::Stall
            }
        }
    }

    fn route(&self, address: u8) -> Option<Route> {
        if self.state != State::Configured || number(address) == 0 {
            return None;
        }
        self.routes[direction(address)][number(address)]
    }

    // Requests.

    /// A request, with `received` bytes of an OUT request's data; an IN request's answer goes in `reply`.
    fn request(&mut self, classes: &mut [&mut dyn Class], setup: &Setup, received: usize) -> Result<usize, Stall> {
        let kind = setup.request_type & 0x60;
        let recipient = setup.request_type & 0x1f;
        if kind == STANDARD {
            match recipient {
                TO_DEVICE => self.device_request(classes, setup),
                INTERFACE => self.interface_request(classes, setup, received),
                ENDPOINT => self.endpoint_request(classes, setup),
                _ => Err(Stall),
            }
        } else if kind == CLASS || kind == VENDOR {
            match recipient {
                // Zephyr's USBD_VREQ_SUPPORT: a vendor request to the device is the first class's that takes it.
                TO_DEVICE if kind == VENDOR && self.state != State::Default => {
                    let data = &self.received[..received];
                    for class in classes.iter_mut() {
                        if let Some(result) = class.vendor_request(setup, data, &mut self.reply) {
                            return result;
                        }
                    }
                    Err(Stall)
                }
                INTERFACE => self.for_interface(classes, setup, received),
                ENDPOINT => {
                    let route = self.route(setup.index as u8).ok_or(Stall)?;
                    let local = Setup {
                        index: setup.index & 0xff00 | u16::from(route.endpoint),
                        ..*setup
                    };
                    classes[usize::from(route.class)].control(&local, &self.received[..received], &mut self.reply)
                }
                _ => Err(Stall),
            }
        } else {
            Err(Stall)
        }
    }

    /// A request for an interface, given to the class it's of with the interface as the class numbers it.
    fn for_interface(
        &mut self,
        classes: &mut [&mut dyn Class],
        setup: &Setup,
        received: usize,
    ) -> Result<usize, Stall> {
        if self.state != State::Configured {
            return Err(Stall);
        }
        let (class, local) = self.owner(setup.index as u8)?;
        let local = Setup {
            index: setup.index & 0xff00 | u16::from(local),
            ..*setup
        };
        classes[usize::from(class)].control(&local, &self.received[..received], &mut self.reply)
    }

    fn owner(&self, interface: u8) -> Result<(u8, u8), Stall> {
        if interface >= self.interfaces {
            return Err(Stall);
        }
        self.interface_owner[usize::from(interface)].ok_or(Stall)
    }

    fn device_request(&mut self, classes: &mut [&mut dyn Class], setup: &Setup) -> Result<usize, Stall> {
        match (setup.request, setup.is_in()) {
            (GET_STATUS, true) => {
                let status = u16::from(self.identity.self_powered) | u16::from(self.remote_wakeup_enabled) << 1;
                self.reply[..2].copy_from_slice(&status.to_le_bytes());
                Ok(2)
            }
            (CLEAR_FEATURE | SET_FEATURE, false) => {
                if setup.value != DEVICE_REMOTE_WAKEUP || !self.identity.remote_wakeup || self.state == State::Default {
                    return Err(Stall);
                }
                self.remote_wakeup_enabled = setup.request == SET_FEATURE;
                Ok(0)
            }
            (SET_ADDRESS, false) => {
                if setup.value > 127 || setup.index != 0 || self.state == State::Configured {
                    return Err(Stall);
                }
                self.pending_address = Some(setup.value as u8);
                Ok(0)
            }
            (GET_DESCRIPTOR, true) => self.descriptor(classes, setup),
            (GET_CONFIGURATION, true) => {
                self.reply[0] = self.configuration;
                Ok(1)
            }
            (SET_CONFIGURATION, false) => {
                let value = setup.value as u8;
                if self.state == State::Default || setup.value > 0xff {
                    return Err(Stall);
                }
                match value {
                    0 => {
                        self.deconfigure(classes);
                        Ok(0)
                    }
                    CONFIGURATION_VALUE => {
                        // Chosen again, it starts again: halts and toggles cleared, settings back to 0.
                        self.deconfigure(classes);
                        self.state = State::Configured;
                        self.configuration = value;
                        for class in classes.iter_mut() {
                            class.configured(true);
                        }
                        Ok(0)
                    }
                    _ => Err(Stall),
                }
            }
            _ => Err(Stall),
        }
    }

    fn interface_request(
        &mut self,
        classes: &mut [&mut dyn Class],
        setup: &Setup,
        received: usize,
    ) -> Result<usize, Stall> {
        if self.state != State::Configured {
            return Err(Stall);
        }
        let interface = setup.index as u8;
        let (class, local) = self.owner(interface)?;
        match (setup.request, setup.is_in()) {
            (GET_STATUS, true) => {
                self.reply[..2].copy_from_slice(&[0, 0]);
                Ok(2)
            }
            (GET_INTERFACE, true) => {
                self.reply[0] = self.alternates[usize::from(interface)];
                Ok(1)
            }
            (SET_INTERFACE, false) => {
                let alternate = setup.value;
                if alternate >= u16::from(classes[usize::from(class)].alternates(local)) {
                    return Err(Stall);
                }
                self.alternates[usize::from(interface)] = alternate as u8;
                // The class's endpoints start again.
                for (way, routes) in self.routes.iter().enumerate() {
                    for (at, route) in routes.iter().enumerate() {
                        if route.is_some_and(|route| route.class == class) {
                            self.halted[way] &= !(1 << at);
                            self.toggles[way] &= !(1 << at);
                        }
                    }
                }
                classes[usize::from(class)].set_alternate(local, alternate as u8);
                Ok(0)
            }
            // A class's own descriptors, such as HID's report descriptor.
            (GET_DESCRIPTOR, true) => self.for_interface(classes, setup, received),
            _ => Err(Stall),
        }
    }

    fn endpoint_request(&mut self, classes: &mut [&mut dyn Class], setup: &Setup) -> Result<usize, Stall> {
        let address = setup.index as u8 & 0x8f;
        if setup.index & 0xff70 != 0 {
            return Err(Stall);
        }
        // EP0 is there in the address state; the rest only once configured.
        let route = if number(address) == 0 {
            if self.state == State::Default {
                return Err(Stall);
            }
            None
        } else {
            Some(self.route(address).ok_or(Stall)?)
        };
        match (setup.request, setup.is_in()) {
            (GET_STATUS, true) => {
                let halted = number(address) != 0 && self.is_halted(address);
                self.reply[..2].copy_from_slice(&u16::from(halted).to_le_bytes());
                Ok(2)
            }
            (CLEAR_FEATURE, false) if setup.value == ENDPOINT_HALT => {
                if let Some(route) = route {
                    self.set_halt(address, false);
                    classes[usize::from(route.class)].halt_cleared(usize::from(route.endpoint));
                }
                Ok(0)
            }
            (SET_FEATURE, false) if setup.value == ENDPOINT_HALT => {
                if route.is_some() {
                    self.set_halt(address, true);
                }
                Ok(0)
            }
            _ => Err(Stall),
        }
    }

    fn descriptor(&mut self, classes: &mut [&mut dyn Class], setup: &Setup) -> Result<usize, Stall> {
        let kind = (setup.value >> 8) as u8;
        let index = setup.value as u8;
        match kind {
            DEVICE => {
                let descriptor = self.device_descriptor();
                self.reply[..18].copy_from_slice(&descriptor);
                Ok(18)
            }
            CONFIGURATION if index == 0 => self.configuration_descriptor(classes, self.speed, CONFIGURATION),
            OTHER_SPEED_CONFIGURATION if index == 0 && self.identity.high_speed => {
                let other = if self.speed == Speed::High {
                    Speed::Full
                } else {
                    Speed::High
                };
                self.configuration_descriptor(classes, other, OTHER_SPEED_CONFIGURATION)
            }
            // Only a device that can go at high speed has one; any other has to refuse it.
            DEVICE_QUALIFIER if self.identity.high_speed => {
                let device = self.device_descriptor();
                self.reply[..10].copy_from_slice(&[
                    10,
                    DEVICE_QUALIFIER,
                    device[2],
                    device[3],
                    device[4],
                    device[5],
                    device[6],
                    device[7],
                    1,
                    0,
                ]);
                Ok(10)
            }
            BOS if self.identity.bos => {
                // The USB 2.0 extension, with LPM not offered.
                let bos = [5, BOS, 12, 0, 1, 7, DEVICE_CAPABILITY, USB_20_EXTENSION, 0, 0, 0, 0];
                self.reply[..bos.len()].copy_from_slice(&bos);
                Ok(bos.len())
            }
            STRING => self.string(classes, index, setup.index),
            _ => Err(Stall),
        }
    }

    fn device_descriptor(&self) -> [u8; 18] {
        let usb: u16 = if self.identity.bos { 0x0201 } else { 0x0200 };
        let (class, subclass, protocol) = if self.associated { (0xef, 2, 1) } else { (0, 0, 0) };
        let [usb_low, usb_high] = usb.to_le_bytes();
        let [vendor_low, vendor_high] = self.identity.vendor.to_le_bytes();
        let [product_low, product_high] = self.identity.product.to_le_bytes();
        let [release_low, release_high] = self.identity.release.to_le_bytes();
        let string = |text: &str, index: u8| if text.is_empty() { 0 } else { index };
        [
            18,
            DEVICE,
            usb_low,
            usb_high,
            class,
            subclass,
            protocol,
            MAX_PACKET0 as u8,
            vendor_low,
            vendor_high,
            product_low,
            product_high,
            release_low,
            release_high,
            string(self.identity.manufacturer, MANUFACTURER_STRING),
            string(self.identity.product_name, PRODUCT_STRING),
            string(self.identity.serial, SERIAL_STRING),
            1,
        ]
    }

    /// The configuration at a speed, as `kind`: the configuration, or the other speed's.
    pub fn write_configuration(
        &self,
        classes: &[&mut dyn Class],
        speed: Speed,
        kind: u8,
        out: &mut [u8],
    ) -> Result<usize, Stall> {
        let mut writer = Writer::new(out, speed);
        writer.raw(&CONFIGURATION_HEADER);
        for (index, class) in classes.iter().enumerate().take(self.classes) {
            let specs = class.endpoints();
            writer.begin_class(
                self.first_interface[index],
                specs,
                &self.addresses[index][..specs.len()],
                self.first_string[index],
            );
            class.descriptors(&mut writer);
        }
        let attributes = 0x80 | u8::from(self.identity.self_powered) << 6 | u8::from(self.identity.remote_wakeup) << 5;
        let power = (self.identity.max_power_ma / 2).min(250) as u8;
        writer.finish_configuration(kind, self.interfaces, CONFIGURATION_VALUE, attributes, power);
        if writer.overflowed() {
            return Err(Stall);
        }
        Ok(writer.len())
    }

    fn configuration_descriptor(
        &mut self,
        classes: &mut [&mut dyn Class],
        speed: Speed,
        kind: u8,
    ) -> Result<usize, Stall> {
        let mut out = [0u8; CONTROL_BUFFER];
        let length = self.write_configuration(classes, speed, kind, &mut out)?;
        self.reply[..length].copy_from_slice(&out[..length]);
        Ok(length)
    }

    fn string(&mut self, classes: &mut [&mut dyn Class], index: u8, language: u16) -> Result<usize, Stall> {
        if index == 0 {
            let [low, high] = LANGUAGE.to_le_bytes();
            self.reply[..4].copy_from_slice(&[4, STRING, low, high]);
            return Ok(4);
        }
        if language != LANGUAGE {
            return Err(Stall);
        }
        let text = match index {
            MANUFACTURER_STRING => Some(self.identity.manufacturer),
            PRODUCT_STRING => Some(self.identity.product_name),
            SERIAL_STRING => Some(self.identity.serial),
            _ => (0..self.classes)
                .rev()
                .find(|&class| index >= self.first_string[class])
                .and_then(|class| classes[class].string(index - self.first_string[class])),
        };
        match text {
            Some(text) if !text.is_empty() => Ok(string_descriptor(text, &mut self.reply)),
            _ => Err(Stall),
        }
    }
}

#[cfg(test)]
mod tests;
