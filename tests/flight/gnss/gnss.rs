//! A receiver's stream, made by `tools/flight_frames/gnss_stream.py` from NMEA's and u-blox's descriptions
//! and fed to the console's input from the host: what's told to the callbacks is what that wrote, and what
//! it broke on purpose is dropped and counted. For setting the fix rate, the host's second stream stands in
//! for the receiver's answer, sent once the image has written its CFG-RATE.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use hermes::gnss::{FixQuality, FixStatus, Gnss, GnssData, Satellite, System, ubx};
use hermes::time::Timeout;
#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

/// For each byte. Time on the simulator is virtual, and leaps on to the end of any wait while the host has yet
/// to send what's asked for, so a wait with a limit can end before anything's been sent. The runner's own
/// timeout is what ends a stream that never comes.
const BYTE: Timeout = Timeout::Forever;
const TOTAL_MS: u64 = 60_000;

static FIXES: AtomicU32 = AtomicU32::new(0);
static NO_FIXES: AtomicU32 = AtomicU32::new(0);
static LISTS: AtomicU32 = AtomicU32::new(0);
/// What the next fix's speed and satellites should be, as NMEA's and UBX's differ: from GGA and RMC, 12
/// knots and 9; from NAV-PVT, 6170 mm/s and 11.
static SPEED: AtomicU32 = AtomicU32::new(0);
static USED: AtomicU32 = AtomicU32::new(0);

/// Where the generator put each epoch: 52 degrees 13.782 minutes north and 21 degrees 0.732 east, moving 0.06
/// and 0.03 minutes an epoch, 110.5 m up and 0.1 m higher each time, at 12:00 and a second an epoch.
fn on_fix(data: &GnssData) {
    let epoch = i64::from(data.utc.millisecond / 1000);
    assert_eq!(
        (data.utc.hour, data.utc.minute, data.utc.millisecond % 1000),
        (12, 0, 0)
    );
    assert_eq!((data.utc.month_day, data.utc.month, data.utc.century_year), (3, 11, 26));
    if data.info.fix_status == FixStatus::NoFix {
        assert_eq!(data.info.fix_quality, FixQuality::Invalid);
        assert_eq!(data.nav.latitude, 0);
        NO_FIXES.fetch_add(1, Relaxed);
        return;
    }
    assert_eq!(data.info.fix_status, FixStatus::GnssFix);
    assert_eq!(data.nav.latitude, 52_229_700_000 + 1_000_000 * epoch, "epoch {epoch}");
    assert_eq!(data.nav.longitude, 21_012_200_000 + 500_000 * epoch, "epoch {epoch}");
    assert_eq!(i64::from(data.nav.altitude), 110_500 + 100 * epoch);
    assert_eq!(data.nav.bearing, 15_000);
    assert_eq!(data.nav.speed, SPEED.load(Relaxed));
    assert_eq!(u32::from(data.info.satellites), USED.load(Relaxed));
    FIXES.fetch_add(1, Relaxed);
}

fn on_satellites(satellites: &[Satellite]) {
    let tracked = satellites.iter().filter(|satellite| satellite.tracked).count();
    let counts = (satellites.len(), tracked);
    match satellites[0].system {
        System::Gps if satellites.len() == 12 => {
            assert_eq!(counts, (12, 10));
            // GSV's PRN 44 is SBAS's 131.
            assert_eq!((satellites[11].system, satellites[11].prn), (System::Sbas, 131));
            assert_eq!(
                (
                    satellites[0].prn,
                    satellites[0].elevation,
                    satellites[0].azimuth,
                    satellites[0].snr
                ),
                (2, 61, 123, 45)
            );
        }
        System::Glonass => assert_eq!(counts, (3, 2)),
        // NAV-SAT's, with all its systems.
        System::Gps => {
            assert_eq!(counts, (3, 2));
            assert_eq!(
                [satellites[0].system, satellites[1].system, satellites[2].system],
                [System::Gps, System::Galileo, System::Beidou]
            );
        }
        other => panic!("satellites of {other:?}"),
    }
    LISTS.fetch_add(1, Relaxed);
}

/// Takes the stream until it's had all of this many of each.
fn take(gnss: &mut Gnss, fixes: u32, lists: u32) {
    while FIXES.load(Relaxed) + NO_FIXES.load(Relaxed) < fixes || LISTS.load(Relaxed) < lists {
        gnss.pump(BYTE).expect("the stream stopped before its end");
    }
}

fn reset() {
    for counter in [&FIXES, &NO_FIXES, &LISTS] {
        counter.store(0, Relaxed);
    }
}

