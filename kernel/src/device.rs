//! The device model: devices and other startup code in a linker section, started in order during
//! boot, and found by their devicetree label.
//!
//! ```ignore
//! fn init(_device: &'static Device) -> Result<(), i32> { MY_DRIVER.start() }
//!
//! static MY_DRIVER: MyDriver = MyDriver::new();
//! hermes::device_define!(pub DEVICE, node = hermes_dt::labels::widget0, level = PostKernel,
//!                        init = init, api = &MY_DRIVER);
//!
//! // Anywhere:
//! let device = hermes::device::get("widget0").unwrap();
//! assert!(device.is_ready());
//! device.api::<MyDriver>().unwrap().do_something();
//! ```
//!
//! See `hermes_kcore::device` for the records themselves. They're below the drivers, so that a
//! driver can declare one with `hermes_kcore::device_define!`.

use core::sync::atomic::{AtomicU8, AtomicU16, Ordering::Relaxed};
pub use hermes_kcore::device::{Device, DeviceStatus, InitEntry, InitFn, InitLevel, InitTarget, PmFn, SysInitFn};
use hermes_kcore::device::{LEVELS, Links, NO_INDEX, OrderKey, next_in_order};

/// A host link only defines a section's bounds if the section exists, so there's always one
/// entry, which starts nothing.
#[used]
#[unsafe(link_section = "hermes_init")]
static SENTINEL: InitEntry = InitEntry::sentinel();

unsafe extern "C" {
    // Only the addresses matter, so the type is an opaque placeholder.
    static __start_hermes_init: u8;
    static __stop_hermes_init: u8;
}

pub(crate) fn entries() -> &'static [InitEntry] {
    // SAFETY: the linker script brackets the section holding only `InitEntry`s placed by
    // `device_define!` and `sys_init!`.
    unsafe {
        let start = (&raw const __start_hermes_init).cast::<InitEntry>();
        let end = (&raw const __stop_hermes_init).cast::<InitEntry>();
        core::slice::from_raw_parts(start, end.offset_from(start) as usize)
    }
}

/// The device in a place in the section, if that's what's there.
pub(crate) fn device_at(index: usize) -> Option<&'static Device> {
    match entries().get(index)?.target {
        InitTarget::Device(device) => Some(device),
        _ => None,
    }
}

/// Every device, in no particular order.
pub fn all() -> impl Iterator<Item = &'static Device> {
    entries().iter().filter_map(|entry| match entry.target {
        InitTarget::Device(device) => Some(device),
        _ => None,
    })
}

/// Finds a device by a devicetree label, or failing that its full path. It might not be ready.
pub fn get(name: &str) -> Option<&'static Device> {
    all().find(|d| d.identity.labels.contains(&name) || d.path() == name)
}

fn order_keys() -> impl Iterator<Item = (InitLevel, u32)> {
    entries().iter().map(|entry| (entry.level, entry.order))
}

static FIRST: AtomicU16 = AtomicU16::new(NO_INDEX);
static LAST: AtomicU16 = AtomicU16::new(NO_INDEX);

/// Works out how devices relate to each other, once, so that the power management walks can happen
/// with interrupts masked without searching. Reverse boot order is what suspends in, so that a
/// device goes before what it depends on.
pub(crate) fn link() {
    let mut previous: Option<&'static Device> = None;
    let mut after: Option<OrderKey> = None;
    while let Some(key) = next_in_order(order_keys(), after) {
        after = Some(key);
        let Some(device) = device_at(key.index) else {
            continue;
        };
        let parent = device.identity.power_domain.and_then(|ordinal| {
            let found = entries().iter().position(|e| match e.target {
                InitTarget::Device(d) => d.identity.ordinal == ordinal,
                _ => false,
            });
            if found.is_none() {
                crate::println!("device: {}: its power domain has no driver", device.path());
            }
            found
        });
        let index = key.index as u16;
        device.set_links(Links {
            index,
            parent: parent.map_or(NO_INDEX, |p| p as u16),
            next: NO_INDEX,
            prev: previous.map_or(NO_INDEX, |p| p.links().index),
        });
        if let Some(previous) = previous {
            previous.set_links(Links {
                next: index,
                ..previous.links()
            });
        } else {
            FIRST.store(index, Relaxed);
        }
        LAST.store(index, Relaxed);
        previous = Some(device);
    }
}

/// From the last device to start to the first.
#[cfg(CONFIG_PM)]
pub(crate) fn walk_reverse() -> impl Iterator<Item = usize> {
    let mut at = LAST.load(Relaxed);
    core::iter::from_fn(move || {
        let here = device_at(at as usize)?;
        at = here.links().prev;
        Some(here.links().index as usize)
    })
}

/// From the first device to start to the last.
#[cfg(CONFIG_PM)]
pub(crate) fn walk_forward() -> impl Iterator<Item = usize> {
    let mut at = FIRST.load(Relaxed);
    core::iter::from_fn(move || {
        let here = device_at(at as usize)?;
        at = here.links().next;
        Some(here.links().index as usize)
    })
}

const NOT_STARTED: u8 = u8::MAX;
const FINISHED: u8 = u8::MAX - 1;

static LEVEL: AtomicU8 = AtomicU8::new(NOT_STARTED);

/// The level running now, or `None` before the first and after the last.
pub fn current_level() -> Option<InitLevel> {
    let raw = LEVEL.load(Relaxed) as usize;
    LEVELS.get(raw).copied()
}

/// True once threads are running, so that blocking means something.
#[cfg(all(CONFIG_PM, CONFIG_MULTITHREADING))]
pub(crate) fn threads_running() -> bool {
    let raw = LEVEL.load(Relaxed);
    raw == FINISHED || raw >= InitLevel::PostKernel as u8 && raw != NOT_STARTED
}

fn start_device(device: &'static Device) {
    let result = device.init.map_or(Ok(()), |init| init(device));
    match result {
        Ok(()) => device.set_status(DeviceStatus::Ready),
        Err(code) => {
            device.set_status(DeviceStatus::Failed(code));
            crate::println!("device: {}: failed to start: {}", device.path(), code);
        }
    }
}

/// Starts everything at a level, in order. Something failing doesn't stop the rest.
pub(crate) fn run_level(level: InitLevel) {
    LEVEL.store(level as u8, Relaxed);
    let mut after = None;
    while let Some(key) = next_in_order(order_keys(), after) {
        after = Some(key);
        if key.level < level {
            continue;
        }
        if key.level > level {
            break;
        }
        let entry = &entries()[key.index];
        match entry.target {
            InitTarget::Sentinel => {}
            InitTarget::Device(device) => start_device(device),
            InitTarget::Sys { name, run } => {
                if let Err(code) = run() {
                    crate::println!("init: {}: failed: {}", name, code);
                }
            }
        }
    }
}

/// Says that the last level has run, and `main` is next.
pub(crate) fn boot_finished() {
    LEVEL.store(FINISHED, Relaxed);
}

mod console_device {
    use hermes_drivers::serial::{CONSOLE, Uart};

    // The console was needed long before the first level, so has already started, and this just
    // makes it something `device::get` can find.
    static API: &(dyn Uart + Sync) = &CONSOLE;

    hermes_kcore::device_define!(
        pub DEVICE,
        node = hermes_dt::chosen::console,
        level = Early,
        api = &API,
    );
}
