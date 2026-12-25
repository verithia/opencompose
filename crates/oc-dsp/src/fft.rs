//! Allocation-free FFT execution using a precomputed radix-2 plan.

use std::f64::consts::TAU;
use std::hint::black_box;
use std::sync::Arc;

/// Common complex sample representation for the reference and SIMD plans.
pub use rustfft::num_complex::Complex64 as Complex;

/// Prepared SIMD transforms for the moving crossover. The static reference
/// uses the deterministic radix-2 plan below. Both inverses include 1/N.
pub(crate) struct BlockFft {
    size: usize,
    plan: BlockPlan,
}

enum BlockPlan {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Accelerate(apple::Plan),
    Portable {
        forward: Arc<dyn rustfft::Fft<f64>>,
        inverse: Arc<dyn rustfft::Fft<f64>>,
        scratch: Vec<Complex>,
    },
}

impl BlockFft {
    pub(crate) fn new(size: usize) -> Self {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(plan) = apple::Plan::new(size) {
            return Self {
                size,
                plan: BlockPlan::Accelerate(plan),
            };
        }

        let mut planner = rustfft::FftPlanner::new();
        let forward = planner.plan_fft_forward(size);
        let inverse = planner.plan_fft_inverse(size);
        let scratch = forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len());
        Self {
            size,
            plan: BlockPlan::Portable {
                forward,
                inverse,
                scratch: vec![Complex::default(); scratch],
            },
        }
    }

    pub(crate) fn forward(&mut self, data: &mut [Complex]) {
        self.transform(data, false);
    }

    pub(crate) fn inverse(&mut self, data: &mut [Complex]) {
        self.transform(data, true);
    }

    fn transform(&mut self, data: &mut [Complex], inverse: bool) {
        assert_eq!(data.len(), self.size);
        match &mut self.plan {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            BlockPlan::Accelerate(plan) => plan.transform(data, inverse),
            BlockPlan::Portable {
                forward,
                inverse: backward,
                scratch,
            } => {
                let plan = if inverse { backward } else { forward };
                plan.process_with_scratch(data, scratch);
                if inverse {
                    let scale = 1.0 / data.len() as f64;
                    for sample in data {
                        *sample *= scale;
                    }
                }
            }
        }
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod apple {
    use super::Complex;
    use std::{ffi::c_void, ptr::NonNull};

    #[repr(C)]
    struct SplitComplex {
        real: *mut f64,
        imag: *mut f64,
    }

    #[link(name = "Accelerate", kind = "framework")]
    unsafe extern "C" {
        fn vDSP_create_fftsetupD(log2n: usize, radix: i32) -> *mut c_void;
        fn vDSP_destroy_fftsetupD(setup: *mut c_void);
        fn vDSP_fft_ziptD(
            setup: *mut c_void,
            data: *const SplitComplex,
            stride: isize,
            scratch: *const SplitComplex,
            log2n: usize,
            direction: i32,
        );
    }

    pub(super) struct Plan {
        setup: NonNull<c_void>,
        log2n: usize,
        work: Vec<f64>,
        scratch: Vec<f64>,
    }

    // SAFETY: The setup has no thread affinity. It and both buffers belong to
    // this plan and are accessed exclusively through &mut self for execution.
    unsafe impl Send for Plan {}

    // SAFETY: A shared reference cannot access or execute the native setup.
    unsafe impl Sync for Plan {}

    impl Plan {
        pub(super) fn new(size: usize) -> Option<Self> {
            if size < 16 || !size.is_power_of_two() {
                return None;
            }
            let log2n = size.trailing_zeros() as usize;
            // SAFETY: The radix-2 setup takes log2 of a supported transform size.
            let setup = NonNull::new(unsafe { vDSP_create_fftsetupD(log2n, 0) })?;
            Some(Self {
                setup,
                log2n,
                work: vec![0.0; size * 2],
                // vDSP uses up to 16 KiB of temporary space per component.
                scratch: vec![0.0; size.min(2048) * 2],
            })
        }

        pub(super) fn transform(&mut self, data: &mut [Complex], inverse: bool) {
            let (real, imag) = self.work.split_at_mut(data.len());
            for ((r, i), sample) in real.iter_mut().zip(imag.iter_mut()).zip(data.iter()) {
                *r = sample.re;
                *i = sample.im;
            }
            let split = SplitComplex {
                real: real.as_mut_ptr(),
                imag: imag.as_mut_ptr(),
            };
            let scratch_half = self.scratch.len() / 2;
            let (scratch_re, scratch_im) = self.scratch.split_at_mut(scratch_half);
            let scratch = SplitComplex {
                real: scratch_re.as_mut_ptr(),
                imag: scratch_im.as_mut_ptr(),
            };
            let direction = if inverse { -1 } else { 1 };
            // SAFETY: The live setup matches the data length. The two split
            // components and scratch are independent, sized for the FFT,
            // and exclusively borrowed for the whole call.
            unsafe {
                vDSP_fft_ziptD(
                    self.setup.as_ptr(),
                    &split,
                    1,
                    &scratch,
                    self.log2n,
                    direction,
                );
            }
            let scale = if inverse {
                1.0 / data.len() as f64
            } else {
                1.0
            };
            for ((r, i), sample) in real.iter().zip(imag).zip(data) {
                *sample = Complex::new(r * scale, *i * scale);
            }
        }
    }

    impl Drop for Plan {
        fn drop(&mut self) {
            // SAFETY: This is the unique owner of a valid vDSP setup.
            unsafe { vDSP_destroy_fftsetupD(self.setup.as_ptr()) };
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
        spectrum: &[f64],
        quarter: &mut BlockFft,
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
        let mut odd = spectrum[0] - spectrum[m];
        work[0].re = spectrum[0] + spectrum[m];
        work[q / 2].re = 2.0 * spectrum[q];
        let bins = spectrum[1..q].iter().zip(spectrum[q + 1..m].iter().rev());
        for (index, ((a, b), w)) in bins.zip(&self.twiddles[1..q]).enumerate() {
            let i = index + 1;
            let sum = a + b;
            let diff = a - b;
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
        let mirrored = std::iter::once(&work[0]).chain(work[1..].iter().rev());
        let folded = work.iter().zip(mirrored);
        let phases = self.twiddles.iter().step_by(2);
        for ((pair, (&a, b)), phase) in taps.chunks_mut(2).zip(folded).zip(phases) {
            // Unpack the inverse of the interleaved real sequence. The
            // quarter transform already includes 1/q, leaving a factor 1/4.
            let b = b.conj();
            let d = a - b;
            let y = a + b + Complex::new(d.im, -d.re) * phase.conj();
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
                    let twiddle = if inverse { twiddle.conj() } else { twiddle };
                    let even = data[start + offset];
                    let odd = data[start + offset + half] * twiddle;
                    data[start + offset] = even + odd;
                    data[start + offset + half] = even - odd;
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
    fn block_transforms_match_the_reference_in_both_directions() {
        for size in [8, 1024, 4096] {
            let reference = Fft::new(size);
            let mut block = BlockFft::new(size);
            let input: Vec<_> = (0..size)
                .map(|i| Complex::new((i as f64 * 0.37).cos(), (i as f64 * 0.47).sin()))
                .collect();
            let mut expected = input.clone();
            let mut actual = input;
            reference.forward(&mut expected);
            block.forward(&mut actual);
            for (a, b) in actual.iter().zip(&expected) {
                assert!((*a - *b).norm() < 1e-11);
            }
            reference.inverse(&mut expected);
            block.inverse(&mut actual);
            for (a, b) in actual.iter().zip(&expected) {
                assert!((*a - *b).norm() < 1e-12);
            }
        }
    }

    #[test]
    fn folded_even_inverse_matches_full_transform_with_dirty_scratch() {
        for size in [8, 64, 16_384] {
            let plan = Fft::new(size);
            let mut quarter = BlockFft::new(size / 4);
            let mut bins = vec![Complex::default(); size];
            for i in 0..=size / 2 {
                let bin = Complex::new((i as f64 * 0.37).cos() + i as f64 / size as f64, 0.0);
                bins[i] = bin;
                bins[(size - i) % size] = bin;
            }
            let spectrum: Vec<_> = bins[..=size / 2].iter().map(|bin| bin.re).collect();
            plan.inverse(&mut bins);
            for length in [1, (size / 2).min(1025), size / 2] {
                let mut work = vec![Complex::new(f64::NAN, f64::NAN); size / 4];
                let mut taps = vec![0.0; length];
                plan.inverse_even_prefix(&spectrum, &mut quarter, &mut work, &mut taps);
                for (index, (&tap, bin)) in taps.iter().zip(&bins).enumerate() {
                    assert!((tap - bin.re).abs() < 1e-12, "size {size}, tap {index}");
                }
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
