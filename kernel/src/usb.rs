//! A USB host stack, as Zephyr's `usb/host`: the board's xHCI controller, devices on its root ports and
//! behind hubs given addresses and configurations, and class drivers for what they are. Disks are
//! [`BlockDevice`]s for FAT, keyboards are input devices, and serial ports are UARTs.
//!
//! Devices are looked for when they're asked for, by [`rescan`] and everything that finds one, rather than
//! by a thread of the stack's own: each call takes the controller, takes what events it has, and compares
//! each port with what's known, so a device plugged in or out is noticed by the next call that looks.
//!
//! ```ignore
//! hermes::usb::wait_for(hermes::usb::ClassKind::MassStorage, 0, 5000)?;
//! hermes::fs::mount("usb", hermes::usb::disk(0)?)?;
//! ```

use crate::sync::{Locked, Semaphore};
use crate::thread;
use crate::time::{self, Timeout};
use core::sync::atomic::{AtomicU32, Ordering};
use hermes_drivers::bus::IrqCell as KCell;
use hermes_drivers::usb::xhci::{self as hw, Controller, Mmio};
use hermes_kcore::irq::IrqClaim;
use hermes_kcore::usb::Pipes;
pub use hermes_kcore::usb::Setup;
use hermes_kcore::usb::desc::{self, DeviceDescriptor, Endpoint};
use hermes_kcore::usb::enumerate::{self, describe};
use hermes_kcore::usb::xhci::{InterruptRegisters, PORT_CONNECTED, SLOTS};

pub use hermes_kcore::usb::enumerate::{Class, DeviceInfo, Name};
pub use hermes_kcore::usb::{Speed, UsbError};

/// How long a control transfer, a command or a port reset may take.
const CONTROL_MS: u64 = 5_000;
/// How long a bulk transfer may take, which for a disk includes the host's own I/O.
const BULK_MS: u64 = 15_000;
/// How long a device's own settling may take at each step, as a hub's ports do.
const HUB_STEP_MS: u64 = 10;

/// Given by the interrupt handler, for whoever's waiting on the controller.
static EVENTS: Semaphore = Semaphore::new(0, 1_000_000);
static INTERRUPTS: AtomicU32 = AtomicU32::new(0);
/// What the interrupt handler needs, set once before the line's connected.
static HANDLER: KCell<Option<(Mmio, InterruptRegisters, bool)>> = KCell::new(None);

/// How a device's class driver is getting on with it.
// Each device's, in one static array, where a serial port's packet of 512 bytes is what it is whichever this holds.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy)]
enum State {
    /// No class driver here takes it, or the one that did gave up.
    None,
    #[cfg(CONFIG_USBH_MSC_CLASS)]
    Disk(hermes_kcore::usb::msc::Bot),
    #[cfg(CONFIG_USBH_HID)]
    Keyboard {
        keyboard: hermes_kcore::usb::hid::BootKeyboard,
        endpoint: u8,
    },
    #[cfg(any(CONFIG_USBH_FTDI, CONFIG_USBH_CDC_ACM))]
    Serial(SerialState),
    #[cfg(CONFIG_USBH_HUB)]
    Hub { ports: u8 },
}

#[cfg(any(CONFIG_USBH_FTDI, CONFIG_USBH_CDC_ACM))]
#[derive(Clone, Copy)]
struct SerialState {
    bulk_in: u8,
    bulk_out: u8,
    packet: u16,
    ftdi: bool,
    received: [u8; RECEIVED],
    head: usize,
    count: usize,
}

#[cfg(any(CONFIG_USBH_FTDI, CONFIG_USBH_CDC_ACM))]
/// What a read brings at most, which is what has to be kept of it for a caller that takes less: a whole
/// packet at high speed. Asking for less than a packet lets a device send more than there's room for, which
/// is babble, as a CDC ACM device at high speed showed.
const RECEIVED: usize = 512;

/// A device, where it is and what it is.
#[derive(Clone, Copy)]
struct Record {
    slot: u8,
    root_port: u8,
    route: u32,
    /// Hubs between it and the root port.
    #[cfg_attr(not(CONFIG_USBH_HUB), allow(dead_code))]
    depth: u8,
    /// Its hub's slot and port, or 0 for a root port.
    parent: u8,
    parent_port: u8,
    speed: Speed,
    info: DeviceInfo,
    class: Class,
    state: State,
}

struct Host {
    xhci: Controller,
    name: &'static str,
    interrupts: bool,
    devices: [Option<Record>; SLOTS],
    /// Root ports whose device couldn't be set up, so that it isn't tried again until it's plugged in again.
    failed: u32,
    /// Whether every root port has been looked at once.
    scanned: bool,
}

