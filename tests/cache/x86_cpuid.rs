//! On a CPU that says more than QEMU's default does, by Intel's or AMD's leaf of CPUID, and that
//! has `clflushopt`, which then is what's used.
#![no_std]
#![no_main]

use hermes::cache::{self, Geometry};

hermes::ktest! {
    fn geometry_comes_from_cpuid() {
        let l1 = cache::data_geometry(0).expect("a first level");
        hermes::println!("{:?} {:?} {:?}", l1, cache::data_geometry(1), cache::instr_geometry());
        assert_eq!(l1.line_size, 64);
        assert_eq!(l1, Geometry { line_size: 64, ..l1 });
        assert_eq!(l1.size(), 32 * 1024);
        assert!(cache::data_geometry(1).is_some());
        assert_eq!(cache::instr_geometry().map(|g| g.line_size), Some(64));
    }

    fn clflushopt_is_what_runs() {
        assert!(hermes_arch::has_clflushopt());
        static BUFFER: [u8; 256] = [7; 256];
        cache::data_flush_range(BUFFER.as_ptr(), BUFFER.len());
        cache::data_flush_and_invalidate_range(BUFFER.as_ptr(), BUFFER.len());
        assert!(BUFFER.iter().all(|byte| *byte == 7));
    }
}

hermes::ktest_main!("cache_x86_cpuid");
