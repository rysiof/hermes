//! `CONFIG_LOG_MAX_LEVEL`: calls above it are gone. `image_checks.py` looks for their text in the
//! image, and here their arguments have to go unevaluated.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use hermes::log;
use hermes::log::memory;

hermes::log_module!(level_test, Debug);

static EVALUATED: AtomicU32 = AtomicU32::new(0);

fn count() -> u32 {
    EVALUATED.fetch_add(1, SeqCst)
}

hermes::ktest! {
    fn calls_above_the_maximum_do_nothing() {
        hermes::log_error!("KEPT-ERROR-MARKER {}", count());
        hermes::log_warn!("KEPT-WARN-MARKER {}", count());
        hermes::log_info!("COMPILED-OUT-INFO-MARKER {}", count());
        hermes::log_debug!("COMPILED-OUT-DEBUG-MARKER {}", count());
        assert_eq!(EVALUATED.load(SeqCst), 2);
        hermes::log::flush();
        let mut buffer = [0; log::MAX_RECORD];
        let mut messages = 0;
        while memory::read(&mut buffer).is_some() {
            messages += 1;
        }
        assert_eq!(messages, 2);
    }

    fn a_module_can_not_be_raised_past_the_maximum() {
        // It was declared Debug, so it's the calls that are missing and not the module's level.
        assert_eq!(log::set_level("level_test", log::Threshold::Debug), Some(log::Threshold::Debug));
        let before = EVALUATED.load(SeqCst);
        hermes::log_debug!("COMPILED-OUT-DEBUG-MARKER-2 {}", count());
        assert_eq!(EVALUATED.load(SeqCst), before);
    }
}

hermes::ktest_main!("compile_level");