// Only ever the one, in a static, where its size is what it is whichever it holds.
#[allow(clippy::large_enum_variant)]
enum Stack {
    Unopened,
    Open(Host),
    Failed(UsbError),
}

static STACK: Locked<Stack> = Locked::new(Stack::Unopened);

fn on_interrupt(_arg: usize) -> IrqClaim {
    let Some((mut mmio, registers, message)) = HANDLER.with(|handler| *handler) else {
        return IrqClaim::NotMine;
    };
    if !registers.acknowledge(&mut mmio) && !message {
        return IrqClaim::NotMine;
    }
    INTERRUPTS.fetch_add(1, Ordering::Relaxed);
    EVENTS.give();
    IrqClaim::Handled
}

/// A function that says whether to go on waiting, for this long: between looks it sleeps until the
/// controller's interrupt, or for a tick, or with no interrupt lets anything else run.
fn waiter(interrupts: bool, millis: u64) -> impl FnMut() -> bool {
    let deadline = time::uptime_millis() + millis;
    move || {
        if time::uptime_millis() >= deadline {
            return false;
        }
        if interrupts {
            let _ = EVENTS.take(Timeout::from_millis(1));
        } else {
            thread::yield_now();
        }
        true
    }
}

fn open() -> Result<Host, UsbError> {
    let found = hw::open()?;
    let mut xhci = found.controller;
    HANDLER.with(|handler| *handler = Some((found.mmio, found.interrupt_registers, found.message)));
    let (line, priority) = found.interrupt;
    let interrupts = crate::irq::connect_shared(line, priority, on_interrupt, 0).is_ok();
    xhci.start(interrupts, &mut waiter(interrupts, CONTROL_MS))?;
    Ok(Host {
        xhci,
        name: found.name,
        interrupts,
        devices: [None; SLOTS],
        failed: 0,
        scanned: false,
    })
}

/// Opens and starts the controller, out of line, as what it builds is big, and every caller of
/// [`with_host`] would otherwise have room for it on its stack.
#[inline(never)]
fn start(stack: &mut Stack) {
    *stack = match open() {
        Ok(host) => Stack::Open(host),
        Err(error) => Stack::Failed(error),
    };
}

/// Runs `f` with the controller, starting it the first time.
fn with_host<R>(f: impl FnOnce(&mut Host) -> Result<R, UsbError>) -> Result<R, UsbError> {
    let mut stack = STACK.lock(Timeout::Forever).map_err(|_| UsbError::Controller)?;
    if let Stack::Unopened = *stack {
        start(&mut stack);
    }
    match &mut *stack {
        Stack::Open(host) => f(host),
        Stack::Failed(error) => Err(*error),
        Stack::Unopened => Err(UsbError::Controller),
    }
}

/// A device's endpoints, through the controller.
struct DevicePipes<'a> {
    xhci: &'a mut Controller,
    slot: u8,
    interrupts: bool,
}

impl Pipes for DevicePipes<'_> {
    fn control_in(&mut self, setup: Setup, buffer: &mut [u8]) -> Result<usize, UsbError> {
        self.xhci
            .control_in(self.slot, setup, buffer, &mut waiter(self.interrupts, CONTROL_MS))
    }

    fn control_out(&mut self, setup: Setup, data: &[u8]) -> Result<(), UsbError> {
        self.xhci
            .control_out(self.slot, setup, data, &mut waiter(self.interrupts, CONTROL_MS))
    }

    fn bulk_in(&mut self, endpoint: u8, buffer: &mut [u8]) -> Result<usize, UsbError> {
        self.xhci
            .bulk_in(self.slot, endpoint, buffer, &mut waiter(self.interrupts, BULK_MS))
    }

    fn bulk_out(&mut self, endpoint: u8, data: &[u8]) -> Result<(), UsbError> {
        self.xhci
            .bulk_out(self.slot, endpoint, data, &mut waiter(self.interrupts, BULK_MS))
    }

    fn clear_halt(&mut self, endpoint: u8) -> Result<(), UsbError> {
        let mut wait = waiter(self.interrupts, CONTROL_MS);
        self.xhci.reset_endpoint(self.slot, endpoint, &mut wait)?;
        self.xhci
            .control_out(self.slot, Setup::clear_halt(endpoint), &[], &mut wait)
    }
}

/// Where a new device is.
#[derive(Clone, Copy)]
struct Place {
    root_port: u8,
    route: u32,
    depth: u8,
    parent: u8,
    parent_port: u8,
    speed: Speed,
}

