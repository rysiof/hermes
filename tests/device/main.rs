//! The device model: what starts when, in what order, and what happens if it fails.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};
use hermes::device::{self, Device, DeviceStatus, InitLevel};
use hermes_dt::labels;
use hermes_kcore::device::InitLevel::{Application, Early, PostKernel, PreKernel1, PreKernel2};

const LOG_SIZE: usize = 32;

/// What ran, in the order it ran. Written with the level it saw itself running in.
static LOG: [AtomicU32; LOG_SIZE] = [const { AtomicU32::new(0) }; LOG_SIZE];
static LOG_LEN: AtomicUsize = AtomicUsize::new(0);

const SYS_FIRST: u32 = 10_000;
const SYS_LAST: u32 = 10_001;
const SYS_APP: u32 = 10_002;

fn record(id: u32) {
    let level = device::current_level().expect("something ran outside the levels") as u32;
    LOG[LOG_LEN.fetch_add(1, SeqCst)].store(level << 24 | id, SeqCst);
}

fn logged() -> impl Iterator<Item = (u32, u32)> {
    LOG[..LOG_LEN.load(SeqCst)]
        .iter()
        .map(|entry| entry.load(SeqCst))
        .map(|entry| (entry >> 24, entry & 0xff_ffff))
}

fn log_position(id: u32) -> usize {
    logged().position(|(_, logged)| logged == id).expect("it never ran")
}

fn init(device: &'static Device) -> Result<(), i32> {
    assert_eq!(
        device.status(),
        DeviceStatus::NotReady,
        "started before its init finished"
    );
    assert_eq!(device.current_level_is_its_own(), true);
    record(device.identity.ordinal);
    Ok(())
}

/// Written in the order least likely to come out right by accident: last in the devicetree's order
/// first, and the levels muddled, as the linker keeps these in about the order they're written.
trait LevelCheck {
    fn current_level_is_its_own(&self) -> bool;
}

impl LevelCheck for Device {
    fn current_level_is_its_own(&self) -> bool {
        device::current_level() == Some(self.level)
    }
}

static HEAP_WORKED: AtomicBool = AtomicBool::new(false);
static TIMER_RAN: AtomicBool = AtomicBool::new(false);
static SLEPT: AtomicBool = AtomicBool::new(false);
static WORK_RAN: AtomicBool = AtomicBool::new(false);

fn init_needing_heap(device: &'static Device) -> Result<(), i32> {
    #[cfg(CONFIG_HEAP)]
    {
        let memory = hermes::mem::alloc(16, 8).map_err(|_| -1)?;
        // SAFETY: just allocated, and nothing else has it.
        unsafe { hermes::mem::free(memory) };
    }
    HEAP_WORKED.store(true, SeqCst);
    init(device)
}

fn init_needing_timer(device: &'static Device) -> Result<(), i32> {
    // Reading it mustn't fall over. It needn't move yet: some timers count by their interrupts.
    let _ = hermes::time::now();
    TIMER_RAN.store(true, SeqCst);
    init(device)
}

fn init_that_blocks(device: &'static Device) -> Result<(), i32> {
    hermes::time::sleep(2);
    SLEPT.store(true, SeqCst);
    init(device)
}

#[cfg(CONFIG_WORKQUEUE)]
fn run_work() {
    WORK_RAN.store(true, SeqCst);
}

#[cfg(CONFIG_WORKQUEUE)]
static WORK: hermes::workq::Work = hermes::workq::Work::new(run_work);

fn init_using_work(device: &'static Device) -> Result<(), i32> {
    #[cfg(CONFIG_WORKQUEUE)]
    {
        WORK.submit();
        #[cfg(not(CONFIG_MULTITHREADING))]
        hermes::workq::run_pending();
        while !WORK_RAN.load(SeqCst) {
            hermes::time::sleep(1);
        }
    }
    init(device)
}

fn failing_init(device: &'static Device) -> Result<(), i32> {
    record(device.identity.ordinal);
    Err(-5)
}

#[allow(dead_code)]
struct Api(u32);

static API: Api = Api(77);

