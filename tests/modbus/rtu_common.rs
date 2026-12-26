// What both ends of the RTU tests are told: tools/modem_peer/modbus_rtu_peer.py has the same.

use hermes::modbus_serial::Line;
use hermes::time::Timeout;

const UNIT: u8 = 17;
/// Slow enough for the quiet that ends a frame, 128 ms, to be more than a host that's busy leaves between two bytes of
/// one. QEMU's line has no speed of its own.
const BAUD: u32 = 300;
const LONG: Timeout = Timeout::from_millis(60_000);

fn line() -> Line {
    Line::new(hermes::modem::uart::open().unwrap(), BAUD).unwrap()
}
