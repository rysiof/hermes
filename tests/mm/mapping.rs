//! `hermes::mm`: mappings by pages, away from the identity map.
#![no_std]
#![no_main]

use hermes::mm::{self, MapFlags, MmError};

const PAGE: usize = 4096;

fn fill(memory: *mut u8, size: usize, seed: u32) {
    for at in (0..size).step_by(4) {
        // SAFETY: mapped, and writable, per the test.
        unsafe { memory.add(at).cast::<u32>().write_volatile(seed ^ at as u32) };
    }
}

fn check(memory: *const u8, size: usize, seed: u32) {
    for at in (0..size).step_by(4) {
        // SAFETY: mapped, per the test.
        assert_eq!(
            unsafe { memory.add(at).cast::<u32>().read_volatile() },
            seed ^ at as u32
        );
    }
}

hermes::ktest! {
    fn a_mapping_is_zeroed_and_keeps_what_is_written() {
        let before = mm::free_frames();
        let memory = mm::map_anon(4 * PAGE, MapFlags::RW).unwrap();
        // Well away from anything identity mapped: the kernel's own data is somewhere else.
        let local = 0u8;
        assert_ne!((memory as usize) >> 20, (&raw const local as usize) >> 20);
        for at in 0..4 * PAGE {
            // SAFETY: just mapped.
            assert_eq!(unsafe { memory.add(at).read_volatile() }, 0);
        }
        fill(memory, 4 * PAGE, 0x1234_5678);
        check(memory, 4 * PAGE, 0x1234_5678);
        // SAFETY: nothing uses it from here on.
        unsafe { mm::unmap(memory, 4 * PAGE) }.unwrap();
        assert_eq!(mm::free_frames(), before);
    }

    fn what_comes_back_is_zeroed_again() {
        let memory = mm::map_anon(PAGE, MapFlags::RW).unwrap();
        fill(memory, PAGE, 0xffff_ffff);
        // SAFETY: nothing uses it from here on.
        unsafe { mm::unmap(memory, PAGE) }.unwrap();
        for _ in 0..8 {
            let memory = mm::map_anon(PAGE, MapFlags::RW).unwrap();
            // SAFETY: just mapped.
            assert_eq!(unsafe { memory.cast::<u32>().read_volatile() }, 0);
            // SAFETY: nothing uses it from here on.
            unsafe { mm::unmap(memory, PAGE) }.unwrap();
        }
    }

    fn mappings_never_overlap_and_have_a_gap_between() {
        let a = mm::map_anon(PAGE, MapFlags::RW).unwrap();
        let b = mm::map_anon(PAGE, MapFlags::RW).unwrap();
        let c = mm::map_anon(2 * PAGE, MapFlags::RW).unwrap();
        // Each one's guard pages at least, and neither is another's.
        assert!((a as usize).abs_diff(b as usize) >= 2 * PAGE);
        assert!((b as usize).abs_diff(c as usize) >= 2 * PAGE);
        fill(a, PAGE, 1);
        fill(b, PAGE, 2);
        fill(c, 2 * PAGE, 3);
        check(a, PAGE, 1);
        check(b, PAGE, 2);
        check(c, 2 * PAGE, 3);
        // SAFETY: nothing uses them from here on.
        unsafe {
            mm::unmap(a, PAGE).unwrap();
            mm::unmap(b, PAGE).unwrap();
            mm::unmap(c, 2 * PAGE).unwrap();
        }
    }

    fn a_physical_mapping_is_another_way_to_the_same_memory() {
        #[repr(align(4096))]
        struct Page(core::cell::UnsafeCell<[u32; 1024]>);
        // SAFETY: only this test touches it.
        unsafe impl Sync for Page {}
        static TARGET: Page = Page(core::cell::UnsafeCell::new([0; 1024]));
        let phys = TARGET.0.get() as usize;
        // SAFETY: it's only this test's, and only ever read and written by volatile.
        let window = mm::map_phys(phys, PAGE, MapFlags::RW).unwrap();
        assert_ne!(window as usize, phys);
        unsafe {
            (phys as *mut u32).add(7).write_volatile(0xabcd);
            assert_eq!(window.cast::<u32>().add(7).read_volatile(), 0xabcd);
            window.cast::<u32>().add(8).write_volatile(0x1234);
            assert_eq!((phys as *mut u32).add(8).read_volatile(), 0x1234);
        }
        let before = mm::free_frames();
        // SAFETY: nothing uses it from here on.
        unsafe { mm::unmap(window, PAGE) }.unwrap();
        // It has no frames of its own to go anywhere.
        assert_eq!(mm::free_frames(), before);
        // SAFETY: only this test touches it.
        unsafe { assert_eq!((phys as *mut u32).add(8).read_volatile(), 0x1234) };
    }

    fn what_kind_of_memory_a_page_is_can_change_and_it_stays_where_it_was() {
        // Which on Arm is the one change of an entry that has to go by way of none at all. Nothing here has a
        // cache for the two kinds to disagree in.
        let memory = mm::map_anon(2 * PAGE, MapFlags::RW).unwrap();
        fill(memory, 2 * PAGE, 0x0ddc_0ffe);
        for round in 0..8 {
            for kind in [MapFlags::DEVICE, MapFlags::RW] {
                // SAFETY: only this test's, and as good to it either way.
                unsafe { mm::protect(memory, 2 * PAGE, kind) }.unwrap();
                check(memory, 2 * PAGE, 0x0ddc_0ffe + round);
                if kind == MapFlags::RW {
                    fill(memory, 2 * PAGE, 0x0ddc_0ffe + round + 1);
                }
            }
        }
        // SAFETY: nothing uses it from here on.
        unsafe { mm::unmap(memory, 2 * PAGE) }.unwrap();
    }

    fn bad_requests_are_refused() {
        assert_eq!(mm::map_anon(0, MapFlags::RW), Err(MmError::Misaligned));
        assert_eq!(mm::map_anon(100, MapFlags::RW), Err(MmError::Misaligned));
        assert_eq!(mm::map_anon(PAGE, MapFlags::RW.union(MapFlags::X)), Err(MmError::BadFlags));
        assert_eq!(mm::map_anon(PAGE, MapFlags::RW.union(MapFlags::USER)), Err(MmError::BadFlags));
        assert_eq!(mm::map_anon(PAGE, MapFlags::DEVICE), Err(MmError::BadFlags));
        assert_eq!(mm::map_phys(100, PAGE, MapFlags::RW), Err(MmError::Misaligned));
        let memory = mm::map_anon(2 * PAGE, MapFlags::RW).unwrap();
        // SAFETY: none of these should do anything, for being refused.
        unsafe {
            assert_eq!(mm::unmap(memory, PAGE), Err(MmError::NotMapped));
            assert_eq!(mm::unmap(memory.add(PAGE), PAGE), Err(MmError::NotMapped));
            assert_eq!(mm::unmap(core::ptr::null_mut(), PAGE), Err(MmError::NotMapped));
            assert_eq!(mm::protect(memory.add(PAGE), 2 * PAGE, MapFlags::READ), Err(MmError::NotMapped));
            mm::unmap(memory, 2 * PAGE).unwrap();
            assert_eq!(mm::unmap(memory, 2 * PAGE), Err(MmError::NotMapped));
        }
    }

    fn running_out_of_frames_is_an_error_and_leaves_nothing_behind() {
        let free = mm::free_frames();
        assert_eq!(
            mm::map_anon((free + 1) * PAGE, MapFlags::RW.union(MapFlags::LOCK)).err(),
            Some(if cfg!(CONFIG_DEMAND_PAGING) { MmError::Pinned } else { MmError::NoFrames }),
        );
        assert_eq!(mm::free_frames(), free);
        let memory = mm::map_anon(PAGE, MapFlags::RW).unwrap();
        // SAFETY: nothing uses it from here on.
        unsafe { mm::unmap(memory, PAGE) }.unwrap();
    }

    fn code_can_be_written_and_then_run() {
        // A function that returns a number, for each of these CPUs.
        #[cfg(target_arch = "aarch64")]
        const CODE: &[u8] = &[0x40, 0x05, 0x80, 0x52, 0xc0, 0x03, 0x5f, 0xd6]; // mov w0, #42; ret
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        const CODE: &[u8] = &[0xb8, 42, 0, 0, 0, 0xc3]; // mov eax, 42; ret
        #[cfg(target_arch = "arm")]
        const CODE: &[u8] = &[0x2a, 0x00, 0xa0, 0xe3, 0x1e, 0xff, 0x2f, 0xe1]; // mov r0, #42; bx lr
        #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
        const CODE: &[u8] = &[0x13, 0x05, 0xa0, 0x02, 0x67, 0x80, 0x00, 0x00]; // li a0, 42; ret
        #[cfg(target_arch = "xtensa")]
        const CODE: &[u8] = &[0x22, 0xa0, 0x2a, 0x80, 0x00, 0x00]; // movi a2, 42; ret
        let memory = mm::map_anon(PAGE, MapFlags::RW).unwrap();
        // SAFETY: just mapped, for this.
        unsafe { core::ptr::copy_nonoverlapping(CODE.as_ptr(), memory, CODE.len()) };
        // SAFETY: what's there is code, and only read while it's run.
        unsafe { mm::protect(memory, PAGE, MapFlags::X) }.unwrap();
        // SAFETY: as above.
        let run: extern "C" fn() -> u32 = unsafe { core::mem::transmute(memory) };
        assert_eq!(run(), 42);
        // SAFETY: nothing uses it from here on.
        unsafe { mm::unmap(memory, PAGE) }.unwrap();
    }

    fn many_mappings_at_random_stay_themselves() {
        struct Live {
            memory: *mut u8,
            size: usize,
            seed: u32,
        }
        let frames = mm::free_frames();
        let mut live: [Option<Live>; 16] = [const { None }; 16];
        let mut state = 0x9e37_79b9u32;
        let mut rand = move |n: u32| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state % n
        };
        for round in 0..1500 {
            let slot = rand(16) as usize;
            match live[slot].take() {
                Some(mapping) => {
                    check(mapping.memory, mapping.size, mapping.seed);
                    // SAFETY: nothing uses it from here on.
                    unsafe { mm::unmap(mapping.memory, mapping.size) }.unwrap();
                }
                None => {
                    let size = (1 + rand(8) as usize) * PAGE;
                    let memory = mm::map_anon(size, MapFlags::RW).unwrap();
                    // SAFETY: just mapped.
                    assert_eq!(unsafe { memory.cast::<u32>().read_volatile() }, 0, "round {round}");
                    let seed = rand(u32::MAX);
                    fill(memory, size, seed);
                    live[slot] = Some(Live { memory, size, seed });
                }
            }
        }
        for mapping in live.iter().flatten() {
            check(mapping.memory, mapping.size, mapping.seed);
            // SAFETY: nothing uses it from here on.
            unsafe { mm::unmap(mapping.memory, mapping.size) }.unwrap();
        }
        assert_eq!(mm::free_frames(), frames);
    }
}

hermes::ktest_main!("mapping");
