//! Parts that QEMU doesn't have, on every board, against models written by the same hand as their
//! drivers, and on a bus in software. It says that they're consistent, through the device model and
//! the real bit-banging, and **nothing about real parts**: these are *model*.
#![no_std]
#![no_main]

use hermes::sensor::{self, Attribute, Channel, SensorError, SensorValue};
use hermes_drivers::i2c::sim_sensors::sim_sensors::BUS;

const MS2: i64 = 9807;

fn found(label: &str) -> hermes_drivers::sensor::SensorRef {
    sensor::get(label).expect("it should have started")
}

hermes::ktest! {
    fn a_bme280_gives_its_datasheets_example() {
        let part = found("bme280");
        part.fetch().unwrap();
        assert_eq!(part.get(Channel::AmbientTemp), Ok(SensorValue::micro(25_080_000)));
        assert_eq!(part.get(Channel::Pressure).unwrap().as_milli(), 100_653);
        assert_eq!(part.get(Channel::Humidity), Ok(SensorValue::micro(54_997_070)));
    }

    fn a_lis3dh_gives_its_axes() {
        let part = found("lis3dh");
        BUS.with_parts(|parts| parts.lis3dh.model.set_counts([1000, -500, 1])).unwrap();
        part.fetch().unwrap();
        assert_eq!(part.get(Channel::AccelX), Ok(SensorValue::micro(1000 * MS2)));
        assert_eq!(part.get(Channel::AccelY), Ok(SensorValue::micro(-500 * MS2)));
        assert_eq!(part.get(Channel::AccelZ), Ok(SensorValue::micro(MS2)));
        part.set_attribute(Channel::AccelX, Attribute::FullScale, SensorValue::whole(30)).unwrap();
        BUS.with_parts(|parts| parts.lis3dh.model.set_counts([1, 0, 0])).unwrap();
        part.fetch().unwrap();
        assert_eq!(part.get(Channel::AccelX), Ok(SensorValue::micro(2 * MS2)));
    }

    fn an_sht3x_gives_what_its_formulas_say_and_checks_its_words() {
        let part = found("sht3x");
        BUS.with_parts(|parts| parts.sht3x.set_raw(65535, 32768)).unwrap();
        part.fetch().unwrap();
        assert_eq!(part.get(Channel::AmbientTemp), Ok(SensorValue::whole(130)));
        assert_eq!(part.get(Channel::Humidity).unwrap().as_milli(), 50_000);
        BUS.with_parts(|parts| parts.sht3x.corrupt = true).unwrap();
        assert_eq!(part.fetch(), Err(SensorError::Device));
        BUS.with_parts(|parts| parts.sht3x.corrupt = false).unwrap();
    }

    fn an_ina219_gives_all_four_from_one_conversion() {
        let part = found("ina219");
        BUS.with_parts(|parts| parts.ina219.model.set_counts(1000, 3000)).unwrap();
        part.fetch().unwrap();
        assert_eq!(part.get(Channel::Voltage), Ok(SensorValue::whole(12)));
        assert_eq!(part.get(Channel::ShuntVoltage), Ok(SensorValue::micro(10_000)));
        assert_eq!(part.get(Channel::Current), Ok(SensorValue::micro(100_000)));
        assert_eq!(part.get(Channel::Power), Ok(SensorValue::micro(1_200_000)));
    }

    fn a_gauge_says_its_battery_in_each_property_s_own_units() {
        use hermes::fuel_gauge::{self, GaugeProperty};
        BUS.with_parts(|parts| parts.gauge.example()).unwrap();
        let gauge = fuel_gauge::get("gauge0").unwrap();
        assert_eq!(gauge.get(GaugeProperty::Voltage), Ok(3_700_000));
        assert_eq!(gauge.get(GaugeProperty::Current), Ok(-250_000));
        assert_eq!(gauge.get(GaugeProperty::RelativeStateOfCharge), Ok(50));
        assert_eq!(gauge.get(GaugeProperty::Temperature), Ok(24_950));
        assert_eq!(gauge.get(GaugeProperty::CycleCount), Ok(42));
    }

    fn a_charger_is_told_on_the_wires_and_says_it_back() {
        use hermes::charger;
        BUS.with_parts(|parts| parts.charger.example()).unwrap();
        let device = charger::get("charger0").unwrap();
        device.set_charge_current(2_000_000).unwrap();
        device.set_charge_voltage(4_200_000).unwrap();
        assert_eq!(device.charge_current(), Ok(2_000_000));
        assert_eq!(device.charge_voltage(), Ok(4_200_000));
        assert_eq!(device.is_online(), Ok(true));
        assert_eq!(BUS.with_parts(|parts| parts.charger.get(0x14)), Ok(2000));
        // And they've nothing to do with the gauge's.
        BUS.with_parts(|parts| parts.gauge.set(0x14, 1)).unwrap();
        assert_eq!(device.charge_current(), Ok(2_000_000));
    }

    fn all_of_that_kept_to_the_rules_of_the_bus() {
        assert_eq!(BUS.violations(), Ok(0));
    }
}

hermes::ktest_main!("sensor_emulated");
