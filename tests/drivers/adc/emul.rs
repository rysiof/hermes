//! What's above an ADC and a DAC, on every board, with emulators wired to each other by this test. It says
//! nothing about hardware.
#![no_std]
#![no_main]

use hermes::adc::{self, ChannelConfig, Gain, Reference, Sequence};
use hermes::dac::{self, DacError};
use hermes_drivers::adc::emul::adc_emul0::ADC;
use hermes_drivers::dac::emul::dac_emul0::DAC;

hermes::ktest! {
    fn a_voltage_on_an_input_reads_as_it_should_at_each_gain() {
        let device = adc::get("adc_emul0").unwrap();
        assert_eq!(device.reference_mv(), 3300);
        device.channel_setup(&ChannelConfig { channel: 0, gain: Gain::ONE, reference: Reference::Internal }).unwrap();
        device.channel_setup(&ChannelConfig { channel: 2, gain: Gain::ONE_HALF, reference: Reference::Vdd }).unwrap();
        device.channel_setup(&ChannelConfig { channel: 3, gain: Gain::TWO, reference: Reference::Internal }).unwrap();
        ADC.set_input(0, 1650).unwrap();
        ADC.set_input(2, 2500).unwrap();
        ADC.set_input(3, 825).unwrap();
        let mut out = [0; 3];
        device.read(&mut Sequence { channels: 1 | 1 << 2 | 1 << 3, resolution: 12, oversampling: 0, buffer: &mut out }).unwrap();
        assert_eq!(out, [2048, 1024, 2048]);
        assert_eq!(adc::raw_to_millivolts(out[0].into(), 3300, Gain::ONE, 12), 1650);
        assert_eq!(adc::raw_to_millivolts(out[1].into(), 5000, Gain::ONE_HALF, 12), 2500);
        assert!(ADC.reads() >= 1);
    }

    fn a_dac_remembers_and_refuses() {
        let device = dac::get("dac_emul0").unwrap();
        assert_eq!(device.write_value(0, 1), Err(DacError::NotSetUp));
        device.channel_setup(0, 8).unwrap();
        assert_eq!(device.write_value(0, 256), Err(DacError::OutOfRange));
        device.write_value(0, 200).unwrap();
        assert_eq!(DAC.output(0), Some(200));
    }

    fn a_dac_wired_to_an_adc_reads_back_through_both() {
        // By this test, as a wire would: a code becomes millivolts, and those an input.
        let device = dac::get("dac_emul0").unwrap();
        device.channel_setup(1, 12).unwrap();
        device.write_value(1, 2048).unwrap();
        let millivolts = DAC.output(1).unwrap() * 3300 / 4096;
        let converter = adc::get("adc_emul0").unwrap();
        converter.channel_setup(&ChannelConfig { channel: 1, gain: Gain::ONE, reference: Reference::Internal }).unwrap();
        ADC.set_input(1, millivolts).unwrap();
        let mut out = [0];
        converter.read(&mut Sequence { channels: 1 << 1, resolution: 12, oversampling: 0, buffer: &mut out }).unwrap();
        assert_eq!(out[0], 2048);
    }
}

hermes::ktest_main!("adc_emul");
