//! Random numbers for jitter, backoff, sampling and tests.
//!
//! **Not cryptographic, whatever seeds it.** It's xoshiro128++, and anyone who sees a few outputs can
//! work out all the rest. Don't make keys, nonces or tokens from this. Those need a real entropy source
//! read directly, and nothing here is one.
//!
//! The first use seeds it, from [`set_seed_source`] if there's one, then from the board's `entropy0`
//! if it has that, and otherwise from whatever's to hand, which is the cycle counter and the clock:
//! not much, and on the simulator or anything else that boots the same way each time, the same. [`seed_quality`] says which it got, and [`seed`] sets it
//! outright, for when the same numbers are wanted every time.
//!
//! Safe from interrupt handlers, though one can't ask a seed source that may block. If that's what
//! comes first, it takes the clock for now, and the first thread to ask afterwards seeds it properly.

use crate::lock::{KCell, KernelGuard};
use crate::{Arch, Cpu};
use hermes_drivers::timer::{SysTimer, Timer};
use hermes_kcore::random::Xoshiro128PlusPlus;

/// Where a seed can come from. Fills in as much of the buffer as it can, and says how much. It's
/// called from a thread, with nothing locked, so it can block.
pub type SeedSource = fn(&mut [u8]) -> usize;

/// Where the numbers are coming from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SeedQuality {
    /// Nothing's asked for any yet.
    NotSeeded,
    /// [`seed`] set it, and it'll do the same again if told the same.
    Chosen,
    /// The cycle counter and the clock: guessable, and maybe the same on every boot.
    Clock,
    /// A [`SeedSource`], with this many bytes. Still not cryptographic.
    Source(usize),
}

struct State {
    generator: Option<Xoshiro128PlusPlus>,
    quality: SeedQuality,
    source: Option<SeedSource>,
}

static STATE: KCell<State> = KCell::new(State {
    generator: None,
    quality: SeedQuality::NotSeeded,
    source: None,
});

/// Says where to get a seed from, in place of the clock. It's used the next time a thread wants
/// numbers, unless [`seed`] has been called.
pub fn set_seed_source(source: SeedSource) {
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    state.source = Some(source);
    if matches!(state.quality, SeedQuality::Clock) {
        state.quality = SeedQuality::NotSeeded;
        state.generator = None;
    }
}

/// Sets the state from `value`, so that what follows can be had again.
pub fn seed(value: u64) {
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    state.generator = Some(Xoshiro128PlusPlus::from_seed(value));
    state.quality = SeedQuality::Chosen;
}

/// Where the numbers are coming from now.
pub fn seed_quality() -> SeedQuality {
    let mut guard = KernelGuard::lock();
    STATE.get(&mut guard.token).quality
}

fn clock_seed() -> u64 {
    let ticks = SysTimer::now();
    Cpu::cycle_count().rotate_left(32) ^ ticks
}

/// Asks the board's entropy device. The simulator's isn't used for this: it gives the same bytes on
/// every run, which is no better than the clock, and would only make that harder to see.
///
/// One that's said it's failed for good isn't asked again: with the clock's seed, every number would otherwise ask
/// it, and a source that retries before failing, as RNDRRS and the seed CSR do, would make each cost milliseconds.
/// It's latched by taking the place of a source that hasn't been set, so it costs no RAM. One that's busy is asked
/// again next time.
#[cfg(not(CONFIG_ENTROPY_SIM))]
fn board_entropy(buffer: &mut [u8]) -> usize {
    use hermes_drivers::entropy::EntropyError;
    let device = crate::device::get("entropy0").filter(|device| device.is_ready());
    let source = device.and_then(hermes_drivers::entropy::of);
    match source.map(|source| source.fill(buffer)) {
        Some(Ok(())) => buffer.len(),
        Some(Err(EntropyError::Busy)) => 0,
        Some(Err(EntropyError::Failed)) => {
            let mut guard = KernelGuard::lock();
            let state = STATE.get(&mut guard.token);
            if state.source.is_none() {
                state.source = Some(failed_board_entropy);
            }
            0
        }
        None => 0,
    }
}

/// What the board's entropy is once it's failed.
#[cfg(not(CONFIG_ENTROPY_SIM))]
fn failed_board_entropy(_buffer: &mut [u8]) -> usize {
    0
}

#[cfg(CONFIG_ENTROPY_SIM)]
fn board_entropy(_buffer: &mut [u8]) -> usize {
    0
}

/// Makes sure there's a generator, and asks the source if there's one and it can.
fn ensure_seeded() {
    let source = {
        let mut guard = KernelGuard::lock();
        let state = STATE.get(&mut guard.token);
        match state.quality {
            SeedQuality::NotSeeded => Some(state.source.unwrap_or(board_entropy)),
            SeedQuality::Clock if !crate::irq::in_isr() => Some(state.source.unwrap_or(board_entropy)),
            _ => return,
        }
    };
    let mut bytes = [0; 16];
    let got = match source {
        Some(source) if !crate::irq::in_isr() => source(&mut bytes).min(bytes.len()),
        _ => 0,
    };
    let mut guard = KernelGuard::lock();
    let clock = clock_seed();
    let state = STATE.get(&mut guard.token);
    // Something else may have got there while the source was working.
    if got > 0 && matches!(state.quality, SeedQuality::NotSeeded | SeedQuality::Clock) {
        state.generator = Some(Xoshiro128PlusPlus::from_seed_bytes(&bytes[..got]));
        state.quality = SeedQuality::Source(got);
    } else if state.generator.is_none() {
        state.generator = Some(Xoshiro128PlusPlus::from_seed(clock));
        state.quality = SeedQuality::Clock;
    }
}

/// A number whose bits are all as likely to be set as not. Not cryptographic.
pub fn u32() -> u32 {
    ensure_seeded();
    let mut guard = KernelGuard::lock();
    let state = STATE.get(&mut guard.token);
    state.generator.as_mut().expect("just seeded").next_u32()
}

/// How much is done with interrupts masked at a time.
const FILL_CHUNK: usize = 64;

/// Fills `out` with random bytes. Not cryptographic.
pub fn fill(out: &mut [u8]) {
    ensure_seeded();
    for chunk in out.chunks_mut(FILL_CHUNK) {
        let mut guard = KernelGuard::lock();
        let state = STATE.get(&mut guard.token);
        state.generator.as_mut().expect("just seeded").fill(chunk);
    }
}
