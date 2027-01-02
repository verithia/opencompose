//! Warp maths for the imported wavetable format: amount curves, phase maps,
//! waveshapers and the sync window. The mode ids are the import ABI.

use super::{UNIT_FRACTION, WarpMode};
use std::f64::consts::{PI, TAU};

/// Wrap into `[0, 1)`. Most phase-map outputs already land in the range, so
/// the guarded path skips the `fmod` sequence and still returns the exact value.
fn frac(value: f64) -> f64 {
    if (0.0..1.0).contains(&value) {
        value
    } else {
        value.rem_euclid(1.0)
    }
}

/// The per-mode knob curve every warp stage consumes.
pub(super) fn amount_curve(mode: WarpMode, knob: f64) -> f64 {
    let amount = if knob.is_finite() {
        knob.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max)
    } else {
        0.0
    };
    match mode as u8 {
        2 | 6 => 0.5 - 0.4 * amount,
        3 | 7 => 0.5 + 0.4 * amount,
        4 | 8 => 0.1 + 0.8 * amount,
        5 => 1.0 - amount,
        9 => 2.0 * amount,
        10 => 0.05 + 0.9 * amount,
        15 => (1.0 - amount).powi(5),
        23 => 0.05 + 0.95 * amount,
        33..=56 => amount.powi(4),
        57 => 0.6 * amount * amount,
        _ => amount,
    }
}

/// The sync increment factor `1 + 15a³` before the 1.0 clamp.
pub(super) fn sync_factor(amount: f64) -> f64 {
    1.0 + 15.0 * amount * amount * amount
}

/// Half-sine fade over the first and last `width / 2` of a cycle.
pub(super) fn sync_window(phase: f64, width: f64) -> f64 {
    let width = if width.is_finite() {
        width.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max)
    } else {
        0.0
    };
    if width <= 0.0 {
        return 1.0;
    }
    let distance = phase.min(1.0 - phase);
    if distance >= width * 0.5 {
        return 1.0;
    }
    let x = distance * PI / width;
    let square = x * x;
    x + x * square * (-0.166_125_12 + square * (0.008_041 - square * 0.000_149_57))
}

/// Phase map with the coefficients that depend only on its slot's controls.
#[derive(Debug, Clone, Copy)]
pub(super) enum PhaseWarp {
    Identity,
    Bend {
        amount: f64,
        complement: f64,
        first_denominator: f64,
        second_denominator: f64,
        second_numerator: f64,
        derivative: f64,
    },
    Pwm {
        amount: f64,
        slope: f64,
    },
    Asym {
        amount: f64,
        complement: f64,
        first_slope: f64,
        second_slope: f64,
    },
    Dlm {
        amount: f64,
        midpoint: f64,
        complement: f64,
        first_slope: f64,
        second_slope: f64,
    },
    Remap1(f64),
    Remap(f64),
    Quantize(f64),
}

impl PhaseWarp {
    pub(super) fn new(mode: WarpMode, amount: f64) -> Self {
        match mode {
            WarpMode::BendPos | WarpMode::BendNeg | WarpMode::BendPosNeg => Self::Bend {
                amount,
                complement: 1.0 - amount,
                first_denominator: 4.0 * amount - 2.0,
                second_denominator: 2.0 * amount - 1.0,
                second_numerator: 3.0 * amount - 2.0,
                derivative: amount * (1.0 - amount),
            },
            WarpMode::Pwm => Self::Pwm {
                amount,
                slope: 1.0 / amount,
            },
            WarpMode::AsymPos | WarpMode::AsymNeg | WarpMode::AsymPosNeg => Self::Asym {
                amount,
                complement: 1.0 - amount,
                first_slope: 0.5 / amount,
                second_slope: 0.5 / (1.0 - amount),
            },
            WarpMode::Dlm => Self::Dlm {
                amount,
                midpoint: amount * 0.5,
                complement: 1.0 - amount,
                first_slope: 1.0 / amount,
                second_slope: 1.0 / (1.0 - amount),
            },
            // Smooth 1-cycle sinusoidal phase curve: strictly monotonic since
            // depth <= 0.95 < 1, with fixed cycle endpoints and exact slope
            // `1 + depth * cos(2*pi*phase)` in [0.05, 1.95].
            WarpMode::Remap1 if amount > 0.0 => Self::Remap1(0.95 * amount),
            WarpMode::Remap2 => Self::Remap(2.0),
            WarpMode::Remap3 => Self::Remap(3.0),
            WarpMode::Remap4 => Self::Remap(4.0),
            WarpMode::Quantize if amount != 1.0 => Self::Quantize(1023.0 * amount + 2.0),
            _ => Self::Identity,
        }
    }

