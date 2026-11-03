//! The I2S class above the emulated device, on every board: the states, the waiting, the codec's gains,
//! and the loopback. The device plays a block at each tick of a kernel timer, so this is about what's above
//! a device and says nothing about timing that a real one has.
#![no_std]
#![no_main]

use hermes::audio::{self, AudioError, Channel, Config, Direction, Format, Property, Sound, State, Trigger};
use hermes_drivers::audio::emul::i2s_emul0::I2S;
use hermes_kcore::audio::emul::fnv1a;

/// 16 frames of mono at 8 kHz: 2 ms a block, which the timer makes a tick.
const CONFIG: Config = Config {
    format: Format::S16,
    channels: 1,
    rate: 8000,
    block_size: 32,
    timeout_ms: 500,
    blocks: 0,
};

fn sound() -> Sound {
    let sound = audio::get("i2s_emul0").expect("the emulator should be there");
    for direction in [Direction::Tx, Direction::Rx] {
        // Whatever the last case left, back to Ready.
        let _ = sound.trigger(direction, Trigger::Drop);
        sound.configure(direction, &CONFIG).unwrap();
    }
    sound
}

/// A block of samples counting from `seed`, as bytes.
fn block(seed: u16) -> [u8; 32] {
    let mut bytes = [0; 32];
    for (i, sample) in bytes.chunks_exact_mut(2).enumerate() {
        sample.copy_from_slice(&(seed.wrapping_mul(16).wrapping_add(i as u16) | 1).to_le_bytes());
    }
    bytes
}

