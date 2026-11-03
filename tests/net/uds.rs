//! UDS, a tester against an ECU over ISO-TP, each on a thread: through the loopback controller on every board,
//! and on `qemu_versal` from one CANFD controller to the other with CAN FD frames. The ECU's firmware goes into a
//! flash partition, which is the kernel's flash map on RAM that keeps to flash's rules. The rules are tested on
//! the host, against the standard.
#![no_std]
#![no_main]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use hermes::can::{self, Filter, Frame, Id, Mode};
use hermes::isotp::{Channel, Options};
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::uds::{
    Application, Client, Context, Error, FlashDownload, Nrc, Progress, Served, Server, Session, Timing, XorAlgorithm,
    serve,
};
use hermes_drivers::can::CanRef;

#[cfg(not(target_has_atomic = "ptr"))]
use hermes_arch_api::atomic::*;

const TESTER_ID: Id = Id::Standard(0x7e0);
const ECU_ID: Id = Id::Standard(0x7e8);
const SECRET: [u8; 4] = [0xde, 0xad, 0xbe, 0xef];
const VIN: &[u8] = b"WVWZZZ1JZXW000001";
const FLASH_BASE: u32 = 0x0800_0000;
/// The longest request the ECU takes: a block of 512 bytes, its counter and the service.
const REQUEST: usize = 514;
const S3_MS: u32 = 400;

fn controllers() -> (CanRef, CanRef) {
    match (can::get("can0"), can::get("can1")) {
        (Some(a), Some(b)) => (a, b),
        _ => {
            let loopback = can::get("loopback0").expect("the overlay has one or the other");
            (loopback, loopback)
        }
    }
}

fn two_controllers() -> bool {
    can::get("can1").is_some()
}

/// CAN FD where there are two of Versal's controllers, and classic frames on the loopback one.
fn options() -> Options {
    if two_controllers() {
        Options::FD
    } else {
        Options::CLASSIC
    }
}

fn start_controllers() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.load(SeqCst) {
        return;
    }
    STARTED.store(true, SeqCst);
    let (a, b) = controllers();
    let both = [a, b];
    let count = if two_controllers() { 2 } else { 1 };
    for can in &both[..count] {
        can.set_mode(if count == 1 { Mode::Loopback } else { Mode::Normal })
            .unwrap();
        can.set_bitrate(500_000).unwrap();
        if count == 2 {
            can.set_fd_mode(true).unwrap();
            can.set_bitrate_data(2_000_000).unwrap();
        }
        can.start().unwrap();
    }
}

/// The ECU: a VIN, a name that can be written once unlocked, and a routine that checks a download's CRC, taking
/// a few looks to, so the tester's told "response pending".
struct Ecu {
    name: [u8; 16],
    name_length: usize,
    flash: FlashDownload,
    checking: u32,
}

impl Application for Ecu {
    fn read_data(&mut self, _context: Context, identifier: u16, out: &mut [u8]) -> Result<usize, Nrc> {
        let data: &[u8] = match identifier {
            0xf190 => VIN,
            0xf18c => &self.name[..self.name_length],
            _ => return Err(Nrc::RequestOutOfRange),
        };
        out.get_mut(..data.len())
            .ok_or(Nrc::ResponseTooLong)?
            .copy_from_slice(data);
        Ok(data.len())
    }

    fn write_data(&mut self, context: Context, identifier: u16, data: &[u8]) -> Result<(), Nrc> {
        if identifier != 0xf18c {
            return Err(Nrc::RequestOutOfRange);
        }
        if context.unlocked.is_none() {
            return Err(Nrc::SecurityAccessDenied);
        }
        if data.len() > self.name.len() {
            return Err(Nrc::IncorrectMessageLength);
        }
        self.name[..data.len()].copy_from_slice(data);
        self.name_length = data.len();
        Ok(())
    }

    fn routine(
        &mut self,
        _context: Context,
        control: u8,
        identifier: u16,
        _data: &[u8],
        out: &mut [u8],
    ) -> Result<Progress<usize>, Nrc> {
        if identifier != 0x0202 || control != 1 {
            return Err(Nrc::RequestOutOfRange);
        }
        self.checking += 1;
        if self.checking < 3 {
            return Ok(Progress::Pending);
        }
        self.checking = 0;
        let (start, size) = self.flash.image();
        let mut crc = 0;
        let mut chunk = [0; 64];
        let mut at = 0;
        while at < size {
            let length = chunk.len().min(size - at);
            self.flash.read(start + at, &mut chunk[..length])?;
            crc = hermes::crc::crc32_ieee_update(crc, &chunk[..length]);
            at += length;
        }
        out[..4].copy_from_slice(&crc.to_be_bytes());
        Ok(Progress::Done(4))
    }

