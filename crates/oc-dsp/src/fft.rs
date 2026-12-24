//! Allocation-free FFT execution using a precomputed radix-2 plan.

use std::f64::consts::TAU;
use std::hint::black_box;

#[derive(Debug, Clone, Copy, Default)]
/// A complex sample used by the in-house FFT.
pub struct Complex {
    pub re: f64,
    pub im: f64,
}

impl Complex {
    #[inline]
    /// Create a complex value.
    pub fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    #[inline]
    /// The complex conjugate.
    pub fn conjugate(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }

    #[inline]
    /// Component-wise addition.
    pub fn plus(self, other: Self) -> Self {
        Self {
            re: self.re + other.re,
            im: self.im + other.im,
        }
    }

    fn sub(self, other: Self) -> Self {
        Self {
            re: self.re - other.re,
            im: self.im - other.im,
        }
    }

    #[inline]
    /// Complex multiplication.
    pub fn times(self, other: Self) -> Self {
        Self {
            re: self.re * other.re - self.im * other.im,
            im: self.re * other.im + self.im * other.re,
        }
    }
}

/// Iterative radix-2 FFT with precomputed twiddles and bit-reversal indices.
pub struct Fft {
    size: usize,
    twiddles: Box<[Complex]>,
    reversed: Box<[u32]>,
}

impl Fft {
    #[inline]
    /// Precompute a radix-2 plan for a power-of-two size.
    pub fn new(size: usize) -> Self {
        assert!(size.is_power_of_two() && size <= u32::MAX as usize);
        let bits = size.trailing_zeros();
        let reversed = (0..size)
            .map(|index| {
                (index as u32)
                    .reverse_bits()
                    .checked_shr(32 - bits)
                    .unwrap_or(0)
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let twiddles = (0..size / 2)
            .map(|index| {
                let angle = -TAU * index as f64 / size as f64;
                // Separate opaque reads keep `cos` and `sin` as two calls. An
                // optimised build would otherwise fuse them into the platform
                // `sincos`, which rounds some twiddles differently, so the
                // shipped app would not match the references its tests pin.
                Complex::new(black_box(angle).cos(), black_box(angle).sin())
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            size,
            twiddles,
            reversed,
        }
    }

    /// Forward-transform a buffer whose length matches the plan.
    pub fn forward(&self, data: &mut [Complex]) {
        self.run(data, false);
    }

    /// Inverse transform of a matching buffer, normalized by its length.
    pub fn inverse(&self, data: &mut [Complex]) {
        self.run(data, true);
    }

    /// Recover the first taps of the inverse of a real, even spectrum.
    /// Only the DC through Nyquist bins of `spectrum` are read. `quarter`
    /// and `work` are a plan and scratch space one quarter of this FFT's size.
    pub(crate) fn inverse_even_prefix(
        &self,
        spectrum: &[Complex],
        quarter: &Fft,
        work: &mut [Complex],
        taps: &mut [f64],
    ) {
        let m = self.size / 2;
        let q = self.size / 4;
        assert!(q >= 2 && quarter.size == q && work.len() == q);
        assert!(spectrum.len() > m && taps.len() <= m && !taps.is_empty());

        // A length-m DCT-I reduction. Fold opposite bins into an even
        // sum and a sine-weighted difference, packed two samples per word.
        // The real transform gives even taps. Its imaginary part gives
        // the differences between successive odd taps, seeded by tap 1.
        let mut odd = spectrum[0].re - spectrum[m].re;
        work[0].re = spectrum[0].re + spectrum[m].re;
        work[q / 2].re = 2.0 * spectrum[q].re;
        for i in 1..q {
            let (a, b) = (spectrum[i].re, spectrum[m - i].re);
            let sum = a + b;
            let diff = a - b;
            let w = self.twiddles[i];
            odd += 2.0 * diff * w.re;
            let delta = -diff * w.im;
            if i % 2 == 0 {
                work[i / 2].re = sum + delta;
                work[(m - i) / 2].re = sum - delta;
            } else {
                work[i / 2].im = sum + delta;
                work[(m - i) / 2].im = sum - delta;
            }
        }
        quarter.inverse(work);
        odd /= self.size as f64;
        for (i, pair) in taps.chunks_mut(2).enumerate() {
            // Unpack the inverse of the interleaved real sequence. The
            // quarter transform already includes 1/q, leaving a factor 1/4.
            let a = work[i];
            let b = work[(q - i) % q].conjugate();
            let d = a.sub(b);
            let angle = self.twiddles[2 * i].conjugate();
            let y = a.plus(b).plus(Complex::new(d.im, -d.re).times(angle));
            pair[0] = y.re * 0.125;
            if pair.len() == 2 {
                odd -= y.im * 0.25;
                pair[1] = odd;
            }
        }
    }

    fn run(&self, data: &mut [Complex], inverse: bool) {
        assert_eq!(data.len(), self.size);
        for index in 0..self.size {
            let target = self.reversed[index] as usize;
            if target > index {
                data.swap(index, target);
            }
        }
        let mut length = 2;
        while length <= self.size {
            let half = length / 2;
            let step = self.size / length;
            for start in (0..self.size).step_by(length) {
                for offset in 0..half {
                    let twiddle = self.twiddles[offset * step];
                    let twiddle = if inverse {
                        twiddle.conjugate()
                    } else {
                        twiddle
                    };
                    let even = data[start + offset];
                    let odd = data[start + offset + half].times(twiddle);
                    data[start + offset] = even.plus(odd);
                    data[start + offset + half] = even.sub(odd);
                }
            }
            length *= 2;
        }
        if inverse {
            let scale = 1.0 / self.size as f64;
            for value in data {
                value.re *= scale;
                value.im *= scale;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folded_even_inverse_matches_full_transform_with_dirty_scratch() {
        for size in [8, 64, 16_384] {
            let plan = Fft::new(size);
            let quarter = Fft::new(size / 4);
            let mut bins = vec![Complex::default(); size];
            for i in 0..=size / 2 {
                let bin = Complex::new((i as f64 * 0.37).cos() + i as f64 / size as f64, 0.0);
                bins[i] = bin;
                bins[(size - i) % size] = bin;
            }
            let mut work = vec![Complex::new(f64::NAN, f64::NAN); size / 4];
            let mut taps = vec![0.0; (size / 2).min(1025)];
            plan.inverse_even_prefix(&bins[..=size / 2], &quarter, &mut work, &mut taps);
            plan.inverse(&mut bins);
            for (index, (&tap, bin)) in taps.iter().zip(&bins).enumerate() {
                assert!((tap - bin.re).abs() < 1e-12, "size {size}, tap {index}");
            }
        }
    }

    #[inline(never)]
    fn cosine(angle: f64) -> f64 {
        black_box(angle).cos()
    }

    #[inline(never)]
    fn sine(angle: f64) -> f64 {
        black_box(angle).sin()
    }

    #[test]
    fn twiddles_round_cosine_and_sine_separately_in_every_profile() {
        for size in [1 << 10, 1 << 12, 1 << 13, 1 << 14, 1 << 15] {
            let plan = Fft::new(size);
            for (index, twiddle) in plan.twiddles.iter().enumerate() {
                let angle = -TAU * index as f64 / size as f64;
                assert_eq!(
                    (twiddle.re.to_bits(), twiddle.im.to_bits()),
                    (cosine(angle).to_bits(), sine(angle).to_bits()),
                    "size {size} twiddle {index}"
                );
            }
        }
    }
}
