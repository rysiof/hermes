//! One-time programmable memory. What it is and SiFive's are in `hermes_kcore::otp`.

use crate::bus::{BusLock, Mmio};
use hermes_kcore::otp::SifiveOtp;
pub use hermes_kcore::otp::{Otp, OtpError};

/// How to find it, by its class alone.
pub type OtpRef = &'static dyn Otp;

pub struct Sifive {
    inner: BusLock<SifiveOtp<Mmio>>,
}

impl Sifive {
    pub const fn new(base: usize) -> Self {
        Self {
            inner: BusLock::new(SifiveOtp::new(Mmio(base))),
        }
    }
}

impl Otp for Sifive {
    fn size(&self) -> usize {
        SifiveOtp::<Mmio>::size()
    }

    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), OtpError> {
        self.inner.lock().ok_or(OtpError::Busy)?.read(offset, out)
    }

    fn program(&self, offset: usize, data: &[u8]) -> Result<(), OtpError> {
        self.inner.lock().ok_or(OtpError::Busy)?.program(offset, data)
    }
}

#[cfg(CONFIG_OTP_SIFIVE)]
macro_rules! define_sifive {
    ($node:ident) => {
        pub mod $node {
            use super::*;

            pub static OTP: Sifive = Sifive::new(hermes_dt::nodes::$node::REG_ADDR);
            static API: OtpRef = &OTP;

            hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, api = &API);
        }
    };
}

#[cfg(CONFIG_OTP_SIFIVE)]
hermes_dt::dt_foreach_okay_sifive_otp0!(define_sifive);
