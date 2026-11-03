//! The FFT of a real signal of `N` samples, by a complex radix-2 FFT of `N/2` points on the even and odd
//! samples as real and imaginary parts, and a last pass that separates them. `N` is a power of two, at
//! least 4. Output is the `N/2 + 1` bins from DC to Nyquist inclusive; the rest are their conjugates.
//!
//! Twiddles are a table of `N` sines, made by `new`, which is `const`: in a `static` the compiler makes
//! the table. It's 4 bytes a point either way.
//!
//! The fixed-point one halves after each stage, and once more in the last pass, so that nothing can
//! overflow: its output is `X[k] / N` in Q31. Each stage rounds, so a bin is within about `log2(N)`
//! steps of Q31 of exact, a few parts in a billion of full scale for the sizes audio uses. The `f32` one
//! isn't scaled, and is within `f32`'s epsilon times about `N log2(N)` of exact.

use super::fixed::{Q31, round_shift, sat32};
use super::math::{TAU, sin};

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Complex<T> {
    pub re: T,
    pub im: T,
}

impl Complex<f32> {
    pub fn norm_squared(self) -> f32 {
        self.re * self.re + self.im * self.im
    }
}

impl Complex<i32> {
    /// |z|², in Q62, which can't overflow: each part is at most 2³¹ in size.
    pub fn norm_squared(self) -> u64 {
        (i64::from(self.re) * i64::from(self.re)) as u64 + (i64::from(self.im) * i64::from(self.im)) as u64
    }
}

const fn check(n: usize) {
    assert!(
        n.is_power_of_two() && n >= 4,
        "an FFT's size is a power of two, at least 4"
    );
}

/// Swaps elements into bit-reversed order of their index, which a decimation in time starts from.
fn bit_reverse<T>(z: &mut [T]) {
    let bits = z.len().trailing_zeros();
    for i in 0..z.len() {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if i < j {
            z.swap(i, j);
        }
    }
}

pub struct RealFftF32<const N: usize> {
    /// sin(2πk/N).
    sines: [f32; N],
}

impl<const N: usize> RealFftF32<N> {
    pub const fn new() -> Self {
        check(N);
        let mut sines = [0.0; N];
        let mut k = 0;
        while k < N {
            sines[k] = sin(TAU * k as f64 / N as f64) as f32;
            k += 1;
        }
        Self { sines }
    }

    /// e^(-2πik/N).
    fn twiddle(&self, k: usize) -> Complex<f32> {
        Complex {
            re: self.sines[(k + N / 4) % N],
            im: -self.sines[k % N],
        }
    }

    /// `input` has `N` samples and `output` room for `N/2 + 1` bins.
    pub fn forward(&self, input: &[f32], output: &mut [Complex<f32>]) {
        assert_eq!(input.len(), N);
        assert_eq!(output.len(), N / 2 + 1);
        let m = N / 2;
        let z = &mut output[..m];
        for (i, slot) in z.iter_mut().enumerate() {
            *slot = Complex {
                re: input[2 * i],
                im: input[2 * i + 1],
            };
        }
        bit_reverse(z);
        let mut len = 2;
        while len <= m {
            let half = len / 2;
            let stride = N / len;
            for start in (0..m).step_by(len) {
                for j in 0..half {
                    let w = self.twiddle(j * stride);
                    let (u, v) = (z[start + j], z[start + j + half]);
                    let t = Complex {
                        re: w.re * v.re - w.im * v.im,
                        im: w.re * v.im + w.im * v.re,
                    };
                    z[start + j] = Complex {
                        re: u.re + t.re,
                        im: u.im + t.im,
                    };
                    z[start + j + half] = Complex {
                        re: u.re - t.re,
                        im: u.im - t.im,
                    };
                }
            }
            len *= 2;
        }
        let z0 = output[0];
        output[0] = Complex {
            re: z0.re + z0.im,
            im: 0.0,
        };
        output[m] = Complex {
            re: z0.re - z0.im,
            im: 0.0,
        };
        for k in 1..=m / 2 {
            let (a, b) = (output[k], output[m - k]);
            // E = (a + b*)/2 and O = -i(a - b*)/2 are the even and odd samples' transforms.
            let e = Complex {
                re: (a.re + b.re) * 0.5,
                im: (a.im - b.im) * 0.5,
            };
            let o = Complex {
                re: (a.im + b.im) * 0.5,
                im: -(a.re - b.re) * 0.5,
            };
            let w = self.twiddle(k);
            let wo = Complex {
                re: w.re * o.re - w.im * o.im,
                im: w.re * o.im + w.im * o.re,
            };
            // The bin opposite has E* and O*, and the twiddle of m - k.
            let w2 = self.twiddle(m - k);
            let wo2 = Complex {
                re: w2.re * o.re + w2.im * o.im,
                im: -w2.re * o.im + w2.im * o.re,
            };
            output[k] = Complex {
                re: e.re + wo.re,
                im: e.im + wo.im,
            };
            output[m - k] = Complex {
                re: e.re + wo2.re,
                im: -e.im + wo2.im,
            };
        }
    }
}

