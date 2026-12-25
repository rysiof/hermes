//! The one that asks on a Modbus RTU line, with pymodbus's server as the unit asked:
//! `tools/modem_peer/modbus_rtu_peer.py`, which judges what's been written to it.
#![no_std]
#![no_main]

use hermes::modbus_serial::{BROADCAST, Device, Error, ModbusError};
use hermes::modem::pipe::Pipe;
use hermes::sync::Semaphore;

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
        let line = Line::new(&BABBLE, BAUD);
        assert_eq!(line.read_coils(UNIT, 0, &mut [false], NO), Err(Error::TimedOut));
        assert_eq!(line.serve(UNIT, &mut Nothing, NO), Err(Error::TimedOut));
    }
}

hermes::ktest_main!("modbus_rtu_client");
