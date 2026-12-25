//! What's been taken away is gone from every CPU's TLB, not only from that of the CPU that took it: a
//! thread on another, in the middle of writing there, faults at its next write. See §7.80 of the design.
#![no_std]
#![no_main]

include!("guard_other_cpu_common.rs");

use hermes::mm::{self, MapFlags};

hermes::ktest! {
    fn breaks_the_rule() {
        // Something else next door keeps the table in use, so it's the page's own entry that has to go.
        let _neighbour = mm::map_anon(4096, MapFlags::RW.union(MapFlags::LOCK)).unwrap();
        let memory = mm::map_anon(4096, MapFlags::RW.union(MapFlags::LOCK)).unwrap();
        start_writing(memory);
        // SAFETY: not at all, deliberately: the other CPU is using it. It faults and the image ends.
        unsafe { mm::unmap(memory, 4096) }.unwrap();
        must_have_stopped();
    }
}

hermes::ktest_main!("guard");
