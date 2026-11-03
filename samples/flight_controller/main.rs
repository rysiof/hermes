//! A flight controller's loop, as far as this can show one with no motors, no IMU and no radio:
//!
//! - CRSF from a receiver, fed down the console's serial line by the host: 150 frames at what would be
//!   50 Hz, disarmed, armed on channel 5, throttle up, a roll to the right, throttle down, then nothing,
//!   as when a transmitter's turned off. The loop takes one frame each time round, every 20 ms.
//! - A mixer for a quad in X, which puts the sticks straight onto the motors. There's no attitude
//!   control, as that needs an IMU, and there's none here.
//! - DShot600 frames for the four motors, as the compares a timer's DMA burst would move to them, with an
//!   idle of 5.5% when armed and the stop command when not.
//! - Telemetry: CRSF battery and attitude frames back to the receiver, and MAVLink 2 for a ground station:
//!   heartbeat, status, attitude, RC channels and position, read back by kcore's own parser as a station
//!   would, as the console is the only line there is. The position is a GNSS fix from the NMEA examples
//!   everyone quotes, parsed at boot as a receiver's would be.
//! - Failsafe: when the link goes, a hold, then a landing, then the motors stop, and a control loop that
//!   misses its deadline would stop them from the task watchdog's interrupt.
//!
//!     bazel test //samples/flight_controller:flight_controller_test
#![no_std]
#![no_main]

use hermes::esc::dshot::{self, BitTiming, Command, Frame, Speed};
use hermes::failsafe::{self, Action, Causes, Config};
use hermes::rc::{Event, Receiver, Telemetry};
use hermes::{ExitCode, println};
use hermes_kcore::gnss::{self, GnssData};

use hermes_kcore::mavlink::{
    Attitude, GlobalPositionInt, Heartbeat, MAX_FRAME, MavMessage, Message, Parser, RcChannels, Sender, Sequences,
    SysStatus,
};

const LOOP_MS: u64 = 20;
/// Far more than a time round takes, so that only a loop that's really stuck is late, even on a busy host.
const DEADLINE_MS: u32 = 500;

const FAILSAFE: Config = Config {
    rc_timeout_ms: 100,
    gnss_timeout_ms: None,
    hold_ms: 400,
    land_ms: 600,
    recover_ms: 200,
    hover_throttle: 450,
    land_throttle: 300,
};

/// Throttle in thousandths when idle but armed, so that props keep turning: Betaflight's 5.5%.
const IDLE: i32 = 55;

/// Sticks as -500 to 500 from the middle, and throttle as 0 to 1000, from a channel's microseconds.
fn stick(us: u16) -> i32 {
    (i32::from(us) - 1500).clamp(-500, 500)
}

fn throttle(us: u16) -> i32 {
    (i32::from(us) - 1000).clamp(0, 1000)
}

/// Betaflight's quad X, as rear right, front right, rear left, front left: what each motor does for roll,
/// pitch and yaw, with a quarter of each stick's authority.
const QUAD_X: [[i32; 3]; 4] = [[-1, 1, -1], [-1, -1, 1], [1, 1, 1], [1, -1, -1]];

/// Each motor's throttle, in DShot's 0 to 1999.
fn mix(throttle: i32, roll: i32, pitch: i32, yaw: i32) -> [u16; 4] {
    QUAD_X.map(|[r, p, y]| {
        let motor = (throttle.max(IDLE) + (r * roll + p * pitch + y * yaw) / 4).clamp(IDLE, 1000);
        (motor * 2).min(1999) as u16
    })
}

struct Flight {
    receiver: Receiver,
    rounds: u32,
    frames: u32,
    statistics: u32,
    armed: bool,
    sticks: [u16; 5],
    action: Action,
    telemetry_bytes: usize,
    dshot: [u16; dshot::BUFFER_LEN * 4],
    timing: BitTiming,
    fix: Option<GnssData>,
    mavlink: Sender,
    /// A ground station's view: what it read, by message, and what it lost.
    station: Parser,
    sequences: Sequences<2>,
    seen: [u32; 5],
    mavlink_bytes: usize,
}

/// What a receiver said once, in the sentences NMEA's references all use: a fix at 12:35:19 at 48 07.038 N
/// 11 31.000 E, eight satellites, 545.4 m, with its RMC, a GSA and a first GSV.
const NMEA_LOG: &[u8] = b"$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47\r\n\
$GPGSA,A,3,04,05,,09,12,,,24,,,,,2.5,1.3,2.1*39\r\n\
$GPRMC,123519,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*6A\r\n";

