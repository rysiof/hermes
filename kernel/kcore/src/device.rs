//! The device model: what a device is, and the order they start in.
//!
//! The records live in a linker section, and the kernel walks them. Drivers sit below the
//! kernel, so all of this has to sit below them too, which is why it's here, and why it has only
//! atomics in it rather than the kernel's lock.
//!
//! ```ignore
//! fn init(device: &'static Device) -> Result<(), i32> { Ok(()) }
//! fn power(device: &'static Device, action: PmAction) -> Result<(), i32> { Ok(()) }
//!
//! static API: MyDriver = MyDriver::new();
//!
//! hermes::device_define!(
//!     pub MY_DEVICE,
//!     node = hermes_dt::labels::my_label,  // a devicetree node, for its ordinal and labels
//!     level = PostKernel,
//!     init = init,                         // optional
//!     pm = power,                          // optional
//!     api = &API,                          // optional: `hermes::device::get("my_label")?.api::<MyDriver>()`
//!     deinit = stop,                       // optional, with DEVICE_DEINIT_SUPPORT: `hermes::device::deinit`
//! );
//! ```

use crate::pm::{PmAction, PowerState, Restore};
use core::any::Any;
use core::sync::atomic::{AtomicI32, AtomicU8, AtomicU16, AtomicU32, Ordering::Relaxed};

/// When something runs during boot. Within a level, devices run in devicetree ordinal order, so
/// each runs after whatever its node depends on.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum InitLevel {
    /// Straight after the console and memory protection. No heap, no interrupts, no timer.
    Early,
    /// The heap and interrupt controller work, so handlers can be connected. Interrupts stay
    /// masked. No timer.
    PreKernel1,
    /// The system timer has started, though it may not move until interrupts are on, as some count
    /// by them. Interrupts stay masked, and there are no threads.
    PreKernel2,
    /// Interrupts are on and threads work, on the main thread, before `main`. Can block.
    PostKernel,
    /// As `PostKernel`, for things that depend on all of that.
    Application,
}

/// Every level, in the order they run.
pub const LEVELS: [InitLevel; 5] = [
    InitLevel::Early,
    InitLevel::PreKernel1,
    InitLevel::PreKernel2,
    InitLevel::PostKernel,
    InitLevel::Application,
];

/// Where a device is in its life.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeviceStatus {
    /// Its level hasn't run yet.
    NotReady,
    /// It started and can be used.
    Ready,
    /// Its `init` failed with this code. Boot carried on without it.
    Failed(i32),
}