hermes::device_define!(
    DEV_AFTER_FAILING,
    node = hermes_dt::labels::dev_after_failing,
    level = Application,
    init = init
);
hermes::device_define!(
    DEV_FAILING,
    node = hermes_dt::labels::dev_failing,
    level = Application,
    init = failing_init
);
hermes::device_define!(
    DEV_APP,
    node = hermes_dt::labels::dev_app,
    level = Application,
    init = init_using_work
);
hermes::device_define!(
    DEV_POST,
    node = hermes_dt::labels::dev_post,
    level = PostKernel,
    init = init_that_blocks
);
hermes::device_define!(
    DEV_PRE2,
    node = hermes_dt::labels::dev_pre2,
    level = PreKernel2,
    init = init_needing_timer
);
hermes::device_define!(
    DEV_PRE1,
    node = hermes_dt::labels::dev_pre1,
    level = PreKernel1,
    init = init_needing_heap
);
hermes::device_define!(
    DEV_FAILING_EARLY,
    node = hermes_dt::labels::dev_failing_early,
    level = Early,
    init = failing_init
);
hermes::device_define!(
    DEV_EARLY,
    node = hermes_dt::labels::dev_early,
    level = Early,
    init = init
);
hermes::device_define!(DEV_C, node = hermes_dt::labels::dev_c, level = PreKernel1, init = init);
hermes::device_define!(
    DEV_B,
    node = hermes_dt::labels::dev_b,
    level = PreKernel1,
    init = init,
    api = &API
);
hermes::device_define!(DEV_A, node = hermes_dt::labels::dev_a, level = PreKernel1, init = init);
// No init and no driver to speak of: it's ready as soon as its level runs.
hermes::device_define!(DEV_BARE, node = hermes_dt::labels::dev_bare, level = PostKernel);

fn sys_first() -> Result<(), i32> {
    record(SYS_FIRST);
    Ok(())
}

fn sys_last() -> Result<(), i32> {
    record(SYS_LAST);
    Ok(())
}

fn sys_app_failing() -> Result<(), i32> {
    record(SYS_APP);
    Err(-1)
}

hermes::sys_init!(sys_last, PreKernel1, u32::MAX);
hermes::sys_init!(sys_first, PreKernel1, 0);
hermes::sys_init!(sys_app_failing, Application, u32::MAX);

const fn ordinal(device: &Device) -> u32 {
    device.identity.ordinal
}

fn level_of(id: u32) -> u32 {
    logged().find(|&(_, logged)| logged == id).expect("it never ran").0
}

