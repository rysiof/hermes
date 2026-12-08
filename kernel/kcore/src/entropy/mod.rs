//! What an entropy driver has to decide, with its hardware behind `Regs` or a closure: when a value is
//! there to take, what to do while none is, and when to give up. Zephyr's `entropy_get_entropy` fills
//! all of a buffer or fails, and so does everything here.

pub mod bcm2835_rng;
pub mod max32_trng;
pub mod nrf_rng;

/// Why there are no random bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntropyError {
    /// Another thread is using the device right now. Try again.
    Busy,
    /// The device isn't there, or has gone wrong, and won't be back.
    Failed,
}

/// One look at a source that's an instruction or a register, not a device with a FIFO: Arm's RNDRRS, or
/// RISC-V's seed CSR.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Draw<const N: usize> {
    /// That many bytes of entropy.
    Value([u8; N]),
    /// None yet: look again in a while.
    NotYet,
    /// It's failed for good.
    Dead,
}

/// Fills all of `buffer` from `draw`, as Zephyr's `entropy_arm64` and `entropy_riscv_zkr` do: up to `retries`
/// looks in a row that find nothing, with `wait` between each, and the count starting again at each value.
pub fn fill_from<const N: usize>(
    buffer: &mut [u8],
    retries: u32,
    mut draw: impl FnMut() -> Draw<N>,
    mut wait: impl FnMut(),
) -> Result<(), EntropyError> {
    let mut at = 0;
    let mut failures = 0;
    while at < buffer.len() {
        match draw() {
            Draw::Value(value) => {
                let count = N.min(buffer.len() - at);
                buffer[at..at + count].copy_from_slice(&value[..count]);
                at += count;
                failures = 0;
            }
            Draw::NotYet if failures < retries => {
                failures += 1;
                wait();
            }
            Draw::NotYet | Draw::Dead => return Err(EntropyError::Failed),
        }
    }
    Ok(())
}

/// The seed CSR's status, OPST, in its top two bits: BIST, WAIT, ES16 and DEAD.
const SEED_OPST_SHIFT: u32 = 30;
const SEED_OPST_ES16: u32 = 2;
const SEED_OPST_DEAD: u32 = 3;

/// What RISC-V's seed CSR said, as read by a `csrrw` of it: Zkr's sixteen bits when OPST is ES16; nothing yet in
/// BIST or WAIT; and DEAD for good. Only its low 32 bits are the CSR, even on RV64.
pub fn zkr_seed(seed: u32) -> Draw<2> {
    match seed >> SEED_OPST_SHIFT {
        SEED_OPST_ES16 => Draw::Value((seed as u16).to_le_bytes()),
        SEED_OPST_DEAD => Draw::Dead,
        _ => Draw::NotYet,
    }
}

/// How many times a driver of a device looks at a status register before taking it as gone.
pub const POLLS: u32 = 1_000_000;

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    fn counting(values: &[Draw<4>]) -> (impl FnMut() -> Draw<4> + '_, impl FnMut()) {
        let mut at = 0;
        let draw = move || {
            let value = values.get(at).copied().unwrap_or(Draw::Dead);
            at += 1;
            value
        };
        (draw, || {})
    }

    #[test]
    fn values_fill_the_buffer_and_no_further() {
        let mut buffer = [0xa5u8; 12];
        let draws = [Draw::Value([1, 2, 3, 4]), Draw::Value([5, 6, 7, 8])];
        let (draw, wait) = counting(&draws);
        fill_from(&mut buffer[..6], 10, draw, wait).unwrap();
        assert_eq!(buffer, [1, 2, 3, 4, 5, 6, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5]);
    }

    #[test]
    fn nothing_asked_for_draws_nothing() {
        let mut draws = 0;
        fill_from::<4>(
            &mut [],
            0,
            || {
                draws += 1;
                Draw::Dead
            },
            || {},
        )
        .unwrap();
        assert_eq!(draws, 0);
    }

    #[test]
    fn a_source_not_ready_is_waited_for_as_many_times_as_allowed() {
        let mut buffer = [0u8; 4];
        let mut waits = 0;
        let mut draws = vec![Draw::NotYet; 3];
        draws.push(Draw::Value([9; 4]));
        let mut draws = draws.into_iter();
        fill_from(&mut buffer, 3, || draws.next().unwrap(), || waits += 1).unwrap();
        assert_eq!((buffer, waits), ([9; 4], 3));

        let mut draws = vec![Draw::NotYet; 4];
        draws.push(Draw::Value([9; 4]));
        let mut draws = draws.into_iter();
        assert_eq!(
            fill_from(&mut buffer, 3, || draws.next().unwrap(), || {}),
            Err(EntropyError::Failed)
        );
    }

    #[test]
    fn each_value_starts_the_count_of_retries_again() {
        let mut buffer = [0u8; 8];
        let draws: Vec<Draw<4>> = vec![
            Draw::NotYet,
            Draw::NotYet,
            Draw::Value([1; 4]),
            Draw::NotYet,
            Draw::NotYet,
            Draw::Value([2; 4]),
        ];
        let mut draws = draws.into_iter();
        fill_from(&mut buffer, 2, || draws.next().unwrap(), || {}).unwrap();
        assert_eq!(buffer, [1, 1, 1, 1, 2, 2, 2, 2]);
    }

    #[test]
    fn a_dead_source_fails_at_once() {
        let mut buffer = [0u8; 4];
        let mut waits = 0;
        assert_eq!(
            fill_from::<4>(&mut buffer, 10, || Draw::Dead, || waits += 1),
            Err(EntropyError::Failed)
        );
        assert_eq!(waits, 0);
    }

    #[test]
    fn the_seed_csr_gives_sixteen_bits_only_in_es16() {
        assert_eq!(zkr_seed(0x8000_beef), Draw::Value([0xef, 0xbe]));
        // The reserved bits between, and custom ones, aren't entropy.
        assert_eq!(zkr_seed(0x80ff_1234), Draw::Value([0x34, 0x12]));
        assert_eq!(zkr_seed(0x0000_1234), Draw::NotYet, "BIST");
        assert_eq!(zkr_seed(0x4000_1234), Draw::NotYet, "WAIT");
        assert_eq!(zkr_seed(0xc000_1234), Draw::Dead, "DEAD");
    }
}