impl Flight {
    /// One frame's worth of what's come from the receiver, if there's one: what's left waits for the next time round.
    fn take_frame(&mut self) -> Option<hermes::rc::Frame> {
        while let Some(byte) = hermes::console::input::try_read() {
            match self.receiver.push(byte) {
                Some(Event::Frame(frame)) => return Some(frame),
                Some(Event::LinkStatistics(link)) => {
                    self.statistics += 1;
                    if self.statistics == 1 {
                        println!(
                            "rc: link quality {}%, RSSI -{} dBm",
                            link.uplink_link_quality, link.uplink_rssi_1
                        );
                    }
                }
                None => {}
            }
        }
        None
    }

    fn round(&mut self) -> bool {
        self.rounds += 1;
        let got = self.take_frame();
        if let Some(frame) = got {
            self.frames += 1;
            if self.frames == 1 {
                println!("rc: first frame, {} channels", frame.channels.len());
            }
            failsafe::rc_frame(frame.failsafe);
            for (slot, channel) in self.sticks.iter_mut().zip(0..) {
                *slot = frame.channels.get(channel).unwrap_or(1500);
            }
            let arm_switch = self.sticks[4] > 1700;
            if arm_switch && !self.armed && throttle(self.sticks[2]) < 50 && failsafe::arm() {
                self.armed = true;
                println!("armed at frame {}", self.frames);
            } else if !arm_switch && self.armed {
                self.armed = false;
                failsafe::disarm();
                println!("disarmed at frame {}", self.frames);
            }
        }
        let status = failsafe::loop_done();
        if status.action != self.action {
            self.say(status.action, status.causes);
            self.action = status.action;
        }
        let motors = match status.action {
            Action::Fly if self.armed => Some(mix(
                throttle(self.sticks[2]),
                stick(self.sticks[0]),
                stick(self.sticks[1]),
                stick(self.sticks[3]),
            )),
            Action::Hold { throttle } | Action::Land { throttle } if self.armed => {
                Some(mix(i32::from(throttle), 0, 0, 0))
            }
            _ => None,
        };
        let frames = match motors {
            Some(motors) => motors.map(|motor| Frame::throttle(motor, false, false).unwrap()),
            None => [Frame::command(Command::MotorStop, false).unwrap(); 4],
        };
        dshot::burst_buffer(&frames, &self.timing, &mut self.dshot).unwrap();
        if got.is_some() && matches!(self.frames, 30 | 60 | 90 | 140) && motors.is_some() {
            let motors = motors.unwrap_or_default();
            println!(
                "frame {}: motors {} {} {} {}, DShot {:04x} {:04x} {:04x} {:04x}",
                self.frames,
                motors[0],
                motors[1],
                motors[2],
                motors[3],
                frames[0].bits(),
                frames[1].bits(),
                frames[2].bits(),
                frames[3].bits()
            );
        }
        if self.rounds.is_multiple_of(10) {
            self.telemetry();
        }
        if self.rounds.is_multiple_of(50) {
            self.send(&Heartbeat {
                mav_type: 2,                                       // MAV_TYPE_QUADROTOR
                autopilot: 0,                                      // MAV_AUTOPILOT_GENERIC
                base_mode: if self.armed { 128 | 64 } else { 64 }, // armed, and manual input
                system_status: match status.action {
                    Action::Fly if self.armed => 4, // active
                    Action::Fly => 3,               // standby
                    Action::Stop if !self.armed => 3,
                    _ => 5, // critical
                },
                mavlink_version: 3,
                ..Default::default()
            });
            self.send(&SysStatus {
                voltage_battery: 16_800,
                current_battery: 1200,
                load: 100,
                ..Default::default()
            });
            if let Some(fix) = self.fix {
                self.send(&GlobalPositionInt {
                    time_boot_ms: self.rounds * 20,
                    lat: (fix.nav.latitude / 100) as i32,
                    lon: (fix.nav.longitude / 100) as i32,
                    alt: fix.nav.altitude,
                    hdg: (fix.nav.bearing / 10) as u16,
                    ..Default::default()
                });
            }
        }
        if self.rounds.is_multiple_of(10) {
            // No IMU, so the attitude is what the sticks ask for, as radians.
            self.send(&Attitude {
                time_boot_ms: self.rounds * 20,
                roll: stick(self.sticks[0]) as f32 / 500.0 * 0.5,
                pitch: stick(self.sticks[1]) as f32 / 500.0 * 0.5,
                ..Default::default()
            });
            self.send(&RcChannels {
                time_boot_ms: self.rounds * 20,
                chan1_raw: self.sticks[0],
                chan2_raw: self.sticks[1],
                chan3_raw: self.sticks[2],
                chan4_raw: self.sticks[3],
                chan5_raw: self.sticks[4],
                chancount: 16,
                rssi: 255,
                ..Default::default()
            });
        }
        // Done once it's stopped after the link went.
        !(self.armed && status.action == Action::Stop && status.causes.contains(Causes::RC_LOST))
    }

