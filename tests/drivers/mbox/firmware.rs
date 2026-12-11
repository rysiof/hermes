//! QEMU's BCM2835 mailbox and its model of the firmware behind it, on `raspi3b`: what comes back has
//! gone through the mailbox to the property channel, into a buffer in memory, and back. Its numbers are
//! as QEMU's own source has them for this machine.
#![no_std]
#![no_main]

use hermes::clock_control::{self, ClockError, ClockStatus};
use hermes::mbox::{self, MboxError, property};
use hermes_drivers::mbox::bcm2835::MBOX;

const QEMU_FIRMWARE_REVISION: u32 = 346337;
/// Raspberry Pi 3B, rev 1.2, as QEMU's `raspi3b` says, with 1 GiB.
#[cfg(not(CONFIG_BOARD_RPI_ZERO_2W))]
const BOARD_REVISION: u32 = 0xa02082;
#[cfg(not(CONFIG_BOARD_RPI_ZERO_2W))]
const RAM: u32 = 0x4000_0000;
/// Raspberry Pi 3A+, rev 1.0, which `rpi_zero_2w` runs on, as QEMU's `raspi3ap` says, with 512 MiB.
#[cfg(CONFIG_BOARD_RPI_ZERO_2W)]
const BOARD_REVISION: u32 = 0x9020e0;
#[cfg(CONFIG_BOARD_RPI_ZERO_2W)]
const RAM: u32 = 0x2000_0000;

hermes::ktest! {
    fn it_is_found_and_says_what_it_can_do() {
        let device = mbox::get("mbox0").unwrap();
        assert_eq!(device.channels(), 16);
        assert_eq!(device.mtu(), 4);
    }

    fn the_firmware_says_what_it_is() {
        assert_eq!(MBOX.property(property::GET_FIRMWARE_REVISION, &[], 1).unwrap()[0], QEMU_FIRMWARE_REVISION);
        assert_eq!(MBOX.property(property::GET_BOARD_REVISION, &[], 1).unwrap()[0], BOARD_REVISION);
    }

    fn it_says_how_much_memory_the_arm_has() {
        // A base, and a size up to where the VideoCore's starts.
        let arm = MBOX.property(property::GET_ARM_MEMORY, &[], 2).unwrap();
        let videocore = MBOX.property(property::GET_VC_MEMORY, &[], 2).unwrap();
        assert_eq!(arm[0], 0);
        assert!(arm[1] > 0);
        assert_eq!(arm[1], videocore[0]);
        assert_eq!(videocore[0] + videocore[1], RAM);
    }

    fn a_tag_it_does_not_know_is_not_taken_for_an_answer() {
        assert_eq!(MBOX.property(0x0001_ffff, &[], 1), Err(MboxError::Device));
    }

    fn a_message_the_class_can_send_is_only_the_size_it_says_and_the_right_shape() {
        let device = mbox::get("mbox0").unwrap();
        assert_eq!(device.send(8, &[0; 5]), Err(MboxError::TooLong));
        assert_eq!(device.send(8, &[1, 0, 0, 0]), Err(MboxError::Malformed));
        assert_eq!(device.send(16, &[0; 4]), Err(MboxError::InvalidChannel));
    }

    fn nothing_is_waiting_when_nothing_was_asked() {
        let device = mbox::get("mbox0").unwrap();
        let mut out = [0; 4];
        assert_eq!(device.receive(8, &mut out), Ok(None));
    }

    fn the_clocks_are_the_firmwares_own() {
        let clocks = clock_control::get("firmware_clocks").unwrap();
        // QEMU's: 3 MHz for the UART, 50 for the eMMC, 350 for the core, and 700 for anything else.
        assert_eq!(clocks.rate(property::CLOCK_UART), Ok(3_000_000));
        assert_eq!(clocks.rate(property::CLOCK_CORE), Ok(350_000_000));
        assert_eq!(clocks.rate(property::CLOCK_EMMC), Ok(50_000_000));
        assert_eq!(clocks.rate(property::CLOCK_ARM), Ok(700_000_000));
        // And it's asked each time: its state comes from the firmware.
        clocks.on(property::CLOCK_UART).unwrap();
        assert_eq!(clocks.status(property::CLOCK_UART), ClockStatus::On);
        // Setting a rate isn't remembered by QEMU's, which answers with what it was asked for.
        assert_eq!(clocks.set_rate(property::CLOCK_ARM, 1_000_000), Ok(1_000_000));
    }

    fn a_crystal_has_a_rate_and_nothing_else() {
        let crystal = clock_control::get("xtal").unwrap();
        assert_eq!(crystal.rate(0), Ok(19_200_000));
        assert_eq!(crystal.off(0), Err(ClockError::NotSupported));
        assert_eq!(crystal.rate(1), Err(ClockError::NoSuchClock));
        assert_eq!(crystal.status(0), ClockStatus::On);
    }
}

hermes::ktest_main!("mbox_firmware");