/// Starts a device. An error marks it failed, and boot carries on.
pub type InitFn = fn(&'static Device) -> Result<(), i32>;
/// Starts something that isn't a device, from `sys_init!`.
pub type SysInitFn = fn() -> Result<(), i32>;
/// Does what a power action needs of the hardware. An error leaves the device as it was.
///
/// May run with interrupts masked and must not block if `hermes::pm::system::state()` isn't
/// `Active`: that's the idle thread or an interrupt, putting the system to sleep or waking it.
pub type PmFn = fn(&'static Device, PmAction) -> Result<(), i32>;

/// No index: stands for "none" in the links between records.
pub const NO_INDEX: u16 = u16::MAX;

const STATUS_NOT_READY: u8 = 0;
const STATUS_READY: u8 = 1;
const STATUS_FAILED: u8 = 2;

/// Where a device's facts come from: its devicetree node.
#[derive(Clone, Copy)]
pub struct Identity {
    pub path: &'static str,
    pub labels: &'static [&'static str],
    pub ordinal: u32,
    /// The ordinal of the device supplying its power, from its `power-domains` property.
    pub power_domain: Option<u32>,
}

/// Undoes a device's init, so it's as it was before: `DEVICE_DEINIT_SUPPORT`.
pub type DeinitFn = fn(&'static Device) -> Result<(), i32>;

/// What `DEVICE_DEPS` and `DEVICE_DEINIT_SUPPORT` add to a device, kept out of [`Device`] itself, which is
/// in RAM for its atomics: a read-only record beside its boot entry, which `device_define!` only makes with
/// one of them on. Without both, every device shares [`NO_EXTRAS`], and costs not a byte more, as Zephyr's
/// `struct device` has `deps` and `ops.deinit` only under those options.
pub struct DeviceExtras {
    /// The ordinals of the nodes it depends on, and of those that depend on it, from its devicetree node:
    /// Zephyr's required and supported handles. Empty without `DEVICE_DEPS`.
    pub requires: &'static [u32],
    pub supports: &'static [u32],
    /// Its deinit function, with `DEVICE_DEINIT_SUPPORT`.
    pub deinit: Option<DeinitFn>,
}

impl DeviceExtras {
    pub const NONE: Self = Self {
        requires: &[],
        supports: &[],
        deinit: None,
    };
}

/// What a device without either option, or a test's, has.
pub static NO_EXTRAS: DeviceExtras = DeviceExtras::NONE;

/// Whether a device that `dependent`'s starts at depends on one that starts at `required` the wrong way
/// round: what's required has to have started first. Each is a level and an ordinal, the order boot goes in.
pub fn out_of_order(dependent: (InitLevel, u32), required: (InitLevel, u32)) -> bool {
    required >= dependent
}

/// One device. Declared with `device_define!`, and `'static` like all kernel objects.
pub struct Device {
    pub identity: Identity,
    pub level: InitLevel,
    pub init: Option<InitFn>,
    pub pm: Option<PmFn>,
    api: Option<&'static (dyn Any + Send + Sync)>,
    status: AtomicU8,
    error: AtomicI32,
    pm_state: AtomicU8,
    restore: AtomicU8,
    usage: AtomicU32,
    pending_put: AtomicU8,
    system_suspended: AtomicU8,
    deadline_low: AtomicU32,
    deadline_high: AtomicU32,
    index: AtomicU16,
    parent: AtomicU16,
    next_in_order: AtomicU16,
    prev_in_order: AtomicU16,
}

impl Device {
    #[doc(hidden)]
    pub const fn new(
        identity: Identity,
        level: InitLevel,
        init: Option<InitFn>,
        pm: Option<PmFn>,
        api: Option<&'static (dyn Any + Send + Sync)>,
    ) -> Self {
        Self {
            identity,
            level,
            init,
            pm,
            api,
            status: AtomicU8::new(STATUS_NOT_READY),
            error: AtomicI32::new(0),
            pm_state: AtomicU8::new(0),
            restore: AtomicU8::new(0),
            usage: AtomicU32::new(0),
            pending_put: AtomicU8::new(0),
            system_suspended: AtomicU8::new(0),
            deadline_low: AtomicU32::new(0),
            deadline_high: AtomicU32::new(0),
            index: AtomicU16::new(NO_INDEX),
            parent: AtomicU16::new(NO_INDEX),
            next_in_order: AtomicU16::new(NO_INDEX),
            prev_in_order: AtomicU16::new(NO_INDEX),
        }
    }

    /// Where it is in the devicetree.
    pub fn path(&self) -> &'static str {
        self.identity.path
    }

    pub fn status(&self) -> DeviceStatus {
        match self.status.load(Relaxed) {
            STATUS_READY => DeviceStatus::Ready,
            STATUS_FAILED => DeviceStatus::Failed(self.error.load(Relaxed)),
            _ => DeviceStatus::NotReady,
        }
    }

    /// True once it has started successfully.
    pub fn is_ready(&self) -> bool {
        self.status() == DeviceStatus::Ready
    }

    #[doc(hidden)]
    pub fn set_status(&self, status: DeviceStatus) {
        let raw = match status {
            DeviceStatus::NotReady => STATUS_NOT_READY,
            DeviceStatus::Ready => STATUS_READY,
            DeviceStatus::Failed(code) => {
                self.error.store(code, Relaxed);
                STATUS_FAILED
            }
        };
        self.status.store(raw, Relaxed);
    }

    /// The driver's interface to this device, if it has one of type `T`. A class of drivers
    /// can use a type like `&'static dyn Uart` here.
    pub fn api<T: Any>(&self) -> Option<&'static T> {
        let api: &'static (dyn Any + Send + Sync) = self.api?;
        api.downcast_ref::<T>()
    }

    /// The current power state.
    pub fn power_state(&self) -> PowerState {
        PowerState::from_raw(self.pm_state.load(Relaxed))
    }

    #[doc(hidden)]
    pub fn set_power_state(&self, state: PowerState) {
        self.pm_state.store(state as u8, Relaxed);
    }

    #[doc(hidden)]
    pub fn restore(&self) -> Restore {
        Restore::from_raw(self.restore.load(Relaxed))
    }

    #[doc(hidden)]
    pub fn set_restore(&self, restore: Restore) {
        self.restore.store(restore as u8, Relaxed);
    }

    /// How many holds runtime power management has on it, not counting one that's only waiting
    /// for an asynchronous put to finish.
    pub fn usage(&self) -> u32 {
        self.raw_usage() - u32::from(self.pending_put())
    }

    #[doc(hidden)]
    pub fn raw_usage(&self) -> u32 {
        self.usage.load(Relaxed)
    }

    #[doc(hidden)]
    pub fn set_raw_usage(&self, usage: u32) {
        self.usage.store(usage, Relaxed);
    }

    #[doc(hidden)]
    pub fn pending_put(&self) -> bool {
        self.pending_put.load(Relaxed) != 0
    }

    #[doc(hidden)]
    pub fn set_pending_put(&self, pending: bool) {
        self.pending_put.store(u8::from(pending), Relaxed);
    }

    #[doc(hidden)]
    pub fn system_suspended(&self) -> bool {
        self.system_suspended.load(Relaxed) != 0
    }

    #[doc(hidden)]
    pub fn set_system_suspended(&self, suspended: bool) {
        self.system_suspended.store(u8::from(suspended), Relaxed);
    }

    #[doc(hidden)]
    pub fn put_deadline(&self) -> u64 {
        u64::from(self.deadline_high.load(Relaxed)) << 32 | u64::from(self.deadline_low.load(Relaxed))
    }

    #[doc(hidden)]
    pub fn set_put_deadline(&self, deadline: u64) {
        self.deadline_low.store(deadline as u32, Relaxed);
        self.deadline_high.store((deadline >> 32) as u32, Relaxed);
    }

    #[doc(hidden)]
    pub fn links(&self) -> Links {
        Links {
            index: self.index.load(Relaxed),
            parent: self.parent.load(Relaxed),
            next: self.next_in_order.load(Relaxed),
            prev: self.prev_in_order.load(Relaxed),
        }
    }

    #[doc(hidden)]
    pub fn set_links(&self, links: Links) {
        self.index.store(links.index, Relaxed);
        self.parent.store(links.parent, Relaxed);
        self.next_in_order.store(links.next, Relaxed);
        self.prev_in_order.store(links.prev, Relaxed);
    }
}

