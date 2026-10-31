//! A virtio random number device, on PCI.
#![no_std]
#![no_main]

const EXPECTED_CLAIMS: (u32, u32) = (0, 1);

include!("rng_common.rs");

mod pci_command {
    use hermes_drivers::storage::pci;

    const COMMAND: usize = 0x04;
    const MEMORY: u32 = 1 << 1;
    const BUS_MASTER: u32 = 1 << 2;
    const VIRTIO_VENDOR: u16 = 0x1af4;

    hermes::ktest! {
        // QEMU's virtio devices reach memory whether this is set or not, and a polling driver has
        // nothing else that would show it, so the register is all there is to look at. Real
        // hardware would just never answer.
        fn the_function_is_allowed_to_answer_and_to_reach_memory() {
            let mut seen = 0;
            for (_, device) in pci::devices().filter(|(_, device)| device.id().0 == VIRTIO_VENDOR) {
                let command = device.read32(COMMAND);
                assert_eq!(command & MEMORY, MEMORY);
                assert_eq!(command & BUS_MASTER, BUS_MASTER);
                seen += 1;
            }
            assert_eq!(seen, 1);
        }
    }
}
