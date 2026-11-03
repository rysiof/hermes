//! What a flight controller sends its motors' ESCs, and hears back from them.
//!
//! - [`dshot`]: digital frames of 16 bits, at 150, 300 or 600 kbit/s, as compares for a timer channel
//!   that DMA moves to it one bit at a time; and bidirectional DShot's answer, the motor's speed in GCR.
//! - [`analog`]: OneShot125, OneShot42, Multishot and servo PWM, which are a pulse's width, for any PWM
//!   controller.
//!
//! None of it has met an ESC. It's held to the protocols' own descriptions and examples.

pub mod analog;
pub mod dshot;
