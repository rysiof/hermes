//! A USB device stack, as Zephyr's `usb/device_next`: the device, its classes, and the controller it's on.
//! What's decided is `hermes_kcore::usbd`'s; here are where those live, the locking that lets the
//! application and the controller at them both, and the controllers:
//!
//! - `UDC_VIRTUAL`, Zephyr's virtual controller, with `UHC_VIRTUAL`'s host on the same bus in the same image,
//!   so that the host side's class drivers drive this side's classes: [`virtual_bus`];
//! - `UDC_USBREDIR`, a controller whose bus is usbredir's protocol on a UART, for QEMU's `usb-redir` in
//!   another machine to plug into one of its host controllers.
//!
//! The classes are those Kconfig turns on, in this order: CDC ACM ([`cdc_acm`]), a HID keyboard ([`hid`]),
//! mass storage on a RAM disk ([`msc`]), Ethernet links by CDC ECM ([`cdc_ecm`]) and NCM ([`cdc_ncm`]), and
//! DFU ([`dfu`]), and the loopback function Linux's `usbtest` drives ([`loopback`]). Each has its own functions for the application, which take the
//! stack's lock for as long as they need it, and tell the controller something may have changed.
//!
//! ```ignore
//! hermes::usbd::enable(hermes::usbd::Identity::zephyr(0x0001, "Hermes CDC ACM"), hermes::usbd::Speed::High)?;
//! hermes::usbd::cdc_acm::port().write(b"hello", 1000);
//! ```

use crate::sync::{Locked, LockedGuard, Semaphore};
use crate::time::{self, Timeout};
use hermes_kcore::usbd::Class;
pub use hermes_kcore::usbd::device::{BindError, State};
pub use hermes_kcore::usbd::{Device, Identity, Speed};

#[cfg(CONFIG_USBD_CDC_ACM_CLASS)]
pub mod cdc_acm;
#[cfg(CONFIG_USBD_CDC_ECM_CLASS)]
pub mod cdc_ecm;
#[cfg(CONFIG_USBD_CDC_NCM_CLASS)]
pub mod cdc_ncm;
#[cfg(CONFIG_USBD_DFU)]
pub mod dfu;
#[cfg(CONFIG_USBD_HID_SUPPORT)]
pub mod hid;
#[cfg(CONFIG_USBD_LOOPBACK_CLASS)]
pub mod loopback;
#[cfg(CONFIG_USBD_MSC_CLASS)]
pub mod msc;
#[cfg(CONFIG_USBD_SHELL)]
mod shell;
#[cfg(CONFIG_UDC_USBREDIR)]
pub mod usbredir;
#[cfg(CONFIG_UDC_VIRTUAL)]
pub mod virtual_bus;

/// The classes there are, in the order the device has them.
const CLASSES: usize = cfg!(CONFIG_USBD_CDC_ACM_CLASS) as usize
    + cfg!(CONFIG_USBD_HID_SUPPORT) as usize
    + cfg!(CONFIG_USBD_MSC_CLASS) as usize
    + cfg!(CONFIG_USBD_CDC_ECM_CLASS) as usize
    + cfg!(CONFIG_USBD_CDC_NCM_CLASS) as usize
    + cfg!(CONFIG_USBD_DFU) as usize
    + cfg!(CONFIG_USBD_LOOPBACK_CLASS) as usize;

/// Why the stack couldn't start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UsbdError {
    /// It's started already.
    AlreadyEnabled,
    /// The classes don't fit on one device.
    Bind(BindError),
    /// The controller couldn't be had.
    Controller,
}

/// The classes, each where the device and its users reach it.
pub(crate) struct Functions {
    #[cfg(CONFIG_USBD_CDC_ACM_CLASS)]
    pub acm: cdc_acm::Acm,
    #[cfg(CONFIG_USBD_HID_SUPPORT)]
    pub keyboard: hid::Keyboard,
    #[cfg(CONFIG_USBD_MSC_CLASS)]
    pub msc: msc::Disk,
    #[cfg(CONFIG_USBD_CDC_ECM_CLASS)]
    pub ecm: cdc_ecm::Ecm,
    #[cfg(CONFIG_USBD_CDC_NCM_CLASS)]
    pub ncm: cdc_ncm::Ncm,
    #[cfg(CONFIG_USBD_DFU)]
    pub dfu: dfu::Class,
    #[cfg(CONFIG_USBD_LOOPBACK_CLASS)]
    pub loopback: loopback::Class,
}

impl Functions {
    const fn new() -> Self {
        Self {
            #[cfg(CONFIG_USBD_CDC_ACM_CLASS)]
            acm: cdc_acm::Acm::new(),
            #[cfg(CONFIG_USBD_HID_SUPPORT)]
            keyboard: hid::Keyboard::new(),
            #[cfg(CONFIG_USBD_MSC_CLASS)]
            msc: msc::new_disk(),
            #[cfg(CONFIG_USBD_CDC_ECM_CLASS)]
            ecm: cdc_ecm::new(),
            #[cfg(CONFIG_USBD_CDC_NCM_CLASS)]
            ncm: cdc_ncm::new(),
            #[cfg(CONFIG_USBD_DFU)]
            dfu: dfu::new(),
            #[cfg(CONFIG_USBD_LOOPBACK_CLASS)]
            loopback: hermes_kcore::usbd::loopback::Loopback::new(),
        }
    }

