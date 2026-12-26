//! `hermes::lorawan` on a board, against `tools/lorawan_ns`'s network server at the far end of the second UART: joining,
//! and every kind of exchange in both of class A's windows, slept to by the kernel's clock. The radio is a model: a
//! frame is a line, and `air_peer.py` says whether a window opened in time to hear it. A host too busy to run the
//! machine makes a window late, so what's not heard is asked for again, as a device does.
#![no_std]
#![no_main]

use core::fmt::Write;
use hermes::lorawan::{self, Device, Identity, LoraError, MAX_FRAME, Radio, Received};
use hermes::modem::pipe::{self, Pipe};
use hermes::modem::uart::{self, UartPipe};
use hermes::time::{self, Timeout};

/// The example key of FIPS 197, for tests alone, as `air_peer.py` has.
const APP_KEY: [u8; 16] = [
    0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
];
const TRIES: u32 = 10;

fn device(app_key: [u8; 16], last_dev_nonce: u16) -> Device {
    let identity = Identity {
        dev_eui: [0x00, 0x04, 0xa3, 0x0b, 0x00, 0x1a, 0x2b, 0x3c],
        join_eui: [0x70, 0xb3, 0xd5, 0x7e, 0xd0, 0x00, 0x00, 0x01],
        app_key,
    };
    // Each case has nonces of its own, as the server takes none twice.
    Device::new(identity, Some(last_dev_nonce))
}

/// The radio: lines to `air_peer.py`, which say when things were by this end's clock.
struct Air {
    line: &'static UartPipe,
    /// When the last frame had gone out.
    sent: u64,
    /// Windows opened since.
    windows: u32,
}

/// Formatted text straight onto the line.
struct Text(&'static UartPipe);

impl Write for Text {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        self.0.write(text.as_bytes());
        Ok(())
    }
}

impl Air {
    fn open() -> Self {
        Self {
            line: uart::open().unwrap(),
            sent: 0,
            windows: 0,
        }
    }

    /// The far end's next line.
    fn answer<'l>(&self, line: &'l mut [u8]) -> &'l [u8] {
        let mut at = 0;
        loop {
            let byte = &mut line[at..=at];
            assert_eq!(
                pipe::read(self.line, byte, Timeout::from_millis(60_000)),
                1,
                "nothing from the air"
            );
            if byte[0] == b'\n' {
                return &line[..at];
            }
            at += 1;
        }
    }
}

impl Radio for Air {
    fn transmit(&mut self, frame: &[u8], data_rate: u8, tx_power: u8) {
        let mut text = Text(self.line);
        write!(text, "tx {data_rate} {tx_power} ").unwrap();
        for byte in frame {
            write!(text, "{byte:02x}").unwrap();
        }
        text.write_str("\n").unwrap();
        assert_eq!(self.answer(&mut [0; 8]), b"ok");
        self.windows = 0;
        self.sent = time::uptime_millis();
    }

    fn receive(&mut self, out: &mut [u8], data_rate: u8, window_ms: u64) -> Option<usize> {
        self.windows += 1;
        let opened = time::uptime_millis() - self.sent;
        writeln!(Text(self.line), "rx {opened} {data_rate} {window_ms}").unwrap();
        let mut line = [0; 6 + 2 * MAX_FRAME + 1];
        let Some(frame) = self.answer(&mut line).strip_prefix(b"frame ") else {
            time::sleep(window_ms);
            return None;
        };
        Some(hermes::hex::hex2bin(frame, out).unwrap())
    }
}

/// Sends `payload` until something's heard back, up to [`TRIES`] times.
fn ask(device: &mut Device, air: &mut Air, payload: &[u8], confirmed: bool, out: &mut [u8; MAX_FRAME]) -> Received {
    for _ in 0..TRIES {
        if let Some(received) = lorawan::send(device, air, 2, payload, confirmed, out).unwrap() {
            return received;
        }
    }
    panic!("nothing heard in {TRIES} tries");
}