impl<const N: usize> Default for RealFftF32<N> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct RealFftQ31<const N: usize> {
    sines: [i32; N],
}

/// (a·b) in Q31, rounded.
fn mul(a: i32, b: i32) -> i64 {
    round_shift(i64::from(a) * i64::from(b), 31)
}

/// A half of a sum, rounded.
fn half(x: i64) -> i32 {
    sat32(round_shift(x, 1))
}

impl<const N: usize> RealFftQ31<N> {
    pub const fn new() -> Self {
        check(N);
        let mut sines = [0; N];
        let mut k = 0;
        while k < N {
            sines[k] = Q31::from_f64(sin(TAU * k as f64 / N as f64)).0;
            k += 1;
        }
        Self { sines }
    }

    fn twiddle(&self, k: usize) -> Complex<i32> {
        Complex {
            re: self.sines[(k + N / 4) % N],
            im: self.sines[k % N].saturating_neg(),
        }
    }

    fn times(w: Complex<i32>, v: Complex<i32>) -> Complex<i64> {
        Complex {
            re: mul(w.re, v.re) - mul(w.im, v.im),
            im: mul(w.re, v.im) + mul(w.im, v.re),
        }
    }

    /// `input` has `N` samples in Q15, and `output` gets `X[k] / N`, in Q31, for `N/2 + 1` bins.
    pub fn forward(&self, input: &[i16], output: &mut [Complex<i32>]) {
        assert_eq!(input.len(), N);
        assert_eq!(output.len(), N / 2 + 1);
        let m = N / 2;
        let z = &mut output[..m];
        for (i, slot) in z.iter_mut().enumerate() {
            *slot = Complex {
                re: i32::from(input[2 * i]) << 16,
                im: i32::from(input[2 * i + 1]) << 16,
            };
        }
        bit_reverse(z);
        let mut len = 2;
        while len <= m {
            let h = len / 2;
            let stride = N / len;
            for start in (0..m).step_by(len) {
                for j in 0..h {
                    let (u, v) = (z[start + j], z[start + j + h]);
                    let t = Self::times(self.twiddle(j * stride), v);
                    z[start + j] = Complex {
                        re: half(i64::from(u.re) + t.re),
                        im: half(i64::from(u.im) + t.im),
                    };
                    z[start + j + h] = Complex {
                        re: half(i64::from(u.re) - t.re),
                        im: half(i64::from(u.im) - t.im),
                    };
                }
            }
            len *= 2;
        }
        // z is now Z / m. What's left is X = E + W·O, halved again to fit, which makes it X / N.
        let z0 = output[0];
        output[0] = Complex {
            re: half(i64::from(z0.re) + i64::from(z0.im)),
            im: 0,
        };
        output[m] = Complex {
            re: half(i64::from(z0.re) - i64::from(z0.im)),
            im: 0,
        };
        for k in 1..=m / 2 {
            let (a, b) = (output[k], output[m - k]);
            let e = Complex {
                re: half(i64::from(a.re) + i64::from(b.re)),
                im: half(i64::from(a.im) - i64::from(b.im)),
            };
            let o = Complex {
                re: half(i64::from(a.im) + i64::from(b.im)),
                im: half(-(i64::from(a.re) - i64::from(b.re))),
            };
            let wo = Self::times(self.twiddle(k), o);
            let o_conj = Complex { re: o.re, im: -o.im };
            let wo2 = Self::times(self.twiddle(m - k), o_conj);
            output[k] = Complex {
                re: half(i64::from(e.re) + wo.re),
                im: half(i64::from(e.im) + wo.im),
            };
            output[m - k] = Complex {
                re: half(i64::from(e.re) + wo2.re),
                im: half(-i64::from(e.im) + wo2.im),
            };
        }
    }
}