impl Host {
    fn pipes(&mut self, slot: u8) -> DevicePipes<'_> {
        DevicePipes {
            xhci: &mut self.xhci,
            slot,
            interrupts: self.interrupts,
        }
    }

    fn wait(&self, millis: u64) -> impl FnMut() -> bool + use<> {
        waiter(self.interrupts, millis)
    }

    /// Takes a new device from its default address to configured, with its class driver started.
    fn attach(&mut self, place: Place) -> Result<(), UsbError> {
        let slot = self.xhci.enable_slot(&mut self.wait(CONTROL_MS))?;
        match self.set_up(slot, place) {
            Ok(record) => {
                self.devices[usize::from(slot - 1)] = Some(record);
                Ok(())
            }
            Err(error) => {
                let _ = self.xhci.disable_slot(slot, &mut self.wait(CONTROL_MS));
                Err(error)
            }
        }
    }

    fn set_up(&mut self, slot: u8, place: Place) -> Result<Record, UsbError> {
        let mut wait = self.wait(CONTROL_MS);
        self.xhci
            .address_device(slot, place.root_port, place.route, place.speed, &mut wait)?;
        // At low and full speed EP0's packets might be bigger than 8, which the descriptor's start says.
        if matches!(place.speed, Speed::Low | Speed::Full) {
            let mut head = [0u8; 8];
            let length =
                self.xhci
                    .control_in(slot, Setup::get_descriptor(desc::DEVICE, 0, 0, 8), &mut head, &mut wait)?;
            let max_packet = DeviceDescriptor::max_packet0(&head[..length])?;
            if max_packet != place.speed.initial_max_packet0() {
                self.xhci.set_max_packet0(slot, max_packet, &mut wait)?;
            }
        }
        let info = describe(&mut self.pipes(slot))?;
        let class = enumerate::classify(&info);
        let (endpoints, count) = class_endpoints(&info, class);
        let hub_ports = self.hub_ports(slot, class)?;
        if count > 0 || hub_ports.is_some() {
            self.xhci
                .configure_endpoints(slot, &endpoints[..count], hub_ports, &mut wait)?;
        }
        self.pipes(slot)
            .control_out(Setup::set_configuration(info.configuration.value), &[])?;
        // A class driver that can't start the device leaves it listed, as nothing but.
        let state = self.start_class(slot, class, hub_ports).unwrap_or(State::None);
        Ok(Record {
            slot,
            root_port: place.root_port,
            route: place.route,
            depth: place.depth,
            parent: place.parent,
            parent_port: place.parent_port,
            speed: place.speed,
            info,
            class,
            state,
        })
    }

    #[cfg(CONFIG_USBH_HUB)]
    fn hub_ports(&mut self, slot: u8, class: Class) -> Result<Option<u8>, UsbError> {
        match class {
            Class::Hub { .. } => Ok(Some(
                hermes_kcore::usb::hub::HubDescriptor::read(&mut self.pipes(slot))?.ports,
            )),
            _ => Ok(None),
        }
    }

    #[cfg(not(CONFIG_USBH_HUB))]
    fn hub_ports(&mut self, _slot: u8, _class: Class) -> Result<Option<u8>, UsbError> {
        Ok(None)
    }

    #[allow(unused_variables)]
    fn start_class(&mut self, slot: u8, class: Class, hub_ports: Option<u8>) -> Result<State, UsbError> {
        let pipes = &mut self.pipes(slot);
        Ok(match class {
            #[cfg(CONFIG_USBH_MSC_CLASS)]
            Class::MassStorage {
                interface,
                bulk_in,
                bulk_out,
            } => {
                let mut bot = hermes_kcore::usb::msc::Bot::new(interface, bulk_in, bulk_out);
                bot.start(pipes)?;
                State::Disk(bot)
            }
            #[cfg(CONFIG_USBH_HID)]
            Class::Keyboard {
                interface, endpoint, ..
            } => {
                hermes_kcore::usb::hid::start_boot_keyboard(pipes, interface)?;
                self.xhci
                    .start_in(slot, endpoint, hermes_kcore::usb::hid::REPORT_LENGTH)?;
                State::Keyboard {
                    keyboard: hermes_kcore::usb::hid::BootKeyboard::new(),
                    endpoint,
                }
            }
            #[cfg(CONFIG_USBH_FTDI)]
            Class::Ftdi {
                bulk_in,
                bulk_out,
                max_packet,
            } => {
                hermes_kcore::usb::serial::start_ftdi(pipes, Default::default())?;
                State::Serial(SerialState::new(bulk_in, bulk_out, max_packet, true))
            }
            #[cfg(CONFIG_USBH_CDC_ACM)]
            Class::CdcAcm {
                control,
                bulk_in,
                bulk_out,
                max_packet,
            } => {
                hermes_kcore::usb::serial::start_cdc_acm(pipes, control, Default::default())?;
                State::Serial(SerialState::new(bulk_in, bulk_out, max_packet, false))
            }
            #[cfg(CONFIG_USBH_HUB)]
            Class::Hub { .. } => {
                let ports = hub_ports.unwrap_or(0);
                for port in 1..=ports {
                    hermes_kcore::usb::hub::set_port_feature(pipes, port, hermes_kcore::usb::hub::PORT_POWER)?;
                }
                State::Hub { ports }
            }
            _ => State::None,
        })
    }

    /// Gives back a device's slot, and those of everything behind it if it's a hub.
    fn detach(&mut self, slot: u8) {
        let children: [Option<u8>; SLOTS] = core::array::from_fn(|index| {
            self.devices[index]
                .filter(|record| record.parent == slot)
                .map(|r| r.slot)
        });
        for child in children.into_iter().flatten() {
            self.detach(child);
        }
        self.devices[usize::from(slot - 1)] = None;
        let _ = self.xhci.disable_slot(slot, &mut self.wait(CONTROL_MS));
    }

    fn known(&self, parent: u8, port: u8) -> Option<u8> {
        self.devices
            .iter()
            .flatten()
            .find(|record| {
                record.parent == parent
                    && (if parent == 0 {
                        record.root_port
                    } else {
                        record.parent_port
                    }) == port
            })
            .map(|record| record.slot)
    }

    /// Compares each root port, and each hub's ports, with what's known of them.
    fn rescan(&mut self) {
        // Every port the first time, and after that those a port status change event has named.
        let changes = self.xhci.take_port_changes();
        let wanted = if self.scanned { changes } else { u32::MAX };
        self.scanned = true;
        for port in 1..=self.xhci.ports() {
            if wanted & 1 << (port - 1) == 0 {
                continue;
            }
            let status = self.xhci.port_status(port);
            let changed = Controller::port_connect_changed(status);
            if changed {
                self.xhci.acknowledge_port(port);
                self.failed &= !(1 << (port - 1));
            }
            let connected = status & PORT_CONNECTED != 0;
            let known = self.known(0, port);
            if let Some(slot) = known
                && (!connected || changed)
            {
                self.detach(slot);
            }
            if connected && (known.is_none() || changed) && self.failed & 1 << (port - 1) == 0 {
                let attached = self
                    .xhci
                    .reset_port(port, &mut self.wait(CONTROL_MS))
                    .and_then(|speed| {
                        self.attach(Place {
                            root_port: port,
                            route: 0,
                            depth: 0,
                            parent: 0,
                            parent_port: 0,
                            speed,
                        })
                    });
                if attached.is_err() {
                    self.failed |= 1 << (port - 1);
                }
            }
        }
        #[cfg(CONFIG_USBH_HUB)]
        self.rescan_hubs();
    }

    #[cfg(CONFIG_USBH_HUB)]
    fn rescan_hubs(&mut self) {
        for index in 0..SLOTS {
            if let Some(hub) = self.devices[index]
                && let State::Hub { ports } = hub.state
            {
                for port in 1..=ports {
                    // A hub that's gone between looking and asking is found gone at the root port next time.
                    if self.rescan_hub_port(&hub, port).is_err() {
                        break;
                    }
                }
            }
        }
    }

    #[cfg(CONFIG_USBH_HUB)]
    fn rescan_hub_port(&mut self, hub: &Record, port: u8) -> Result<(), UsbError> {
        use hermes_kcore::usb::hub;
        let (status, change) = hub::port_status(&mut self.pipes(hub.slot), port)?;
        let changed = change & hub::CHANGE_CONNECTION != 0;
        if changed {
            hub::clear_port_feature(&mut self.pipes(hub.slot), port, hub::C_PORT_CONNECTION)?;
        }
        let connected = status & hub::STATUS_CONNECTION != 0;
        let known = self.known(hub.slot, port);
        if let Some(slot) = known
            && (!connected || changed)
        {
            self.detach(slot);
        }
        if !connected || known.is_some() && !changed {
            return Ok(());
        }
        hub::set_port_feature(&mut self.pipes(hub.slot), port, hub::PORT_RESET)?;
        let mut status = 0;
        for _ in 0..CONTROL_MS / HUB_STEP_MS {
            let (now, change) = hub::port_status(&mut self.pipes(hub.slot), port)?;
            status = now;
            if change & hub::CHANGE_RESET != 0 && now & hub::STATUS_RESET == 0 {
                break;
            }
            thread::sleep(HUB_STEP_MS);
        }
        hub::clear_port_feature(&mut self.pipes(hub.slot), port, hub::C_PORT_RESET)?;
        if status & hub::STATUS_ENABLE == 0 {
            return Err(UsbError::Transaction);
        }
        // Whatever a device behind it does, the hub itself is fine.
        let _ = self.attach(Place {
            root_port: hub.root_port,
            route: hub::route(hub.route, hub.depth, port)?,
            depth: hub.depth + 1,
            parent: hub.slot,
            parent_port: port,
            speed: hub::speed(status),
        });
        Ok(())
    }

    /// The `nth` device whose state `pick` takes, in slot order.
    fn nth(&self, nth: usize, pick: impl Fn(&State) -> bool) -> Option<usize> {
        (0..SLOTS)
            .filter(|index| self.devices[*index].is_some_and(|record| pick(&record.state)))
            .nth(nth)
    }
}

