//! `-cpu rv64,zicbom=false` and without `CONFIG_RISCV_ISA_EXT_ZICBOM`: any `cbo` is an illegal instruction, so
//! that this gets to the end is what shows the port has none left. All that's left is `fence.i`.
#![no_std]
#![no_main]

use hermes::cache;

static BUFFER: [u8; 256] = [0; 256];

hermes::ktest! {
    fn the_core_really_has_none() {
        assert_eq!(cache::data_line_size(), 0);
    }

    fn the_whole_api_runs_with_no_cbo() {
        cache::data_flush_all();
        cache::data_invalidate_all();
        cache::data_flush_and_invalidate_all();
        cache::data_flush_range(BUFFER.as_ptr(), BUFFER.len());
        cache::data_flush_and_invalidate_range(BUFFER.as_ptr(), BUFFER.len());
        assert!(!cache::dma_needs_maintenance());
        assert_eq!(cache::dma_sync_for_device(BUFFER.as_ptr(), 3, cache::DmaDirection::FromDevice), Ok(()));
    }

    fn fence_i_stays() {
        cache::instr_invalidate_all();
        cache::sync_icache(BUFFER.as_ptr(), BUFFER.len());
    }
}

hermes::ktest_main!("cache_no_zicbom");
