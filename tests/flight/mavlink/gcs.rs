//! A vehicle talking MAVLink 2 to a ground station that isn't this, over UDP: `tools/net_peer`'s, in
//! Python, on the host's own sockets through QEMU's slirp. Both ends sign everything with a key they share.
//! The station answers the first heartbeat, asks for GLOBAL_POSITION_INT by COMMAND_LONG, sends a
//! heartbeat with a wrong signature and replays its first, lists the parameters and sets one. It checks what
//! comes back, and says what it made of it all when it's asked on its control connection.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::net::socket::{SocketError, TcpStream, UdpSocket};
use hermes::time::Timeout;
use hermes_kcore::mavlink::sha256::sha256;
use hermes_kcore::mavlink::{
    Attitude, CommandAck, FrameError, GlobalPositionInt, Heartbeat, MAX_FRAME, MavMessage, Message, ParamValue, Parser,
    Sender, Sequences, Signing, SysStatus,
};

const LONG: Timeout = Timeout::from_millis(120_000);
const HOST: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2));
const MAV_CMD_REQUEST_MESSAGE: u16 = 512;
const MAV_PARAM_TYPE_REAL32: u8 = 9;
const GCS: (u8, u8) = (255, 190);

/// Asks the peer something on its control connection, and returns its answer of one line.
fn ask<'a>(control: &mut TcpStream, question: &str, answer: &'a mut [u8]) -> &'a str {
    control.write_all(question.as_bytes(), LONG).unwrap();
    control.write_all(b"\n", LONG).unwrap();
    let mut length = 0;
    loop {
        assert!(length < answer.len(), "an answer too long");
        let count = control.read(&mut answer[length..length + 1], LONG).unwrap();
        assert_ne!(count, 0, "the peer went away");
        if answer[length] == b'\n' {
            break;
        }
        length += 1;
    }
    core::str::from_utf8(&answer[..length]).unwrap()
}

fn param_id(name: &str) -> [u8; 16] {
    let mut id = [0; 16];
    id[..name.len()].copy_from_slice(name.as_bytes());
    id
}