hermes::ktest! {
    fn nmea_makes_fixes_and_lists_of_satellites_and_drops_what_is_damaged() {
        reset();
        SPEED.store(12_000 * 1852 / 3600, Relaxed);
        USED.store(9, Relaxed);
        let mut gnss = Gnss::new();
        gnss.receiver().on_data(on_fix).unwrap();
        gnss.receiver().on_satellites(on_satellites).unwrap();
        hermes::println!("HERMES-FEED");
        // Ten epochs. 3 and 5 make no fix, and 8 a fix of none; 6 loses a set of satellites.
        take(&mut gnss, 8, 19);
        assert_eq!((FIXES.load(Relaxed), NO_FIXES.load(Relaxed), LISTS.load(Relaxed)), (7, 1, 19));
        let stats = *gnss.receiver().nmea_stats();
        assert_eq!(stats.sentences, 67);
        assert_eq!(stats.checksum_errors, 1);
        // 5's broken-off RMC, and the stray bytes' `$$ *`, which is two.
        assert_eq!(stats.malformed, 3);
        assert_eq!(stats.gsv_out_of_order, 1);
        assert_eq!((stats.too_long, stats.ignored), (0, 0));
        let dop = gnss.receiver().dop();
        assert_eq!((dop.fix_type, dop.used_count, dop.pdop, dop.hdop, dop.vdop), (3, 9, 1500, 800, 1270));
        assert_eq!(hermes::console::input::stats().dropped, 0);
    }

    fn ubx_with_nmea_between_and_the_fix_rate_set_and_read_back() {
        reset();
        SPEED.store(6170, Relaxed);
        USED.store(11, Relaxed);
        let mut gnss = Gnss::new();
        gnss.receiver().on_data(on_fix).unwrap();
        gnss.receiver().on_satellites(on_satellites).unwrap();
        let mut sent = [[0u8; 16]; 2];
        let mut writes = 0;
        let mut write = |frame: &[u8]| {
            sent[writes][..frame.len()].copy_from_slice(frame);
            if writes == 0 {
                // The receiver's answers, from here on.
                hermes::println!("HERMES-FEED");
            }
            writes += 1;
        };
        gnss.set_fix_rate(200, &mut write, BYTE, TOTAL_MS).expect("CFG-RATE wasn't acknowledged");
        // NAV-PVTs 0 to 4 came first, and the NAK for something else didn't count.
        assert_eq!(FIXES.load(Relaxed), 5);
        // NAV-PVT and NMEA say different things about speed and satellites, and NMEA's fix comes next.
        SPEED.store(12_000 * 1852 / 3600, Relaxed);
        USED.store(9, Relaxed);
        assert_eq!(gnss.fix_rate(&mut write, BYTE, TOTAL_MS), Ok(200));
        assert_eq!(FIXES.load(Relaxed), 6);
        SPEED.store(6170, Relaxed);
        USED.store(11, Relaxed);
        // The NAV-SAT, 6 with no fix, then 9, as 5's checksum is wrong and 7 goes with the one broken off before it.
        take(&mut gnss, 8, 1);
        assert_eq!((FIXES.load(Relaxed), NO_FIXES.load(Relaxed), LISTS.load(Relaxed)), (7, 1, 1));
        assert_eq!(gnss.receiver().data().utc.millisecond, 9_000);
        let stats = *gnss.receiver().ubx_stats();
        assert_eq!((stats.frames, stats.checksum_errors, stats.too_long, stats.malformed), (11, 2, 0, 0));
        assert_eq!(writes, 2);
        let mut expected = [0; 16];
        let rate = ubx::Rate { measurement_ms: 200, cycles: 1, time_reference: 0 };
        let length = ubx::cfg_rate(rate, &mut expected).unwrap();
        assert_eq!(&sent[0][..length], &expected[..length]);
        assert_eq!(&sent[0][..length], &[0xb5, 0x62, 0x06, 0x08, 0x06, 0x00, 0xc8, 0x00, 0x01, 0x00, 0x00, 0x00, 0xdd, 0x68]);
        assert_eq!(&sent[1][..8], &[0xb5, 0x62, 0x06, 0x08, 0x00, 0x00, 0x0e, 0x30]);
        assert_eq!(hermes::console::input::stats().dropped, 0);
    }

    fn a_rate_of_nothing_is_refused_without_asking() {
        let mut gnss = Gnss::new();
        let mut write = |_: &[u8]| panic!("it shouldn't have asked");
        assert_eq!(gnss.set_fix_rate(0, &mut write, BYTE, TOTAL_MS), Err(hermes::gnss::GnssError::Invalid));
    }
}

hermes::ktest_main!("gnss");