    fn reset(&mut self, context: Context, kind: u8) -> Result<(), Nrc> {
        // Not while it's being programmed.
        if context.session == Session::Programming && kind != 1 {
            return Err(Nrc::ConditionsNotCorrect);
        }
        Ok(())
    }

    fn download_start(&mut self, context: Context, address: u32, size: u32) -> Result<Progress<()>, Nrc> {
        if context.unlocked.is_none() {
            return Err(Nrc::SecurityAccessDenied);
        }
        self.flash.start(address, size)
    }

    fn download_write(&mut self, offset: u32, data: &[u8]) -> Result<Progress<()>, Nrc> {
        self.flash.write(offset, data)
    }

    fn download_finish(&mut self) -> Result<Progress<()>, Nrc> {
        self.flash.finish()
    }
}

static ECU_CHANNEL: Channel = Channel::new();
static TESTER_CHANNEL: Channel = Channel::new();
static LISTENING: Semaphore = Semaphore::new(0, 1);
static STOP: AtomicBool = AtomicBool::new(false);
static RESETS: AtomicU32 = AtomicU32::new(0);
static LAST_RESET: AtomicU32 = AtomicU32::new(0);

fn ecu() {
    let open = ECU_CHANNEL
        .open_with(controllers().1, ECU_ID, TESTER_ID, options())
        .unwrap();
    let ecu = Ecu {
        name: [0; 16],
        name_length: 0,
        flash: FlashDownload::new("firmware", FLASH_BASE),
        checking: 0,
    };
    let timing = Timing {
        s3_ms: S3_MS,
        ..Timing::DEFAULT
    };
    let mut server: Server<Ecu, XorAlgorithm, REQUEST> = Server::new(ecu, XorAlgorithm::new(SECRET, 1), timing);
    let mut request = [0; REQUEST];
    let mut response = [0; 128];
    LISTENING.give();
    loop {
        match serve(&open, &mut server, &mut request, &mut response, &|| STOP.load(SeqCst)) {
            Served::Stopped => return,
            // A real ECU would go through its reset here, and come back in the default session.
            Served::Reset(kind) => {
                LAST_RESET.store(u32::from(kind), SeqCst);
                RESETS.store(RESETS.load(SeqCst) + 1, SeqCst);
                server = Server::new(
                    core::mem::replace(
                        server.app(),
                        Ecu {
                            name: [0; 16],
                            name_length: 0,
                            flash: FlashDownload::new("firmware", FLASH_BASE),
                            checking: 0,
                        },
                    ),
                    XorAlgorithm::new(SECRET, 1),
                    timing,
                );
            }
        }
    }
}

hermes::thread!(ECU_THREAD, stack = 16384, priority = 12, ecu);

/// How many "response pending" answers have gone by, as frames on the tester's controller.
static PENDING_SEEN: AtomicU32 = AtomicU32::new(0);

fn watch(frame: &Frame, _arg: usize) {
    if frame.bytes().get(1..4) == Some(&[0x7f, 0x31, 0x78]) {
        PENDING_SEEN.store(PENDING_SEEN.load(SeqCst) + 1, SeqCst);
    }
}

/// The ECU going on its thread, and a tester's channel to it, for the length of one test.
fn with_tester(body: impl FnOnce(&Client)) {
    start_controllers();
    STOP.store(false, SeqCst);
    ECU_THREAD.start();
    LISTENING.take(Timeout::from_millis(10_000)).unwrap();
    let open = TESTER_CHANNEL
        .open_with(controllers().0, TESTER_ID, ECU_ID, options())
        .unwrap();
    let watcher = controllers().0.add_rx_filter(Filter::exact(ECU_ID), watch, 0).unwrap();
    let client = Client::new(&open);
    body(&client);
    controllers().0.remove_rx_filter(watcher).unwrap();
    STOP.store(true, SeqCst);
    ECU_THREAD.join();
}

fn key(level: u8, seed: &[u8], out: &mut [u8]) -> usize {
    out[..4].copy_from_slice(&XorAlgorithm::key_for(SECRET, level, seed));
    4
}

fn wrong_key(_level: u8, _seed: &[u8], out: &mut [u8]) -> usize {
    out[..4].copy_from_slice(&[1, 2, 3, 4]);
    4
}

fn image_byte(at: usize) -> u8 {
    (at * 31 + (at >> 8)) as u8
}

static IMAGE: [u8; 3000] = {
    let mut image = [0; 3000];
    let mut at = 0;
    while at < image.len() {
        image[at] = (at * 31 + (at >> 8)) as u8;
        at += 1;
    }
    image
};

