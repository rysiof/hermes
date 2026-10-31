//! On QEMU boards, an ID is what the command line said, and this one didn't say.
#![no_std]
#![no_main]

use hermes::hwinfo::{self, HwInfoError};

hermes::ktest! {
    fn nobody_said_who_this_machine_is() {
        assert_eq!(hwinfo::device_id(&mut [0; 16]), Err(HwInfoError::NotSet));
    }
}

hermes::ktest_main!("hwinfo_no_uuid");
