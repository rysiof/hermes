//! The page after a mapping is never mapped, so running off its end faults.
#![no_std]
#![no_main]

use hermes::mm::{self, MapFlags};

hermes::ktest! {
    fn breaks_the_rule() {
        let memory = mm::map_anon(8192, MapFlags::RW.union(MapFlags::LOCK)).unwrap();
        // SAFETY: not at all, deliberately. It faults and the image ends.
        unsafe { memory.add(8192).write_volatile(1) };
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("guard");
