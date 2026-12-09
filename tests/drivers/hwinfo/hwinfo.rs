//! A machine's identity, compared with what the emulator's command line or its source says it is.
#![no_std]
#![no_main]

use hermes::hwinfo;

#[cfg(any(CONFIG_HWINFO_FW_CFG_MMIO, CONFIG_HWINFO_FW_CFG_IOPORT))]
const EXPECTED: &[u8] = &[
    0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
];
// QEMU's `scc-id` for this machine, and a Cortex-M3's CPUID.
#[cfg(CONFIG_HWINFO_MPS2)]
const EXPECTED: &[u8] = &[0x41, 0x04, 0x38, 0x50, 0x41, 0x0f, 0xc2, 0x31];
// QEMU's FICR, from its `nrf51_nvm.c`: DEVICEID[1], 0x12345678, then DEVICEID[0], 3, each big-endian, as Zephyr
// orders them. (QEMU's table has the constant that looks meant for DEVICEID[0] in DEVICEID[1], a word on.)
#[cfg(CONFIG_HWINFO_NRF)]
const EXPECTED: &[u8] = &[0x12, 0x34, 0x56, 0x78, 0x00, 0x00, 0x00, 0x03];
// "HRMS", from its devicetree.
#[cfg(CONFIG_HWINFO_SIM)]
const EXPECTED: &[u8] = b"HRMS";

hermes::ktest! {
    fn it_is_registered_by_the_device_model() {
        let device = hermes::device::get("hwinfo0").unwrap();
        assert!(device.is_ready());
        assert!(device.api::<&'static dyn hwinfo::HwInfo>().is_some());
    }

    fn the_id_is_the_one_the_machine_was_given() {
        let mut id = [0; 32];
        let length = hwinfo::device_id(&mut id).unwrap();
        assert_eq!(&id[..length], EXPECTED);
    }

    fn a_short_buffer_gets_what_fits() {
        let mut id = [0xaa; 3];
        assert_eq!(hwinfo::device_id(&mut id), Ok(3));
        assert_eq!(&id, &EXPECTED[..3]);
        assert_eq!(hwinfo::device_id(&mut []), Ok(0));
    }

    fn it_says_the_same_each_time() {
        let (mut first, mut second) = ([0; 32], [0; 32]);
        hwinfo::device_id(&mut first).unwrap();
        hwinfo::device_id(&mut second).unwrap();
        assert_eq!(first, second);
    }
}

hermes::ktest_main!("hwinfo");