struct Vehicle {
    socket: UdpSocket,
    station: SocketAddr,
    me: Sender,
    params: [(&'static str, f32); 3],
    heard_station: bool,
    acked: bool,
    listed: bool,
    set: bool,
}

impl Vehicle {
    fn send<M: Message>(&mut self, message: &M) {
        let mut out = [0; MAX_FRAME];
        let length = self.me.frame(message, &mut out);
        self.socket.send_to(&out[..length], self.station, LONG).unwrap();
    }

    fn param_value(&mut self, index: usize) {
        let (name, value) = self.params[index];
        self.send(&ParamValue {
            param_value: value,
            param_count: self.params.len() as u16,
            param_index: index as u16,
            param_id: param_id(name),
            param_type: MAV_PARAM_TYPE_REAL32,
        });
    }

    fn take(&mut self, system: u8, component: u8, message: MavMessage) {
        assert_eq!((system, component), GCS);
        match message {
            MavMessage::Heartbeat(beat) => {
                assert_eq!(
                    (beat.mav_type, beat.autopilot),
                    (6, 8),
                    "a ground station's, of no autopilot"
                );
                self.heard_station = true;
            }
            MavMessage::CommandLong(command) => {
                assert_eq!(
                    (command.command, command.param1, command.target_system),
                    (MAV_CMD_REQUEST_MESSAGE, 33.0, 1)
                );
                self.send(&CommandAck {
                    command: command.command,
                    result: 0,
                    target_system: GCS.0,
                    target_component: GCS.1,
                    ..Default::default()
                });
                self.send(&GlobalPositionInt {
                    time_boot_ms: hermes::time::uptime_millis() as u32,
                    lat: 473977420,
                    lon: 85455940,
                    alt: 488000,
                    relative_alt: 10000,
                    vx: -12,
                    vy: 34,
                    vz: -5,
                    hdg: 27000,
                });
                self.acked = true;
            }
            MavMessage::ParamRequestList(request) => {
                assert_eq!((request.target_system, request.target_component), (1, 1));
                for index in 0..self.params.len() {
                    self.param_value(index);
                }
                self.listed = true;
            }
            MavMessage::ParamSet(set) => {
                let index = self
                    .params
                    .iter()
                    .position(|(name, _)| param_id(name) == set.param_id)
                    .unwrap();
                self.params[index].1 = set.param_value;
                self.param_value(index);
                self.set = true;
            }
            other => panic!("the station sent {other:?}"),
        }
    }
}

hermes::ktest! {
    fn a_signed_exchange_with_a_ground_station_on_the_host() {
        let interface = hermes::net::attach("eth0").unwrap();
        interface.start_dhcp().unwrap();
        interface.wait_for_ipv4(LONG).unwrap();
        let mac = interface.mac();
        let mut control = TcpStream::connect(SocketAddr::new(HOST, u16::from_be_bytes([mac[4], mac[5]])), LONG).unwrap();
        let mut answer = [0; 512];
        let ports = ask(&mut control, "ports", &mut answer);
        let port = ports
            .split(' ')
            .find_map(|pair| pair.strip_prefix("mavlink="))
            .expect("the peer has a MAVLink station")
            .parse()
            .unwrap();

        let key = sha256(&[b"hermes mavlink test key"]);
        let mut vehicle = Vehicle {
            socket: UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)).unwrap(),
            station: SocketAddr::new(HOST, port),
            me: Sender::new(1, 1),
            params: [("RATE_RLL_P", 0.15), ("RATE_PIT_P", 0.15), ("THR_HOVER", 0.4)],
            heard_station: false,
            acked: false,
            listed: false,
            set: false,
        };
        vehicle.me.sign(key, 1, 0);
        let mut parser = Parser::new();
        parser.set_signing(Some(Signing { key, require: true }));
        let mut sequences = Sequences::<2>::new();
        let (mut bad_signatures, mut replays) = (0, 0);
        let started = hermes::time::uptime_millis();
        while !vehicle.set {
            assert!(hermes::time::uptime_millis() - started < 60_000, "the station never set a parameter");
            vehicle.send(&Heartbeat {
                mav_type: 2,
                autopilot: 3,
                base_mode: 0x81,
                system_status: 4,
                mavlink_version: 3,
                ..Default::default()
            });
            vehicle.send(&SysStatus { voltage_battery: 11800, battery_remaining: 77, ..Default::default() });
            vehicle.send(&Attitude { time_boot_ms: 1, roll: 0.5, pitch: -0.25, yaw: 3.0, ..Default::default() });
            // What comes back, until it's quiet for a while.
            let mut datagram = [0; 512];
            loop {
                let length = match vehicle.socket.recv_from(&mut datagram, Timeout::from_millis(100)) {
                    Ok((length, _)) => length,
                    Err(SocketError::TimedOut) => break,
                    Err(error) => panic!("{error:?}"),
                };
                let mut taken = [None; 4];
                let mut count = 0;
                parser.feed(&datagram[..length], |frame| match frame {
                    Ok(frame) => {
                        assert!(frame.signature_checked);
                        sequences.record(&frame);
                        taken[count] = Some((frame.system_id, frame.component_id, frame.message().unwrap()));
                        count += 1;
                    }
                    Err(FrameError::BadSignature) => bad_signatures += 1,
                    Err(FrameError::Replay) => replays += 1,
                    Err(error) => panic!("{error:?}"),
                });
                for (system, component, message) in taken.into_iter().flatten() {
                    vehicle.take(system, component, message);
                }
            }
        }
        assert!(vehicle.heard_station && vehicle.acked && vehicle.listed);
        assert_eq!(vehicle.params[0].1, 0.2);
        // One frame was signed with the wrong key and another was its first heartbeat again, and the
        // gap in the sequence that the first left is all the loss there is.
        assert_eq!((bad_signatures, replays), (1, 1));
        let link = sequences.link(GCS.0, GCS.1).unwrap();
        assert_eq!((link.received, link.lost), (4, 1));
        assert_eq!(parser.stats().crc_errors, 0);

        let verdict = ask(&mut control, "mavlink-verdict", &mut answer);
        hermes::println!("the station says: {verdict}");
        assert!(verdict.starts_with("ok "), "{verdict}");
    }
}

hermes::ktest_main!("mavlink_gcs");