impl<const N: usize> Default for RealFftQ31<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// The bin with the most power, past DC, and its power. For finding what tone is there.
pub fn peak_bin(bins: &[Complex<i32>]) -> (usize, u64) {
    bins.iter()
        .enumerate()
        .skip(1)
        .map(|(k, z)| (k, z.norm_squared()))
        .fold((0, 0), |best, this| if this.1 > best.1 { this } else { best })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    const N: usize = 64;

    fn signal(n: usize) -> f64 {
        ((n * 37) % 64) as f64 / 64.0 - 0.5
    }

    /// `np.fft.rfft(((np.arange(64) * 37) % 64) / 64 - 0.5)`, bins 0 to 4 and 32.
    const NUMPY: [(usize, f64, f64); 6] = [
        (0, -0.5, 0.0),
        (1, -0.5000000000000001, -0.37082527313601765),
        (2, -0.5, 0.1516733418036711),
        (3, -0.5000000000000001, 1.3974063862452386),
        (4, -0.5000000000000001, -0.7483028813327445),
        (32, -0.5, 0.0),
    ];

    /// The definition, in `f64`.
    fn dft(x: &[f64]) -> Vec<(f64, f64)> {
        (0..=x.len() / 2)
            .map(|k| {
                x.iter().enumerate().fold((0.0, 0.0), |(re, im), (n, &v)| {
                    let w = -core::f64::consts::TAU * (k * n) as f64 / x.len() as f64;
                    (re + v * w.cos(), im + v * w.sin())
                })
            })
            .collect()
    }

    #[test]
    fn the_definition_here_is_numpys() {
        let x: Vec<f64> = (0..N).map(signal).collect();
        let exact = dft(&x);
        for (k, re, im) in NUMPY {
            assert!(
                (exact[k].0 - re).abs() < 1e-12 && (exact[k].1 - im).abs() < 1e-12,
                "bin {k}"
            );
        }
    }

    #[test]
    fn floating_point_is_the_definition_to_within_its_bound() {
        static FFT: RealFftF32<N> = RealFftF32::new();
        let x: Vec<f64> = (0..N).map(signal).collect();
        let input: Vec<f32> = x.iter().map(|&v| v as f32).collect();
        let mut out = [Complex::default(); N / 2 + 1];
        FFT.forward(&input, &mut out);
        for (k, (re, im)) in dft(&x).into_iter().enumerate() {
            // ε·N·log2(N) is 2.3e-5 here.
            assert!((f64::from(out[k].re) - re).abs() < 2.3e-5, "bin {k}: {:?} {re}", out[k]);
            assert!((f64::from(out[k].im) - im).abs() < 2.3e-5, "bin {k}: {:?} {im}", out[k]);
        }
    }

    #[test]
    fn fixed_point_is_the_definition_over_n_to_within_its_bound() {
        let fft = RealFftQ31::<N>::new();
        let input: Vec<i16> = (0..N).map(|n| (signal(n) * 32768.0) as i16).collect();
        let x: Vec<f64> = input.iter().map(|&v| f64::from(v) / 32768.0).collect();
        let mut out = [Complex::default(); N / 2 + 1];
        fft.forward(&input, &mut out);
        for (k, (re, im)) in dft(&x).into_iter().enumerate() {
            let (ours_re, ours_im) = (Q31(out[k].re).to_f64(), Q31(out[k].im).to_f64());
            // Six stages and the last pass, each rounding by up to a step or so of Q31, which is 4.7e-10.
            let bound = 8.0 * 2.0 * 4.7e-10;
            assert!(
                (ours_re - re / N as f64).abs() < bound,
                "bin {k}: {ours_re} {}",
                re / N as f64
            );
            assert!(
                (ours_im - im / N as f64).abs() < bound,
                "bin {k}: {ours_im} {}",
                im / N as f64
            );
        }
    }

    #[test]
    fn full_scale_can_not_overflow() {
        let fft = RealFftQ31::<256>::new();
        let mut out = [Complex::default(); 129];
        fft.forward(&[i16::MAX; 256], &mut out);
        assert!(Q31(out[0].re).to_f64() > 0.9999);
        fft.forward(&[i16::MIN; 256], &mut out);
        assert!(Q31(out[0].re).to_f64() < -0.9999);
        // Nyquist: alternating full scale.
        let alternating: Vec<i16> = (0..256).map(|n| if n % 2 == 0 { i16::MIN } else { i16::MAX }).collect();
        fft.forward(&alternating, &mut out);
        assert!(Q31(out[128].re).to_f64() < -0.9999);
    }

    #[test]
    fn a_tone_is_found_in_its_bin() {
        let fft = RealFftQ31::<256>::new();
        // 48 kHz in 256 points is 187.5 Hz a bin: 1500 Hz is bin 8.
        let input: Vec<i16> = (0..256)
            .map(|n| (12000.0 * (core::f64::consts::TAU * 1500.0 * n as f64 / 48_000.0).sin()) as i16)
            .collect();
        let mut out = [Complex::default(); 129];
        fft.forward(&input, &mut out);
        assert_eq!(peak_bin(&out).0, 8);
    }
}