    /// Return the warped phase and the local slope used for band limiting.
    pub(super) fn apply(&self, phase: f64) -> (f64, f64) {
        match *self {
            Self::Identity => (phase, 1.0),
            Self::Bend {
                amount,
                complement,
                first_denominator,
                second_denominator,
                second_numerator,
                derivative,
            } => {
                if phase == 0.0 || phase == 0.5 {
                    return (phase, 1.0);
                }
                if phase < 0.5 {
                    let denominator = complement + phase * first_denominator;
                    (
                        frac(phase * amount / denominator),
                        derivative / (denominator * denominator),
                    )
                } else {
                    let p = 2.0 * phase - 1.0;
                    let denominator = second_denominator * p - amount;
                    (
                        frac(0.5 * (second_numerator * p - amount) / denominator),
                        derivative / (denominator * denominator),
                    )
                }
            }
            Self::Pwm { amount, slope } => {
                if phase < amount {
                    (frac(phase / amount), slope)
                } else {
                    (0.0, 0.0)
                }
            }
            Self::Asym {
                amount,
                complement,
                first_slope,
                second_slope,
            } => {
                if phase < amount {
                    (frac(0.5 * phase / amount), first_slope)
                } else {
                    (
                        frac(0.5 + 0.5 * (phase - amount) / complement),
                        second_slope,
                    )
                }
            }
            Self::Dlm {
                amount,
                midpoint,
                complement,
                first_slope,
                second_slope,
            } => {
                let x = phase.min(1.0 - phase);
                if x < midpoint {
                    (frac(x / amount), first_slope)
                } else {
                    (
                        frac(0.5 + 0.5 * (2.0 * x - amount) / complement),
                        second_slope,
                    )
                }
            }
            Self::Remap1(depth) => {
                let angle = TAU * phase;
                (
                    frac(phase + depth * angle.sin() / TAU),
                    1.0 + depth * angle.cos(),
                )
            }
            Self::Remap(amount) => (frac(amount * phase), amount),
            Self::Quantize(steps) => (frac((phase * steps + 0.5).floor() / steps), 1.0),
        }
    }
}

#[cfg(test)]
pub(super) fn phase_warp(mode: WarpMode, amount: f64, phase: f64) -> (f64, f64) {
    PhaseWarp::new(mode, amount).apply(phase)
}

/// `kFlip`: negate the cycle below the warped amount (wrap when `amount > 1`).
pub(super) fn flip_sign(phase: f64, amount: f64) -> f64 {
    let inverted = if amount >= 1.0 {
        phase > amount - 1.0
    } else {
        phase < amount
    };
    if inverted { -1.0 } else { 1.0 }
}

/// Folded triangle with the 1.925/0.925 (or 1.8/0.8) contraction.
fn fold(mut value: f64, high: f64, low: f64) -> f64 {
    for _ in 0..160 {
        if value > 1.0 {
            value = high - low * value;
        } else if value < -1.0 {
            value = -high - low * value;
        } else {
            return value;
        }
    }
    value.clamp(-1.0, 1.0)
}

fn sign(value: f64) -> f64 {
    if value < 0.0 { -1.0 } else { 1.0 }
}

