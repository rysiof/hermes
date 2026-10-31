//! With the class turned off, it says so rather than failing some other way.
#![no_std]
#![no_main]

use hermes::boot::BootReason;
use hermes::hwinfo::{self, HwInfoError, ResetCause};

hermes::ktest! {
    fn it_says_it_cant() {
        assert_eq!(hwinfo::device_id(&mut [0; 16]), Err(HwInfoError::NotSupported));
        assert!(hermes::device::get("hwinfo0").is_none());
    }

    fn the_reset_cause_doesnt_need_it() {
        assert_eq!(hermes::boot::reason(), BootReason::PowerOn);
        assert_eq!(hwinfo::reset_cause(), ResetCause::PowerOn);
    }
}

hermes::ktest_main!("hwinfo_not_configured");