/// The endpoints of the interface or interfaces the class driver uses, which the controller's given rings.
fn class_endpoints(info: &DeviceInfo, class: Class) -> ([Endpoint; 3], usize) {
    let mut endpoints = [Endpoint::default(); 3];
    let mut count = 0;
    let wanted = |endpoint: &Endpoint| match class {
        Class::MassStorage { bulk_in, bulk_out, .. }
        | Class::Ftdi { bulk_in, bulk_out, .. }
        | Class::CdcAcm { bulk_in, bulk_out, .. } => endpoint.address == bulk_in || endpoint.address == bulk_out,
        Class::Keyboard { endpoint: wanted, .. } | Class::Hub { endpoint: wanted } => endpoint.address == wanted,
        Class::Unknown => false,
    };
    for interface in info.configuration.interfaces() {
        for endpoint in interface.endpoints() {
            if wanted(endpoint) && count < endpoints.len() {
                endpoints[count] = *endpoint;
                count += 1;
            }
        }
    }
    (endpoints, count)
}

/// What a class is called, for listing.
pub fn class_name(class: Class) -> &'static str {
    match class {
        Class::MassStorage { .. } => "mass storage",
        Class::Keyboard { .. } => "keyboard",
        Class::Ftdi { .. } => "serial (FTDI)",
        Class::CdcAcm { .. } => "serial (CDC ACM)",
        Class::Hub { .. } => "hub",
        Class::Unknown => "unknown",
    }
}