/// How a device relates to the others in the record section, by position. Worked out once
/// during boot, so that walking them needs no searching with interrupts masked.
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Links {
    pub index: u16,
    pub parent: u16,
    pub next: u16,
    pub prev: u16,
}

/// What an entry in the record section starts.
#[derive(Clone, Copy)]
pub enum InitTarget {
    /// The one entry that's always there, so that a host link defines the section's bounds.
    Sentinel,
    /// A device, and what its options add: in the room a `Sys` entry takes anyway.
    Device(&'static Device, &'static DeviceExtras),
    Sys {
        name: &'static str,
        run: SysInitFn,
    },
}

/// One thing to start during boot.
pub struct InitEntry {
    pub level: InitLevel,
    /// Devices use their devicetree ordinal. `sys_init!` gives a number on the same scale.
    pub order: u32,
    pub target: InitTarget,
}

impl InitEntry {
    #[doc(hidden)]
    pub const fn device(device: &'static Device, extras: &'static DeviceExtras) -> Self {
        Self {
            level: device.level,
            order: device.identity.ordinal,
            target: InitTarget::Device(device, extras),
        }
    }

    #[doc(hidden)]
    pub const fn sys(name: &'static str, level: InitLevel, order: u32, run: SysInitFn) -> Self {
        Self {
            level,
            order,
            target: InitTarget::Sys { name, run },
        }
    }

