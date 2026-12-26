//! Modbus TCP with both ends in this image on loopback. `kcore`'s tests hold the protocol up against the
//! specification's own examples. This is only that it goes over a socket, and nobody else's server has met it.
#![no_std]
#![no_main]

use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use hermes::modbus::{Device, Exception, ModbusError};
use hermes::net::SocketError;
use hermes::net::modbus::{Client, Error, serve_connection};
use hermes::net::socket::TcpListener;
use hermes::sync::Semaphore;
use hermes::time::Timeout;

const LONG: Timeout = Timeout::from_millis(30_000);
const SERVER: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 502);
const SILENT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 503);

static READY: Semaphore = Semaphore::new(0, 1);

// Sixteen registers, where the last says it's broken.
struct Registers([u16; 16]);

impl Device for Registers {
    fn read_holding_register(&mut self, address: u16) -> Result<u16, Exception> {
        self.0
            .get(usize::from(address))
            .copied()
            .ok_or(Exception::IllegalAddress)
    }
    fn write_holding_register(&mut self, address: u16, value: u16) -> Result<(), Exception> {
        if address == 15 {
            return Err(Exception::DeviceFailure);
        }
        *self.0.get_mut(usize::from(address)).ok_or(Exception::IllegalAddress)? = value;
        Ok(())
    }
}

fn server() {
    let listener = TcpListener::bind(SERVER, 1).unwrap();
    READY.give();
    let (mut stream, _) = listener.accept(LONG).unwrap();
    let mut device = Registers([0; 16]);
    device.0[3] = 0xbeef;
    serve_connection(&mut stream, &mut device, LONG).unwrap();
}

hermes::thread!(SERVER_THREAD, stack = 32768, priority = 12, server);

hermes::ktest! {
    fn reads_and_writes_and_is_told_no() {
        SERVER_THREAD.start();
        READY.take(LONG).unwrap();
        let mut client = Client::connect(SERVER, 1, LONG).unwrap();
        let mut out = [0; 2];
        assert_eq!(client.read_holding_registers(3, &mut out, LONG), Ok(2));
        assert_eq!(out, [0xbeef, 0]);
        client.write_registers(4, &[7, 8, 9], LONG).unwrap();
        let mut out = [0; 3];
        client.read_holding_registers(4, &mut out, LONG).unwrap();
        assert_eq!(out, [7, 8, 9]);
        assert_eq!(client.read_holding_registers(100, &mut out, LONG), Err(Error::Modbus(ModbusError::Exception(2))));
        assert_eq!(client.write_registers(15, &[1], LONG), Err(Error::Modbus(ModbusError::Exception(4))));
        drop(client);
        SERVER_THREAD.join();
    }

    fn a_request_that_got_no_answer_is_the_last_one() {
        // Whoever connects is left waiting.
        let listener = TcpListener::bind(SILENT, 1).unwrap();
        let mut client = Client::connect(SILENT, 1, LONG).unwrap();
        let soon = Timeout::from_millis(100);
        assert_eq!(client.write_register(1, 2, soon), Err(Error::Socket(SocketError::TimedOut)));
        // Its answer would be taken for this one's.
        assert_eq!(client.write_register(3, 4, soon), Err(Error::Closed));
        drop(client);
        let (mut stream, _) = listener.accept(LONG).unwrap();
        let mut heard = [0; 64];
        let count = stream.read_full(&mut heard, LONG).unwrap();
        assert_eq!(heard[..count], [0, 1, 0, 0, 0, 6, 1, 6, 0, 1, 0, 2]);
    }
}

hermes::ktest_main!("net_modbus");
