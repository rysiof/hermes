//! The one that asks on a Modbus RTU line, with pymodbus's server as the unit asked:
//! `tools/modem_peer/modbus_rtu_peer.py`, which judges what's been written to it.
#![no_std]
#![no_main]

use hermes::modbus_serial::{BROADCAST, Device, Error, ModbusError};
use hermes::modem::pipe::Pipe;
use hermes::sync::{Semaphore, SpinLock, Timer};
use hermes::time;
use hermes_kcore::modbus::{MAX_RTU, write_rtu};

include!("rtu_common.rs");

const NO: Timeout = Timeout::from_millis(1000);

/// Asks until pymodbus has its end of the line open.
fn ready() -> Line {
    let line = line();
    for _ in 0..60 {
        if line.read_coils(UNIT, 0, &mut [false], NO).is_ok() {
            return line;
        }
    }
    panic!("nobody on the line");
}

/// A line with something on it that never stops.
struct Babble(Semaphore);

impl Pipe for Babble {
    fn write(&self, data: &[u8]) -> usize {
        data.len()
    }
    fn read(&self, buffer: &mut [u8]) -> usize {
        buffer.fill(0x55);
        buffer.len()
    }
    fn readable(&self) -> &'static Semaphore {
        &BABBLE.0
    }
}

static BABBLE: Babble = Babble(Semaphore::new(0, 1));

/// A line that keeps when each frame was put on it, and after one has what it's been told to have, each a while after the
/// one before.
struct Script {
    readable: Semaphore,
    said: SpinLock<Said>,
}

struct Said {
    /// When each write began, in ticks, and how long it was.
    sent: [(u64, usize); 4],
    count: usize,
    answers: &'static [(u8, &'static [u8])],
    next_at: u64,
}

/// Longer than the quiet that ends a frame.
const BETWEEN_MS: u64 = 300;

impl Script {
    const fn new() -> Self {
        Self {
            readable: Semaphore::new(0, 1),
            said: SpinLock::new(Said {
                sent: [(0, 0); 4],
                count: 0,
                answers: &[],
                next_at: 0,
            }),
        }
    }

    fn sent(&self) -> ([(u64, usize); 4], usize) {
        let said = self.said.lock();
        (said.sent, said.count)
    }
}

impl Pipe for Script {
    fn write(&self, data: &[u8]) -> usize {
        let mut said = self.said.lock();
        let at = said.count;
        said.sent[at] = (time::now(), data.len());
        said.count += 1;
        said.next_at = time::now() + time::millis_to_ticks(BETWEEN_MS);
        data.len()
    }
    fn read(&self, buffer: &mut [u8]) -> usize {
        let mut said = self.said.lock();
        if said.count == 0 || time::now() < said.next_at {
            return 0;
        }
        let Some((&(unit, pdu), rest)) = said.answers.split_first() else {
            return 0;
        };
        said.answers = rest;
        said.next_at = time::now() + time::millis_to_ticks(BETWEEN_MS);
        let mut frame = [0; MAX_RTU];
        let length = write_rtu(unit, pdu, &mut frame).unwrap();
        buffer[..length].copy_from_slice(&frame[..length]);
        length
    }
    fn readable(&self) -> &'static Semaphore {
        &SCRIPT.readable
    }
}

static SCRIPT: Script = Script::new();
/// Has whoever's waiting look again.
static LOOK: Timer = Timer::new(Some(|| SCRIPT.readable.give()));

/// A line with nothing on it but these, by `SCRIPT`, once something's been sent.
fn scripted(answers: &'static [(u8, &'static [u8])]) -> Line {
    let mut said = SCRIPT.said.lock();
    said.count = 0;
    said.answers = answers;
    drop(said);
    LOOK.start(1, 1).unwrap();
    Line::new(&SCRIPT, BAUD).unwrap()
}

struct Nothing;

impl Device for Nothing {}

