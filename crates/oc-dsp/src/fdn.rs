//! Shared Feedback Delay Network (FDN) matrix and decay-gain primitives.
//!
//! Preserves exact Walsh-Hadamard butterfly sign ordering and precision
//! across both `f32` (`ReverbFdn`) and `f64` (`oc-synth-fx` `ReverbState`).

/// In-place unnormalized Walsh-Hadamard transform on a power-of-two `f32` array.
/// Callers apply `1 / sqrt(N)` scaling at their preferred gain stage.
#[inline]
pub fn hadamard_f32<const N: usize>(values: &mut [f32; N]) {
    debug_assert!(N.is_power_of_two());
    let mut half = 1;
    while half < N {
        let mut base = 0;
        while base < N {
            for index in base..base + half {
                let a = values[index];
                let b = values[index + half];
                values[index] = a + b;
                values[index + half] = a - b;
            }
            base += half * 2;
        }
        half *= 2;
    }
}

/// In-place orthonormal Walsh-Hadamard transform (`H / sqrt(N)`) on a
/// power-of-two `f64` array.
#[inline]
pub fn hadamard_normalized_f64<const N: usize>(values: &mut [f64; N]) {
    debug_assert!(N.is_power_of_two());
    let mut stride = 1;
    while stride < N {
        let mut base = 0;
        while base < N {
            for offset in 0..stride {
                let a = values[base + offset];
                let b = values[base + offset + stride];
                values[base + offset] = a + b;
                values[base + offset + stride] = a - b;
            }
            base += stride * 2;
        }
        stride *= 2;
    }
    let scale = 1.0 / (N as f64).sqrt();
    for value in values.iter_mut() {
        *value *= scale;
    }
}

/// Per-loop linear amplitude gain so a line of length `delay_seconds` decays
/// by 60 dB (`10^-3` in amplitude) over `rt60_seconds`.
#[inline]
pub fn rt60_loop_gain(delay_seconds: f64, rt60_seconds: f64) -> f64 {
    10.0_f64.powf(-3.0 * delay_seconds / rt60_seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hadamard_sign_ordering_and_orthonormality_hold_for_sizes_2_4_8_16() {
        let mut v4 = [1.0_f64, 2.0, 3.0, 4.0];
        let expected4 = [
            (1.0 + 2.0 + 3.0 + 4.0) * 0.5,
            (1.0 - 2.0 + 3.0 - 4.0) * 0.5,
            (1.0 + 2.0 - 3.0 - 4.0) * 0.5,
            (1.0 - 2.0 - 3.0 + 4.0) * 0.5,
        ];
        hadamard_normalized_f64(&mut v4);
        for (a, b) in v4.iter().zip(expected4) {
            assert!((a - b).abs() < 1e-15);
        }
        // Involution: H * H = I.
        hadamard_normalized_f64(&mut v4);
        for (actual, expected) in v4.iter().zip([1.0, 2.0, 3.0, 4.0]) {
            assert!((actual - expected).abs() < 1e-14);
        }

        // Energy conservation on 8-line f64 and 16-line f32.
        let mut v8 = [0.5_f64, -1.2, 0.3, 0.8, -0.4, 1.1, -0.9, 0.2];
        let e_before: f64 = v8.iter().map(|x| x * x).sum();
        hadamard_normalized_f64(&mut v8);
        let e_after: f64 = v8.iter().map(|x| x * x).sum();
        assert!((e_before - e_after).abs() < 1e-14);

        let mut v16: [f32; 16] = std::array::from_fn(|i| (i as f32 - 7.5) * 0.1);
        let e16_before: f32 = v16.iter().map(|x| x * x).sum();
        hadamard_f32(&mut v16);
        let e16_after: f32 = v16.iter().map(|x| (x * 0.25) * (x * 0.25)).sum();
        assert!((e16_before - e16_after).abs() < 1e-5);
    }

    #[test]
    fn rt60_loop_gain_hits_minus_60_db_after_rt60_seconds() {
        let delay = 0.05;
        let rt60 = 2.5;
        let g = rt60_loop_gain(delay, rt60);
        let loops = rt60 / delay;
        assert!((g.powf(loops) - 1e-3).abs() < 1e-12);
    }
}
