//! That each instruction of `hermes::cache` runs at the level it's meant to, on each board, that what a
//! CPU says about its caches is what's read back, and that the bits that turn them on go on and off.
//!
//! QEMU doesn't model a cache's contents: none of these instructions does anything on it, on any board.
//! So nothing here can show that one works, and a test of data being coherent would pass with them all
//! taken out. That's what the test bed on the simulator is for, and the model in kcore.
#![no_std]
#![no_main]

use hermes::cache::{self, DmaAligned, DmaDirection, Geometry, SharedCacheLine};
use hermes_arch::Cpu;
use hermes_arch_api::cache::{Cache, LineOp};

const SIZE: usize = 4096;
#[repr(align(4096))]
struct Page(#[allow(dead_code)] [u8; SIZE]);
static mut BUFFER: Page = Page([0; SIZE]);

fn buffer() -> *mut u8 {
    (&raw mut BUFFER).cast()
}

fn fill() {
    for i in 0..SIZE {
        // SAFETY: tests run one at a time, and this is in the buffer.
        unsafe { buffer().add(i).write_volatile(i as u8) };
    }
}

fn check() {
    for i in 0..SIZE {
        // SAFETY: as above.
        assert_eq!(unsafe { buffer().add(i).read_volatile() }, i as u8);
    }
}

#[allow(dead_code)] // Only Arm's tables say what a cache should be.
const fn g(line_size: usize, sets: usize, ways: usize) -> Geometry {
    Geometry { line_size, sets, ways }
}

include!("enable_bits.rs");

/// QEMU's M7 and M55 ignore CCR's enable bits, as they do what's behind them. So whether those show
/// anything depends on the core, and any other that has them is on, from boot.
const ENABLE_BITS_WORK: bool = !cfg!(any(CONFIG_CPU_CORTEX_M7, CONFIG_CPU_CORTEX_M55));

struct Expected {
    data_line: usize,
    instr_line: usize,
    granule: usize,
    levels: &'static [Geometry],
    instr: Option<Geometry>,
    has_enable_bit: bool,
}

/// What QEMU's CPUs report in CTR, CLIDR and CCSIDR, each worked out by hand from those registers' raw
/// values. They're only QEMU's: a real Cortex-A57's first level has 2 ways, not 4. So what this shows is
/// that the right register is read for each level, and taken apart correctly.
fn expected() -> Expected {
    #[cfg(target_arch = "aarch64")]
    {
        let midr: u64;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mrs {}, midr_el1", out(reg) midr) };
        let (levels, instr, line): (&[Geometry], _, _) = match midr >> 4 & 0xfff {
            // Cortex-A53
            0xd03 => (const { &[g(64, 128, 4), g(64, 1024, 16)] }, g(64, 512, 1), 64),
            // Cortex-A57
            0xd07 => (const { &[g(64, 128, 4), g(64, 2048, 16)] }, g(64, 256, 3), 64),
            // Cortex-A72
            0xd08 => (const { &[g(64, 128, 4), g(64, 1024, 16)] }, g(64, 256, 3), 64),
            // Cortex-A76
            0xd0b => (const { &[g(64, 256, 4), g(64, 1024, 8)] }, g(64, 256, 4), 64),
            // `-cpu max`, with QEMU's own values
            0x051 => (const { &[g(64, 128, 4), g(64, 2048, 16)] }, g(64, 256, 3), 64),
            part => panic!("no table for part {part:#x}"),
        };
        Expected {
            data_line: line,
            instr_line: line,
            granule: line,
            levels,
            instr: Some(instr),
            has_enable_bit: true,
        }
    }
    #[cfg(all(target_arch = "arm", any(CONFIG_CPU_AARCH32_CORTEX_A, CONFIG_CPU_AARCH32_CORTEX_R)))]
    {
        let midr: u32;
        // SAFETY: reads a register.
        unsafe { core::arch::asm!("mrc p15, 0, {}, c0, c0, 0", out(reg) midr) };
        match midr >> 4 & 0xfff {
            // Cortex-A7
            0xc07 => Expected {
                data_line: 64,
                instr_line: 32,
                granule: 64,
                levels: const { &[g(64, 256, 2), g(64, 2304, 16)] },
                instr: Some(g(64, 256, 2)),
                has_enable_bit: true,
            },
            // Cortex-A15
            0xc0f => Expected {
                data_line: 64,
                instr_line: 64,
                granule: 64,
                levels: const { &[g(64, 256, 2), g(64, 2304, 16)] },
                instr: Some(g(64, 256, 2)),
                has_enable_bit: true,
            },
            // Cortex-A9. It has no CWG, so that's from Kconfig.
            0xc09 => Expected {
                data_line: 32,
                instr_line: 32,
                granule: 64,
                levels: const { &[g(32, 128, 4)] },
                instr: Some(g(32, 128, 4)),
                has_enable_bit: true,
            },
            // Cortex-R52
            0xd13 => Expected {
                data_line: 64,
                instr_line: 64,
                granule: 64,
                levels: const { &[g(64, 128, 4)] },
                instr: Some(g(64, 256, 2)),
                has_enable_bit: true,
            },
            part => panic!("no table for part {part:#x}"),
        }
    }
    // As for what QEMU says on M: only CTR says anything, and these are all from that, and from the
    // CCSIDR of zero that it has, which comes out as one line of the shortest. Real ones say otherwise.
    #[cfg(CONFIG_CPU_CORTEX_M7)]
    {
        Expected {
            data_line: 4,
            instr_line: 4,
            granule: 32,
            levels: const { &[g(16, 1, 1)] },
            instr: Some(g(16, 1, 1)),
            has_enable_bit: true,
        }
    }
    #[cfg(CONFIG_CPU_CORTEX_M55)]
    {
        Expected {
            data_line: 32,
            instr_line: 32,
            granule: 32,
            levels: const { &[g(16, 1, 1)] },
            instr: Some(g(16, 1, 1)),
            has_enable_bit: true,
        }
    }
    #[cfg(any(
        all(target_arch = "arm", CONFIG_CPU_CORTEX_M, not(CONFIG_CPU_HAS_DCACHE)),
        CONFIG_NEW_ARCH_NO_CACHE
    ))]
    {
        Expected {
            data_line: 0,
            instr_line: 0,
            granule: 0,
            levels: &[],
            instr: None,
            has_enable_bit: false,
        }
    }
    // Nothing to ask about at all, on either: it's Kconfig's, and it just isn't known.
    #[cfg(any(target_arch = "riscv32", target_arch = "riscv64"))]
    {
        const LINE: usize = hermes_config::DCACHE_LINE_SIZE as usize;
        Expected {
            data_line: LINE,
            instr_line: 0,
            granule: LINE,
            levels: &[],
            instr: None,
            has_enable_bit: false,
        }
    }
    // QEMU's default CPU has neither leaf: that's in `x86_cpuid`.
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        Expected {
            data_line: 64,
            instr_line: 0,
            granule: 64,
            levels: &[],
            instr: None,
            has_enable_bit: true,
        }
    }
    // The model.
    #[cfg(all(target_arch = "x86_64", not(target_os = "none")))]
    {
        Expected {
            data_line: 64,
            instr_line: 64,
            granule: 64,
            levels: const { &[g(64, 16, 2)] },
            instr: Some(g(64, 16, 2)),
            has_enable_bit: true,
        }
    }
}

