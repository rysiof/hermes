//! A unit on a Modbus RTU line, with pymodbus's client asking: `tools/modem_peer/modbus_rtu_peer.py`, which says what's
//! asked and judges the answers.
#![no_std]
#![no_main]

use hermes::modbus_serial::{Device, Exception};

include!("rtu_common.rs");

const SIZE: usize = 2000;

/// Coils and inputs that begin on and go on every third, and registers that begin as their own address.
struct Plc {
    coils: [bool; SIZE],
    registers: [u16; 200],
    over: bool,
}

/// The register that a write to every unit ends the test with.
const GOODBYE: u16 = 199;

impl Device for Plc {
    fn read_coil(&mut self, address: u16) -> Result<bool, Exception> {
        self.coils
            .get(usize::from(address))
            .copied()
            .ok_or(Exception::IllegalAddress)
    }
    fn read_discrete_input(&mut self, address: u16) -> Result<bool, Exception> {
        Ok(address % 3 == 1)
    }
    fn read_holding_register(&mut self, address: u16) -> Result<u16, Exception> {
        self.registers
            .get(usize::from(address))
            .copied()
            .ok_or(Exception::IllegalAddress)
    }
    fn read_input_register(&mut self, address: u16) -> Result<u16, Exception> {
        Ok(!address)
    }
    fn write_coil(&mut self, address: u16, value: bool) -> Result<(), Exception> {
        *self
            .coils
            .get_mut(usize::from(address))
            .ok_or(Exception::IllegalAddress)? = value;
        Ok(())
    }
    fn write_holding_register(&mut self, address: u16, value: u16) -> Result<(), Exception> {
        self.over |= address == GOODBYE;
        *self
            .registers
            .get_mut(usize::from(address))
            .ok_or(Exception::IllegalAddress)? = value;
        Ok(())
    }
}

hermes::ktest! {
    fn pymodbus_is_answered_until_it_says_goodbye() {
        static mut PLC: Plc = Plc { coils: [false; SIZE], registers: [0; 200], over: false };
        // SAFETY: only this case, which runs once, has it.
        let plc = unsafe { &mut *(&raw mut PLC) };
        for (address, coil) in plc.coils.iter_mut().enumerate() {
            *coil = address % 3 == 0;
        }
        for (address, register) in plc.registers.iter_mut().enumerate() {
            *register = address as u16;
        }
        let line = line();
        let mut asked = [0u32; 256];
        while !plc.over {
            asked[usize::from(line.serve(UNIT, plc, LONG).unwrap())] += 1;
        }
        for function in [1, 2, 3, 4, 5, 6, 15, 16] {
            assert!(asked[function] > 0, "function {function} was never asked");
        }
        assert_eq!(plc.registers[usize::from(GOODBYE)], 0xb1e);
    }
}

hermes::ktest_main!("modbus_rtu_server");
