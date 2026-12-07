//! What devices depend on, from the devicetree (`DEVICE_DEPS`), and taking one down and up again
//! (`DEVICE_DEINIT_SUPPORT`). The overlay is `app.overlay`'s: `dev-b` names `dev-a` as its peer, `dev-c`
//! names `dev-b`, and `dev-early` names `dev-c`, which here starts later than it.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::device::{self, DeinitError, Device, DeviceStatus};
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

static INITS: AtomicU32 = AtomicU32::new(0);
static DEINITS: AtomicU32 = AtomicU32::new(0);

fn init(_device: &'static Device) -> Result<(), i32> {
    INITS.fetch_add(1, SeqCst);
    Ok(())
}

fn deinit(_device: &'static Device) -> Result<(), i32> {
    DEINITS.fetch_add(1, SeqCst);
    Ok(())
}

fn refuse(_device: &'static Device) -> Result<(), i32> {
    Err(-16)
}

hermes::device_define!(
    DEV_A,
    node = hermes_dt::labels::dev_a,
    level = PreKernel1,
    init = init,
    deinit = deinit
);
hermes::device_define!(
    DEV_B,
    node = hermes_dt::labels::dev_b,
    level = PreKernel1,
    init = init,
    deinit = deinit
);
hermes::device_define!(
    DEV_C,
    node = hermes_dt::labels::dev_c,
    level = PostKernel,
    init = init,
    deinit = deinit
);
// Depends on DEV_C, but starts before it.
hermes::device_define!(
    DEV_EARLY,
    node = hermes_dt::labels::dev_early,
    level = Early,
    init = init,
    deinit = deinit
);
hermes::device_define!(
    DEV_BARE,
    node = hermes_dt::labels::dev_bare,
    level = PostKernel,
    deinit = refuse
);
hermes::device_define!(DEV_POST, node = hermes_dt::labels::dev_post, level = PostKernel);

fn paths(devices: impl Iterator<Item = &'static Device>) -> [&'static str; 4] {
    let mut out = [""; 4];
    for (slot, device) in out.iter_mut().zip(devices) {
        *slot = device.path();
    }
    out
}

hermes::ktest! {
    fn each_device_knows_what_it_requires_and_supports() {
        assert_eq!(paths(device::required(&DEV_B)), ["/dev-a", "", "", ""]);
        assert_eq!(paths(device::supported(&DEV_B)), ["/dev-c", "", "", ""]);
        assert_eq!(paths(device::required(&DEV_A)), [""; 4]);
        assert_eq!(paths(device::supported(&DEV_C)), ["/dev-early", "", "", ""]);
        // Nodes with no driver aren't devices to be found.
        assert_eq!(paths(device::required(&DEV_BARE)), [""; 4]);
    }

    fn a_device_that_starts_before_what_it_requires_is_found() {
        let mut found = device::order_violations();
        let (dependent, required) = found.next().expect("dev-early starts before dev-c");
        assert_eq!((dependent.path(), required.path()), ("/dev-early", "/dev-c"));
        assert!(found.next().is_none(), "only that one");
    }

    fn devices_go_down_after_what_depends_on_them_and_come_back_up() {
        let (inits, deinits) = (INITS.load(SeqCst), DEINITS.load(SeqCst));
        // Each is depended on by the next, which is ready.
        assert_eq!(device::deinit(&DEV_A), Err(DeinitError::InUse));
        assert_eq!(device::deinit(&DEV_B), Err(DeinitError::InUse));
        assert_eq!(device::deinit(&DEV_C), Err(DeinitError::InUse));
        assert!(DEV_A.is_ready() && DEV_B.is_ready() && DEV_C.is_ready());
        assert_eq!(DEINITS.load(SeqCst), deinits, "a deinit ran while something depended on it");
        // From the top down, each can go.
        for device in [&DEV_EARLY, &DEV_C, &DEV_B, &DEV_A] {
            assert_eq!(device::deinit(device), Ok(()));
            assert_eq!(device.status(), DeviceStatus::NotReady);
        }
        assert_eq!(DEINITS.load(SeqCst), deinits + 4);
        assert_eq!(device::deinit(&DEV_A), Err(DeinitError::NotInitialized));
        // And back up from the bottom.
        for device in [&DEV_A, &DEV_B, &DEV_C, &DEV_EARLY] {
            assert_eq!(device::init(device), Ok(()));
            assert!(device.is_ready());
        }
        assert_eq!(INITS.load(SeqCst), inits + 4);
        assert_eq!(device::init(&DEV_A), Err(-120), "already initialized");
    }

    fn a_deinit_can_refuse_and_one_can_be_missing() {
        assert_eq!(device::deinit(&DEV_BARE), Err(DeinitError::Failed(-16)));
        assert!(DEV_BARE.is_ready());
        assert_eq!(device::deinit(&DEV_POST), Err(DeinitError::NotSupported));
    }
}

hermes::ktest_main!("device_deps");