hermes::ktest! {
    // RX1, two seconds after an uplink and a data rate below it, by this server's JoinAccept.
    fn joins_and_has_every_kind_of_exchange() {
        let mut air = Air::open();
        let mut device = device(APP_KEY, 100);
        let mut out = [0; MAX_FRAME];
        assert_eq!(lorawan::send(&mut device, &mut air, 2, b"x", false, &mut out), Err(LoraError::NotJoined));
        lorawan::join(&mut device, &mut air, TRIES).unwrap();
        assert_eq!(device.dev_addr(), Some(0x2601_1bda));
        assert_eq!(device.rx_settings(), Some((3, 1)));

        let echo = ask(&mut device, &mut air, b"echo hello, network", false, &mut out);
        assert_eq!(echo, Received { port: Some(2), length: 14, confirmed: false, ack: false });
        assert_eq!(&out[..14], b"krowten ,olleh");
        assert_eq!(air.windows, 1, "RX2 was opened after RX1 had brought the answer");

        let wanted = ask(&mut device, &mut air, b"confirm-me", false, &mut out);
        assert!(wanted.confirmed && !wanted.ack);
        // This acknowledges that, which the server counts, and is acknowledged itself.
        let ack = ask(&mut device, &mut air, b"please ack", true, &mut out);
        assert_eq!(ack, Received { port: None, length: 0, confirmed: false, ack: true });

        // SF7 from here, so RX1, one rate below, has 15 ms to open in and not 237.
        ask(&mut device, &mut air, b"adr", false, &mut out);
        assert_eq!((device.data_rate(), device.tx_power()), (5, 3));
        let echo = ask(&mut device, &mut air, b"echo faster", false, &mut out);
        assert_eq!(&out[..echo.length], b"retsaf");
    }

    fn rx2_opens_unless_rx1_brought_something_of_this_devices() {
        let mut air = Air::open();
        let mut device = device(APP_KEY, 200);
        let mut out = [0; MAX_FRAME];
        lorawan::join(&mut device, &mut air, TRIES).unwrap();
        let later = ask(&mut device, &mut air, b"later in rx2", false, &mut out);
        assert_eq!(&out[..later.length], b"2xr ni");
        assert_eq!(air.windows, 2);
        // Another device's frame in RX1, whose address isn't this one's, then this one's in RX2.
        let after = ask(&mut device, &mut air, b"stray after another's", false, &mut out);
        assert_eq!(&out[..after.length], b"s'rehtona retfa");
        assert_eq!(air.windows, 2);
        // One in RX1 with this one's address, and the next count, that the network never sent.
        let after = ask(&mut device, &mut air, b"forged after a lie", false, &mut out);
        assert_eq!(&out[..after.length], b"eil a retfa");
        assert_eq!(air.windows, 2);
        // MAC commands on port 0 are done, and not the application's to see.
        let done = ask(&mut device, &mut air, b"adr on port 0", false, &mut out);
        assert_eq!(done, Received { port: None, length: 0, confirmed: false, ack: false });
        assert_eq!((device.data_rate(), device.tx_power()), (5, 3));
        // Both windows, and nothing in either.
        let before = time::uptime_millis();
        assert_eq!(lorawan::send(&mut device, &mut air, 2, b"quiet", false, &mut out), Ok(None));
        assert_eq!(air.windows, 2);
        assert!(time::uptime_millis() - before >= 3_000, "RX2 opens three seconds after an uplink");
    }

    fn a_join_with_the_wrong_key_is_never_answered() {
        let mut air = Air::open();
        let mut key = APP_KEY;
        key[0] ^= 1;
        let mut device = device(key, 300);
        assert_eq!(lorawan::join(&mut device, &mut air, 1), Err(LoraError::NotJoined));
        assert_eq!(air.windows, 2);
        assert!(!device.is_joined());
    }
}

hermes::ktest_main!("lorawan");
