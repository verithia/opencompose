//! Shared allocation-free circular delay-line tap readers.
//!
//! Each processor keeps ownership of its own delay memory, write cursor, and
//! precision (`f32` or `f64`). These helpers unify wrapped addressing, negative
//! position handling, linear/Hermite/sinc interpolation, and boundary tests.

use std::sync::OnceLock;

use crate::kernel::{kaiser, sinc};

/// Taps per phase in the shared windowed-sinc fractional delay table.
pub const SINC_INTERP_TAPS: usize = 8;
/// Quantized fractional phases in the shared windowed-sinc delay table.
pub const SINC_INTERP_PHASES: usize = 256;

/// Linear fractional read of an `f32` ring buffer at an arbitrary (including
/// negative or out-of-range) `position`, wrapped with Euclidean modulo.
#[inline]
pub fn read_linear_f32(buffer: &[f32], position: f64) -> f32 {
    let len = buffer.len();
    debug_assert!(len > 0);
    let base = position.floor() as isize;
    let frac = position - base as f64;
    let first = base.rem_euclid(len as isize) as usize;
    let second = if first + 1 == len { 0 } else { first + 1 };
    buffer[first] * (1.0 - frac) as f32 + buffer[second] * frac as f32
}

/// Linear fractional read of an `f32` ring buffer accumulated in `f64` precision,
/// wrapped with Euclidean modulo.
#[inline]
pub fn read_linear_f32_as_f64(buffer: &[f32], position: f64) -> f64 {
    let len = buffer.len();
    debug_assert!(len > 0);
    let base = position.floor() as isize;
    let frac = position - base as f64;
    let first = base.rem_euclid(len as isize) as usize;
    let second = if first + 1 == len { 0 } else { first + 1 };
    f64::from(buffer[first]) * (1.0 - frac) + f64::from(buffer[second]) * frac
}

/// Backward fractional tap read from a pre-resolved integer ring index
/// (`near = buffer[index]`, `far = buffer[index - 1]` wrapped).
#[inline]
pub fn read_tap_backward_f32(buffer: &[f32], index: usize, fraction: f32) -> f32 {
    let near = buffer[index];
    if fraction != 0.0 {
        let far = buffer[if index == 0 {
            buffer.len() - 1
        } else {
            index - 1
        }];
        near + (far - near) * fraction
    } else {
        near
    }
}

/// 4-point Catmull-Rom cubic Hermite fractional delay read (Smith 2010 §4.2).
/// Exact at integer delays and preserves high-frequency response on modulated
/// delay lines.
#[inline]
pub fn read_hermite_f64(buffer: &[f64], write: usize, delay: f64) -> f64 {
    let len = buffer.len();
    debug_assert!(len >= 4);
    let wrapped = (write as f64 - delay).rem_euclid(len as f64);
    // Tiny negative offsets can round up to `len as f64` in IEEE-754 rem_euclid.
    let i1 = (wrapped.floor() as usize) % len;
    let t = wrapped - wrapped.floor();
    if t == 0.0 {
        return buffer[i1];
    }
    let i0 = if i1 == 0 { len - 1 } else { i1 - 1 };
    let i2 = if i1 + 1 == len { 0 } else { i1 + 1 };
    let i3 = if i2 + 1 == len { 0 } else { i2 + 1 };
    let y0 = buffer[i0];
    let y1 = buffer[i1];
    let y2 = buffer[i2];
    let y3 = buffer[i3];
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}

/// Shared immutable 8-tap, 256-phase Kaiser-windowed sinc table (16 KiB).
/// Phase 0 is the exact centre tap; initialized once on the load/control path.
pub fn sinc_interp_table() -> &'static [[f64; SINC_INTERP_TAPS]; SINC_INTERP_PHASES] {
    static TABLE: OnceLock<[[f64; SINC_INTERP_TAPS]; SINC_INTERP_PHASES]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [[0.0; SINC_INTERP_TAPS]; SINC_INTERP_PHASES];
        for (phase, row) in table.iter_mut().enumerate() {
            let fraction = phase as f64 / SINC_INTERP_PHASES as f64;
            let mut sum = 0.0;
            for (tap, coefficient) in row.iter_mut().enumerate() {
                let offset = fraction - (tap as f64 - 3.0);
                *coefficient = sinc(offset) * kaiser(tap, SINC_INTERP_TAPS, 8.0);
                sum += *coefficient;
            }
            for coefficient in row.iter_mut() {
                *coefficient /= sum;
            }
        }
        table
    })
}