/// A device, as listed.
#[derive(Clone, Copy)]
pub struct DeviceSummary {
    pub slot: u8,
    pub root_port: u8,
    /// The hub ports on the way, four bits each from the root.
    pub route: u32,
    pub speed: Speed,
    pub info: DeviceInfo,
    pub class: Class,
    /// Whether its class driver has it.
    pub driven: bool,
}

/// Which kind of device [`wait_for`] waits for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClassKind {
    MassStorage,
    Keyboard,
    Serial,
    Hub,
}

fn is_kind(state: &State, kind: ClassKind) -> bool {
    match (state, kind) {
        #[cfg(CONFIG_USBH_MSC_CLASS)]
        (State::Disk(_), ClassKind::MassStorage) => true,
        #[cfg(CONFIG_USBH_HID)]
        (State::Keyboard { .. }, ClassKind::Keyboard) => true,
        #[cfg(any(CONFIG_USBH_FTDI, CONFIG_USBH_CDC_ACM))]
        (State::Serial(_), ClassKind::Serial) => true,
        #[cfg(CONFIG_USBH_HUB)]
        (State::Hub { .. }, ClassKind::Hub) => true,
        _ => false,
    }
}

/// Looks at every port for devices come and gone, and says how many there are.
pub fn rescan() -> Result<usize, UsbError> {
    with_host(|host| {
        host.rescan();
        Ok(host.devices.iter().flatten().count())
    })
}

/// Each device there is, after a rescan.
pub fn for_each_device(mut visit: impl FnMut(&DeviceSummary)) -> Result<(), UsbError> {
    with_host(|host| {
        host.rescan();
        for record in host.devices.iter().flatten() {
            visit(&DeviceSummary {
                slot: record.slot,
                root_port: record.root_port,
                route: record.route,
                speed: record.speed,
                info: record.info,
                class: record.class,
                driven: !matches!(record.state, State::None),
            });
        }
        Ok(())
    })
}

/// Waits for there to be at least `nth + 1` devices of a kind, with their class drivers started.
pub fn wait_for(kind: ClassKind, nth: usize, millis: u64) -> Result<(), UsbError> {
    let deadline = time::uptime_millis() + millis;
    loop {
        if with_host(|host| {
            host.rescan();
            Ok(host.nth(nth, |state| is_kind(state, kind)).is_some())
        })? {
            return Ok(());
        }
        if time::uptime_millis() >= deadline {
            return Err(UsbError::Timeout);
        }
        thread::sleep(HUB_STEP_MS);
    }
}

