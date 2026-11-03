//! A Modbus TCP "PLC" and a client that polls and writes it, in one image over loopback:
//!
//! The PLC is a thermostat with four holding registers: a temperature it measures, a setpoint
//! that can be written, whether the heater is on, and how many writes it has taken. A write
//! runs its logic again. The main thread is the client: it polls the registers, changes the
//! setpoint, and shows what the PLC says to a value out of range and to a register it hasn't got.
//!
//!     bazel run //samples/modbus:modbus_qemu_riscv64
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::modbus::{Device, Exception, ModbusError};
use hermes::net::modbus::{Client, Error, serve_connection};
use hermes::net::socket::TcpListener;
use hermes::sync::Semaphore;
use hermes::time::Timeout;
use hermes::{ExitCode, println};

const WAIT: Timeout = Timeout::from_millis(30_000);
const PLC: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 502);
const UNIT: u8 = 1;

// The registers, all in tenths of a degree where they're temperatures.
const TEMPERATURE: u16 = 0;
const SETPOINT: u16 = 1;
const HEATER: u16 = 2;
const WRITES: u16 = 3;
const REGISTERS: usize = 4;
const SETPOINT_RANGE: core::ops::RangeInclusive<u16> = 50..=900;

static READY: Semaphore = Semaphore::new(0, 1);

/// The PLC's memory and its one rule: heat while it's colder than the setpoint.
struct Thermostat {
    registers: [u16; REGISTERS],
}

impl Thermostat {
    fn new() -> Self {
        let mut plc = Self {
            registers: [0; REGISTERS],
        };
        plc.registers[usize::from(TEMPERATURE)] = 215;
        plc.registers[usize::from(SETPOINT)] = 200;
        plc.scan();
        plc
    }

    fn scan(&mut self) {
        let cold = self.registers[usize::from(TEMPERATURE)] < self.registers[usize::from(SETPOINT)];
        self.registers[usize::from(HEATER)] = u16::from(cold);
    }
}

impl Device for Thermostat {
    fn read_holding_register(&mut self, address: u16) -> Result<u16, Exception> {
        self.registers
            .get(usize::from(address))
            .copied()
            .ok_or(Exception::IllegalAddress)
    }

    fn write_holding_register(&mut self, address: u16, value: u16) -> Result<(), Exception> {
        match address {
            SETPOINT if SETPOINT_RANGE.contains(&value) => {
                self.registers[usize::from(SETPOINT)] = value;
                self.registers[usize::from(WRITES)] += 1;
                self.scan();
                Ok(())
            }
            SETPOINT => Err(Exception::IllegalValue),
            // The rest are only read.
            _ => Err(Exception::IllegalAddress),
        }
    }
}

/// Serves one client for as long as it stays connected.
fn plc() {
    let listener = TcpListener::bind(PLC, 1).unwrap();
    READY.give();
    let (mut stream, _) = listener.accept(WAIT).unwrap();
    serve_connection(&mut stream, &mut Thermostat::new(), WAIT).unwrap();
}

hermes::thread!(PLC_THREAD, stack = 16384, priority = 12, plc);

struct Tenths(u16);

impl core::fmt::Display for Tenths {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}.{} C", self.0 / 10, self.0 % 10)
    }
}

fn poll(client: &mut Client) {
    let mut registers = [0; REGISTERS];
    client
        .read_holding_registers(TEMPERATURE, &mut registers, WAIT)
        .unwrap();
    let [temperature, setpoint, heater, writes] = registers;
    println!(
        "poll: temperature {}, setpoint {}, heater {}, writes taken {}",
        Tenths(temperature),
        Tenths(setpoint),
        if heater == 0 { "off" } else { "on" },
        writes
    );
}

fn refusal(result: Result<(), Error>) -> &'static str {
    match result {
        Err(Error::Modbus(ModbusError::Exception(2))) => "refused: illegal data address",
        Err(Error::Modbus(ModbusError::Exception(3))) => "refused: illegal data value",
        Err(_) => "failed",
        Ok(()) => "accepted",
    }
}

fn entry() {
    println!("Hermes Modbus sample, PLC at {}", PLC);
    PLC_THREAD.start();
    READY.take(WAIT).unwrap();
    let mut client = Client::connect(PLC, UNIT, WAIT).unwrap();
    poll(&mut client);
    for setpoint in [250, 180] {
        client.write_registers(SETPOINT, &[setpoint], WAIT).unwrap();
        println!("wrote setpoint {}", Tenths(setpoint));
        poll(&mut client);
    }
    let result = client.write_registers(SETPOINT, &[2000], WAIT);
    println!("setpoint {}: {}", Tenths(2000), refusal(result));
    let result = client.write_registers(TEMPERATURE, &[0], WAIT);
    println!("write to the temperature: {}", refusal(result));
    let mut beyond = [0; 1];
    let result = client
        .read_holding_registers(REGISTERS as u16, &mut beyond, WAIT)
        .map(drop);
    println!("read of register {}: {}", REGISTERS, refusal(result));
    poll(&mut client);
    drop(client);
    PLC_THREAD.join();
    println!("done");
    hermes::exit(ExitCode::Success);
}

hermes::main!(entry);
