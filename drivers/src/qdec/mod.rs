//! Quadrature decoders. What one does with its lines is `hermes_kcore::qdec`.

pub use hermes_kcore::qdec::{Qdec, QdecError, Sample};

/// How to find a decoder, by its class alone.
pub type QdecRef = &'static dyn Qdec;

#[cfg(CONFIG_QDEC_EMUL)]
pub mod emul {
    //! A decoder in software: whoever has it moves the lines, and says when.

    use super::*;
    use crate::bus::IrqCell;
    use hermes_kcore::qdec::{Decoder, Step, levels_at};

    struct State {
        decoder: Decoder,
        /// Microseconds, as the one moving the lines last said.
        now_us: u64,
    }

    pub struct Chip {
        inner: IrqCell<State>,
    }

    impl Chip {
        pub const fn new(counts_per_revolution: u32) -> Self {
            Self {
                inner: IrqCell::new(State {
                    decoder: Decoder::new(counts_per_revolution),
                    now_us: 0,
                }),
            }
        }

        /// The lines are at these levels, at `now_us`.
        pub fn lines(&self, a: bool, b: bool, now_us: u64) -> Step {
            self.inner.with(|state| {
                state.now_us = now_us;
                state.decoder.lines(a, b)
            })
        }

        /// Turns it `counts` from `from`, evenly between the times given, as an encoder would.
        pub fn turn(&self, from: i64, counts: i64, start_us: u64, end_us: u64) {
            let steps = counts.unsigned_abs();
            for step in 1..=steps {
                let at = from + step as i64 * counts.signum();
                let (a, b) = levels_at(at);
                let now = start_us + (end_us.saturating_sub(start_us)) * step / steps;
                self.lines(a, b, now);
            }
        }

        pub fn index(&self) {
            self.inner.with(|state| state.decoder.index());
        }
    }

    impl Qdec for Chip {
        fn fetch(&self) -> Result<Sample, QdecError> {
            self.inner.with(|state| state.decoder.sample(state.now_us))
        }
    }

    macro_rules! define_emul {
        ($node:ident) => {
            pub mod $node {
                use super::*;

                pub static QDEC: Chip = Chip::new(hermes_dt::nodes::$node::COUNTS_PER_REVOLUTION as u32);
                static API: QdecRef = &QDEC;

                hermes_kcore::device_define!(pub DEVICE, node = hermes_dt::nodes::$node, level = PreKernel1, api = &API);
            }
        };
    }

    hermes_dt::dt_foreach_okay_hermes_qdec_emul!(define_emul);
}
