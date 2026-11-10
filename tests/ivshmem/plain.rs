//! Two machines on one memory, by QEMU's `ivshmem-plain` and a `memory-backend-file` both map, with no doorbell:
//! this one and `tests/ivshmem:plain_peer` in another QEMU each write a pattern and check the other's.
#![no_std]
#![no_main]

include!("shared.rs");

fn ivshmem() -> &'static hermes::ivshmem::Ivshmem {
    hermes::ivshmem::get("ivshmem0").expect("no ivshmem")
}

hermes::ktest! {
    fn it_is_plain_with_a_mebibyte_where_the_devicetree_says() {
        let ivshmem = ivshmem();
        let (address, size) = ivshmem.mem();
        assert_eq!(size, 1 << 20);
        assert_eq!(address, hermes_dt::labels::ivshmem0::BAR_ADDRESS as usize);
        assert_eq!(ivshmem.vectors(), 0, "no doorbell");
        assert_eq!(ivshmem.id(), 0, "no ID without one");
        assert_eq!(ivshmem.int_peer(1, 0), Err(hermes::ivshmem::IvshmemError::NoDoorbell));
        assert_eq!(ivshmem.read32(size), None, "nothing past the end");
        assert_eq!(ivshmem.read32(2), None, "nothing but words");
    }

    fn what_the_other_machine_writes_is_read_here() {
        let ivshmem = ivshmem();
        assert!(wait_for(ivshmem, PEER_WROTE, DONE, 60_000), "the other machine never wrote");
        for i in 0..WORDS {
            assert_eq!(ivshmem.read32(PEER_PATTERN + 4 * i), Some(peer_word(i)), "its word {i}");
        }
    }

    fn what_this_machine_writes_is_read_there() {
        let ivshmem = ivshmem();
        for i in 0..WORDS {
            assert!(ivshmem.write32(TEST_PATTERN + 4 * i, test_word(i)));
        }
        ivshmem.write32(TEST_WROTE, DONE);
        assert!(wait_for(ivshmem, PEER_SAW, DONE, 60_000), "the other machine never saw it");
    }
}

hermes::ktest_main!("ivshmem_plain");