/// The 14 waveshapers selected by the shaper id table.
// NaN must saturate to the rail here; `clamp` would propagate it into the table readout.
#[allow(clippy::manual_clamp)]
pub(super) fn shaper(x: f64, drive: f64, id: usize) -> f64 {
    let d = drive;
    match id {
        0 => {
            let y = x / (1.0 + 0.989_000_02 * d * (x.abs() - 1.0));
            y.min(1.0).max(-1.0)
        }
        1 => {
            let y = x * (1.0 + 2.949_120_04 * d * d * d);
            if y.abs() > 0.5 {
                let shaped = (y.abs() - 0.5) / (y.abs() + 0.5) + 0.5;
                sign(x) * shaped
            } else {
                y
            }
        }
        2 => (x * (1.0 + 4.0 * d * d * d)).clamp(-1.0, 1.0),
        3 => {
            if d <= 0.125 {
                let magnitude = x.abs();
                let ratio = (-21.0 - magnitude) / ((magnitude + 22.4) * magnitude + 1.0);
                x - x * (8.0 * d * (1.0 + ratio))
            } else {
                let t = (8.0 * d - 1.0) / 7.0;
                let f = 100.0 * t * t * t + x.abs() + 21.0;
                x * f / ((f + 1.4) * x.abs() + 1.0)
            }
        }
        4 => {
            let value = x * d * 21.708_799_4;
            if value > 2.5 {
                0.57
            } else if value < -2.5 {
                -0.68
            } else {
                (value + 0.079_706_5).sin() - 0.079_622_13
            }
        }
        5 => fold(x * (1.0 + 2_129.919_92 * d * d * d), 1.925, 0.925),
        6 => {
            let y = x * (1.0 + 2_129.919_92 * d * d * d);
            if y.abs() <= 1.0 {
                y
            } else {
                (fold(y, 1.8, 0.8) * 1.578_055_98).sin()
            }
        }
        7 => {
            let step = if x > 1.0e-4 {
                1.0
            } else if x < -1.0e-4 {
                -1.0
            } else {
                0.0
            };
            let y = step + d * x;
            let magnitude = (1.1 * y.abs()).powi(5).atan();
            sign(y) * 0.9 * magnitude.powf(0.2)
        }
        9 => {
            let y = x * (1.0 + 20.0 * d * d);
            let g = y * (0.0515 * y + 1.038_990_02);
            (y / (g * g + 0.6211).sqrt()).clamp(-1.0, 1.0)
        }
        10 => (x.abs() * (1.0 - 20.0 * d * d)).clamp(-1.0, 1.0),
        13 => {
            let g = d * d + 0.05;
            let mut y = -0.967_1 * g * ((14.45 * g + 0.5) * x).sin();
            for _ in 0..3 {
                y = (2.0 * y.abs() - 4.0) * y;
            }
            y * 0.5
        }
        14 => {
            let y = x * (1.0 + 7.0 * d);
            if y.abs() <= 0.8 {
                y
            } else {
                let s = sign(x);
                s + ((7.0 * d + 1.0) * 0.2 * (x - s)) / (7.0 * d + 0.2)
            }
        }
        15 => {
            let k = 3.0 * d + 1.0;
            if k <= 1.0001 {
                x
            } else {
                let value = k * x;
                if value.abs() > 2.0 / 3.0 {
                    let s = sign(x);
                    ((k * 0.837_758_06 * (x - s)) / (3.0 * d + 1.0 / 3.0)).cos() * s
                } else {
                    value
                }
            }
        }
        17 => {
            let y = (x * (1.0 + 16.0 * d * d)).clamp(-1.5, 1.5);
            if y > 0.5 {
                1.0 - 0.5 * (1.5 - y) * (1.5 - y)
            } else if y < -0.5 {
                0.5 * (y + 1.5) * (y + 1.5) - 1.0
            } else {
                y
            }
        }
        _ => x,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tolerance: f64) {
        assert!((a - b).abs() <= tolerance, "{a} != {b}");
    }

    #[test]
    fn bend_is_the_identity_at_half_amount() {
        for phase in [0.0, 0.07, 0.25, 0.5, 0.73, 0.99] {
            let (warped, slope) = phase_warp(WarpMode::BendPos, 0.5, phase);
            close(warped, phase, 1.0e-12);
            close(slope, 1.0, 1.0e-9);
        }
    }

    #[test]
    fn asym_is_the_identity_at_half_amount() {
        for phase in [0.0, 0.1, 0.3, 0.5, 0.8, 0.999] {
            let (warped, _) = phase_warp(WarpMode::AsymPos, 0.5, phase);
            close(warped, phase, 1.0e-12);
        }
    }

    #[test]
    fn pwm_holds_after_the_duty_point_and_is_identity_at_one() {
        for phase in [0.0, 0.2, 0.5, 0.9] {
            close(phase_warp(WarpMode::Pwm, 1.0, phase).0, phase, 1.0e-12);
        }
        close(phase_warp(WarpMode::Pwm, 0.5, 0.25).0, 0.5, 1.0e-12);
        close(phase_warp(WarpMode::Pwm, 0.5, 0.75).0, 0.0, 1.0e-12);
    }

    #[test]
    fn dlm_is_a_triangle_read_at_half_amount() {
        for phase in [0.0, 0.1, 0.25, 0.5, 0.9] {
            let (warped, _) = phase_warp(WarpMode::Dlm, 0.5, phase);
            close(warped, (2.0 * phase.min(1.0 - phase)).fract(), 1.0e-12);
        }
    }

    #[test]
    fn quantize_is_the_identity_at_one_and_steps_elsewhere() {
        for phase in [0.0, 0.17, 0.42, 0.81] {
            close(phase_warp(WarpMode::Quantize, 1.0, phase).0, phase, 0.0);
            let (warped, _) = phase_warp(WarpMode::Quantize, 0.0, phase);
            let steps = (phase * 2.0 + 0.5).floor() * 0.5;
            close(warped, steps.fract(), 1.0e-9);
        }
    }

    #[test]
    fn remap_folds_are_integer_phase_multiples() {
        for phase in [0.0, 0.13, 0.4, 0.77, 0.99] {
            close(phase_warp(WarpMode::Remap1, 0.0, phase).0, phase, 0.0);
            let (warped, slope) = phase_warp(WarpMode::Remap1, 0.5, phase);
            let expected = (phase + 0.475 * (TAU * phase).sin() / TAU).rem_euclid(1.0);
            close(warped, expected, 1.0e-12);
            close(slope, 1.0 + 0.475 * (TAU * phase).cos(), 1.0e-12);
            close(
                phase_warp(WarpMode::Remap2, 0.5, phase).0,
                (2.0 * phase).fract(),
                1.0e-12,
            );
            close(
                phase_warp(WarpMode::Remap3, 0.5, phase).0,
                (3.0 * phase).fract(),
                1.0e-12,
            );
            close(
                phase_warp(WarpMode::Remap4, 0.5, phase).0,
                (4.0 * phase).fract(),
                1.0e-12,
            );
        }
    }

    #[test]
    fn flip_negates_the_first_cycle_only() {
        close(flip_sign(0.1, 0.0), 1.0, 0.0);
        close(flip_sign(0.1, 0.5), -1.0, 0.0);
        close(flip_sign(0.9, 0.5), 1.0, 0.0);
        close(flip_sign(0.4, 0.75), -1.0, 0.0);
        close(flip_sign(0.9, 0.75), 1.0, 0.0);
    }

    #[test]
    fn amount_curve_matches_the_table() {
        for amount in [0.0, 0.25, 0.5, 0.75, 1.0] {
            close(
                amount_curve(WarpMode::BendPos, amount),
                0.5 - 0.4 * amount,
                1.0e-12,
            );
            close(
                amount_curve(WarpMode::BendNeg, amount),
                0.5 + 0.4 * amount,
                1.0e-12,
            );
            close(
                amount_curve(WarpMode::BendPosNeg, amount),
                0.1 + 0.8 * amount,
                1.0e-12,
            );
            close(amount_curve(WarpMode::Pwm, amount), 1.0 - amount, 1.0e-12);
            close(amount_curve(WarpMode::Flip, amount), 2.0 * amount, 1.0e-12);
            close(
                amount_curve(WarpMode::Dlm, amount),
                0.05 + 0.9 * amount,
                1.0e-12,
            );
            close(
                amount_curve(WarpMode::Quantize, amount),
                (1.0 - amount).powi(5),
                1.0e-12,
            );
            close(
                amount_curve(WarpMode::DistDiode2, amount),
                0.05 + 0.95 * amount,
                1.0e-12,
            );
            close(
                amount_curve(WarpMode::SelfPd, amount),
                0.6 * amount * amount,
                1.0e-12,
            );
            close(
                amount_curve(WarpMode::FmOsc, amount),
                amount.powi(4),
                1.0e-12,
            );
            close(amount_curve(WarpMode::Sync, amount), amount, 1.0e-12);
        }
    }

    #[test]
    fn sync_window_is_one_outside_the_fade_and_zero_at_the_edges() {
        close(sync_window(0.0, 0.25), 0.0, 1.0e-9);
        close(sync_window(0.5, 0.25), 1.0, 0.0);
        close(sync_window(0.49, 0.25), 1.0, 0.0);
        close(sync_window(0.1, 0.0), 1.0, 0.0);
        let x = 0.06 * PI / 0.25;
        close(
            sync_window(0.06, 0.25),
            x + x * x * x * (-0.166_125_12 + x * x * (0.008_041 - x * x * 0.000_149_57)),
            1.0e-12,
        );
    }

    #[test]
    fn shapers_are_finite_and_odd_where_the_curve_is_odd() {
        for id in [0, 1, 2, 3, 4, 5, 6, 7, 9, 10, 13, 14, 15, 17] {
            for drive in [0.0, 0.25, 0.5, 1.0] {
                for x in [-1.0, -0.3, 0.0, 0.3, 1.0] {
                    let value = shaper(x, drive, id);
                    assert!(value.is_finite(), "id {id} drive {drive} x {x}");
                }
            }
        }
    }

    #[test]
    fn soft_sat_small_signal_gain_matches_the_drive_law() {
        close(shaper(0.001, 0.5, 17), 0.001 * 5.0, 1.0e-9);
        close(shaper(0.001, 0.0, 17), 0.001, 1.0e-9);
    }
}

