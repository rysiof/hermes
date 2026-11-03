//! PWM capture and the quadrature decoder, on the emulated controllers, which are fed their inputs by the
//! test. That shows the class and what's above it, on every board, and nothing about hardware: QEMU has no
//! timer with an input to capture from.
#![no_std]
#![no_main]

use hermes::pwm::{
    self, Capture, CaptureConfig, CaptureError, CaptureKind, CaptureMode, CaptureWaitError, Polarity, PwmError,
};
use hermes::qdec;
use hermes::sensor::SensorValue;
use hermes::sync::MsgQueue;
use hermes::time::Timeout;
use hermes_drivers::pwm::emul::pwm_emul0::PWM;
use hermes_drivers::qdec::emul::qdec0::QDEC;
use hermes_kcore::rc::ppm;

static RESULTS: MsgQueue<(u8, Result<Capture, CaptureError>, usize), 16> = MsgQueue::new();

fn on_capture(channel: u8, result: Result<Capture, CaptureError>, user: usize) {
    RESULTS.put((channel, result, user), Timeout::NoWait).unwrap();
}

fn drain() -> usize {
    let mut count = 0;
    while RESULTS.get(Timeout::NoWait).is_ok() {
        count += 1;
    }
    count
}

/// The PPM decoder, fed by a continuous capture of periods.
static PPM: hermes::sync::Locked<Option<ppm::Decoder>> = hermes::sync::Locked::new(None);

fn on_ppm(_channel: u8, result: Result<Capture, CaptureError>, _user: usize) {
    let period = result.unwrap().period.unwrap();
    let mut decoder = PPM.lock(Timeout::Forever).unwrap();
    if let Some(frame) = decoder.as_mut().unwrap().push(period) {
        RESULTS
            .put(
                (
                    frame.len() as u8,
                    Ok(Capture {
                        period: frame.get(0).map(u32::from),
                        pulse: frame.get(7).map(u32::from),
                    }),
                    99,
                ),
                Timeout::NoWait,
            )
            .unwrap();
    }
}