hermes::ktest! {
    fn each_kind_of_thing_is_read_as_much_as_goes_in_a_frame() {
        let line = ready();
        let mut bits = [false; 2000];
        line.read_coils(UNIT, 0, &mut bits, LONG).unwrap();
        assert!(bits.iter().enumerate().all(|(address, &on)| on == (address % 3 == 0)));
        line.read_discrete_inputs(UNIT, 1, &mut bits[..13], LONG).unwrap();
        assert!(bits[..13].iter().enumerate().all(|(at, &on)| on == ((at + 1) % 3 == 1)));
        let mut words = [0; 125];
        line.read_holding_registers(UNIT, 0, &mut words, LONG).unwrap();
        assert!(words.iter().enumerate().all(|(address, &word)| usize::from(word) == address));
        line.read_input_registers(UNIT, 7, &mut words[..3], LONG).unwrap();
        assert_eq!(words[..3], [!7, !8, !9]);
    }

    fn what_is_written_is_read_back() {
        let line = ready();
        line.write_coil(UNIT, 1501, true, LONG).unwrap();
        line.write_coil(UNIT, 1500, false, LONG).unwrap();
        let mut bits = [false; 3];
        line.read_coils(UNIT, 1500, &mut bits, LONG).unwrap();
        assert_eq!(bits, [false, true, false]);
        line.write_register(UNIT, 150, 0xbeef, LONG).unwrap();
        let most: [u16; 123] = core::array::from_fn(|at| at as u16 * 259);
        line.write_registers(UNIT, 0x200, &most, LONG).unwrap();
        let mut words = [0; 123];
        line.read_holding_registers(UNIT, 0x200, &mut words, LONG).unwrap();
        assert_eq!(words, most);
        // To all the units, and answered by none.
        line.write_register(BROADCAST, 151, 0xb0a, LONG).unwrap();
        line.read_holding_registers(UNIT, 150, &mut words[..2], LONG).unwrap();
        assert_eq!(words[..2], [0xbeef, 0xb0a]);
        // Several at once, and another right behind it.
        line.write_registers(BROADCAST, 160, &[0xace, 0xbad, 0xc0e], LONG).unwrap();
        line.write_register(BROADCAST, 161, 0xdab, LONG).unwrap();
        line.read_holding_registers(UNIT, 160, &mut words[..3], LONG).unwrap();
        assert_eq!(words[..3], [0xace, 0xdab, 0xc0e]);
    }

    fn two_requests_to_every_unit_have_the_quiet_between_them_that_tells_them_apart() {
        let line = scripted(&[]);
        line.write_register(BROADCAST, 1, 2, NO).unwrap();
        line.write_registers(BROADCAST, 1, &[2, 3], NO).unwrap();
        line.write_coil(BROADCAST, 1, true, NO).unwrap();
        // Which nobody's asked, as nobody would answer.
        assert_eq!(line.read_holding_registers(BROADCAST, 1, &mut [0], NO), Err(Error::Invalid));
        assert_eq!(line.read_coils(BROADCAST, 1, &mut [false], NO), Err(Error::Invalid));
        LOOK.stop();
        let (sent, count) = SCRIPT.sent();
        assert_eq!(count, 3);
        assert_eq!(sent.map(|(_, length)| length)[..3], [8, 13, 8]);
        for pair in sent[..3].windows(2) {
            let ((began, length), (next, _)) = (pair[0], pair[1]);
            // Eleven bits a character, and three and a half of them of nothing.
            let least = (length as u64 * 11 * 2 + 77) * 1_000_000 / (2 * BAUD as u64);
            let took = time::ticks_to_micros(next - began);
            assert!(took >= least, "{length} characters and the quiet after them take {least} us, not {took}");
        }
    }

    fn another_unit_s_answer_is_passed_over_and_the_one_asked_is_waited_for() {
        let line = scripted(&[(UNIT + 1, &[3, 2, 0, 1]), (UNIT, &[3, 2, 0, 9])]);
        let mut word = [0];
        line.read_holding_registers(UNIT, 0, &mut word, LONG).unwrap();
        assert_eq!(word, [9]);
        let line = scripted(&[(UNIT + 1, &[3, 2, 0, 1])]);
        assert_eq!(line.read_holding_registers(UNIT, 0, &mut word, NO), Err(Error::TimedOut));
        LOOK.stop();
    }

    fn what_cannot_be_asked_is_an_error() {
        assert!(matches!(Line::new(&SCRIPT, 0), Err(Error::Invalid)));
        let line = scripted(&[(UNIT, &[16, 0, 8, 0, 1])]);
        static mut MANY: [bool; 0x1_0001] = [false; 0x1_0001];
        // SAFETY: only this case, which runs once, has it.
        let many = unsafe { &mut *(&raw mut MANY) };
        assert_eq!(line.read_coils(UNIT, 0, many, NO), Err(Error::Modbus(ModbusError::Malformed)));
        assert_eq!(SCRIPT.sent().1, 0);
        // Told it's set one register, of the two there were.
        assert_eq!(line.write_registers(UNIT, 8, &[1, 2], LONG), Err(Error::Modbus(ModbusError::Malformed)));
        LOOK.stop();
    }

    fn what_it_has_not_got_is_an_exception_and_who_is_not_there_is_silent() {
        let line = ready();
        let refused = line.read_holding_registers(UNIT, 60_000, &mut [0], LONG);
        assert_eq!(refused, Err(Error::Modbus(ModbusError::Exception(2))));
        assert_eq!(line.read_holding_registers(UNIT + 1, 0, &mut [0], NO), Err(Error::TimedOut));
        // And the line's as good as it was.
        line.read_holding_registers(UNIT, 5, &mut [0], LONG).unwrap();
    }

    fn a_line_that_is_never_quiet_is_given_up_on_in_time() {
        let line = Line::new(&BABBLE, BAUD).unwrap();
        assert_eq!(line.read_coils(UNIT, 0, &mut [false], NO), Err(Error::TimedOut));
        assert_eq!(line.serve(UNIT, &mut Nothing, NO), Err(Error::TimedOut));
    }
}

hermes::ktest_main!("modbus_rtu_client");
