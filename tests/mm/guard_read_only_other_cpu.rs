//! A change of protection takes effect on every CPU by the time it returns, whatever their TLBs had: a
//! thread on another, in the middle of writing there, faults at its next write. See §7.80 of the design.
#![no_std]
#![no_main]

include!("guard_other_cpu_common.rs");

use hermes::mm::{self, MapFlags};

hermes::ktest! {
    fn breaks_the_rule() {
        let memory = mm::map_anon(4096, MapFlags::RW.union(MapFlags::LOCK)).unwrap();
        start_writing(memory);
        // SAFETY: not at all, deliberately: the other CPU is writing it. It faults and the image ends.
        unsafe { mm::protect(memory, 4096, MapFlags::READ) }.unwrap();
        must_have_stopped();
    }
}

hermes::ktest_main!("guard");