hermes::ktest! {
    fn a_capture_measures_what_an_output_puts_out() {
        let device = pwm::get("pwm_emul0").unwrap();
        drain();
        device.set_cycles(0, 2000, 500, Polarity::Normal).unwrap();
        device
            .configure_capture(1, CaptureConfig::new(CaptureKind::Both, CaptureMode::Continuous), on_capture, 5)
            .unwrap();
        device.enable_capture(1).unwrap();
        assert_eq!(
            device.configure_capture(1, CaptureConfig::new(CaptureKind::Period, CaptureMode::Single), on_capture, 5),
            Err(PwmError::Busy)
        );
        PWM.play(0, 1, 1_000, 4);
        for _ in 0..3 {
            let (channel, result, user) = RESULTS.get(Timeout::NoWait).unwrap();
            assert_eq!((channel, user), (1, 5));
            assert_eq!(result, Ok(Capture { period: Some(2000), pulse: Some(500) }));
        }
        assert_eq!(drain(), 0);
        device.disable_capture(1).unwrap();
        PWM.play(0, 1, 100_000, 4);
        assert_eq!(drain(), 0);
    }

    fn single_says_once_and_inverted_measures_the_low_part() {
        let device = pwm::get("pwm_emul0").unwrap();
        drain();
        device.set_cycles(0, 1000, 300, Polarity::Normal).unwrap();
        device
            .configure_capture(2, CaptureConfig::new(CaptureKind::Pulse, CaptureMode::Single).inverted(), on_capture, 0)
            .unwrap();
        device.enable_capture(2).unwrap();
        PWM.play(0, 2, 0, 5);
        let (_, result, _) = RESULTS.get(Timeout::NoWait).unwrap();
        assert_eq!(result, Ok(Capture { period: None, pulse: Some(700) }));
        assert_eq!(drain(), 0);
    }

    fn too_long_a_gap_is_an_overflow() {
        let device = pwm::get("pwm_emul0").unwrap();
        drain();
        device
            .configure_capture(3, CaptureConfig::new(CaptureKind::Period, CaptureMode::Continuous), on_capture, 0)
            .unwrap();
        device.enable_capture(3).unwrap();
        PWM.feed_edges(3, [(0, true), (1 << 33, true), ((1 << 33) + 40, true)]);
        assert_eq!(RESULTS.get(Timeout::NoWait).unwrap().1, Err(CaptureError::Overflow));
        assert_eq!(RESULTS.get(Timeout::NoWait).unwrap().1, Ok(Capture { period: Some(40), pulse: None }));
        device.disable_capture(3).unwrap();
    }

    fn waiting_for_one_capture_gets_it_or_times_out() {
        let device = pwm::get("pwm_emul0").unwrap();
        // Nothing comes, so it times out, and the capture's left off.
        assert_eq!(
            pwm::capture_cycles(device, 1, CaptureKind::Period, Polarity::Normal, Timeout::from_millis(20)),
            Err(CaptureWaitError::TimedOut)
        );
        assert_eq!(
            pwm::capture_cycles(device, 9, CaptureKind::Period, Polarity::Normal, Timeout::from_millis(20)),
            Err(CaptureWaitError::Pwm(PwmError::InvalidChannel))
        );
        device.set_cycles(0, 5000, 1250, Polarity::Normal).unwrap();
        waiting_with_a_feeder(device);
    }

    fn ppm_comes_from_a_capture_of_periods() {
        let device = pwm::get("pwm_emul0").unwrap();
        drain();
        *PPM.lock(Timeout::Forever).unwrap() = Some(ppm::Decoder::new(ppm::Limits::DEFAULT));
        device
            .configure_capture(1, CaptureConfig::new(CaptureKind::Period, CaptureMode::Continuous), on_ppm, 0)
            .unwrap();
        device.enable_capture(1).unwrap();
        // Eight channels in a 22.5 ms frame, a pulse of 300 us at the start of each, at 1 MHz.
        let channels = [1500, 1000, 2000, 1200, 1800, 1100, 1900, 1234];
        let mut intervals = [0u32; 9];
        let count = ppm::encode(&channels, 22_500, &mut intervals).unwrap();
        let mut time = 0u64;
        for _ in 0..10 {
            for interval in &intervals[..count] {
                PWM.feed_edges(1, [(time, true), (time + 300, false)]);
                time += u64::from(*interval);
            }
        }
        device.disable_capture(1).unwrap();
        // Nine frames have ended, the first three settle the count, and one was half seen.
        let mut frames = 0;
        while let Ok((length, result, user)) = RESULTS.get(Timeout::NoWait) {
            assert_eq!((length, user), (8, 99));
            assert_eq!(result, Ok(Capture { period: Some(1500), pulse: Some(1234) }));
            frames += 1;
        }
        assert_eq!(frames, 9 - 3);
    }

    fn the_decoder_counts_turns_and_finds_the_index() {
        let encoder = qdec::get("qdec0").unwrap();
        QDEC.lines(false, false, 0);
        encoder.fetch().unwrap();
        // A quarter of a revolution in 10 ms is 1500 rpm.
        QDEC.turn(0, 256, 0, 10_000);
        let sample = encoder.fetch().unwrap();
        assert_eq!(sample.count, 256);
        assert_eq!(sample.rotation, SensorValue::whole(90));
        assert_eq!(sample.rpm, SensorValue::whole(1500));
        assert!(!sample.indexed);
        QDEC.index();
        QDEC.turn(256, -128, 10_000, 20_000);
        let sample = encoder.fetch().unwrap();
        assert_eq!(sample.count, 128);
        assert_eq!(sample.rotation, SensorValue::whole(315));
        assert_eq!(sample.rpm, SensorValue::whole(-750));
        assert!(sample.indexed);
        // Both lines at once can't be counted.
        QDEC.lines(true, true, 20_000);
        assert_eq!(encoder.fetch().unwrap().errors, 1);
        assert!(qdec::get("nothing").is_none());
    }
}

#[cfg(CONFIG_MULTITHREADING)]
fn feeder() {
    // Long enough for the waiter to be waiting, which it doesn't have to be: a capture that comes first
    // is kept for it.
    hermes::thread::sleep(10);
    PWM.play(0, 1, 0, 3);
}

#[cfg(CONFIG_MULTITHREADING)]
hermes::thread!(FEEDER, stack = 4096, priority = 5, feeder);

/// Another thread feeds the edges while this one waits for them.
#[cfg(CONFIG_MULTITHREADING)]
fn waiting_with_a_feeder(device: hermes_drivers::pwm::PwmRef) {
    FEEDER.start();
    let capture = pwm::capture_cycles(
        device,
        1,
        CaptureKind::Both,
        Polarity::Normal,
        Timeout::from_millis(5_000),
    )
    .unwrap();
    assert_eq!(
        capture,
        Capture {
            period: Some(5000),
            pulse: Some(1250)
        }
    );
    FEEDER.join();
}

#[cfg(not(CONFIG_MULTITHREADING))]
fn waiting_with_a_feeder(_device: hermes_drivers::pwm::PwmRef) {}

hermes::ktest_main!("capture");
