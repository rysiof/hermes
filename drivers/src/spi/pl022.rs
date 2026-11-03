//! ARM PL022, as Zephyr's `spi_pl022`. All its decisions are in `hermes_kcore::spi::pl022`.
//!
//! Polled, unless `CONFIG_SPI_PL022_INTERRUPT` has the interrupt move a transaction along while its
//! caller sleeps. Otherwise the interrupt only tells someone the transmit FIFO has room, which is what
//! makes the MPS2's shared lines something that can be tried for real.

use crate::bus::{BusLock, IrqCell, Mmio};
use hermes_kcore::irq::IrqClaim;
use hermes_kcore::pm::PmAction;
use hermes_kcore::spi::pl022::{Pl022, arm_interrupt, take_interrupt};
use hermes_kcore::spi::{ChipSelect, SpiConfig, SpiController, SpiError};

const EBUSY: i32 = 16;

/// Who to tell when there's room, and what to tell them.
type Notify = Option<(fn(usize), usize)>;

pub struct Controller {
    base: usize,
    inner: BusLock<Pl022<Mmio>>,
    notify: IrqCell<Notify>,
    #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
    job: IrqCell<Option<interrupt_driven::Job>>,
    /// Set by the interrupt that finishes a transaction, for its caller to sleep on.
    #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
    done: core::sync::atomic::AtomicU32,
    #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
    interrupts: core::sync::atomic::AtomicU32,
}

impl Controller {
    pub const fn new(base: usize, clock: u32) -> Self {
        Self {
            base,
            inner: BusLock::new(Pl022::new(Mmio(base), clock)),
            notify: IrqCell::new(None),
            #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
            job: IrqCell::new(None),
            #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
            done: core::sync::atomic::AtomicU32::new(0),
            #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
            interrupts: core::sync::atomic::AtomicU32::new(0),
        }
    }

    pub fn init(&self) -> Result<(), SpiError> {
        self.inner.lock().ok_or(SpiError::Busy)?.init()
    }

    /// Calls `handler` once, from an interrupt, when the transmit FIFO has room, which with nothing
    /// being sent is straight away.
    pub fn notify_when_room(&self, handler: fn(usize), arg: usize) {
        self.notify.with(|slot| *slot = Some((handler, arg)));
        self.notify.with(|_| arm_interrupt(&mut Mmio(self.base)));
    }

    pub fn on_interrupt(&self) -> IrqClaim {
        #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
        if let Some(claim) = self.on_job_interrupt() {
            return claim;
        }
        if !self.notify.with(|_| take_interrupt(&mut Mmio(self.base))) {
            return IrqClaim::NotMine;
        }
        if let Some((handler, arg)) = self.notify.with(|slot| slot.take()) {
            handler(arg);
        }
        IrqClaim::Handled
    }

    /// Never waits for the bus, as it can be called with interrupts masked.
    pub fn power(&self, action: PmAction) -> Result<(), i32> {
        let mut port = self.inner.try_lock().ok_or(-EBUSY)?;
        port.set_suspended(matches!(action, PmAction::Suspend | PmAction::TurnOff));
        Ok(())
    }
}

impl SpiController for Controller {
    fn transfer(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        command: &[u8],
        out: &[u8],
        input: &mut [u8],
    ) -> Result<(), SpiError> {
        let mut port = self.inner.lock().ok_or(SpiError::Busy)?;
        #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
        if self.can_wait() {
            let keep_from = command.len() + out.len();
            return self.exchange(&mut port, config, cs, [command, out], input, keep_from);
        }
        port.transfer(config, cs, command, out, input)
    }

    fn transceive(
        &self,
        config: &SpiConfig,
        cs: Option<&dyn ChipSelect>,
        tx: &[u8],
        rx: &mut [u8],
    ) -> Result<(), SpiError> {
        let mut port = self.inner.lock().ok_or(SpiError::Busy)?;
        #[cfg(CONFIG_SPI_PL022_INTERRUPT)]
        if self.can_wait() {
            return self.exchange(&mut port, config, cs, [tx, &[]], rx, 0);
        }
        port.transceive(config, cs, tx, rx)
    }
}

macro_rules! define_pl022 {
    ($node:ident) => {
        pub mod $node {
            use super::*;
            use crate::spi::SpiRef;
            use hermes_kcore::device::Device;

            pub static CONTROLLER: Controller =
                Controller::new(hermes_dt::nodes::$node::REG_ADDR, hermes_dt::nodes::$node::CLOCK_FREQUENCY);
            static API: SpiRef = &CONTROLLER;

            fn init(_device: &'static Device) -> Result<(), i32> {
                CONTROLLER.init().map_err(|_| -19)
            }

            fn power(_device: &'static Device, action: PmAction) -> Result<(), i32> {
                CONTROLLER.power(action)
            }

            pub fn interrupt(_arg: usize) -> IrqClaim {
                CONTROLLER.on_interrupt()
            }

            hermes_kcore::device_define!(
                pub DEVICE,
                node = hermes_dt::nodes::$node,
                level = PreKernel1,
                init = init,
                pm = power,
                api = &API,
            );
        }
    };
}

hermes_dt::dt_foreach_okay_arm_pl022!(define_pl022);

