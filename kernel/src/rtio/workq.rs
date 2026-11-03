//! Iodevs over drivers that block, run on a thread of their own, as Zephyr's `rtio_workq` and its
//! default I2C and SPI iodevs. One thread does them all in turn, so a unit waits behind others' units
//! on any bus.

use super::{Context, Handle, Iodev, Op, RtioError, RtioResult};
use crate::sync::MsgQueue;
use crate::time::Timeout;

/// An iodev whose work is done by calling something that waits.
pub trait BlockingIodev: Sync {
    /// Does a unit, on the worker thread, and says how it went: the context's completed with that.
    fn run(&'static self, ctx: &'static dyn Context, head: Handle) -> RtioResult;
}

#[derive(Clone, Copy)]
struct Job {
    iodev: &'static dyn BlockingIodev,
    ctx: &'static dyn Context,
    head: Handle,
}

static JOBS: MsgQueue<Job, { hermes_config::RTIO_WORKQ_DEPTH as usize }> = MsgQueue::new();

/// Hands a unit to the worker. From a handler that can't wait, so a full queue fails it at once.
fn queue(iodev: &'static dyn BlockingIodev, ctx: &'static dyn Context, head: Handle) {
    if JOBS.put(Job { iodev, ctx, head }, Timeout::NoWait).is_err() {
        ctx.complete(head, Err(RtioError::NoMemory));
    }
}

fn worker() {
    loop {
        let Ok(job) = JOBS.get(Timeout::Forever) else { continue };
        let result = if job.ctx.is_canceled(job.head) {
            Err(RtioError::Canceled)
        } else {
            job.iodev.run(job.ctx, job.head)
        };
        job.ctx.complete(job.head, result);
    }
}

crate::thread!(
    WORKER,
    stack = hermes_config::RTIO_WORKQ_STACK_SIZE as usize,
    priority = hermes_config::RTIO_WORKQ_PRIORITY as u8,
    worker
);

fn start() -> Result<(), i32> {
    WORKER.start();
    Ok(())
}

hermes_kcore::sys_init!(start, Application, 0);

/// The most requests in a unit.
const MOST: usize = 8;

/// The operations of a unit, taken for as long as `body` runs, and given back after, whatever it does.
fn with_unit(
    ctx: &'static dyn Context,
    head: Handle,
    body: impl FnOnce(&mut [(Handle, Op)]) -> RtioResult,
) -> RtioResult {
    let mut ops: [(Handle, Op); MOST] = core::array::from_fn(|_| (head, Op::Nop));
    let mut count = 0;
    let mut refused = None;
    let mut at = Some(head);
    while let Some(handle) = at {
        if count == MOST {
            refused = Some(Err(RtioError::Invalid));
            break;
        }
        let Some(op) = ctx.take_op(handle) else { break };
        ops[count] = (handle, op);
        count += 1;
        at = ctx.txn_next(handle);
    }
    let result = refused.unwrap_or_else(|| body(&mut ops[..count]));
    for (handle, op) in ops.into_iter().take(count) {
        ctx.restore_op(handle, op);
    }
    result
}

