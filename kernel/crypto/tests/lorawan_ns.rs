//! The LoRaWAN end device's MAC against a network server written from the specification in Python
//! (tools/lorawan_ns), over a modelled radio: what each sends goes to the other as a line, with the time it would be
//! on the air, and a downlink is only heard if it comes when one of the device's class A windows is open. There's no
//! radio emulator here, so this is a model: DESIGN.md §7.79.

use hermes_crypto::lorawan::{Device, Identity, LoraError, MAX_FRAME, Windows};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const DEV_EUI: [u8; 8] = [0x00, 0x04, 0xa3, 0x0b, 0x00, 0x1a, 0x2b, 0x3c];
const JOIN_EUI: [u8; 8] = [0x70, 0xb3, 0xd5, 0x7e, 0xd0, 0x00, 0x00, 0x01];
const APP_KEY: [u8; 16] = [
    0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

/// The network server, and the radio between: the time, in milliseconds.
struct Air {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    now: u64,
    notes: Vec<String>,
}

impl Air {
    fn start() -> Self {
        let ns = std::env::var("LORAWAN_NS").expect("the network server's path");
        let mut child = Command::new(ns)
            .args([hex(&DEV_EUI), hex(&JOIN_EUI), hex(&APP_KEY)])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the network server");
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
            now: 0,
            notes: Vec::new(),
        }
    }

    fn line(&mut self) -> String {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        assert!(!line.is_empty(), "the network server went away");
        line.trim_end().to_string()
    }

    /// An uplink on the air now: the downlinks the server sends, each with when it starts.
    fn up(&mut self, frame: &[u8]) -> Vec<(u64, Vec<u8>)> {
        writeln!(self.input, "up {} {}", self.now, hex(frame)).unwrap();
        let mut downs = Vec::new();
        loop {
            let line = self.line();
            if line == "done" {
                return downs;
            }
            if let Some(note) = line.strip_prefix("note ") {
                self.notes.push(note.to_string());
                continue;
            }
            let mut words = line.split(' ');
            assert_eq!(words.next(), Some("down"), "{line}");
            let at: u64 = words.next().unwrap().parse().unwrap();
            downs.push((at, unhex(words.next().unwrap())));
        }
    }

    fn report(&mut self) -> String {
        writeln!(self.input, "report").unwrap();
        self.line()
    }
}

impl Drop for Air {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The downlink that starts in one of the windows after an uplink sent at `sent`, as class A hears it: RX1 first,
/// RX2 only if nothing came in RX1. A window's open for its preamble's time, taken here as 100 ms.
fn heard(sent: u64, windows: Windows, downs: &mut Vec<(u64, Vec<u8>)>) -> Option<Vec<u8>> {
    for window in [windows.rx1, windows.rx2] {
        let open = sent + window;
        if let Some(at) = downs.iter().position(|(start, _)| (open..open + 100).contains(start)) {
            return Some(downs.remove(at).1);
        }
    }
    None
}

#[test]
fn join_and_exchange_with_a_network_server_from_the_specification() {
    let mut air = Air::start();
    let mut device = Device::new(
        Identity {
            dev_eui: DEV_EUI,
            join_eui: JOIN_EUI,
            app_key: APP_KEY,
        },
        None,
    );
    let mut request = [0; 23];
    let windows = device.join_request(&mut request).unwrap();
    let mut downs = air.up(&request);
    let mut accept = heard(air.now, windows, &mut downs).expect("a JoinAccept in a join's windows");
    device.join_accept(&mut accept).unwrap();
    assert_eq!(device.dev_addr(), Some(0x2601_1bda));
    // The same JoinRequest again is a replay to the server.
    assert!(air.up(&request).is_empty());
    assert!(
        air.notes.last().unwrap().contains("DevNonce used before"),
        "{:?}",
        air.notes
    );

    let mut out = [0; MAX_FRAME];
    let mut exchange = |air: &mut Air, device: &mut Device, payload: &[u8], confirmed: bool| {
        air.now += 60_000;
        let (length, windows) = device.uplink(2, payload, confirmed, &mut out).unwrap();
        let frame = out[..length].to_vec();
        let mut downs = air.up(&frame);
        let down = heard(air.now, windows, &mut downs);
        assert!(downs.is_empty(), "a downlink outside the windows");
        (frame, down)
    };
    // Echoed, reversed, on the same port.
    let (_, down) = exchange(&mut air, &mut device, b"echo hello, network", false);
    let mut down = down.expect("an echo");
    let got = device.downlink(&mut down).unwrap();
    assert_eq!((got.port, got.payload), (Some(2), &b"krowten ,olleh"[..]));
    // A confirmed downlink, acknowledged in the next uplink, which the server counts.
    let (_, down) = exchange(&mut air, &mut device, b"confirm-me", false);
    let mut down = down.unwrap();
    assert!(device.downlink(&mut down).unwrap().confirmed);
    let (_, down) = exchange(&mut air, &mut device, b"nothing", false);
    assert!(down.is_none());
    // A confirmed uplink, acknowledged by the server.
    let (_, down) = exchange(&mut air, &mut device, b"please ack", true);
    assert!(device.downlink(&mut down.unwrap()).unwrap().ack);
    // ADR: LinkADRReq taken, answered in the next uplink.
    let (_, down) = exchange(&mut air, &mut device, b"adr", false);
    device.downlink(&mut down.unwrap()).unwrap();
    assert_eq!(
        (device.data_rate(), device.tx_power(), device.channel_mask()),
        (5, 3, 0x0007)
    );
    let (replayed, _) = exchange(&mut air, &mut device, b"after adr", false);
    // The same uplink again: the server sees its FCnt isn't past the last.
    assert!(air.up(&replayed).is_empty());
    // Silence: ADRACKReq after ADR_ACK_LIMIT uplinks, which the server answers.
    let mut answered = false;
    for _ in 0..70 {
        let (_, down) = exchange(&mut air, &mut device, b"quiet", false);
        if let Some(mut down) = down {
            device.downlink(&mut down).unwrap();
            answered = true;
            break;
        }
    }
    assert!(answered, "no answer to ADRACKReq");
    // A downlink that isn't the device's, by its MIC.
    let (_, down) = exchange(&mut air, &mut device, b"echo x", false);
    let mut forged = down.unwrap();
    let last = forged.len() - 1;
    forged[last] ^= 1;
    assert_eq!(device.downlink(&mut forged), Err(LoraError::BadMic));
    let report = air.report();
    for wanted in [
        "joins=1",
        "replays=2",
        "bad_mic=0",
        "acked=1",
        "linkadrans=1",
        "adrackreq=1",
    ] {
        assert!(
            report.split(' ').any(|word| word == wanted),
            "{wanted} not in {report}; {:?}",
            air.notes
        );
    }
    assert!(air.notes.iter().any(|note| note == "LinkADRAns 07"), "{:?}", air.notes);
}