/// Transactions moved by the interrupt, with the caller asleep meanwhile, as Zephyr's
/// `CONFIG_SPI_PL022_INTERRUPT`. A caller that can't sleep, being a handler or with no threads, polls as
/// before.
#[cfg(CONFIG_SPI_PL022_INTERRUPT)]
mod interrupt_driven {
    use super::*;
    use core::sync::atomic::{AtomicU32, Ordering};
    use hermes_kcore::spi::pl022::{Exchange, pending, pump};

    unsafe extern "Rust" {
        safe fn hermes_bus_can_block() -> bool;
        safe fn hermes_bus_block(word: &AtomicU32, value: u32, ms: u32);
        safe fn hermes_bus_wake(word: &AtomicU32);
    }

    /// Longer than any transaction should take: a megabyte at the slowest clock is more.
    const TIMEOUT_MS: u32 = 2000;

    /// A transaction under way: what goes out is `first`, then `second`, then zeros, and what comes back
    /// from frame `keep_from` on goes into `rx`. The caller's buffers, which it's asleep on, and which
    /// nothing touches once this is gone from its cell.
    pub(super) struct Job {
        first: (*const u8, usize),
        second: (*const u8, usize),
        rx: (*mut u8, usize),
        keep_from: usize,
        exchange: Exchange,
    }

    // SAFETY: the buffers are only reached through the cell holding this, and the caller doesn't touch
    // them, or return, until it's empty.
    unsafe impl Send for Job {}

    impl Job {
        fn step(&mut self, regs: &mut Mmio) -> bool {
            let (first, second, rx, keep_from) = (self.first, self.second, self.rx, self.keep_from);
            pump(
                regs,
                &mut self.exchange,
                |at| {
                    // SAFETY: each index is checked against its buffer's length, which is still the caller's.
                    unsafe {
                        if at < first.1 {
                            *first.0.add(at)
                        } else if at - first.1 < second.1 {
                            *second.0.add(at - first.1)
                        } else {
                            0
                        }
                    }
                },
                |at, byte| {
                    if at >= keep_from && at - keep_from < rx.1 {
                        // SAFETY: as above.
                        unsafe { *rx.0.add(at - keep_from) = byte }
                    }
                },
            )
        }
    }

    impl Controller {
        /// How many interrupts have moved a transaction along, since boot.
        pub fn interrupts(&self) -> u32 {
            self.interrupts.load(Ordering::Relaxed)
        }

        pub(super) fn can_wait(&self) -> bool {
            hermes_bus_can_block()
        }

        /// One transaction, by the interrupt, with the bus already the caller's: `out`'s two parts go,
        /// then zeros, for as long as either side has frames, and what comes back from frame
        /// `keep_from` on goes into `rx`.
        pub(super) fn exchange(
            &self,
            port: &mut Pl022<Mmio>,
            config: &SpiConfig,
            cs: Option<&dyn ChipSelect>,
            [first, second]: [&[u8]; 2],
            rx: &mut [u8],
            keep_from: usize,
        ) -> Result<(), SpiError> {
            let count = (first.len() + second.len()).max(keep_from + rx.len());
            port.begin(config)?;
            if let Some(cs) = cs {
                cs.set_active(true)?;
            }
            self.done.store(0, Ordering::SeqCst);
            let job = Job {
                first: (first.as_ptr(), first.len()),
                second: (second.as_ptr(), second.len()),
                rx: (rx.as_mut_ptr(), rx.len()),
                keep_from,
                exchange: Exchange::new(count),
            };
            // The first of it goes from here, which is also what sets the interrupt off.
            let finished = self.job.with(|slot| {
                let job = slot.insert(job);
                let finished = job.step(&mut Mmio(self.base));
                if finished {
                    *slot = None;
                }
                finished
            });
            let mut result = Ok(());
            if !finished {
                // Woken by the interrupt that finishes it, or by its time running out. Not by looking
                // now and then, which would hide a wake that never came.
                hermes_bus_block(&self.done, 0, TIMEOUT_MS);
                if self.done.load(Ordering::SeqCst) == 0 {
                    // Nothing can reach the buffers once it's out of the cell.
                    self.job.with(|slot| {
                        hermes_kcore::spi::pl022::take_interrupt(&mut Mmio(self.base));
                        *slot = None;
                    });
                    result = Err(SpiError::Timeout);
                }
            }
            let released = cs.map_or(Ok(()), |cs| cs.set_active(false));
            result.and(released)
        }

        /// Moves a transaction along, if there's one, and says whether the interrupt was this port's.
        pub(super) fn on_job_interrupt(&self) -> Option<IrqClaim> {
            let finished = self.job.with(|slot| {
                let job = slot.as_mut()?;
                if !pending(&mut Mmio(self.base)) {
                    return Some(None);
                }
                let finished = job.step(&mut Mmio(self.base));
                if finished {
                    *slot = None;
                }
                Some(Some(finished))
            })?;
            let Some(finished) = finished else {
                return Some(IrqClaim::NotMine);
            };
            self.interrupts.fetch_add(1, Ordering::Relaxed);
            if finished {
                self.done.store(1, Ordering::SeqCst);
                hermes_bus_wake(&self.done);
            }
            Some(IrqClaim::Handled)
        }
    }
}
