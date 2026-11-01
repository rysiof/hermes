//! QEMU's models of real parts, on QEMU's model of a real I2C controller. What they read is set from
//! outside, through QOM, by the bench.
#![no_std]
#![no_main]

use hermes::sensor::{self, Attribute, Channel, SensorError, SensorValue};
use hermes_drivers::sensor::SensorRef;

fn temp0() -> SensorRef {
    sensor::get("temp0").expect("it should have started")
}

fn temp1() -> SensorRef {
    sensor::get("temp1").expect("it should have started")
}

fn magn0() -> SensorRef {
    sensor::get("magn0").expect("it should have started")
}

fn set(device: &str, property: &str, value: i64) {
    hermes::test::bench(
        "monitor",
        format_args!("qom-set /machine/peripheral/{} {} {}", device, property, value),
    );
}

fn tmp105_reads(millidegrees: i64) -> SensorValue {
    set("temp0", "temperature", millidegrees);
    temp0().fetch().unwrap();
    temp0().get(Channel::AmbientTemp).unwrap()
}

hermes::ktest! {
    fn a_tmp105_reads_what_it_is_told_it_is_at() {
        assert_eq!(tmp105_reads(25_000), SensorValue::whole(25));
        assert_eq!(tmp105_reads(0), SensorValue::whole(0));
        assert_eq!(tmp105_reads(-40_000), SensorValue::whole(-40));
        assert_eq!(tmp105_reads(100_500), SensorValue::micro(100_500_000));
    }

    fn a_sample_stays_until_the_next_fetch() {
        let first = tmp105_reads(10_000);
        set("temp0", "temperature", 20_000);
        assert_eq!(temp0().get(Channel::AmbientTemp), Ok(first));
        temp0().fetch().unwrap();
        assert_eq!(temp0().get(Channel::AmbientTemp), Ok(SensorValue::whole(20)));
    }

    fn resolution_really_goes_to_the_part() {
        // At 12 bits it says sixteenths, and at 9 only halves.
        assert_eq!(tmp105_reads(25_250), SensorValue::micro(25_250_000));
        temp0().set_attribute(Channel::AmbientTemp, Attribute::Resolution, SensorValue::whole(9)).unwrap();
        assert_eq!(temp0().get_attribute(Channel::AmbientTemp, Attribute::Resolution), Ok(SensorValue::whole(9)));
        assert_eq!(tmp105_reads(25_250), SensorValue::whole(25));
        assert_eq!(tmp105_reads(25_500), SensorValue::micro(25_500_000));
        temp0().set_attribute(Channel::AmbientTemp, Attribute::Resolution, SensorValue::whole(12)).unwrap();
        assert_eq!(tmp105_reads(25_250), SensorValue::micro(25_250_000));
        assert_eq!(
            temp0().set_attribute(Channel::AmbientTemp, Attribute::Resolution, SensorValue::whole(8)),
            Err(SensorError::InvalidValue)
        );
    }

    fn thresholds_go_to_the_part_and_come_back() {
        let channel = Channel::AmbientTemp;
        temp0().set_attribute(channel, Attribute::UpperThreshold, SensorValue::whole(60)).unwrap();
        temp0().set_attribute(channel, Attribute::LowerThreshold, SensorValue::micro(-5_500_000)).unwrap();
        assert_eq!(temp0().get_attribute(channel, Attribute::UpperThreshold), Ok(SensorValue::whole(60)));
        assert_eq!(temp0().get_attribute(channel, Attribute::LowerThreshold), Ok(SensorValue::micro(-5_500_000)));
    }

    fn what_a_part_does_not_measure_is_refused() {
        assert_eq!(temp0().get(Channel::Humidity), Err(SensorError::NotSupported));
        assert_eq!(
            temp0().set_attribute(Channel::Humidity, Attribute::Resolution, SensorValue::whole(9)),
            Err(SensorError::NotSupported)
        );
    }

    fn a_tmp421_tells_its_own_from_its_diode() {
        set("temp1", "temperature0", 30_000);
        set("temp1", "temperature1", 41_500);
        temp1().fetch().unwrap();
        // QEMU's rounds down to the step below, in what it keeps, whatever's asked for.
        assert_eq!(temp1().get(Channel::DieTemp), Ok(SensorValue::micro(29_937_500)));
        assert_eq!(temp1().get(Channel::RemoteTemp(0)), Ok(SensorValue::micro(41_437_500)));
        // The kind it says it is has only the one.
        assert_eq!(temp1().get(Channel::RemoteTemp(1)), Err(SensorError::NotSupported));
    }

    fn a_tmp421_in_its_wider_range_reads_below_zero() {
        set("temp1", "temperature0", -40_000);
        temp1().fetch().unwrap();
        assert_eq!(temp1().get(Channel::DieTemp), Ok(SensorValue::whole(-40)));
    }

    fn a_magnetometer_reads_each_axis_at_its_own_gain() {
        // In QEMU's units, where 100,000 is a gauss.
        set("magn0", "mag-x", 100_000);
        // Positive only: QEMU's takes a negative one as a huge unsigned number, and refuses it. Negative
        // counts are checked in `kcore`, against a little model of the part.
        set("magn0", "mag-y", 50_000);
        set("magn0", "mag-z", 25_000);
        magn0().fetch().unwrap();
        assert_eq!(magn0().get(Channel::MagnX), Ok(SensorValue::whole(1)));
        assert_eq!(magn0().get(Channel::MagnY), Ok(SensorValue::micro(500_000)));
        assert_eq!(magn0().get(Channel::MagnZ).unwrap().as_milli(), 250);
        // Its temperature isn't asked about: the part keeps it left justified, as the datasheet says, and
        // QEMU's right justified, so only `kcore`'s model checks it.
    }

    fn a_wider_range_changes_what_the_magnetometer_counts_are() {
        // Counts stay as they are in QEMU's, so that one's only right if it's been told after the gain's set.
        magn0().set_attribute(Channel::MagnX, Attribute::FullScale, SensorValue::whole(4)).unwrap();
        assert_eq!(magn0().get_attribute(Channel::MagnX, Attribute::FullScale), Ok(SensorValue::whole(4)));
        set("magn0", "mag-x", 300_000);
        magn0().fetch().unwrap();
        assert_eq!(magn0().get(Channel::MagnX), Ok(SensorValue::whole(3)));
    }
}

hermes::ktest_main!("sensor_qemu");
