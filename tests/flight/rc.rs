//! An RC receiver's frames, SBUS and then CRSF, made by `tools/flight_frames/rc_frames.py` from the protocols'
//! descriptions, sent by the host down the console's real serial line, and parsed as they come. Each stream
//! has damage in it, which mustn't count, and the frame after each piece of damage still has to.
//!
//! What a channel holds is the same formula on both sides, so a frame that's wrong anywhere is noticed.
#![no_std]
#![no_main]

use hermes::console::input;
use hermes::rc::{Event, Receiver, Stats, ticks_to_us};
use hermes::time::Timeout;

const FRAMES: usize = 60;
/// Forever, as the simulator's virtual time could otherwise run past a wait before the host has sent anything.
const WAIT: Timeout = Timeout::Forever;

fn channel_value(frame: usize, channel: usize) -> u16 {
    (172 + (frame * 37 + channel * 101) % 1640) as u16
}

/// Which frame of the stream these channels are, if any.
fn which(channels: &hermes::rc::Channels) -> Option<usize> {
    (0..FRAMES)
        .find(|frame| (0..16).all(|channel| channels.get(channel) == Some(ticks_to_us(channel_value(*frame, channel)))))
}

hermes::ktest! {
    fn sbus_frames_and_their_flags_come_through_and_damage_does_not() {
        hermes::println!("HERMES-FEED");
        let mut receiver = Receiver::sbus();
        let mut seen = [false; FRAMES];
        let mut last = None;
        while last != Some(FRAMES - 1) {
            let Event::Frame(frame) = receiver.read_console(WAIT).expect("the stream stopped early") else {
                panic!("SBUS has nothing but frames");
            };
            let index = which(&frame.channels).expect("a frame that isn't one of those sent");
            assert!(last.is_none_or(|last| index > last), "frame {index} out of order");
            assert_eq!(frame.frame_lost, index == 20 || (40..=44).contains(&index), "frame {index}");
            assert_eq!(frame.failsafe, (40..=44).contains(&index), "frame {index}");
            seen[index] = true;
            last = Some(index);
        }
        for (index, seen) in seen.iter().enumerate() {
            // 30's footer is wrong and 50 is cut short.
            assert_eq!(*seen, index != 30 && index != 50, "frame {index}");
        }
        let Stats::Sbus(stats) = receiver.stats() else { unreachable!() };
        assert_eq!(stats.frames, 58);
        assert_eq!(stats.frames_lost, 6);
        assert_eq!(stats.failsafes, 5);
        assert!(stats.refused >= 2);
        assert_eq!(input::try_read(), None);
    }

    fn crsf_channels_and_link_statistics_come_through_and_damage_does_not() {
        hermes::println!("HERMES-FEED");
        let mut receiver = Receiver::crsf();
        let mut seen = [false; FRAMES];
        let mut statistics = 0;
        let mut last = None;
        while statistics < FRAMES / 10 {
            match receiver.read_console(WAIT).expect("the stream stopped early") {
                Event::Frame(frame) => {
                    let index = which(&frame.channels).expect("a frame that isn't one of those sent");
                    assert!(last.is_none_or(|last| index > last), "frame {index} out of order");
                    assert!(!frame.failsafe && !frame.frame_lost);
                    seen[index] = true;
                    last = Some(index);
                }
                Event::LinkStatistics(link) => {
                    // After every tenth frame, the tenth's number in it.
                    assert_eq!(last, Some(statistics * 10 + 9));
                    assert_eq!(link.uplink_rssi_1, 40 + statistics as u8);
                    assert_eq!(link.uplink_link_quality, 100 - statistics as u8);
                    assert_eq!(link.downlink_snr, -5);
                    statistics += 1;
                }
            }
        }
        for (index, seen) in seen.iter().enumerate() {
            // A bad CRC, an address for someone else, and one cut short.
            assert_eq!(*seen, ![15, 25, 45].contains(&index), "frame {index}");
        }
        let Stats::Crsf(stats) = receiver.stats() else { unreachable!() };
        assert_eq!(stats.rc_frames, 57);
        assert_eq!(stats.link_statistics, 6);
        // The battery frame before 35 is good, of a type a flight controller has no use for.
        assert_eq!(stats.frames, 57 + 6 + 1);
        assert!(stats.crc_errors >= 2);
        assert_eq!(input::try_read(), None);
    }
}

hermes::ktest_main!("rc");
