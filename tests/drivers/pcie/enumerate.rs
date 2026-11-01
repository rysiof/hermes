//! The hierarchy under QEMU's real root ports and bridges: `hermes,enumerate` numbers the buses and places
//! regions with no help, and then what's behind them has to answer at where it was put. An `edu`'s
//! registers can't be faked by anything in the way: the first says what it is, and the second gives
//! back the inverse of what's written.
#![no_std]
#![no_main]

use hermes::pcie::{self, BarKind, Bdf};

const EDU: (u16, u16) = (0x1234, 0x11e8);
const VIRTIO_RNG: (u16, u16) = (0x1af4, 0x1044);
const KVASER: (u16, u16) = (0x10e8, 0x8406);
const ROOT_PORT: (u16, u16) = (0x1b36, 0x000c);

const EDU_IDENTITY: usize = 0x00;
const EDU_LIVENESS: usize = 0x04;
/// Version 1.0, in its own format.
const EDU_IDENTITY_VALUE: u32 = 0x0100_00ed;

fn edu_answers_at(address: u64) {
    let registers = address as usize;
    // SAFETY: a region of a device on the machine, placed in what the devicetree says is mapped.
    let identity = unsafe { ((registers + EDU_IDENTITY) as *const u32).read_volatile() };
    assert_eq!(identity, EDU_IDENTITY_VALUE);
    for value in [0x1234_5678u32, 0] {
        // SAFETY: as above.
        unsafe { ((registers + EDU_LIVENESS) as *mut u32).write_volatile(value) };
        // SAFETY: as above.
        let back = unsafe { ((registers + EDU_LIVENESS) as *const u32).read_volatile() };
        assert_eq!(back, !value);
    }
}

fn nth_edu(nth: usize) -> Bdf {
    pcie::find(EDU.0, EDU.1, nth).expect("it's on the machine").bdf
}

hermes::ktest! {
    fn the_walk_found_no_problems() {
        let walked = pcie::walked().expect("the overlay asks for it");
        assert_eq!(walked.problem, None);
        // The two root ports and the bridge behind the second, and the one the second one has its own bus from.
        assert_eq!(walked.bridges, 3);
        assert_eq!(walked.last_bus, 3);
    }

    fn a_function_on_bus_0_answers_where_it_was_put() {
        let bdf = nth_edu(0);
        assert_eq!(bdf, Bdf::new(0, 5, 0));
        let bar = pcie::bar(bdf, 0).unwrap().unwrap();
        assert_eq!(bar.size, 1 << 20);
        assert!(matches!(bar.kind, BarKind::Memory32 { .. }));
        edu_answers_at(bar.address);
    }

    fn only_with_function_0_saying_so_are_others_seen() {
        // Function 3 of a slot whose function 0 says it's multifunction.
        assert_eq!(nth_edu(1), Bdf::new(0, 5, 3));
        edu_answers_at(pcie::bar(nth_edu(1), 0).unwrap().unwrap().address);
    }

    fn behind_a_root_port_a_function_answers_through_its_window() {
        let bdf = nth_edu(2);
        assert_eq!(bdf.bus, 1, "the first root port's");
        edu_answers_at(pcie::bar(bdf, 0).unwrap().unwrap().address);
    }

    fn two_bridges_down_a_function_answers_through_both() {
        let bdf = nth_edu(3);
        assert_eq!(bdf.bus, 3);
        edu_answers_at(pcie::bar(bdf, 0).unwrap().unwrap().address);
    }

    fn every_function_has_its_own_address() {
        let addresses: [u64; 4] = core::array::from_fn(|nth| pcie::bar(nth_edu(nth), 0).unwrap().unwrap().address);
        for (index, one) in addresses.iter().enumerate() {
            assert_eq!(one % (1 << 20), 0, "each aligned to its size");
            for other in &addresses[index + 1..] {
                assert_ne!(one, other);
            }
        }
        // And writing one isn't seen by another.
        let registers = addresses[0] as usize + EDU_LIVENESS;
        // SAFETY: a region of a device on the machine, placed in what's mapped.
        unsafe { (registers as *mut u32).write_volatile(0x55) };
        let other = addresses[2] as usize + EDU_LIVENESS;
        // SAFETY: as above.
        unsafe { (other as *mut u32).write_volatile(0xaa) };
        // SAFETY: as above.
        assert_eq!(unsafe { (registers as *const u32).read_volatile() }, !0x55);
    }

    fn a_region_of_64_bits_is_placed_and_says_so() {
        let bdf = pcie::find(VIRTIO_RNG.0, VIRTIO_RNG.1, 0).expect("it's on the machine").bdf;
        // Its notifications and configuration are in the fifth, as QEMU has it.
        let bar = pcie::bar(bdf, 4).unwrap().unwrap();
        assert!(matches!(bar.kind, BarKind::Memory64 { prefetchable: true }));
        assert!(bar.size >= 0x4000 && bar.size.is_power_of_two());
        assert_ne!(bar.address, 0);
        assert_eq!(bar.address % bar.size, 0);
    }

    fn a_capability_that_is_there_is_found_and_one_that_is_not_is_not() {
        const CAPABILITY_MSI: u8 = 0x05;
        const CAPABILITY_VENDOR: u8 = 0x09;
        const CAPABILITY_PCI_EXPRESS: u8 = 0x10;
        assert!(pcie::capability(nth_edu(0), CAPABILITY_MSI).is_some());
        assert!(pcie::capability(nth_edu(0), CAPABILITY_VENDOR).is_none());
        let port = pcie::find(ROOT_PORT.0, ROOT_PORT.1, 0).unwrap().bdf;
        assert!(pcie::capability(port, CAPABILITY_PCI_EXPRESS).is_some());
    }

    fn io_regions_go_in_io_space_where_their_bar_says() {
        let bdf = pcie::find(KVASER.0, KVASER.1, 0).expect("it's on the machine").bdf;
        let bar = pcie::bar(bdf, 2).unwrap().unwrap();
        assert_eq!(bar.kind, BarKind::Io);
        assert_eq!(bar.size, 8);
        assert!((0x1000..0x10000).contains(&bar.address));
        // The card's little register that says what version it is, in the high half.
        use hermes_kcore::regs::Regs;
        let version = pcie::IoRegs(bar.address as u16).read(7);
        assert_eq!(version >> 4, 13);
    }

    fn every_function_found_is_a_function() {
        let mut seen = 0;
        pcie::for_each(|function| {
            assert_ne!(function.vendor, 0xffff);
            seen += 1;
        });
        assert!(seen >= 8, "{}", seen);
    }
}

hermes::ktest_main!("pcie_enumerate");