    /// One MAVLink frame, read straight back as the station would read it.
    fn send<M: Message>(&mut self, message: &M) {
        let mut frame = [0; MAX_FRAME];
        let length = self.mavlink.frame(message, &mut frame);
        self.mavlink_bytes += length;
        for byte in &frame[..length] {
            if let Some(Ok(read)) = self.station.push(*byte) {
                self.sequences.record(&read);
                let index = match read.message() {
                    Some(MavMessage::Heartbeat(_)) => 0,
                    Some(MavMessage::SysStatus(_)) => 1,
                    Some(MavMessage::Attitude(_)) => 2,
                    Some(MavMessage::RcChannels(_)) => 3,
                    Some(MavMessage::GlobalPositionInt(_)) => 4,
                    _ => continue,
                };
                self.seen[index] += 1;
            }
        }
    }

    fn say(&self, action: Action, causes: Causes) {
        let why = if causes.contains(Causes::LOOP_LATE) {
            "the loop was late"
        } else if causes.contains(Causes::RC_FAILSAFE) {
            "the receiver's in failsafe"
        } else if causes.contains(Causes::RC_LOST) {
            "the link's lost"
        } else {
            "all's well"
        };
        match action {
            Action::Fly => println!("failsafe: flying, as {}", why),
            Action::Hold { throttle } => println!("failsafe: holding level at throttle {}, as {}", throttle, why),
            Action::Land { throttle } => println!("failsafe: landing at throttle {}", throttle),
            Action::Stop => println!("failsafe: motors stopped, as {}", why),
        }
    }

    /// What goes back to the receiver for the pilot's screen.
    fn telemetry(&mut self) {
        let roll = stick(self.sticks[0]) as i16 * 10;
        for frame in [
            Telemetry::Battery {
                decivolts: 168,
                deciamps: 120,
                used_mah: self.frames,
                remaining: 90,
            }
            .encode(),
            Telemetry::Attitude { pitch: 0, roll, yaw: 0 }.encode(),
            Telemetry::FlightMode(if self.armed { "ACRO" } else { "WAIT" }).encode(),
        ]
        .into_iter()
        .flatten()
        {
            self.telemetry_bytes += frame.as_bytes().len();
        }
    }
}

fn stop_motors(action: Action) {
    // From the watchdog's interrupt: a real one would write the stop frame to every motor here.
    let _ = action;
}

fn entry() {
    println!("Hermes flight controller sample");
    failsafe::start(FAILSAFE, DEADLINE_MS, stop_motors).unwrap();
    let mut flight = Flight {
        receiver: Receiver::crsf(),
        rounds: 0,
        frames: 0,
        statistics: 0,
        armed: false,
        sticks: [1500, 1500, 1000, 1500, 1000],
        action: Action::Stop,
        telemetry_bytes: 0,
        dshot: [0; dshot::BUFFER_LEN * 4],
        timing: BitTiming::new(48_000_000, Speed::DShot600).unwrap(),
        fix: None,
        mavlink: Sender::new(1, 1),
        station: Parser::new(),
        sequences: Sequences::new(),
        seen: [0; 5],
        mavlink_bytes: 0,
    };
    let mut receiver = gnss::Receiver::new();
    for byte in NMEA_LOG {
        if receiver.push(*byte) == Some(gnss::Event::Data) {
            flight.fix = Some(*receiver.data());
        }
    }
    let fix = flight.fix.expect("the log has a GGA and an RMC of one time");
    println!(
        "gnss: fix at {}.{:06} N {}.{:06} E, {} satellites, {} m, at {:02}:{:02}:{:02}",
        fix.nav.latitude / 1_000_000_000,
        fix.nav.latitude % 1_000_000_000 / 1000,
        fix.nav.longitude / 1_000_000_000,
        fix.nav.longitude % 1_000_000_000 / 1000,
        fix.info.satellites,
        fix.nav.altitude / 1000,
        fix.utc.hour,
        fix.utc.minute,
        fix.utc.millisecond / 1000
    );
    println!(
        "dshot600: {} timer ticks a bit, {} for a one, {} for a zero",
        flight.timing.ticks_per_bit, flight.timing.one, flight.timing.zero
    );
    println!("HERMES-FEED");
    let mut next = hermes::time::uptime_millis();
    while flight.round() {
        next += LOOP_MS;
        let now = hermes::time::uptime_millis();
        hermes::thread::sleep(next.saturating_sub(now));
    }
    failsafe::stop();
    println!("rc: {} frames and {} link statistics", flight.frames, flight.statistics);
    println!(
        "telemetry: {} bytes of CRSF back to the receiver",
        flight.telemetry_bytes
    );
    let link = flight.sequences.link(1, 1).expect("the station heard it");
    println!(
        "mavlink: {} frames, {} bytes, read back as {} heartbeats, {} statuses, {} attitudes, {} RC channels and {} positions, {} lost",
        link.received,
        flight.mavlink_bytes,
        flight.seen[0],
        flight.seen[1],
        flight.seen[2],
        flight.seen[3],
        flight.seen[4],
        link.lost
    );
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
