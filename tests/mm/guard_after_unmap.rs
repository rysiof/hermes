//! What's been taken away is gone, TLB and all.
#![no_std]
#![no_main]

use hermes::mm::{self, MapFlags};

hermes::ktest! {
    fn breaks_the_rule() {
        let memory = mm::map_anon(4096, MapFlags::RW.union(MapFlags::LOCK)).unwrap();
        // SAFETY: just mapped, and so now it's in the TLB.
        unsafe { memory.write_volatile(1) };
        // SAFETY: not used after this, or that's the idea.
        unsafe { mm::unmap(memory, 4096) }.unwrap();
        // SAFETY: not at all, deliberately. It faults and the image ends.
        unsafe { memory.write_volatile(2) };
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("guard");