    #[doc(hidden)]
    pub const fn sentinel() -> Self {
        Self {
            level: InitLevel::Early,
            order: 0,
            target: InitTarget::Sentinel,
        }
    }
}

/// A position in the boot order: level, then order, then place in the section to break ties.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct OrderKey {
    pub level: InitLevel,
    pub order: u32,
    pub index: usize,
}

/// The entry that comes straight after `after` in the boot order, or the first if that's `None`.
/// Takes no memory, at the price of a walk per step, which suits a few dozen records once at
/// boot. The section can't be sorted at link time, as Rust can't compute a `link_section` name.
pub fn next_in_order(keys: impl Iterator<Item = (InitLevel, u32)>, after: Option<OrderKey>) -> Option<OrderKey> {
    keys.enumerate()
        .map(|(index, (level, order))| OrderKey { level, order, index })
        .filter(|key| after.is_none_or(|after| *key > after))
        .min()
}

/// Declares a device, with the forms in the example at the top of `hermes_kcore::device`. `init`,
/// `pm` and `api` are each optional. Without `init` a device is ready as soon as its level runs.
///
/// To make one per devicetree node, in a driver:
///
/// ```ignore
/// macro_rules! define_mine {
///     ($node:ident) => {
///         pub mod $node {
///             use super::*;
///             hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, init = init);
///         }
///     };
/// }
/// hermes_dt::dt_foreach_okay_vendor_mine!(define_mine);
/// ```
#[macro_export]
macro_rules! device_define {
    (
        $vis:vis $name:ident,
        node = $($node:ident)::+,
        level = $level:ident
        $(, init = $init:expr)?
        $(, pm = $pm:expr)?
        $(, api = $api:expr)?
        $(, deinit = $deinit:expr)?
        $(,)?
    ) => {
        $vis static $name: $crate::device::Device = $crate::device::Device::new(
            $crate::device::Identity {
                path: $($node)::+::PATH,
                labels: $($node)::+::LABELS,
                ordinal: $($node)::+::ORDINAL,
                power_domain: $($node)::+::POWER_DOMAIN,
            },
            $crate::device::InitLevel::$level,
            $crate::__device_optional!($($init)?),
            $crate::__device_optional!($($pm)?),
            $crate::__device_optional!($($api)?),
        );

        const _: () = {
            // Only made with one of the options on: otherwise the device shares the empty one.
            #[cfg(any(CONFIG_DEVICE_DEPS, CONFIG_DEVICE_DEINIT_SUPPORT))]
            #[allow(clippy::needless_update)]
            static EXTRAS: $crate::device::DeviceExtras = $crate::device::DeviceExtras {
                #[cfg(CONFIG_DEVICE_DEPS)]
                requires: $($node)::+::REQUIRES,
                #[cfg(CONFIG_DEVICE_DEPS)]
                supports: $($node)::+::SUPPORTS,
                #[cfg(CONFIG_DEVICE_DEINIT_SUPPORT)]
                deinit: $crate::__device_optional!($($deinit)?),
                ..$crate::device::DeviceExtras::NONE
            };
            #[cfg(not(any(CONFIG_DEVICE_DEPS, CONFIG_DEVICE_DEINIT_SUPPORT)))]
            use $crate::device::NO_EXTRAS as EXTRAS;
            #[used]
            #[unsafe(link_section = "hermes_init")]
            static ENTRY: $crate::device::InitEntry = $crate::device::InitEntry::device(&$name, &EXTRAS);
        };
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __device_optional {
    () => {
        None
    };
    ($value:expr) => {
        Some($value)
    };
}

/// Runs `fn() -> Result<(), i32>` during boot, at a level, for what isn't a device. `order` is on
/// the same scale as devicetree ordinals, and an error is reported without stopping boot.
#[macro_export]
macro_rules! sys_init {
    ($run:path, $level:ident, $order:expr) => {
        const _: () = {
            #[used]
            #[unsafe(link_section = "hermes_init")]
            static ENTRY: $crate::device::InitEntry = $crate::device::InitEntry::sys(
                core::stringify!($run),
                $crate::device::InitLevel::$level,
                $order,
                $run,
            );
        };
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;
    use std::vec::Vec;

    fn walk(keys: &[(InitLevel, u32)]) -> Vec<usize> {
        let mut out = Vec::new();
        let mut after = None;
        while let Some(key) = next_in_order(keys.iter().copied(), after) {
            out.push(key.index);
            after = Some(key);
        }
        out
    }

    #[test]
    fn levels_come_before_ordinals() {
        let keys = [
            (InitLevel::Application, 1),
            (InitLevel::Early, 9),
            (InitLevel::PreKernel2, 3),
            (InitLevel::PreKernel1, 7),
            (InitLevel::PostKernel, 2),
            (InitLevel::Early, 4),
        ];
        assert_eq!(walk(&keys), [5, 1, 3, 2, 4, 0]);
    }

    #[test]
    fn nothing_to_start_is_fine() {
        assert_eq!(walk(&[]), Vec::<usize>::new());
    }

    #[test]
    fn agrees_with_sorting_and_visits_each_once() {
        for seed in 0..200 {
            let mut rng = Rng::new(seed);
            let len = rng.below(40) as usize;
            let keys: Vec<(InitLevel, u32)> = (0..len)
                .map(|_| (LEVELS[rng.below(5) as usize], rng.below(8) as u32))
                .collect();
            let mut expected: Vec<usize> = (0..len).collect();
            expected.sort_by_key(|&i| (keys[i].0, keys[i].1, i));
            assert_eq!(walk(&keys), expected, "seed {seed}");
        }
    }

    #[test]
    fn a_device_starts_not_ready_and_active() {
        static DEVICE: Device = Device::new(
            Identity {
                path: "/x",
                labels: &["x"],
                ordinal: 1,
                power_domain: None,
            },
            InitLevel::Early,
            None,
            None,
            None,
        );
        assert_eq!(DEVICE.status(), DeviceStatus::NotReady);
        assert!(!DEVICE.is_ready());
        assert_eq!(DEVICE.power_state(), PowerState::Active);
        DEVICE.set_status(DeviceStatus::Failed(-5));
        assert_eq!(DEVICE.status(), DeviceStatus::Failed(-5));
        DEVICE.set_status(DeviceStatus::Ready);
        assert!(DEVICE.is_ready());
    }

    #[test]
    fn api_is_found_only_by_its_type() {
        static API: u32 = 7;
        static DEVICE: Device = Device::new(
            Identity {
                path: "/x",
                labels: &[],
                ordinal: 1,
                power_domain: None,
            },
            InitLevel::Early,
            None,
            None,
            Some(&API),
        );
        assert_eq!(DEVICE.api::<u32>(), Some(&7));
        assert_eq!(DEVICE.api::<u8>(), None);
    }

    /// A device is in RAM, for its atomics, on boards with 8 KB of it: what an option adds goes in its
    /// [`DeviceExtras`], in flash, and only with the option. This grows only on purpose.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn a_device_holds_nothing_an_option_adds() {
        assert_eq!(size_of::<Device>(), 112, "a Device changed size");
    }

    #[test]
    fn what_is_required_has_to_start_first() {
        use InitLevel::*;
        assert!(!out_of_order((PostKernel, 5), (PreKernel1, 9)));
        assert!(!out_of_order((PostKernel, 5), (PostKernel, 4)));
        assert!(out_of_order((PostKernel, 5), (PostKernel, 5)));
        assert!(out_of_order((PostKernel, 5), (PostKernel, 6)));
        assert!(out_of_order((Early, 9), (PreKernel1, 1)));
    }
}