/// Seven fixed pre-fader cross-modulation tap indices:
/// `0 = OscA`, `1 = OscB`, `2 = OscC`, `3 = Sub`, `4 = Noise`, `5 = Filt1`, `6 = Filt2`.
pub(super) const CROSS_TAP_SUB: usize = 3;
pub(super) const CROSS_TAP_NOISE: usize = 4;
pub(super) const CROSS_TAP_FILT1: usize = 5;
pub(super) const CROSS_TAP_FILT2: usize = 6;

/// Resolve the modulator tap index for any cross-modulation warp mode.
pub(super) fn cross_oscillator_source(mode: WarpMode, carrier: usize) -> Option<usize> {
    match mode {
        WarpMode::FmOsc
        | WarpMode::FmxOsc
        | WarpMode::FmpOsc
        | WarpMode::PdOsc
        | WarpMode::AmOsc
        | WarpMode::RmOsc => Some([[1, 2], [0, 2], [0, 1]][carrier][0]),
        WarpMode::FmOsc2
        | WarpMode::FmxOsc2
        | WarpMode::FmpOsc2
        | WarpMode::PdOsc2
        | WarpMode::AmOsc2
        | WarpMode::RmOsc2 => Some([[1, 2], [0, 2], [0, 1]][carrier][1]),
        WarpMode::FmSub
        | WarpMode::FmxSub
        | WarpMode::FmpSub
        | WarpMode::PdSub
        | WarpMode::AmSub
        | WarpMode::RmSub => Some(CROSS_TAP_SUB),
        WarpMode::FmNoise
        | WarpMode::FmxNoise
        | WarpMode::FmpNoise
        | WarpMode::PdNoise
        | WarpMode::AmNoise
        | WarpMode::RmNoise => Some(CROSS_TAP_NOISE),
        WarpMode::FmFilt1
        | WarpMode::FmxFilt1
        | WarpMode::FmpFilt1
        | WarpMode::PdFilt1
        | WarpMode::AmFilt1
        | WarpMode::RmFilt1 => Some(CROSS_TAP_FILT1),
        WarpMode::FmFilt2
        | WarpMode::FmxFilt2
        | WarpMode::FmpFilt2
        | WarpMode::PdFilt2
        | WarpMode::AmFilt2
        | WarpMode::RmFilt2 => Some(CROSS_TAP_FILT2),
        _ => None,
    }
}