/// The same sample, 16 times.
fn every_sample(value: i16) -> [u8; 32] {
    let mut bytes = [0; 32];
    for sample in bytes.chunks_exact_mut(2) {
        sample.copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

hermes::ktest! {
    fn it_is_found_and_driven_by_the_kernels_clock() {
        let sound = sound();
        assert!(!sound.by_interrupt());
        assert_eq!(sound.state(Direction::Tx), State::Ready);
        assert_eq!(sound.config(Direction::Tx), Some(CONFIG));
        assert_eq!(sound.device().slots(), 4);
    }

    fn what_is_written_is_played_in_order_and_a_drain_ends_ready() {
        let sound = sound();
        let (bytes_before, _) = I2S.played();
        // More than the slots, so that writing has to wait for the device.
        let mut hash = I2S.played().1;
        sound.write(&block(0)).unwrap();
        sound.trigger(Direction::Tx, Trigger::Start).unwrap();
        hash = fnv1a(hash, &block(0));
        for seed in 1..12 {
            sound.write(&block(seed)).unwrap();
            hash = fnv1a(hash, &block(seed));
        }
        assert_eq!(sound.drain(Direction::Tx, 1000), Ok(State::Ready));
        assert_eq!(I2S.played(), (bytes_before + 12 * 32, hash));
        let stats = sound.stats(Direction::Tx);
        assert_eq!((stats.blocks, stats.underruns), (12, 0));
        assert_eq!(stats.most_queued, 4, "writing kept every slot full");
    }

    fn running_out_is_an_underrun_and_prepare_recovers() {
        let sound = sound();
        sound.write(&block(1)).unwrap();
        sound.trigger(Direction::Tx, Trigger::Start).unwrap();
        assert_eq!(sound.wait_while(Direction::Tx, State::Running, 1000), Ok(State::Error));
        assert_eq!(sound.stats(Direction::Tx).underruns, 1);
        assert_eq!(sound.write(&block(2)), Err(AudioError::InvalidState));
        assert_eq!(sound.trigger(Direction::Tx, Trigger::Start), Err(AudioError::InvalidState));
        sound.trigger(Direction::Tx, Trigger::Prepare).unwrap();
        assert_eq!(sound.state(Direction::Tx), State::Ready);
    }

    fn a_write_with_nowhere_to_go_times_out() {
        let sound = sound();
        sound.configure(Direction::Tx, &Config { timeout_ms: 30, ..CONFIG }).unwrap();
        for seed in 0..4 {
            sound.write(&block(seed)).unwrap();
        }
        // Not started, so nothing's taken.
        let before = hermes::time::uptime_millis();
        assert_eq!(sound.write(&block(4)), Err(AudioError::Timeout));
        let waited = hermes::time::uptime_millis() - before;
        assert!((30..300).contains(&waited), "waited {waited} ms");
        sound.trigger(Direction::Tx, Trigger::Drop).unwrap();
        sound.write(&block(5)).unwrap();
    }

    fn what_is_played_comes_back_in_order_through_the_loopback() {
        let sound = sound();
        let mut out = [0; 32];
        sound.trigger(Direction::Rx, Trigger::Start).unwrap();
        // Silence first, with nothing playing.
        assert_eq!(sound.read(&mut out), Ok(32));
        assert_eq!(out, [0; 32]);
        sound.write(&block(100)).unwrap();
        sound.write(&block(101)).unwrap();
        sound.trigger(Direction::Tx, Trigger::Start).unwrap();
        let mut next = 100;
        for _ in 0..8 {
            assert_eq!(sound.read(&mut out), Ok(32));
            if out == block(next) {
                next += 1;
            } else {
                assert!(next == 100 || next == 102, "out of order: expected {next}");
            }
            if next < 106 && sound.state(Direction::Tx) == State::Running {
                let _ = sound.write(&block(next + 1));
            }
            if next == 102 {
                break;
            }
        }
        assert!(next >= 102, "never saw what was played");
        sound.trigger(Direction::Rx, Trigger::Stop).unwrap();
        assert_eq!(sound.state(Direction::Rx), State::Ready);
    }

    fn a_capture_nobody_reads_overruns() {
        let sound = sound();
        sound.trigger(Direction::Rx, Trigger::Start).unwrap();
        assert_eq!(sound.wait_while(Direction::Rx, State::Running, 1000), Ok(State::Error));
        assert_eq!(sound.stats(Direction::Rx).overruns, 1);
        let mut out = [0; 32];
        for _ in 0..4 {
            assert_eq!(sound.read(&mut out), Ok(32));
        }
        assert_eq!(sound.read(&mut out), Err(AudioError::InvalidState));
    }

    fn volume_and_mute_apply_together_and_only_when_applied() {
        let sound = sound();
        let play = |block: &[u8; 32]| {
            sound.write(block).unwrap();
            sound.trigger(Direction::Tx, Trigger::Start).unwrap();
            assert_eq!(sound.drain(Direction::Tx, 1000), Ok(State::Ready));
        };
        sound.set_property(Property::OutputVolume(-12), Channel::All).unwrap();
        assert_eq!(sound.set_property(Property::OutputVolume(3), Channel::All), Err(audio::CodecError::OutOfRange));
        let hash = I2S.played().1;
        play(&every_sample(10000));
        assert_eq!(I2S.played().1, fnv1a(hash, &every_sample(10000)), "not yet applied");
        sound.apply_properties();
        let hash = I2S.played().1;
        play(&every_sample(10000));
        // -6 dB of 10000 is 5012.
        assert_eq!(I2S.played().1, fnv1a(hash, &every_sample(5012)));
        sound.set_property(Property::OutputMute(true), Channel::All).unwrap();
        sound.apply_properties();
        let hash = I2S.played().1;
        play(&every_sample(10000));
        assert_eq!(I2S.played().1, fnv1a(hash, &[0; 32]));
        sound.set_property(Property::OutputMute(false), Channel::All).unwrap();
        sound.set_property(Property::OutputVolume(0), Channel::All).unwrap();
        sound.apply_properties();
        let hash = I2S.played().1;
        play(&every_sample(10000));
        assert_eq!(I2S.played().1, fnv1a(hash, &every_sample(10000)));
    }

    fn triggers_are_refused_where_zephyr_refuses_them() {
        let sound = sound();
        assert_eq!(sound.trigger(Direction::Tx, Trigger::Start), Err(AudioError::NoBlock));
        assert_eq!(sound.trigger(Direction::Tx, Trigger::Stop), Err(AudioError::InvalidState));
        assert_eq!(sound.trigger(Direction::Tx, Trigger::Drain), Err(AudioError::InvalidState));
        assert_eq!(sound.trigger(Direction::Tx, Trigger::Prepare), Err(AudioError::InvalidState));
        assert_eq!(sound.configure(Direction::Tx, &Config { block_size: 64, ..CONFIG }), Err(AudioError::NotSupported));
        sound.configure(Direction::Tx, &Config { rate: 0, ..CONFIG }).unwrap();
        assert_eq!(sound.state(Direction::Tx), State::NotReady);
        assert_eq!(sound.trigger(Direction::Tx, Trigger::Drop), Err(AudioError::InvalidState));
        assert_eq!(sound.write(&block(0)), Err(AudioError::InvalidState));
    }
}

hermes::ktest_main!("audio_emul");
