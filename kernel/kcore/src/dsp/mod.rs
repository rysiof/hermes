//! Signal processing for audio, after what Zephyr's `subsys/dsp` hands to CMSIS-DSP: filters, transforms,
//! detection, mixing and rates, written here from the formulas rather than wrapped.
//!
//! Everything comes twice. The fixed-point kind, on `i16` samples and `Q15`/`Q31` coefficients, needs no
//! FPU and is what a Cortex-M0 or an RV32E should use: its arithmetic saturates rather than wraps, so a
//! filter driven past full scale clips the way a converter would. The `f32` kind is for what has an FPU,
//! and is also there to be compared with. `f32` compiles everywhere, in software where there's no FPU, so
//! nothing stops a board without one using it, only the time it takes.
//!
//! `core` has no `sin`, `exp` or `sqrt`, so [`math`] has its own, in `const fn`, which is how tables of
//! twiddles and sines get made at compile time rather than at boot.
//!
//! Each function says how far from exact it can be, and the tests hold it to that against values
//! computed elsewhere, by NumPy, or by the definition in `f64`.

pub mod biquad;
pub mod fft;
pub mod fir;
pub mod fixed;
pub mod goertzel;
pub mod math;
pub mod mix;
pub mod osc;

pub use fixed::{Q15, Q31};
