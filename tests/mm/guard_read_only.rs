//! A change of protection takes effect right away, whatever the TLB had.
#![no_std]
#![no_main]

use hermes::mm::{self, MapFlags};

hermes::ktest! {
    fn breaks_the_rule() {
        let memory = mm::map_anon(4096, MapFlags::RW.union(MapFlags::LOCK)).unwrap();
        // SAFETY: just mapped, and so now it's in the TLB as writable.
        unsafe { memory.write_volatile(1) };
        // SAFETY: this test knows.
        unsafe { mm::protect(memory, 4096, MapFlags::READ) }.unwrap();
        // SAFETY: it's still readable.
        assert_eq!(unsafe { memory.read_volatile() }, 1);
        // SAFETY: not at all, deliberately. It faults and the image ends.
        unsafe { memory.write_volatile(2) };
        hermes::println!("still here, so nothing stopped it");
    }
}

hermes::ktest_main!("guard");