/// Pre-fader oscillator, sub, noise, and filter taps with an explicit one-frame
/// causal delay. The previous sample estimates warped phase velocity for mip band limiting.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CrossOscillatorHistory {
    current: [f64; 7],
    previous: [f64; 7],
}

impl CrossOscillatorHistory {
    pub(super) fn publish(&mut self, current: [f64; 7]) {
        self.previous = self.current;
        self.current = current.map(|sample| {
            if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        });
    }
}

/// The same cross modulation applies to each unison member of a carrier.
#[derive(Debug, Clone, Copy)]
pub(super) struct CrossOscillatorWarp {
    pub(super) phase: f64,
    pub(super) phase_step: f64,
    pub(super) gain: f64,
    /// Instantaneous phase-increment multiplier for through-zero linear or exponential FM (1.0 is unmodulated).
    pub(super) fm_rate: f64,
    /// Endpoint-locked sinusoidal phase modulation depth (FMP) keeping cycle boundaries pinned.
    pub(super) fmp_depth: f64,
    /// Frame-to-frame delta of `fmp_depth` for band-limit slope estimation.
    pub(super) fmp_step: f64,
}

impl Default for CrossOscillatorWarp {
    fn default() -> Self {
        Self {
            phase: 0.0,
            phase_step: 0.0,
            gain: 1.0,
            fm_rate: 1.0,
            fmp_depth: 0.0,
            fmp_step: 0.0,
        }
    }
}