/// What a pooled read reads into, from its context.
fn pooled(ctx: &'static dyn Context, handle: Handle) -> Result<&'static mut [u8], RtioError> {
    ctx.pool_buf(handle).ok_or(RtioError::Invalid)
}

#[cfg(CONFIG_I2C)]
mod i2c {
    use super::*;
    use crate::i2c::{I2cError, I2cMsg};

    /// One target on an I2C bus, as Zephyr's `I2C_DT_IODEV_DEFINE`: each unit is one transfer, with a
    /// message for each of its requests, joined by repeated STARTs where the direction changes.
    pub struct I2cIodev {
        bus: &'static str,
        address: u8,
    }

    impl I2cIodev {
        /// The target at `address` on the bus with this devicetree label or path.
        pub const fn new(bus: &'static str, address: u8) -> Self {
            Self { bus, address }
        }
    }

    pub(super) fn error(error: I2cError) -> RtioError {
        match error {
            I2cError::Timeout => RtioError::Timeout,
            I2cError::InvalidMessage | I2cError::Unsupported => RtioError::Invalid,
            other => RtioError::Io(other as i32 + 1),
        }
    }

    impl BlockingIodev for I2cIodev {
        fn run(&'static self, ctx: &'static dyn Context, head: Handle) -> RtioResult {
            let bus = crate::i2c::get(self.bus).ok_or(RtioError::Io(19))?;
            with_unit(ctx, head, |ops| {
                let mut pools: [Option<&'static mut [u8]>; MOST] = [const { None }; MOST];
                for (at, (handle, op)) in ops.iter().enumerate() {
                    if matches!(op, Op::ReadPool { .. }) {
                        pools[at] = Some(pooled(ctx, *handle)?);
                    }
                }
                let mut moved = 0;
                let mut messages: [Option<I2cMsg>; MOST] = [const { None }; MOST];
                for ((slot, (_, op)), pool) in messages.iter_mut().zip(ops.iter_mut()).zip(pools.iter_mut()) {
                    let message = match op {
                        Op::Write(tx) => I2cMsg::Write(tx),
                        Op::TinyWrite(tiny) => I2cMsg::Write(tiny.as_slice()),
                        Op::Read(rx) => I2cMsg::Read(rx),
                        Op::ReadPool { .. } => I2cMsg::Read(pool.take().expect("taken above")),
                        Op::Nop => continue,
                        Op::Transceive { .. } | Op::Callback { .. } | Op::Delay { .. } => {
                            return Err(RtioError::Invalid);
                        }
                    };
                    moved += match &message {
                        I2cMsg::Write(data) => data.len(),
                        I2cMsg::Read(data) => data.len(),
                    };
                    *slot = Some(message);
                }
                let mut list: [I2cMsg; MOST] = core::array::from_fn(|_| I2cMsg::Write(&[]));
                let mut count = 0;
                for message in messages.into_iter().flatten() {
                    list[count] = message;
                    count += 1;
                }
                if count == 0 {
                    return Ok(0);
                }
                bus.transfer(self.address, &mut list[..count]).map_err(error)?;
                Ok(moved)
            })
        }
    }

    impl Iodev for I2cIodev {
        fn submit(&'static self, ctx: &'static dyn Context, head: Handle) {
            queue(self, ctx, head);
        }
    }
}

#[cfg(CONFIG_I2C)]
pub use i2c::I2cIodev;

#[cfg(CONFIG_SPI)]
mod spi {
    use super::*;
    use crate::spi::{ChipSelect, SpiConfig, SpiError};

    /// One peripheral on an SPI controller, as Zephyr's `SPI_DT_IODEV_DEFINE`. Each unit is one of the
    /// controller's transactions, with the chip selected throughout, so it's one of two shapes: a
    /// transceive alone, or up to two writes, such as a command and its data, then at most one read.
    /// Anything else is refused as `Invalid`, as no controller here can hold a chip selected between
    /// transactions of its own.
    pub struct SpiIodev {
        controller: &'static str,
        config: SpiConfig,
        cs: Option<&'static (dyn ChipSelect + Sync)>,
    }

    impl SpiIodev {
        pub const fn new(
            controller: &'static str,
            config: SpiConfig,
            cs: Option<&'static (dyn ChipSelect + Sync)>,
        ) -> Self {
            Self { controller, config, cs }
        }
    }

    fn error(error: SpiError) -> RtioError {
        match error {
            SpiError::Timeout => RtioError::Timeout,
            SpiError::Unsupported => RtioError::Invalid,
            other => RtioError::Io(other as i32 + 1),
        }
    }

    impl BlockingIodev for SpiIodev {
        fn run(&'static self, ctx: &'static dyn Context, head: Handle) -> RtioResult {
            let controller = crate::spi::get(self.controller).ok_or(RtioError::Io(19))?;
            let cs = self.cs.map(|cs| cs as &dyn ChipSelect);
            with_unit(ctx, head, |ops| {
                if let [(_, Op::Transceive { tx, rx })] = ops {
                    controller.transceive(&self.config, cs, tx, rx).map_err(error)?;
                    return Ok(tx.len().max(rx.len()));
                }
                let mut writes: [&[u8]; 2] = [&[], &[]];
                let mut written = 0;
                let mut read: Option<&mut [u8]> = None;
                for (handle, op) in ops.iter_mut() {
                    let data: &[u8] = match op {
                        Op::Write(tx) => tx,
                        Op::TinyWrite(tiny) => tiny.as_slice(),
                        Op::Nop => continue,
                        Op::Read(rx) if read.is_none() => {
                            read = Some(rx);
                            continue;
                        }
                        Op::ReadPool { .. } if read.is_none() => {
                            read = Some(pooled(ctx, *handle)?);
                            continue;
                        }
                        _ => return Err(RtioError::Invalid),
                    };
                    // A write after the read, or a third, isn't one transaction.
                    if read.is_some() || written == writes.len() {
                        return Err(RtioError::Invalid);
                    }
                    writes[written] = data;
                    written += 1;
                }
                let input = read.unwrap_or(&mut []);
                let moved = writes[0].len() + writes[1].len() + input.len();
                controller
                    .transfer(&self.config, cs, writes[0], writes[1], input)
                    .map_err(error)?;
                Ok(moved)
            })
        }
    }

    impl Iodev for SpiIodev {
        fn submit(&'static self, ctx: &'static dyn Context, head: Handle) {
            queue(self, ctx, head);
        }
    }
}

#[cfg(CONFIG_SPI)]
pub use spi::SpiIodev;