    /// The classes as the device takes them.
    pub fn classes<R>(&mut self, f: impl FnOnce(&mut [&mut dyn Class]) -> R) -> R {
        let mut classes: [&mut dyn Class; CLASSES] = [
            #[cfg(CONFIG_USBD_CDC_ACM_CLASS)]
            &mut self.acm,
            #[cfg(CONFIG_USBD_HID_SUPPORT)]
            &mut self.keyboard,
            #[cfg(CONFIG_USBD_MSC_CLASS)]
            &mut self.msc,
            #[cfg(CONFIG_USBD_CDC_ECM_CLASS)]
            &mut self.ecm,
            #[cfg(CONFIG_USBD_CDC_NCM_CLASS)]
            &mut self.ncm,
            #[cfg(CONFIG_USBD_DFU)]
            &mut self.dfu,
            #[cfg(CONFIG_USBD_LOOPBACK_CLASS)]
            &mut self.loopback,
        ];
        f(&mut classes)
    }
}

/// Everything behind the stack's lock.
pub(crate) struct Stack {
    pub device: Option<Device>,
    pub functions: Functions,
    #[cfg(CONFIG_UDC_USBREDIR)]
    pub bridge: usbredir::Bridge,
}

impl Stack {
    /// The device and its classes, once it's enabled.
    #[cfg(CONFIG_UDC_VIRTUAL)]
    pub fn with_device<R>(&mut self, f: impl FnOnce(&mut Device, &mut [&mut dyn Class]) -> R) -> Option<R> {
        let Stack { device, functions, .. } = self;
        let device = device.as_mut()?;
        Some(functions.classes(|classes| f(device, classes)))
    }
}

static STACK: Locked<Stack> = Locked::new(Stack {
    device: None,
    functions: Functions::new(),
    #[cfg(CONFIG_UDC_USBREDIR)]
    bridge: usbredir::Bridge::new(),
});

/// Given whenever a class may have something new to say or room to take more, for the controller; and by
/// the controller whenever it's moved something, for whoever's waiting on a class.
static KICK: Semaphore = Semaphore::new(0, 1);
static MOVED: Semaphore = Semaphore::new(0, 1);

pub(crate) fn lock() -> LockedGuard<Stack> {
    // Nothing holds it for long, and never while waiting for anything.
    match STACK.lock(Timeout::Forever) {
        Ok(guard) => guard,
        Err(_) => panic!("usbd: the stack's lock taken twice by one thread"),
    }
}

/// Tells the controller a class may have more to say, or room for more.
pub(crate) fn kick() {
    KICK.give();
}

/// What the controller waits on, for up to `millis`.
#[cfg_attr(not(CONFIG_UDC_USBREDIR), allow(dead_code))]
pub(crate) fn wait_for_kick(millis: u64) {
    let _ = KICK.take(Timeout::from_millis(millis));
}

/// Tells whoever's waiting on a class that the controller's moved something.
pub(crate) fn moved() {
    MOVED.give();
    // The network stack's links have no thread of their own to be woken by.
    #[cfg(CONFIG_USBD_CDC_ECM_CLASS)]
    cdc_ecm::moved();
    #[cfg(CONFIG_USBD_CDC_NCM_CLASS)]
    cdc_ncm::moved();
}

/// Waits until `ready` says so, looking each time the controller moves something and at least every
/// millisecond, for up to `millis`; says whether it was.
pub(crate) fn wait_until(millis: u64, mut ready: impl FnMut(&mut Stack) -> bool) -> bool {
    let deadline = time::uptime_millis() + millis;
    loop {
        if ready(&mut lock()) {
            kick();
            return true;
        }
        kick();
        if time::uptime_millis() >= deadline {
            return false;
        }
        let _ = MOVED.take(Timeout::from_millis(1));
    }
}

/// Starts the device on the controller Kconfig chose, with the classes Kconfig turned on, at a speed.
pub fn enable(identity: Identity, speed: Speed) -> Result<(), UsbdError> {
    {
        let mut stack = lock();
        if stack.device.is_some() {
            return Err(UsbdError::AlreadyEnabled);
        }
        let device = stack
            .functions
            .classes(|classes| Device::new(identity, speed, classes))
            .map_err(UsbdError::Bind)?;
        stack.device = Some(device);
    }
    #[cfg(CONFIG_UDC_USBREDIR)]
    usbredir::start()?;
    Ok(())
}

/// Chapter 9's state: default, addressed or configured.
pub fn state() -> Option<State> {
    lock().device.as_ref().map(Device::state)
}

pub fn is_configured() -> bool {
    state() == Some(State::Configured)
}

/// Waits up to `millis` for the host to choose the configuration.
pub fn wait_configured(millis: u64) -> bool {
    wait_until(millis, |stack| stack.device.as_ref().is_some_and(Device::is_configured))
}

/// The device's address, and its configuration.
pub fn address() -> Option<(u8, u8)> {
    lock()
        .device
        .as_ref()
        .map(|device| (device.address(), device.configuration()))
}