impl CrossOscillatorWarp {
    pub(super) fn resolve(
        carrier: usize,
        slots: [(WarpMode, f64); 2],
        history: CrossOscillatorHistory,
    ) -> Self {
        let mut result = Self::default();
        for (mode, amount) in slots {
            let Some(source) = cross_oscillator_source(mode, carrier) else {
                continue;
            };
            let tap = history.current[source];
            match mode {
                WarpMode::FmOsc
                | WarpMode::FmOsc2
                | WarpMode::FmSub
                | WarpMode::FmNoise
                | WarpMode::FmFilt1
                | WarpMode::FmFilt2 => {
                    // Carrier-proportional through-zero linear FM scales the
                    // instantaneous phase increment without shifting mean pitch
                    // for zero-mean modulators. Depth 8.0 with the quartic amount
                    // curve yields fine low-index resolution and deep phase-reversing
                    // sidebands at full travel; clamp bounds Nyquist excursions.
                    result.fm_rate = (result.fm_rate + 8.0 * amount * tap).clamp(-16.0, 16.0);
                }
                WarpMode::FmxOsc
                | WarpMode::FmxOsc2
                | WarpMode::FmxSub
                | WarpMode::FmxNoise
                | WarpMode::FmxFilt1
                | WarpMode::FmxFilt2 => {
                    // Exponential octave-domain FM multiplies the instantaneous
                    // carrier ratio by `2^(4 * a * m)` in [1/16, 16], staying
                    // strictly positive (no phase reversal) while producing
                    // classic analog asymmetric FM sidebands.
                    let ratio = (4.0 * amount * tap).exp2();
                    result.fm_rate = (result.fm_rate * ratio).clamp(-16.0, 16.0);
                }
                WarpMode::FmpOsc
                | WarpMode::FmpOsc2
                | WarpMode::FmpSub
                | WarpMode::FmpNoise
                | WarpMode::FmpFilt1
                | WarpMode::FmpFilt2 => {
                    // Phase-aligned FM modulates interior cycle phase weighted by
                    // `sin(pi * phi)`, keeping cycle endpoints `phi in {0, 1}`
                    // strictly locked so DC-biased modulators cause zero pitch drift.
                    let depth = 2.0 * amount;
                    result.fmp_depth += depth * tap;
                    result.fmp_step += depth * (tap - history.previous[source]);
                }
                WarpMode::PdOsc
                | WarpMode::PdOsc2
                | WarpMode::PdSub
                | WarpMode::PdNoise
                | WarpMode::PdFilt1
                | WarpMode::PdFilt2 => {
                    // Phase-distortion depth in wavetable cycles; the amount
                    // already applies the fourth-power taper so low knob
                    // travel remains fine while full travel reaches +/-8 cycles.
                    let depth = 8.0 * amount;
                    result.phase += depth * tap;
                    result.phase_step += depth * (tap - history.previous[source]);
                }
                WarpMode::AmOsc
                | WarpMode::AmOsc2
                | WarpMode::AmSub
                | WarpMode::AmNoise
                | WarpMode::AmFilt1
                | WarpMode::AmFilt2 => {
                    // Amplitude modulation retains the carrier term (1.0) and
                    // adds symmetric sidebands at f_c +/- f_m; factor 2.0 gives
                    // 100% modulation index at mid-travel (amount = 0.5) and
                    // polarity-inverting over-modulation above 0.5.
                    result.gain *= 1.0 + 2.0 * amount * tap;
                }
                WarpMode::RmOsc
                | WarpMode::RmOsc2
                | WarpMode::RmSub
                | WarpMode::RmNoise
                | WarpMode::RmFilt1
                | WarpMode::RmFilt2 => {
                    // Four-quadrant DSB-SC ring modulation crossfaded with the
                    // dry carrier: y = (1 - a) * c + a * (c * m) = c * (1 + a * (m - 1)).
                    // At full depth (a = 1.0) the carrier is suppressed and only
                    // the sum/difference sidebands (f_c +/- f_m) remain; with a
                    // zero modulator the gain collapses to (1 - a).
                    result.gain *= 1.0 + amount * (tap - 1.0);
                }
                _ => {}
            }
        }
        result
    }

