//! QEMU's XADC on `xilinx-zynq-a9`, in its PS interface: a command FIFO and a data FIFO with the answer a
//! command behind. It doesn't convert anything: its registers hold what was last written. So this has
//! writes of its own to them, standing for a voltage arriving, and only the interface is QEMU's.
#![no_std]
#![no_main]

use hermes::adc::{self, AdcError, ChannelConfig, Gain, Reference, Sequence};
use hermes_drivers::adc::AdcRef;

const BASE: usize = 0xf800_7100;
const CMDFIFO: usize = 0x10;
const RDFIFO: usize = 0x14;
const CMD_WRITE: u32 = 2 << 26;

const TEMPERATURE: u8 = 0;
const VP_VN: u8 = 3;
const AUX_0: u8 = 16;
const AUX_15: u8 = 31;

/// Goes to the registers by the same way as anything would, and takes out the answer that leaves.
fn put(register: u8, native: u16) {
    // SAFETY: registers of a device on this machine.
    unsafe {
        ((BASE + CMDFIFO) as *mut u32).write_volatile(CMD_WRITE | u32::from(register) << 16 | u32::from(native));
        ((BASE + RDFIFO) as *const u32).read_volatile();
    }
}

fn adc() -> AdcRef {
    adc::get("adc0").expect("it should have started")
}

fn setup(channel: u8) {
    let config = ChannelConfig {
        channel,
        gain: Gain::ONE,
        reference: Reference::Internal,
    };
    adc().channel_setup(&config).unwrap();
}

fn read_one(channel: u8, resolution: u8) -> u16 {
    let mut out = [0];
    adc()
        .read(&mut Sequence {
            channels: 1 << channel,
            resolution,
            oversampling: 0,
            buffer: &mut out,
        })
        .unwrap();
    out[0]
}

hermes::ktest! {
    fn each_channel_reads_its_own_register_and_not_the_last_ones() {
        setup(TEMPERATURE);
        setup(VP_VN);
        put(TEMPERATURE, 0xa000);
        put(VP_VN, 0x5550);
        assert_eq!(read_one(TEMPERATURE, 12), 0xa00);
        assert_eq!(read_one(VP_VN, 12), 0x555);
        assert_eq!(read_one(TEMPERATURE, 12), 0xa00);
        put(VP_VN, 0x1230);
        assert_eq!(read_one(VP_VN, 12), 0x123);
    }

    fn a_sequence_comes_lowest_first_including_the_auxiliaries_above_the_gap() {
        setup(TEMPERATURE);
        setup(AUX_0);
        setup(AUX_15);
        put(TEMPERATURE, 0x1000);
        put(AUX_0, 0x2000);
        put(AUX_15, 0x3000);
        let mut out = [0; 3];
        adc().read(&mut Sequence {
            channels: 1 << TEMPERATURE | 1 << AUX_0 | 1 << AUX_15,
            resolution: 12,
            oversampling: 0,
            buffer: &mut out,
        }).unwrap();
        assert_eq!(out, [0x100, 0x200, 0x300]);
    }

    fn fewer_bits_are_its_top_ones() {
        setup(VP_VN);
        put(VP_VN, 0xabcd);
        assert_eq!(read_one(VP_VN, 12), 0xabc);
        assert_eq!(read_one(VP_VN, 8), 0xab);
    }

    fn what_a_voltage_means_comes_from_its_own_reference() {
        setup(VP_VN);
        put(VP_VN, 0x8000);
        let raw = read_one(VP_VN, 12);
        assert_eq!(adc().reference_mv(), 1250);
        assert_eq!(adc::raw_to_millivolts(raw.into(), adc().reference_mv(), Gain::ONE, 12), 625);
    }

    fn the_fifo_is_left_empty_and_so_many_reads_stay_in_step() {
        setup(VP_VN);
        // Its FIFO holds 15. If a read left anything in it, these would run out of step.
        for round in 0..100u16 {
            put(VP_VN, round << 4);
            assert_eq!(read_one(VP_VN, 12), round);
        }
    }

    fn it_refuses_what_it_cannot_do() {
        let config = |channel, gain, reference| ChannelConfig { channel, gain, reference };
        assert_eq!(adc().channel_setup(&config(7, Gain::ONE, Reference::Internal)), Err(AdcError::InvalidChannel));
        assert_eq!(adc().channel_setup(&config(0, Gain::TWO, Reference::Internal)), Err(AdcError::NotSupported));
        assert_eq!(adc().channel_setup(&config(0, Gain::ONE, Reference::Vdd)), Err(AdcError::NotSupported));
        let mut out = [0; 1];
        let mut sequence = Sequence { channels: 1 << 8, resolution: 12, oversampling: 0, buffer: &mut out };
        assert_eq!(adc().read(&mut sequence), Err(AdcError::InvalidChannel));
    }
}

hermes::ktest_main!("adc_xadc");
