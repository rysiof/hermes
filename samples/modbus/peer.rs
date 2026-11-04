//! Modbus TCP with pymodbus at the other end, both ways round: a PLC here that pymodbus's client polls and sets
//! by every function code the PLC has, and then this image's client on pymodbus's server.
//!
//! The PLC is a tank's controls: a setpoint, mode and alarm limit in holding registers, a count of writes taken,
//! the temperature, pressure and flow in input registers, eight outputs in coils, and four sensors in discrete
//! inputs. On QEMU, pymodbus is on the host's side of a tap device: see tools/indnet_peer/modbus_peer.py.
//!
//!     bazel test //samples/modbus:modbus_pymodbus_test_qemu_x86_64
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::modbus::{Device, Exception, ModbusError};
use hermes::net::Ipv4Config;
use hermes::net::modbus::{Client, Error, serve_connection};
use hermes::net::socket::TcpListener;
use hermes::time::Timeout;
use hermes::{ExitCode, println, time};

const WAIT: Timeout = Timeout::from_millis(60_000);
const ADDRESS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const PYMODBUS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 5020);
const UNIT: u8 = 1;

const SETPOINT: u16 = 0;
const MODE: u16 = 1;
const ALARM: u16 = 2;
const WRITES: u16 = 3;
const SETPOINT_RANGE: core::ops::RangeInclusive<u16> = 50..=900;

struct Plc {
    holding: [u16; 4],
    input: [u16; 3],
    coils: [bool; 8],
    sensors: [bool; 4],
}

impl Device for Plc {
    fn read_coil(&mut self, address: u16) -> Result<bool, Exception> {
        self.coils
            .get(usize::from(address))
            .copied()
            .ok_or(Exception::IllegalAddress)
    }

    fn read_discrete_input(&mut self, address: u16) -> Result<bool, Exception> {
        self.sensors
            .get(usize::from(address))
            .copied()
            .ok_or(Exception::IllegalAddress)
    }

    fn read_holding_register(&mut self, address: u16) -> Result<u16, Exception> {
        self.holding
            .get(usize::from(address))
            .copied()
            .ok_or(Exception::IllegalAddress)
    }

    fn read_input_register(&mut self, address: u16) -> Result<u16, Exception> {
        self.input
            .get(usize::from(address))
            .copied()
            .ok_or(Exception::IllegalAddress)
    }

    fn write_coil(&mut self, address: u16, value: bool) -> Result<(), Exception> {
        *self
            .coils
            .get_mut(usize::from(address))
            .ok_or(Exception::IllegalAddress)? = value;
        Ok(())
    }

    fn write_holding_register(&mut self, address: u16, value: u16) -> Result<(), Exception> {
        match address {
            SETPOINT if !SETPOINT_RANGE.contains(&value) => return Err(Exception::IllegalValue),
            MODE if value > 2 => return Err(Exception::IllegalValue),
            SETPOINT | MODE | ALARM => self.holding[usize::from(address)] = value,
            // The count of writes is only read.
            _ => return Err(Exception::IllegalAddress),
        }
        self.holding[usize::from(WRITES)] += 1;
        Ok(())
    }
}

struct Bits<'a>(&'a [bool]);

impl core::fmt::Display for Bits<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for bit in self.0 {
            f.write_str(if *bit { "1" } else { "0" })?;
        }
        Ok(())
    }
}

fn exception(result: Result<usize, Error>) -> &'static str {
    match result {
        Err(Error::Modbus(ModbusError::Exception(2))) => "refused: illegal data address",
        Err(_) => "failed",
        Ok(_) => "accepted",
    }
}

fn plc() {
    let mut plc = Plc {
        holding: [200, 1, 800, 0],
        input: [215, 1013, 42],
        coils: [false; 8],
        sensors: [true, false, true, false],
    };
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 502), 1).unwrap();
    println!("PLC listening on {}:502", ADDRESS);
    let (mut stream, from) = listener.accept(WAIT).unwrap();
    println!("pymodbus connected from {}", from.ip());
    serve_connection(&mut stream, &mut plc, WAIT).unwrap();
    println!(
        "pymodbus gone: setpoint {}, mode {}, alarm {}, {} writes taken, coils {}",
        plc.holding[0],
        plc.holding[1],
        plc.holding[2],
        plc.holding[3],
        Bits(&plc.coils)
    );
}

fn client() {
    // pymodbus's server is up once its client's done with the PLC, and refuses until then.
    let mut client = loop {
        match Client::connect(PYMODBUS, UNIT, WAIT) {
            Ok(client) => break client,
            Err(_) => time::sleep(200),
        }
    };
    println!("connected to pymodbus's server at {}", PYMODBUS);
    let mut input = [0; 3];
    client.read_input_registers(0, &mut input, WAIT).unwrap();
    let mut holding = [0; 3];
    client.read_holding_registers(0, &mut holding, WAIT).unwrap();
    let mut coils = [false; 8];
    client.read_coils(0, &mut coils, WAIT).unwrap();
    let mut inputs = [false; 4];
    client.read_discrete_inputs(0, &mut inputs, WAIT).unwrap();
    println!(
        "read: input registers {:?}, holding registers {:?}, coils {}, discrete inputs {}",
        input,
        holding,
        Bits(&coils),
        Bits(&inputs)
    );
    client.write_register(10, 4242, WAIT).unwrap();
    client.write_registers(20, &[111, 222, 333], WAIT).unwrap();
    client.write_coil(5, true, WAIT).unwrap();
    let mut back = [0; 3];
    client.read_holding_registers(20, &mut back, WAIT).unwrap();
    client.read_coils(0, &mut coils, WAIT).unwrap();
    println!(
        "wrote: register 10, registers 20 to 22 read back as {:?}, coils now {}",
        back,
        Bits(&coils)
    );
    let mut beyond = [0; 1];
    println!(
        "read of register 1000: {}",
        exception(client.read_holding_registers(1000, &mut beyond, WAIT))
    );
}

fn entry() {
    println!("Hermes Modbus TCP sample, with pymodbus as client and as server");
    let interface = hermes::net::attach("eth0").unwrap();
    interface
        .set_ipv4(Some(Ipv4Config {
            address: ADDRESS,
            prefix: 24,
            gateway: None,
            dns: None,
        }))
        .unwrap();
    plc();
    client();
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