/// Waits for there to be no more than `count` devices of a kind, as after one's unplugged.
pub fn wait_for_gone(kind: ClassKind, count: usize, millis: u64) -> Result<(), UsbError> {
    let deadline = time::uptime_millis() + millis;
    loop {
        if with_host(|host| {
            host.rescan();
            Ok(host.nth(count, |state| is_kind(state, kind)).is_none())
        })? {
            return Ok(());
        }
        if time::uptime_millis() >= deadline {
            return Err(UsbError::Timeout);
        }
        thread::sleep(HUB_STEP_MS);
    }
}

/// Which controller there is, once it's started.
pub fn controller() -> Result<&'static str, UsbError> {
    with_host(|host| Ok(host.name))
}

/// Whether the controller's interrupt is connected, and how many it's taken.
pub fn interrupts() -> Result<(bool, u32), UsbError> {
    with_host(|host| Ok((host.interrupts, INTERRUPTS.load(Ordering::Relaxed))))
}

/// A no-op through the controller's command ring, as many times as asked, for the ring to go round.
pub fn no_ops(count: usize) -> Result<(), UsbError> {
    with_host(|host| {
        for _ in 0..count {
            host.xhci.no_op(&mut host.wait(CONTROL_MS))?;
        }
        Ok(())
    })
}

/// A control transfer to the `nth` device's EP0, for what a class driver doesn't do.
pub fn control_in(nth: usize, setup: Setup, buffer: &mut [u8]) -> Result<usize, UsbError> {
    with_host(|host| {
        let index = (0..SLOTS)
            .filter(|index| host.devices[*index].is_some())
            .nth(nth)
            .ok_or(UsbError::Disconnected)?;
        let slot = index as u8 + 1;
        host.pipes(slot).control_in(setup, buffer)
    })
}

#[cfg(CONFIG_USBH_MSC_CLASS)]
mod disk {
    use super::*;
    use crate::storage::{BlockDevice, SECTOR_SIZE, StorageError};

    /// A USB disk's first logical unit, in 512-byte sectors.
    pub struct UsbDisk {
        slot: u8,
        sectors: u64,
    }

    fn storage_error(error: UsbError) -> StorageError {
        match error {
            UsbError::Timeout => StorageError::Timeout,
            UsbError::Disconnected => StorageError::NoDevice,
            UsbError::Unsupported => StorageError::Unsupported,
            _ => StorageError::Device,
        }
    }

    /// The `nth` disk there is, after a rescan.
    pub fn disk(nth: usize) -> Result<UsbDisk, StorageError> {
        with_host(|host| {
            host.rescan();
            let index = host
                .nth(nth, |state| matches!(state, State::Disk(_)))
                .ok_or(UsbError::Disconnected)?;
            let Some(Record {
                slot,
                state: State::Disk(bot),
                ..
            }) = host.devices[index]
            else {
                return Err(UsbError::Disconnected);
            };
            if bot.block_size as usize != SECTOR_SIZE {
                return Err(UsbError::Unsupported);
            }
            Ok(UsbDisk {
                slot,
                sectors: bot.blocks,
            })
        })
        .map_err(storage_error)
    }

    impl UsbDisk {
        fn with_bot<R>(
            &mut self,
            f: impl FnOnce(&mut hermes_kcore::usb::msc::Bot, &mut DevicePipes<'_>) -> Result<R, UsbError>,
        ) -> Result<R, StorageError> {
            let slot = self.slot;
            with_host(|host| {
                let Host {
                    xhci,
                    devices,
                    interrupts,
                    ..
                } = host;
                let Some(Some(Record {
                    state: State::Disk(bot),
                    ..
                })) = devices.get_mut(usize::from(slot - 1))
                else {
                    return Err(UsbError::Disconnected);
                };
                let mut pipes = DevicePipes {
                    xhci,
                    slot,
                    interrupts: *interrupts,
                };
                f(bot, &mut pipes)
            })
            .map_err(storage_error)
        }

        fn check(&self, sector: u64, length: usize) -> Result<(), StorageError> {
            if !length.is_multiple_of(SECTOR_SIZE) || length == 0 {
                return Err(StorageError::Misaligned);
            }
            let count = (length / SECTOR_SIZE) as u64;
            if sector.checked_add(count).is_none_or(|end| end > self.sectors) {
                return Err(StorageError::OutOfRange);
            }
            Ok(())
        }
    }

    impl BlockDevice for UsbDisk {
        fn sector_count(&self) -> u64 {
            self.sectors
        }

        fn read(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), StorageError> {
            self.check(sector, buffer.len())?;
            self.with_bot(|bot, pipes| bot.read(pipes, sector, buffer))
        }