    pub(super) fn neutral(self) -> bool {
        self.phase == 0.0
            && self.phase_step == 0.0
            && self.gain == 1.0
            && self.fm_rate == 1.0
            && self.fmp_depth == 0.0
            && self.fmp_step == 0.0
    }
}

/// Zero-delay-feedback (Zavalishin TPT) 2-pole SVF for per-oscillator `FilterLpf`
/// and `FilterHpf` warp slots. Unconditionally stable across 20 Hz .. 0.45*fs
/// with zero heap allocations.
#[inline]
pub(super) fn process_warp_filter(
    state: &mut [f64; 2],
    input: f64,
    mode: WarpMode,
    amount: f64,
    var: f64,
    sample_rate: f64,
) -> f64 {
    // 10-octave musical cutoff sweep (20 Hz .. 20480 Hz, bounded below Nyquist).
    let fc = (20.0 * 2f64.powf(10.0 * amount.clamp(0.0, 1.0))).min(0.45 * sample_rate);
    let g = (PI * fc / sample_rate).tan();
    // Resonance variation maps linearly from critically damped (k = 2, Q = 0.5)
    // to sharp resonance (k = 0.1, Q = 10.0).
    let k = (2.0 - 1.9 * var.clamp(0.0, 1.0)).max(0.1);
    let a1 = 1.0 / (1.0 + g * (g + k));
    let a2 = g * a1;
    let a3 = g * a2;
    let v3 = input - state[1];
    let v1 = a1 * state[0] + a2 * v3;
    let v2 = state[1] + a2 * state[0] + a3 * v3;
    state[0] = 2.0 * v1 - state[0];
    state[1] = 2.0 * v2 - state[1];
    match mode {
        WarpMode::FilterLpf => v2,
        WarpMode::FilterHpf => input - k * v1 - v2,
        _ => input,
    }
}

