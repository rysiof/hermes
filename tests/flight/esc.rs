//! ESC outputs. OneShot125 on the emulated PWM controller, read back from what it was told, and DShot's
//! frames and DMA buffers worked out on each CPU, read back by a model of the line. No ESC is on the other end
//! of anything here.
#![no_std]
#![no_main]

use hermes::esc::dshot::{self, BitTiming, Command, Frame, Response, Speed};
use hermes::esc::{AnalogEsc, EscError, FULL, Protocol, Timing};
use hermes::pwm::{self, Polarity};
use hermes_drivers::pwm::emul::EmulChannel;
use hermes_drivers::pwm::emul::pwm_emul0::PWM;

hermes::ktest! {
    fn oneshot125_pulses_go_from_125_to_250_us() {
        let motors = AnalogEsc::new(pwm::get("pwm_emul0").unwrap(), [0, 1, 2, 3], Timing::new(Protocol::OneShot125, 2000).unwrap());
        motors.stop().unwrap();
        // The controller counts at 1 MHz, so a cycle is a microsecond.
        for channel in 0..4 {
            assert_eq!(PWM.channel(channel), Some(EmulChannel { period: 500, pulse: 125, polarity: Polarity::Normal }));
        }
        motors.set_all(&[0, 250, 500, FULL]).unwrap();
        let pulses: [u32; 4] = core::array::from_fn(|channel| PWM.channel(channel as u8).unwrap().pulse);
        assert_eq!(pulses, [125, 156, 187, 250]);
        // One bad throttle changes none of them.
        assert!(motors.set_all(&[100, 100, 100, FULL + 1]).is_err());
        assert_eq!(PWM.channel(0).unwrap().pulse, 125);
        assert_eq!(motors.set(4, 0), Err(EscError::Motor));
        motors.off().unwrap();
        assert_eq!(PWM.level_at(2, 0), Some(false));
    }

    fn dshot_buffers_read_back_as_their_frames() {
        let timing = BitTiming::new(48_000_000, Speed::DShot600).unwrap();
        let frames = [
            Frame::throttle(0, false, true).unwrap(),
            Frame::throttle(1000, true, true).unwrap(),
            Frame::command(Command::MotorStop, true).unwrap(),
            Frame::new(1046, false, false).unwrap(),
        ];
        assert_eq!(frames[3].bits(), 0x82c6);
        let mut burst = [0u16; dshot::BUFFER_LEN * 4];
        dshot::burst_buffer(&frames, &timing, &mut burst).unwrap();
        for (motor, frame) in frames.iter().enumerate() {
            let mut highs = [0u32; 16];
            for (bit, high) in highs.iter_mut().enumerate() {
                *high = u32::from(burst[bit * 4 + motor]);
            }
            assert_eq!(dshot::decode_pulses(&highs, &timing), Ok((*frame, motor != 3)));
        }
    }

    fn a_bidirectional_answer_comes_back_through_gcr() {
        let mut edges = [0u32; 21];
        // 2496 us is 312 << 3, which nine bits of mantissa say exactly.
        let count = dshot::encode_response(Response::period_value(2496), 64, &mut edges);
        let response = dshot::decode_response(&edges[..count], 64).unwrap();
        assert_eq!(response, Response::Period(Some(2496)));
        assert_eq!(response.erpm(), Some(24_038));
    }
}

hermes::ktest_main!("esc");
