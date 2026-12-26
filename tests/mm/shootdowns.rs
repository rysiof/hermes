//! Which changes to `hermes::mm`'s window the other CPUs are told of, and how many times. QEMU's TLBs keep nothing that's
//! wrong, so what a CPU that isn't told would do can't be seen here: this counts the asking.
#![no_std]
#![no_main]

use hermes::mm::{self, MapFlags, MmError};

include!("shootdowns_common.rs");

#[repr(align(4096))]
struct Pages(core::cell::UnsafeCell<[u32; 4 * 1024]>);
// SAFETY: only this file's tests touch it, one at a time.
unsafe impl Sync for Pages {}
static TARGET: Pages = Pages(core::cell::UnsafeCell::new([0; 4 * 1024]));

hermes::ktest! {
    fn a_new_mapping_is_told_once_where_a_tlb_may_remember_there_was_none() {
        let (memory, asked) = asked_during(|| mm::map_anon(4 * PAGE, MapFlags::RW).unwrap());
        assert_eq!(asked, FOR_A_NEW_MAPPING);
        // SAFETY: nothing uses it.
        unsafe { mm::unmap(memory, 4 * PAGE) }.unwrap();
        let phys = TARGET.0.get() as usize;
        let (window, asked) = asked_during(|| mm::map_phys(phys, 4 * PAGE, MapFlags::RW).unwrap());
        assert_eq!(asked, FOR_A_NEW_MAPPING);
        // And one taken away is told everywhere, once for all of it.
        // SAFETY: nothing uses it.
        let ((), asked) = asked_during(|| unsafe { mm::unmap(window, 4 * PAGE) }.unwrap());
        assert_eq!(asked, 1);
    }

    fn a_mapping_that_runs_out_of_tables_half_way_is_taken_back_everywhere() {
        let phys = TARGET.0.get() as usize;
        // It would take 60 tables of the 48 there are. Nothing's read or written through it.
        let (result, asked) = asked_during(|| mm::map_phys(phys, 120 << 20, MapFlags::RW));
        assert_eq!(result, Err(MmError::NoTables));
        assert_eq!(asked, 1, "what was mapped before the tables ran out");
        // It gave everything back: the same again, and then something that fits.
        let (result, asked) = asked_during(|| mm::map_phys(phys, 120 << 20, MapFlags::RW));
        assert_eq!((result, asked), (Err(MmError::NoTables), 1));
        let window = mm::map_phys(phys, 4 * PAGE, MapFlags::RW).unwrap();
        // SAFETY: mapped, and only this test's.
        unsafe {
            window.cast::<u32>().add(3000).write_volatile(0x7a81e5);
            assert_eq!((phys as *const u32).add(3000).read_volatile(), 0x7a81e5);
            mm::unmap(window, 4 * PAGE).unwrap();
        }
    }
}

hermes::ktest_main!("mm_shootdowns");