hermes::ktest! {
    fn what_the_cpu_says_is_what_is_read() {
        let e = expected();
        hermes::println!(
            "data line {} instr line {} granule {} data on {:?} instr on {:?}",
            cache::data_line_size(), cache::instr_line_size(), cache::data_granule(),
            cache::data_is_enabled(), cache::instr_is_enabled(),
        );
        let mut level = 0;
        while let Some(geometry) = cache::data_geometry(level) {
            hermes::println!("level {level}: {geometry:?}");
            level += 1;
        }
        hermes::println!("instructions: {:?}", cache::instr_geometry());
        assert_eq!(cache::data_line_size(), e.data_line);
        assert_eq!(cache::instr_line_size(), e.instr_line);
        assert_eq!(cache::data_granule(), e.granule);
        for (level, geometry) in e.levels.iter().enumerate() {
            assert_eq!(cache::data_geometry(level as u32), Some(*geometry));
        }
        assert_eq!(cache::data_geometry(e.levels.len() as u32), None);
        assert_eq!(cache::instr_geometry(), e.instr);
    }

    fn compile_time_line_is_enough_for_what_hardware_says() {
        assert!(cache::data_granule() <= hermes_config::DCACHE_LINE_SIZE as usize);
        assert!(cache::data_line_size() <= hermes_config::DCACHE_LINE_SIZE as usize);
        assert_eq!(align_of::<DmaAligned<u8>>(), (hermes_config::DCACHE_LINE_SIZE as usize).max(1));
        let aligned = DmaAligned::new([0u8; 3]);
        assert!(size_of_val(&aligned) >= 3 && size_of_val(&aligned) % align_of::<DmaAligned<u8>>() == 0);
        assert!(cache::dma_range_is_exclusive((&raw const aligned).cast(), size_of_val(&aligned)));
    }

    fn data_turns_off_and_back_on() {
        cache::data_disable();
        let off = data_enable_bit();
        cache::data_enable();
        let on = data_enable_bit();
        assert_eq!(cache::data_is_enabled(), on);
        if ENABLE_BITS_WORK && expected().has_enable_bit {
            assert_eq!((off, on), (Some(false), Some(true)));
        } else {
            assert_eq!(off, on);
        }
    }

    fn data_enable_is_harmless_when_on() {
        fill();
        cache::data_enable();
        check();
    }

    fn instructions_turn_off_and_back_on() {
        cache::instr_disable();
        let off = instr_enable_bit();
        cache::instr_enable();
        let on = instr_enable_bit();
        assert_eq!(cache::instr_is_enabled(), on);
        // x86 has just the one bit, which isn't for this to change.
        if ENABLE_BITS_WORK && expected().has_enable_bit && !cfg!(all(target_arch = "x86_64", target_os = "none")) {
            assert_eq!((off, on), (Some(false), Some(true)));
        } else {
            assert_eq!(off, on);
        }
    }

    fn data_off_is_a_state_it_can_work_in() {
        fill();
        cache::data_disable();
        check();
        fill();
        cache::data_invalidate_all();
        check();
        cache::data_enable();
        check();
    }

    fn all_of_data_runs() {
        fill();
        cache::data_flush_all();
        check();
        cache::data_invalidate_all();
        check();
        cache::data_flush_and_invalidate_all();
        check();
    }

    fn all_of_instructions_runs() {
        cache::instr_flush_all();
        cache::instr_invalidate_all();
        cache::instr_flush_and_invalidate_all();
    }

    fn ranges_of_data_run_wherever_they_start_and_end() {
        fill();
        let line = cache::data_line_size().max(1);
        for (start, size) in [
            (0, SIZE),
            (1, SIZE - 2),
            (line - 1, 2),
            (line / 2, line),
            (line, line),
            (3, 1),
            (SIZE - 1, 1),
            (7, 0),
        ] {
            // SAFETY: as above, though nothing's dirty: it was all flushed.
            let at = unsafe { buffer().add(start) };
            cache::data_flush_range(at, size);
            cache::data_flush_and_invalidate_range(at, size);
            cache::data_flush_range(buffer(), SIZE);
            // SAFETY: the test's own, and just flushed.
            unsafe { cache::data_invalidate_range(at, size) };
            check();
        }
    }

    fn ranges_of_instructions_run() {
        let code = ranges_of_instructions_run as *const () as *const u8;
        cache::instr_flush_range(code, 64);
        cache::instr_invalidate_range(code, 64);
        cache::instr_flush_and_invalidate_range(code, 64);
        cache::sync_icache(code, 64);
        // Nothing to do, is something to do as well.
        cache::instr_invalidate_range(code, 0);
        cache::sync_icache(code, 0);
    }

    fn the_ports_own_operations_all_run_at_this_level() {
        fill();
        let address = buffer() as usize;
        Cpu::data_begin();
        for op in [LineOp::Clean, LineOp::CleanInvalidate] {
            Cpu::data_line(op, address);
            Cpu::data_set_way(op, 0);
        }
        // The test's own line, just cleaned. Invalidating by set and way could lose anyone's data,
        // though not on QEMU, so that goes only with the cache off, as on real hardware it would.
        Cpu::data_line(LineOp::Invalidate, address);
        Cpu::data_finish();
        let key = <Cpu as hermes_arch_api::Arch>::irq_lock();
        Cpu::data_disable();
        Cpu::data_set_way(LineOp::Invalidate, 0);
        Cpu::data_enable();
        <Cpu as hermes_arch_api::Arch>::irq_unlock(key);
        Cpu::instr_line(address);
        Cpu::instr_all();
        Cpu::instr_finish();
        check();
    }

    fn a_transfer_runs() {
        fill();
        let line = cache::dma_align().max(1);
        let directions = [DmaDirection::ToDevice, DmaDirection::FromDevice, DmaDirection::Bidirectional];
        for direction in directions {
            assert_eq!(cache::dma_sync_for_device(buffer(), line * 2, direction), Ok(()));
            // SAFETY: the test's own, and it's not been written since.
            assert_eq!(unsafe { cache::dma_sync_for_cpu(buffer(), line * 2, direction) }, Ok(()));
        }
        check();
    }

    fn a_buffer_sharing_a_line_with_something_else_is_refused_if_a_device_writes_it() {
        if !cache::dma_needs_maintenance() {
            assert!(cache::dma_range_is_exclusive(buffer().wrapping_add(1), 3));
            assert_eq!(cache::dma_sync_for_device(buffer().wrapping_add(1), 3, DmaDirection::FromDevice), Ok(()));
            return;
        }
        let shared = buffer().wrapping_add(1);
        let line = cache::dma_align();
        assert!(!cache::dma_range_is_exclusive(shared, line));
        assert!(cache::dma_range_is_exclusive(buffer(), line));
        assert!(!cache::dma_range_is_exclusive(buffer(), line + 1));
        for direction in [DmaDirection::FromDevice, DmaDirection::Bidirectional] {
            assert_eq!(cache::dma_sync_for_device(shared, line, direction), Err(SharedCacheLine));
            // SAFETY: refused, so does nothing.
            assert_eq!(unsafe { cache::dma_sync_for_cpu(shared, line, direction) }, Err(SharedCacheLine));
        }
        assert_eq!(cache::dma_sync_for_device(shared, line, DmaDirection::ToDevice), Ok(()));
    }

    fn whether_dma_is_coherent_is_up_to_the_board() {
        assert_eq!(cache::dma_is_coherent(), cfg!(CONFIG_DMA_COHERENT));
        assert_eq!(cache::dma_needs_maintenance(), !cfg!(CONFIG_DMA_COHERENT) && cache::data_line_size() != 0);
    }
}

hermes::ktest_main!("cache");
