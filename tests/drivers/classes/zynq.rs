//! The FPGA reset lines on QEMU's model of the Zynq's system registers, which holds the lock in force.
#![no_std]
#![no_main]

use hermes::reset::{self, ResetError};

const FPGA_RST_CTRL: usize = 0xf800_0240;

fn lines() -> u32 {
    // SAFETY: a register of a device on this machine.
    unsafe { (FPGA_RST_CTRL as *const u32).read_volatile() }
}

fn write_lines(value: u32) {
    // SAFETY: as in `lines`.
    unsafe { (FPGA_RST_CTRL as *mut u32).write_volatile(value) };
}

hermes::ktest! {
    fn each_line_holds_alone_and_lets_go_alone() {
        let controller = reset::get("reset0").unwrap();
        let before = lines();
        controller.assert_line(2).unwrap();
        assert_eq!(controller.status(2), Ok(true));
        assert_eq!(lines(), before | 0b100);
        controller.assert_line(0).unwrap();
        controller.deassert_line(2).unwrap();
        assert_eq!(controller.status(2), Ok(false));
        assert_eq!(controller.status(0), Ok(true));
        controller.deassert_line(0).unwrap();
        assert_eq!(lines(), before & !0b101);
    }

    fn the_lock_is_back_on_afterwards() {
        reset::get("reset0").unwrap().toggle(1).unwrap();
        let before = lines();
        write_lines(before ^ 0b1000);
        assert_eq!(lines(), before, "it's locked, so nothing should have gone in");
    }

    fn a_line_it_has_not_got_is_refused() {
        assert_eq!(reset::get("reset0").unwrap().status(4), Err(ResetError::NoSuchLine));
    }
}

hermes::ktest_main!("classes_zynq");