hermes::ktest! {
    fn the_vin_is_read_in_the_default_session() {
        with_tester(|client| {
            let mut vin = [0; 32];
            let length = client.read_data(0xf190, &mut vin).unwrap();
            assert_eq!(&vin[..length], VIN);
            assert_eq!(client.read_data(0x1234, &mut vin), Err(Error::Negative(Nrc::RequestOutOfRange)));
        });
    }

    fn writing_needs_the_extended_session_and_the_key() {
        with_tester(|client| {
            assert_eq!(client.write_data(0xf18c, b"x"), Err(Error::Negative(Nrc::SecurityAccessDenied)));
            assert_eq!(
                client.unlock(1, &key),
                Err(Error::Negative(Nrc::ServiceNotSupportedInActiveSession))
            );
            client.session(Session::Extended).unwrap();
            assert_eq!(client.unlock(1, &wrong_key), Err(Error::Negative(Nrc::InvalidKey)));
            client.unlock(1, &key).unwrap();
            client.write_data(0xf18c, b"HERMES ECU").unwrap();
            let mut name = [0; 16];
            let length = client.read_data(0xf18c, &mut name).unwrap();
            assert_eq!(&name[..length], b"HERMES ECU");
            // Asked again, it's unlocked already, which a seed of zeros says.
            client.unlock(1, &wrong_key).unwrap();
            client.session(Session::Default).unwrap();
        });
    }

    fn a_session_ends_after_s3_unless_the_tester_is_present() {
        with_tester(|client| {
            let mut out = [0; 8];
            client.session(Session::Extended).unwrap();
            // Kept going for three times S3.
            for _ in 0..12 {
                hermes::time::sleep(u64::from(S3_MS) / 4);
                client.tester_present().unwrap();
            }
            client.unlock(1, &key).unwrap();
            // And then let go.
            hermes::time::sleep(u64::from(S3_MS) * 2);
            assert_eq!(
                client.routine(1, 0x0202, &[], &mut out),
                Err(Error::Negative(Nrc::ServiceNotSupportedInActiveSession))
            );
            assert_eq!(client.write_data(0xf18c, b"x"), Err(Error::Negative(Nrc::SecurityAccessDenied)));
        });
    }

    fn firmware_goes_into_flash_and_its_crc_is_checked() {
        with_tester(|client| {
            client.session(Session::Extended).unwrap();
            // Not straight from the default session, and not without the key.
            client.session(Session::Programming).unwrap();
            assert_eq!(
                client.download(FLASH_BASE, &IMAGE),
                Err(Error::Negative(Nrc::SecurityAccessDenied))
            );
            client.unlock(1, &key).unwrap();
            // Outside the partition.
            assert_eq!(
                client.download(FLASH_BASE + 0x10_0000, &IMAGE),
                Err(Error::Negative(Nrc::RequestOutOfRange))
            );
            let blocks = client.download(FLASH_BASE, &IMAGE).unwrap();
            assert_eq!(blocks, IMAGE.len().div_ceil(512));
            PENDING_SEEN.store(0, SeqCst);
            let mut crc = [0; 4];
            assert_eq!(client.routine(1, 0x0202, &[], &mut crc).unwrap(), 4);
            assert_eq!(u32::from_be_bytes(crc), hermes::crc::crc32_ieee(&IMAGE));
            assert!(PENDING_SEEN.load(SeqCst) >= 1, "the ECU said it was still working");
            assert_eq!(image_byte(2999), IMAGE[2999]);
            // A second image over the whole of the first, which has to be erased again, block by block.
            let mut second = [0u8; 3000];
            for (at, byte) in second.iter_mut().enumerate() {
                *byte = !IMAGE[at];
            }
            client.download(FLASH_BASE, &second).unwrap();
            client.routine(1, 0x0202, &[], &mut crc).unwrap();
            assert_eq!(u32::from_be_bytes(crc), hermes::crc::crc32_ieee(&second));
            client.session(Session::Default).unwrap();
        });
    }

    fn a_reset_is_answered_and_the_ecu_comes_back_in_the_default_session() {
        with_tester(|client| {
            let before = RESETS.load(SeqCst);
            client.session(Session::Extended).unwrap();
            client.unlock(1, &key).unwrap();
            client.reset(1).unwrap();
            // The server's started again by now, or soon: its answer to this says so.
            let mut vin = [0; 32];
            client.read_data(0xf190, &mut vin).unwrap();
            assert_eq!(RESETS.load(SeqCst), before + 1);
            assert_eq!(LAST_RESET.load(SeqCst), 1);
            assert_eq!(client.write_data(0xf18c, b"x"), Err(Error::Negative(Nrc::SecurityAccessDenied)));
            assert_eq!(client.reset(9), Err(Error::Negative(Nrc::SubFunctionNotSupported)));
        });
    }
}

hermes::ktest_main!("uds");
