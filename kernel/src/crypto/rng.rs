//! Random numbers for keys, nonces and anything else an attacker mustn't guess, as Zephyr's
//! `sys_csrand_get`.
//!
//! An HMAC-DRBG with SHA-256 (NIST SP 800-90A), seeded from the board's `entropy0` the first time it's
//! asked, and reseeded from it every `CONFIG_CSPRNG_RESEED_INTERVAL` requests, or when [`reseed`] says.
//! It's only ever as good as that device: on QEMU's boards it's virtio-rng, which reads the host's
//! `/dev/urandom` unless told otherwise. With no device it refuses, rather than use the clock as
//! `hermes::random` would. The simulator's entropy is the same on every run, so it's refused too, unless
//! `CONFIG_TEST_RANDOM_GENERATOR` says that's wanted, for tests.
//!
//! Only from threads: a request can wait for the device, and holds a mutex while it works.

use crate::sync::Locked;
use crate::time::Timeout;
use crate::{Arch, Cpu};
use hermes_crypto::drbg::{self, HmacDrbg};
use hermes_drivers::entropy::EntropyError;

/// Why there are no random bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RngError {
    /// The board has no entropy device that's started, or only one that isn't random.
    NoEntropy,
    /// The device said no.
    Entropy(EntropyError),
}

/// Where it stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Status {
    pub seeded: bool,
    /// How many times it's been seeded, the first included.
    pub seedings: u32,
    /// Requests since it was last seeded.
    pub requests: u32,
}

struct State {
    drbg: Option<HmacDrbg>,
    seedings: u32,
    requests: u32,
}

static STATE: Locked<State> = Locked::new(State {
    drbg: None,
    seedings: 0,
    requests: 0,
});

const RESEED_INTERVAL: u32 = hermes_config::CSPRNG_RESEED_INTERVAL;

/// Entropy and a nonce, as SP 800-90A §8.6.7 allows taking both from the source: 256 bits and 128.
const SEED: usize = drbg::MIN_ENTROPY + 16;

/// The board's entropy, if it's a source this will take.
fn entropy(out: &mut [u8]) -> Result<(), RngError> {
    if cfg!(CONFIG_ENTROPY_SIM) && !cfg!(CONFIG_TEST_RANDOM_GENERATOR) {
        return Err(RngError::NoEntropy);
    }
    let device = crate::device::get("entropy0").filter(|device| device.is_ready());
    let source = device
        .and_then(hermes_drivers::entropy::of)
        .ok_or(RngError::NoEntropy)?;
    source.fill(out).map_err(RngError::Entropy)
}

/// Not entropy, but different on each request, so that two images seeded alike still differ.
fn additional() -> [u8; 16] {
    let mut out = [0; 16];
    out[..8].copy_from_slice(&Cpu::cycle_count().to_le_bytes());
    out[8..].copy_from_slice(&crate::time::now().to_le_bytes());
    out
}

fn seed(state: &mut State) -> Result<(), RngError> {
    let mut seed = [0; SEED];
    entropy(&mut seed)?;
    let (entropy, nonce) = seed.split_at(drbg::MIN_ENTROPY);
    let result = match &mut state.drbg {
        Some(drbg) => drbg.reseed(entropy, &additional()),
        None => HmacDrbg::new(entropy, nonce, b"hermes::crypto::rng", u64::MAX).map(|drbg| {
            state.drbg = Some(drbg);
        }),
    };
    seed.fill(0);
    result.expect("the seed is the right size");
    state.seedings += 1;
    state.requests = 0;
    Ok(())
}

/// Fills `out` with random bytes, seeding or reseeding first if it's time.
pub fn fill(out: &mut [u8]) -> Result<(), RngError> {
    let mut state = STATE.lock(Timeout::Forever).expect("only this module takes it");
    if state.drbg.is_none() || state.requests >= RESEED_INTERVAL {
        seed(&mut state)?;
    }
    state.requests += 1;
    let extra = additional();
    let drbg = state.drbg.as_mut().expect("just seeded");
    for chunk in out.chunks_mut(drbg::MAX_REQUEST) {
        // Requests are counted here, far below its own limit, and come in pieces it allows.
        drbg.generate(chunk, &extra).expect("an HMAC-DRBG that's seeded");
    }
    Ok(())
}

/// A random `u32`, for when that's all that's wanted.
pub fn u32() -> Result<u32, RngError> {
    let mut bytes = [0; 4];
    fill(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

/// Mixes in fresh entropy now, as after anything that might have shown its state.
pub fn reseed() -> Result<(), RngError> {
    let mut state = STATE.lock(Timeout::Forever).expect("only this module takes it");
    seed(&mut state)
}

pub fn status() -> Status {
    let state = STATE.lock(Timeout::Forever).expect("only this module takes it");
    Status {
        seeded: state.drbg.is_some(),
        seedings: state.seedings,
        requests: state.requests,
    }
}
