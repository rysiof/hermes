//! The Security Manager Protocol, Vol 3 Part H. Its codes, and pairing's state.

use super::{Address, Buf};

pub mod code {
    pub const PAIRING_REQUEST: u8 = 0x01;
    pub const PAIRING_RESPONSE: u8 = 0x02;
    pub const PAIRING_CONFIRM: u8 = 0x03;
    pub const PAIRING_RANDOM: u8 = 0x04;
    pub const PAIRING_FAILED: u8 = 0x05;
    pub const PAIRING_PUBLIC_KEY: u8 = 0x0c;
    pub const PAIRING_DHKEY_CHECK: u8 = 0x0d;
    pub const SECURITY_REQUEST: u8 = 0x0b;
}

pub mod reason {
    pub const CONFIRM_VALUE_FAILED: u8 = 0x04;
    pub const PAIRING_NOT_SUPPORTED: u8 = 0x05;
    pub const UNSPECIFIED: u8 = 0x08;
    pub const DHKEY_CHECK_FAILED: u8 = 0x0b;
}

pub type SmpPdu = Buf<65>;

/// One pairing, from either end.
#[derive(Clone, Copy)]
pub struct Pairing {
    initiator: bool,
}

impl Pairing {
    pub fn new(initiator: bool, _random: fn(&mut [u8])) -> Self {
        Self { initiator }
    }

    pub fn start(&mut self) -> SmpPdu {
        let _ = self.initiator;
        Buf::from_slice(&[code::PAIRING_FAILED, reason::PAIRING_NOT_SUPPORTED]).unwrap_or_default()
    }

    pub fn receive(
        &mut self,
        _pdu: &[u8],
        _local: Address,
        _peer: Address,
    ) -> (Option<SmpPdu>, Option<Result<(), u8>>) {
        (
            Buf::from_slice(&[code::PAIRING_FAILED, reason::PAIRING_NOT_SUPPORTED]),
            Some(Err(reason::PAIRING_NOT_SUPPORTED)),
        )
    }
}
