//! An ordinary PTP clock on `eth0`, following a grandmaster and then becoming one.
//!
//! On QEMU, the far end is linuxptp's ptp4l on the host's tap device: first as a grandmaster this follows,
//! and then, once it's gone, as a slave that measures this clock. With `CONFIG_NET_GPTP` it's 802.1AS's
//! profile on Ethernet, peer to peer; without, IEEE 1588's default profile in UDP over IPv4, end to end.
//!
//! QEMU's clock is the host's, so there'd be no frequency for the servo to find. So the clock starts 150 ppm
//! fast on purpose, as a crystal might be, and what the servo finds is that, less whatever the host's clock
//! is doing against the one ptp4l reads.
//!
//! With `CONFIG_NET_PKT_TIMESTAMP` and QEMU's 82576 as `eth0`, the clock is the 82576's SYSTIM and its
//! timestamps are used wherever it has them, and it says how many it had.
//!
//!     bazel test //samples/ptp:ptp_test_qemu_x86_64
#![no_std]
#![no_main]

use hermes::ptp::{self, Config, Event, ServoConfig, State, Status, Transport};
use hermes::{ExitCode, println, ptp_clock, time};

/// Within this many nanoseconds of the grandmaster at each second, for this many seconds, is locked.
const LOCKED_NS: i64 = 200_000;
const LOCKED_SECONDS: u32 = 5;
const CRYSTAL_PPB: f64 = 150_000.0;
/// What's given for anything to happen, in seconds.
const PATIENCE: u32 = 120;
/// How long it serves time once it's grandmaster, in seconds.
const SERVING: u32 = 30;

/// ptp4l's servo for software timestamps would take 40 s to estimate the frequency at all, and its terms for
/// hardware are too big for samples as noisy as these. These wait 7 s for the first estimate.
const SERVO: ServoConfig = ServoConfig {
    kp_scale: 0.2,
    ki_scale: 0.005,
    ..ServoConfig::DEFAULT
};

#[cfg(CONFIG_NET_GPTP)]
fn setup() -> (Transport, Config, &'static str) {
    let config = Config {
        // 802.1AS's 800 ns is for a cable, not software timestamps on QEMU.
        neighbor_prop_delay_thresh: 10_000_000,
        servo: SERVO,
        ..Config::GPTP
    };
    (Transport::Ethernet, config, "gPTP on Ethernet, peer to peer")
}

#[cfg(not(CONFIG_NET_GPTP))]
fn setup() -> (Transport, Config, &'static str) {
    let config = Config {
        log_announce_interval: 0,
        log_sync_interval: -3,
        log_min_delay_req_interval: -3,
        servo: SERVO,
        ..Config::DEFAULT
    };
    let address = core::net::Ipv4Addr::new(192, 0, 2, 2);
    (
        Transport::UdpIpv4(address),
        config,
        "UDP over IPv4 from 192.0.2.2, end to end",
    )
}

struct Identity([u8; 8]);

impl core::fmt::Display for Identity {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let i = &self.0;
        write!(
            f,
            "{:02x}{:02x}{:02x}.{:02x}{:02x}.{:02x}{:02x}{:02x}",
            i[0], i[1], i[2], i[3], i[4], i[5], i[6], i[7]
        )
    }
}

fn show_events() {
    while let Some(event) = ptp::take_event() {
        match event {
            Event::State { from, to } => println!("port: {} to {}", from.name(), to.name()),
            Event::Parent(parent) => println!("following {}", Identity(parent.clock)),
            Event::Stepped(nanos) => println!("clock stepped by {} ns", nanos),
            Event::AsCapable(capable) => println!("neighbour asCapable: {}", capable),
        }
    }
}

fn show(status: &Status) {
    if status.state == State::Master {
        // What's measured is against a master, and it has none.
        println!("{}", status.state.name());
        return;
    }
    match (status.offset, status.path_delay) {
        (Some(offset), Some(delay)) => println!(
            "{}: offset {:+} ns, path delay {} ns, rate {:+.3} ppm",
            status.state.name(),
            offset,
            delay,
            status.frequency / 1000.0
        ),
        (_, Some(delay)) => println!("{}: path delay {} ns", status.state.name(), delay),
        _ => println!("{}", status.state.name()),
    }
}

fn now() -> Status {
    ptp::status().unwrap()
}

fn entry() {
    let (transport, config, how) = setup();
    println!("Hermes PTP sample: an ordinary clock on eth0, {}", how);
    if ptp_clock::is_hardware() {
        println!("the clock is eth0's own");
    }
    ptp_clock::rate_adjust(CRYSTAL_PPB);
    ptp::start("eth0", transport, config).unwrap();
    println!("clock identity {}", Identity(now().identity.clock));

    // Following.
    let mut good = 0;
    let mut waited = 0;
    // The servo's estimate each of the locked seconds. QEMU held up by the host moves one a long way,
    // so the crystal's taken as their median.
    let mut estimates = [0.0; LOCKED_SECONDS as usize];
    while good < LOCKED_SECONDS {
        time::sleep(1000);
        show_events();
        let status = now();
        show(&status);
        let near = status.offset.is_some_and(|offset| offset.abs() < LOCKED_NS);
        good = if status.state == State::Slave && near {
            estimates[good as usize] = status.frequency_estimate;
            good + 1
        } else {
            0
        };
        waited += 1;
        if waited > PATIENCE {
            println!("never locked");
            hermes::exit(ExitCode::Failure);
        }
    }
    let status = now();
    estimates.sort_unstable_by(f64::total_cmp);
    let found = (CRYSTAL_PPB - estimates[estimates.len() / 2]) / 1000.0;
    println!(
        "locked to {}: within {} us for {} s, the crystal's {:+.0} ppm found as {:+.3} ppm",
        Identity(status.grandmaster),
        LOCKED_NS / 1000,
        LOCKED_SECONDS,
        CRYSTAL_PPB / 1000.0,
        found
    );
    // What's left is the host's clock against the counter QEMU gives this, which is a few ppm.
    if (found - CRYSTAL_PPB / 1000.0).abs() > 50.0 {
        println!("that's not the crystal");
        hermes::exit(ExitCode::Failure);
    }

    // Taking over when the grandmaster goes.
    let mut waited = 0;
    while now().state != State::Master {
        time::sleep(1000);
        show_events();
        waited += 1;
        if waited > PATIENCE {
            println!("never took over");
            hermes::exit(ExitCode::Failure);
        }
    }
    println!("grandmaster now, serving the time it kept for {} s", SERVING);
    for _ in 0..SERVING {
        time::sleep(1000);
        show_events();
        show(&now());
    }
    #[cfg(CONFIG_NET_PKT_TIMESTAMP)]
    {
        let (received, sent) = ptp::hardware_timestamps();
        println!("eth0's timestamps: {} on arrival, {} on leaving", received, sent);
    }
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