        fn write(&mut self, sector: u64, data: &[u8]) -> Result<(), StorageError> {
            self.check(sector, data.len())?;
            self.with_bot(|bot, pipes| bot.write(pipes, sector, data))
        }

        /// Bulk-Only devices write what they're given before their status says they have.
        fn flush(&mut self) -> Result<(), StorageError> {
            self.with_bot(|_, _| Ok(()))
        }
    }
}

#[cfg(CONFIG_USBH_MSC_CLASS)]
pub use disk::{UsbDisk, disk};

#[cfg(CONFIG_USBH_HID)]
mod keyboard {
    use super::*;
    use hermes_kcore::input::{Event, EventRing, InputDevice, InputError};

    /// The `nth` USB keyboard, whichever device that is when it's asked.
    pub struct UsbKeyboard {
        nth: usize,
        events: KCell<EventRing<64>>,
    }

    static KEYBOARDS: [UsbKeyboard; 2] = [UsbKeyboard::new(0), UsbKeyboard::new(1)];

    impl UsbKeyboard {
        const fn new(nth: usize) -> Self {
            Self {
                nth,
                events: KCell::new(EventRing::new()),
            }
        }

        /// Takes the report the keyboard's sent, if it's sent one, and asks for the next.
        fn poll(&self, host: &mut Host) -> Result<(), UsbError> {
            let index = host
                .nth(self.nth, |state| matches!(state, State::Keyboard { .. }))
                .ok_or(UsbError::Disconnected)?;
            let interrupts = host.interrupts;
            let Host { xhci, devices, .. } = host;
            let Some(Some(Record {
                slot,
                state: State::Keyboard { keyboard, endpoint },
                ..
            })) = devices.get_mut(index)
            else {
                return Err(UsbError::Disconnected);
            };
            let mut report = [0u8; hermes_kcore::usb::hid::REPORT_LENGTH];
            // A NAK never ends a transfer, so an error is the device's, and the next is tried.
            if let Some(Ok(length)) = xhci.poll_in(*slot, *endpoint, &mut report, &mut waiter(interrupts, CONTROL_MS)) {
                self.events
                    .with(|events| keyboard.report(&report[..length], |event| events.push(event)));
            }
            xhci.start_in(*slot, *endpoint, report.len())
        }
    }

    impl InputDevice for UsbKeyboard {
        fn next_event(&self) -> Result<Option<Event>, InputError> {
            if let Some(event) = self.events.with(|events| events.pop()) {
                return Ok(Some(event));
            }
            match with_host(|host| self.poll(host)) {
                Ok(()) => Ok(self.events.with(|events| events.pop())),
                Err(UsbError::Disconnected) => Ok(None),
                Err(_) => Err(InputError::Device),
            }
        }
    }

    /// The `nth` keyboard, as an input device. It's there whether or not a keyboard is, and says nothing
    /// until one is.
    pub fn keyboard(nth: usize) -> Option<hermes_drivers::input::InputRef> {
        KEYBOARDS
            .get(nth)
            .map(|keyboard| keyboard as hermes_drivers::input::InputRef)
    }
}

#[cfg(CONFIG_USBH_HID)]
pub use keyboard::{UsbKeyboard, keyboard};

#[cfg(any(CONFIG_USBH_FTDI, CONFIG_USBH_CDC_ACM))]
impl SerialState {
    fn new(bulk_in: u8, bulk_out: u8, packet: u16, ftdi: bool) -> Self {
        Self {
            bulk_in,
            bulk_out,
            packet,
            ftdi,
            received: [0; RECEIVED],
            head: 0,
            count: 0,
        }
    }

    fn take(&mut self, out: &mut [u8]) -> usize {
        let mut taken = 0;
        while taken < out.len() && self.count > 0 {
            out[taken] = self.received[self.head];
            self.head = (self.head + 1) % RECEIVED;
            self.count -= 1;
            taken += 1;
        }
        taken
    }

    fn put(&mut self, data: &[u8]) {
        for byte in data {
            if self.count == RECEIVED {
                return;
            }
            self.received[(self.head + self.count) % RECEIVED] = *byte;
            self.count += 1;
        }
    }
}

#[cfg(any(CONFIG_USBH_FTDI, CONFIG_USBH_CDC_ACM))]
mod serial {
    use super::*;

    /// The `nth` USB serial port, FTDI or CDC ACM, whichever device that is when it's asked.
    pub struct UsbSerial {
        nth: usize,
    }

    static SERIALS: [UsbSerial; 2] = [UsbSerial { nth: 0 }, UsbSerial { nth: 1 }];