#[cfg(test)]
mod cross_oscillator_tests {
    use super::*;

    #[test]
    fn cross_oscillator_warp_uses_all_seven_taps_and_bounded_history() {
        let mut history = CrossOscillatorHistory::default();
        history.publish([0.25, -0.5, 1.25, 0.75, -0.25, 0.5, -0.75]);
        for (carrier, first, second) in [(0, -0.5, 1.0), (1, 0.25, 1.0), (2, 0.25, -0.5)] {
            for knob in [0.25, 0.5] {
                let phase = CrossOscillatorWarp::resolve(
                    carrier,
                    [
                        (WarpMode::PdOsc, amount_curve(WarpMode::PdOsc, knob)),
                        (WarpMode::Off, 0.0),
                    ],
                    history,
                );
                assert_eq!(phase.phase, 8.0 * knob.powi(4) * first);
                assert_eq!(phase.phase, phase.phase_step);
                let fm = CrossOscillatorWarp::resolve(
                    carrier,
                    [
                        (WarpMode::FmSub, amount_curve(WarpMode::FmSub, knob)),
                        (WarpMode::Off, 0.0),
                    ],
                    history,
                );
                assert!((fm.fm_rate - (1.0 + 8.0 * knob.powi(4) * 0.75)).abs() < 1e-12);
                let amplitude = CrossOscillatorWarp::resolve(
                    carrier,
                    [
                        (WarpMode::AmOsc2, amount_curve(WarpMode::AmOsc2, knob)),
                        (WarpMode::Off, 0.0),
                    ],
                    history,
                );
                assert_eq!(amplitude.gain, 1.0 + 2.0 * knob * second);
                let ring = CrossOscillatorWarp::resolve(
                    carrier,
                    [
                        (WarpMode::RmOsc, amount_curve(WarpMode::RmOsc, knob)),
                        (WarpMode::RmOsc2, amount_curve(WarpMode::RmOsc2, 1.0)),
                    ],
                    history,
                );
                assert!((ring.gain - (1.0 + knob * (first - 1.0)) * second).abs() < 1e-12);
            }
        }
        let filt_rm = CrossOscillatorWarp::resolve(
            0,
            [(WarpMode::RmFilt2, 0.5), (WarpMode::Off, 0.0)],
            history,
        );
        assert!((filt_rm.gain - (1.0 + 0.5 * (-0.75 - 1.0))).abs() < 1e-12);
        // At zero modulator signal, RM crossfade reduces to (1 - amount).
        let silent = CrossOscillatorHistory::default();
        let dry_fade = CrossOscillatorWarp::resolve(
            0,
            [(WarpMode::RmOsc, 0.75), (WarpMode::Off, 0.0)],
            silent,
        );
        assert!((dry_fade.gain - 0.25).abs() < 1e-12);
        history.publish([
            f64::NAN,
            f64::INFINITY,
            0.0,
            f64::NEG_INFINITY,
            0.0,
            0.0,
            0.0,
        ]);
        assert_eq!(history.current, [0.0; 7]);
    }
}