/// Fractional 8-tap Kaiser-windowed sinc read of `buffer` at `position`,
/// wrapped into the ring buffer.
#[inline]
pub fn read_sinc_f64(
    buffer: &[f64],
    position: f64,
    taps: &[[f64; SINC_INTERP_TAPS]; SINC_INTERP_PHASES],
) -> f64 {
    let len = buffer.len();
    debug_assert!(len >= SINC_INTERP_TAPS);
    let wrapped = position.rem_euclid(len as f64);
    // Tiny negative positions can round up to `len as f64` in IEEE-754 rem_euclid.
    let base = (wrapped.floor() as usize) % len;
    let phase = ((wrapped - wrapped.floor()) * SINC_INTERP_PHASES as f64).round() as usize;
    if phase == 0 {
        return buffer[base];
    }
    if phase >= SINC_INTERP_PHASES {
        return buffer[(base + 1) % len];
    }
    let row = &taps[phase];
    let mut sum = 0.0;
    for (tap, coefficient) in row.iter().enumerate() {
        let index = (base + len + tap - 3) % len;
        sum += coefficient * buffer[index];
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_readers_handle_exact_integer_fractional_wrap_and_negative_positions() {
        let buf = [10.0_f32, 20.0, 30.0, 40.0];
        // Exact integer positions and multi-wrap equivalences.
        for i in 0..4 {
            assert_eq!(read_linear_f32(&buf, i as f64), buf[i]);
            assert_eq!(read_linear_f32(&buf, (i + 4) as f64), buf[i]);
            assert_eq!(read_linear_f32(&buf, (i as isize - 4) as f64), buf[i]);
            assert_eq!(read_linear_f32_as_f64(&buf, i as f64), f64::from(buf[i]));
            assert_eq!(
                read_linear_f32_as_f64(&buf, (i as isize - 8) as f64),
                f64::from(buf[i])
            );
        }
        // Fractional midpoint and wrap from len - 1 to 0.
        assert!((read_linear_f32(&buf, 0.25) - 12.5).abs() < 1e-6);
        assert!((read_linear_f32(&buf, 3.5) - 25.0).abs() < 1e-6);
        assert!((read_linear_f32(&buf, -0.5) - 25.0).abs() < 1e-6);
        assert!((read_linear_f32_as_f64(&buf, -0.25) - 17.5).abs() < 1e-12);
        // Tiny negative position right below 0 wraps cleanly between buf[3] and buf[0].
        assert!((read_linear_f32(&buf, -1e-12) - 10.0).abs() < 1e-5);
    }

    #[test]
    fn backward_tap_reader_handles_zero_wrap_and_zero_fraction() {
        let buf = [1.0_f32, 2.0, 3.0, 4.0];
        assert_eq!(read_tap_backward_f32(&buf, 0, 0.0), 1.0);
        assert_eq!(read_tap_backward_f32(&buf, 0, 0.25), 1.75);
        assert_eq!(read_tap_backward_f32(&buf, 2, 0.5), 2.5);
    }

    #[test]
    fn hermite_and_sinc_preserve_dc_exact_integers_and_negative_wrap_edges() {
        let dc = [0.75_f64; 16];
        let table = sinc_interp_table();
        for pos in [-1e-20, -16.25, -0.5, 0.0, 0.37, 15.99999, 16.0, 32.125] {
            let h = read_hermite_f64(&dc, 0, -pos);
            let s = read_sinc_f64(&dc, pos, table);
            assert!((h - 0.75).abs() < 1e-12, "hermite dc at {pos}: {h}");
            assert!((s - 0.75).abs() < 1e-12, "sinc dc at {pos}: {s}");
        }

        // Exact integer delays recover exact stored values with zero error.
        let ramp: Vec<f64> = (0..16).map(|i| i as f64 * 0.125).collect();
        for write in [0, 3, 15] {
            for delay in [2.0, 5.0, 13.0] {
                let expected = ramp[(write + 16 - delay as usize) % 16];
                assert_eq!(read_hermite_f64(&ramp, write, delay), expected);
                assert_eq!(read_sinc_f64(&ramp, write as f64 - delay, table), expected);
            }
        }
        // Tiny negative offset near wrap does not panic.
        let _ = read_hermite_f64(&ramp, 0, 1e-20);
        let _ = read_sinc_f64(&ramp, -1e-20, table);
    }
}