    /// The `nth` serial port. It's there whether or not a device is.
    pub fn serial(nth: usize) -> Option<&'static UsbSerial> {
        SERIALS.get(nth)
    }

    impl UsbSerial {
        fn with<R>(
            &self,
            f: impl FnOnce(&mut SerialState, &mut DevicePipes<'_>) -> Result<R, UsbError>,
        ) -> Result<R, UsbError> {
            let nth = self.nth;
            with_host(|host| {
                let index = host
                    .nth(nth, |state| matches!(state, State::Serial(_)))
                    .ok_or(UsbError::Disconnected)?;
                let Host {
                    xhci,
                    devices,
                    interrupts,
                    ..
                } = host;
                let Some(Some(Record {
                    slot,
                    state: State::Serial(serial),
                    ..
                })) = devices.get_mut(index)
                else {
                    return Err(UsbError::Disconnected);
                };
                let mut pipes = DevicePipes {
                    xhci,
                    slot: *slot,
                    interrupts: *interrupts,
                };
                f(serial, &mut pipes)
            })
        }

        /// Whether there's a device for it.
        pub fn is_ready(&self) -> bool {
            self.with(|_, _| Ok(())).is_ok()
        }

        /// Sends all of `data`.
        pub fn write(&self, data: &[u8]) -> Result<(), UsbError> {
            self.with(|serial, pipes| pipes.bulk_out(serial.bulk_out, data))
        }

        /// What's come, without waiting for more, up to `out`'s length.
        pub fn try_read(&self, out: &mut [u8]) -> Result<usize, UsbError> {
            self.with(|serial, pipes| {
                if serial.count == 0 {
                    let length = usize::from(serial.packet).min(RECEIVED);
                    pipes.xhci.start_in(pipes.slot, serial.bulk_in, length)?;
                    let mut data = [0u8; RECEIVED];
                    let length = length.min(data.len());
                    let mut wait = waiter(pipes.interrupts, CONTROL_MS);
                    if let Some(result) = pipes
                        .xhci
                        .poll_in(pipes.slot, serial.bulk_in, &mut data[..length], &mut wait)
                    {
                        let mut length = result?;
                        if serial.ftdi {
                            length =
                                hermes_kcore::usb::serial::ftdi_strip(&mut data[..length], usize::from(serial.packet));
                        }
                        serial.put(&data[..length]);
                    }
                }
                Ok(serial.take(out))
            })
        }

        /// Waits up to `millis` for something to come, and says how much did.
        pub fn read(&self, out: &mut [u8], millis: u64) -> Result<usize, UsbError> {
            let deadline = time::uptime_millis() + millis;
            loop {
                let length = self.try_read(out)?;
                if length > 0 || time::uptime_millis() >= deadline {
                    return Ok(length);
                }
                let _ = EVENTS.take(Timeout::from_millis(1));
            }
        }
    }

    impl hermes_drivers::serial::Uart for UsbSerial {
        fn init(&self) {}

        fn putc(&self, byte: u8) {
            let _ = self.write(&[byte]);
        }

        fn poll_in(&self) -> Option<u8> {
            let mut byte = [0u8; 1];
            (self.try_read(&mut byte) == Ok(1)).then_some(byte[0])
        }

        /// There's no interrupt for a byte: the device's bulk endpoint is only looked at when asked.
        fn rx_interrupt(&self, _enable: bool) {}
    }
}

#[cfg(any(CONFIG_USBH_FTDI, CONFIG_USBH_CDC_ACM))]
pub use serial::{UsbSerial, serial};

#[cfg(CONFIG_USBH_SHELL)]
mod shell {
    use crate::shell::Shell;
    use core::fmt::Write;

    fn list(shell: &mut Shell, _args: &[&str]) -> Result<(), i32> {
        let mut count = 0;
        let listed = super::for_each_device(|device| {
            count += 1;
            let _ = writeln!(
                shell,
                "{}: port {} route {:#x} {} speed {:04x}:{:04x} {}{} \"{}\" \"{}\"",
                device.slot,
                device.root_port,
                device.route,
                device.speed.name(),
                device.info.device.vendor,
                device.info.device.product,
                super::class_name(device.class),
                if device.driven { "" } else { " (no driver)" },
                device.info.manufacturer.as_str(),
                device.info.product.as_str(),
            );
        });
        match listed {
            Ok(()) => {
                let _ = writeln!(shell, "{count} devices");
                Ok(())
            }
            Err(error) => {
                let _ = writeln!(shell, "usb: {error:?}");
                Err(error.code())
            }
        }
    }

    crate::shell_group!("usb", help = "USB devices");
    crate::shell_cmd!("usb list", help = "Lists USB devices", handler = list);
}
