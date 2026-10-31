//! What was queued when a panic came along still gets out, and the harness checks that it does,
//! as nothing in the image can after that.
#![no_std]
#![no_main]

use hermes::{log_error, log_info, log_warn};

hermes::log_module!(panicky, Debug);

hermes::ktest! {
    fn queued_messages_survive_a_panic() {
        // This thread outranks the log thread and doesn't block, so none of these have been
        // written when the panic comes.
        log_info!("queued before the panic {}", 1u8);
        log_warn!("queued before the panic {}", 2u8);
        log_error!("queued before the panic {}", 3u8);
        assert_eq!(hermes::log::stats().written, 0);
        panic!("as planned");
    }
}

hermes::ktest_main!("panic_flush");
