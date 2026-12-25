//! A TPM 2.0 behind the TIS's FIFO interface in memory: on a PC at 0xfed4_0000, QEMU's `tpm-tis`, and on
//! Arm's virt wherever the platform bus puts `tpm-tis-device`, which the devicetree says. The interface's
//! state machine is `hermes_kcore::tpm::tis`'s. Nothing interrupts: each state is looked for, a
//! `TPM_TIS_POLL_USEC` apart, for `TPM_TIS_TIMEOUT_MS` at most, each wait its own. The waiting's done by
//! spinning, which is why an interrupt handler's turned away.
//!
//! The device's `init` finds the interface, takes locality 0 and sends TPM2_Startup of a cleared state,
//! which firmware before it may have sent already: that's no failure, and `started_by_firmware` says so.

use super::{Tpm, TpmError};
use crate::bus::{BusLock, Mmio, busy_wait_us};
use core::sync::atomic::{AtomicBool, Ordering};
use hermes_kcore::regs::Regs;
use hermes_kcore::tpm::tis::{Identity, Tis, TisBus};
use hermes_kcore::tpm::{SHA256_SIZE, Tpm2, Wait};

unsafe extern "Rust" {
    /// Whether the caller's an interrupt handler: drivers are below the kernel, which knows.
    safe fn hermes_driver_in_isr() -> bool;
}

/// The interface's registers.
#[derive(Clone, Copy)]
pub struct Registers(pub usize);

impl TisBus for Registers {
    fn read8(&mut self, offset: usize) -> u8 {
        // SAFETY: made from the node's `reg` in the devicetree, and the interface's logic only uses offsets
        // inside a locality's 4 KiB. A byte is the register's whole width, and reading the FIFO a word at a
        // time would take four bytes out of it.
        unsafe { ((self.0 + offset) as *const u8).read_volatile() }
    }

    fn write8(&mut self, offset: usize, value: u8) {
        // SAFETY: as in `read8`.
        unsafe { ((self.0 + offset) as *mut u8).write_volatile(value) }
    }

    fn read32(&mut self, offset: usize) -> u32 {
        Mmio(self.0).read(offset)
    }

    fn write32(&mut self, offset: usize, value: u32) {
        Mmio(self.0).write(offset, value);
    }
}

/// Looks again every `TPM_TIS_POLL_USEC`, until `TPM_TIS_TIMEOUT_MS` have gone by since the wait began.
struct Polled {
    left: u32,
}

const POLL_US: u32 = hermes_config::TPM_TIS_POLL_USEC;
const POLLS: u32 = hermes_config::TPM_TIS_TIMEOUT_MS.saturating_mul(1000) / POLL_US;

impl Wait for Polled {
    fn begin(&mut self) {
        self.left = POLLS;
    }

    fn wait(&mut self) -> bool {
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        busy_wait_us(POLL_US);
        true
    }
}

fn polled() -> Polled {
    Polled { left: POLLS }
}

pub struct TpmTis {
    tpm: BusLock<Tpm2<Tis<Registers>>>,
    already_started: AtomicBool,
}

impl TpmTis {
    pub const fn new(base: usize) -> Self {
        Self {
            tpm: BusLock::new(Tpm2::new(Tis::new(Registers(base)))),
            already_started: AtomicBool::new(false),
        }
    }

    fn with<R>(
        &self,
        f: impl FnOnce(&mut Tpm2<Tis<Registers>>, &mut Polled) -> Result<R, TpmError>,
    ) -> Result<R, TpmError> {
        if hermes_driver_in_isr() {
            return Err(TpmError::Busy);
        }
        let mut tpm = self.tpm.lock().ok_or(TpmError::Busy)?;
        f(&mut tpm, &mut polled())
    }

    /// Finds the interface and starts the TPM.
    pub fn start(&self) -> Result<(), TpmError> {
        self.with(|tpm, wait| {
            tpm.transport().start(wait)?;
            let ours = tpm.startup(false, wait)?;
            self.already_started.store(!ours, Ordering::Relaxed);
            Ok(())
        })
    }
}

impl Tpm for TpmTis {
    fn identity(&self) -> Result<Identity, TpmError> {
        self.with(|tpm, _| tpm.transport().identity().ok_or(TpmError::NoDevice))
    }

    fn started_by_firmware(&self) -> bool {
        self.already_started.load(Ordering::Relaxed)
    }

    fn manufacturer(&self) -> Result<[u8; 4], TpmError> {
        self.with(|tpm, wait| tpm.manufacturer(wait))
    }

    fn get_random(&self, buffer: &mut [u8]) -> Result<(), TpmError> {
        self.with(|tpm, wait| tpm.get_random(buffer, wait))
    }

    fn pcr_extend(&self, pcr: u32, digest: &[u8; SHA256_SIZE]) -> Result<(), TpmError> {
        self.with(|tpm, wait| tpm.pcr_extend(pcr, digest, wait))
    }

    fn pcr_read(&self, pcr: u32) -> Result<[u8; SHA256_SIZE], TpmError> {
        self.with(|tpm, wait| tpm.pcr_read(pcr, wait))
    }

    fn shutdown(&self, saved_state: bool) -> Result<(), TpmError> {
        self.with(|tpm, wait| tpm.shutdown(saved_state, wait))
    }
}

macro_rules! define_tpm_tis {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use hermes_kcore::device::Device;

            pub static TPM: TpmTis = TpmTis::new(hermes_dt::nodes::$node::REG_ADDR);
            static API: crate::tpm::TpmRef = &TPM;

            fn init(_device: &'static Device) -> Result<(), i32> {
                TPM.start().map_err(crate::tpm::errno)
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PostKernel,
                init = init,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_tcg_tpm_tis_mmio!(define_tpm_tis);