hermes::ktest! {
    fn the_devicetree_gives_the_ordinals_used_here() {
        assert_eq!(ordinal(&DEV_A), labels::dev_a::ORDINAL);
        assert!(labels::dev_a::ORDINAL < labels::dev_b::ORDINAL);
        assert!(labels::dev_b::ORDINAL < labels::dev_c::ORDINAL);
        assert!(labels::dev_c::ORDINAL < labels::dev_early::ORDINAL);
    }

    fn levels_run_in_order_whatever_the_ordinals() {
        let levels = [
            (ordinal(&DEV_EARLY), Early),
            (ordinal(&DEV_A), PreKernel1),
            (ordinal(&DEV_PRE2), PreKernel2),
            (ordinal(&DEV_POST), PostKernel),
            (ordinal(&DEV_APP), Application),
        ];
        let mut last = 0;
        for (id, level) in levels {
            assert_eq!(level_of(id), level as u32, "ran at the wrong level");
            let position = log_position(id);
            assert!(position >= last, "levels ran out of order");
            last = position;
        }
        // dev_early depends on dev_a, dev_b and dev_c, so has a higher ordinal, but an earlier level.
        assert!(ordinal(&DEV_EARLY) > ordinal(&DEV_A));
        assert!(log_position(ordinal(&DEV_EARLY)) < log_position(ordinal(&DEV_A)));
    }

    fn within_a_level_ordinal_order_decides() {
        let (a, b, c) = (ordinal(&DEV_A), ordinal(&DEV_B), ordinal(&DEV_C));
        assert!(log_position(a) < log_position(b));
        assert!(log_position(b) < log_position(c));
    }

    fn the_whole_order_is_sorted() {
        // Over the devices, as a sys_init's place is its own number rather than what's in the log.
        let mut previous = (0, 0);
        for entry in logged().filter(|entry| entry.1 < SYS_FIRST) {
            assert!(entry > previous, "{:?} ran after {:?}", entry, previous);
            previous = entry;
        }
        // Everything expected, with no repeats: eleven devices with an init, and three sys_inits.
        assert_eq!(logged().count(), 11 + 3);
    }

    fn sys_init_takes_its_place_by_number() {
        assert_eq!(level_of(SYS_FIRST), PreKernel1 as u32);
        assert!(log_position(SYS_FIRST) < log_position(ordinal(&DEV_A)));
        assert_eq!(level_of(SYS_LAST), PreKernel1 as u32);
        assert!(log_position(SYS_LAST) > log_position(ordinal(&DEV_C)));
        assert!(log_position(SYS_LAST) < log_position(ordinal(&DEV_PRE2)));
    }

    fn each_level_had_what_it_promises() {
        assert!(HEAP_WORKED.load(SeqCst), "pre-kernel 1 has the heap");
        assert!(TIMER_RAN.load(SeqCst), "pre-kernel 2 has the timer");
        assert!(SLEPT.load(SeqCst), "post-kernel can block");
        #[cfg(CONFIG_WORKQUEUE)]
        assert!(WORK_RAN.load(SeqCst), "application has work queues");
    }

    fn boot_is_over_by_main() {
        assert_eq!(device::current_level(), None);
    }

    fn a_failed_device_is_marked_and_says_how() {
        assert_eq!(DEV_FAILING.status(), DeviceStatus::Failed(-5));
        assert!(!DEV_FAILING.is_ready());
        assert_eq!(DEV_FAILING_EARLY.status(), DeviceStatus::Failed(-5));
        assert!(!DEV_FAILING_EARLY.is_ready());
    }

    fn a_failure_doesnt_stop_what_comes_after() {
        assert!(DEV_AFTER_FAILING.is_ready());
        assert!(log_position(ordinal(&DEV_FAILING)) < log_position(ordinal(&DEV_AFTER_FAILING)));
        // The whole of boot carried on after the one that failed in the first level.
        assert!(DEV_PRE1.is_ready());
        // A sys_init failing doesn't stop anything either, as this running shows.
        assert_eq!(log_position(SYS_APP) + 1, logged().count());
    }

    fn everything_else_is_ready() {
        for device in [&DEV_A, &DEV_B, &DEV_C, &DEV_EARLY, &DEV_PRE1, &DEV_PRE2, &DEV_POST, &DEV_APP, &DEV_BARE] {
            assert_eq!(device.status(), DeviceStatus::Ready, "{}", device.path());
        }
    }

    fn lookup_finds_by_label_and_path() {
        let found = device::get("dev_b").unwrap();
        assert!(core::ptr::eq(found, &DEV_B));
        assert!(core::ptr::eq(device::get("/dev-b").unwrap(), &DEV_B));
        assert_eq!(found.path(), "/dev-b");
    }

    fn lookup_doesnt_find_what_isnt_there() {
        assert!(device::get("nope").is_none());
        assert!(device::get("").is_none());
        // Disabled in the devicetree, and nothing registered for it.
        assert!(device::get("dev_disabled").is_none());
    }

    fn lookup_finds_a_failed_device_for_it_to_be_seen_as_failed() {
        assert!(!device::get("dev_failing").unwrap().is_ready());
    }

    fn api_comes_back_by_type() {
        let device = device::get("dev_b").unwrap();
        assert_eq!(device.api::<Api>().unwrap().0, 77);
        assert!(device.api::<u32>().is_none());
        assert!(device::get("dev_a").unwrap().api::<Api>().is_none());
    }

    fn the_console_is_a_device_too() {
        use hermes_drivers::serial::Uart;
        let name = hermes_dt::chosen::console::LABELS[0];
        let console = device::get(name).unwrap();
        assert!(console.is_ready());
        assert_eq!(console.identity.ordinal, hermes_dt::chosen::console::ORDINAL);
        let uart = console.api::<&(dyn Uart + Sync)>().unwrap();
        uart.putc(b'\n');
    }

    fn a_drivers_records_make_it_into_the_image() {
        // Nothing in this image refers to that driver: the devicetree node alone brings it in.
        let domain = device::get("dev_domain").unwrap();
        assert!(domain.is_ready());
        assert_eq!(domain.identity.ordinal, labels::dev_domain::ORDINAL);
    }

    fn every_device_is_there_once() {
        // The twelve here, the console and the domain, and whichever clocks and such the board has.
        let boards_own = |d: &&Device| {
            d.api::<&'static dyn hermes::rtc::Rtc>().is_some()
                || d.api::<&'static dyn hermes::counter::Counter>().is_some()
                || d.api::<&'static dyn hermes::watchdog::Watchdog>().is_some()
                || d.api::<&'static dyn hermes::hwinfo::HwInfo>().is_some()
        };
        assert_eq!(device::all().filter(|d| !boards_own(d)).count(), 14);
        assert!(device::all().all(|d| !d.path().is_empty()));
    }

    fn level_numbers_are_in_the_documented_order() {
        assert!(InitLevel::Early < InitLevel::PreKernel1);
        assert!(InitLevel::PreKernel1 < InitLevel::PreKernel2);
        assert!(InitLevel::PreKernel2 < InitLevel::PostKernel);
        assert!(InitLevel::PostKernel < InitLevel::Application);
    }
}

hermes::ktest_main!("device");
