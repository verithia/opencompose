//! Biquad filter — the building block for EQ, high/low pass, shelving, etc.
//!
//! Standard Direct Form II transposed implementation.
//! Coefficient calculation from Audio EQ Cookbook (Robert Bristow-Johnson).

use std::f64::consts::PI;

const DEFAULT_RATE_CEILING: f64 = 0.45;
/// EQ controls reach 20 kHz at 44.1 kHz while retaining a margin below Nyquist.
pub(crate) const EQ_RATE_CEILING: f64 = 0.49;

#[derive(Debug, Clone, Copy, PartialEq)]
/// The biquad response shape.
pub enum FilterType {
    LowPass,
    HighPass,
    BandPass,
    Notch,
    Peak,
    LowShelf,
    HighShelf,
    /// First-order tilt shelf with a 10^(-G/40) centring term.
    TiltShelf,
}

/// Normalized biquad coefficients (a0 = 1) designed with the RBJ cookbook.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BiquadCoefficients {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl BiquadCoefficients {
    fn audition_history(&self) -> Option<u64> {
        use crate::audition::{RESIDUAL, settling_steps};

        if self.b0 == 1.0 && self.b1 == self.a1 && self.b2 == self.a2 {
            return Some(0);
        }
        // Solve z² + a1*z + a2 = 0. Complex conjugates share one
        // decay envelope. Real poles can be treated as two serial sections.
        let discriminant = self.a1 * self.a1 - 4.0 * self.a2;
        if discriminant < 0.0 {
            settling_steps(self.a2.sqrt(), RESIDUAL)
        } else {
            let root = discriminant.sqrt();
            let first = settling_steps(((-self.a1 + root) * 0.5).abs(), RESIDUAL)?;
            let second = settling_steps(((-self.a1 - root) * 0.5).abs(), RESIDUAL)?;
            Some(first.saturating_add(second))
        }
    }

    /// Design normalized coefficients at `sample_rate`; frequency clamps to
    /// 20 Hz..0.45·rate and Q to at least 0.05.
    pub fn design(
        filter_type: FilterType,
        freq: f64,
        q: f64,
        gain_db: f64,
        sample_rate: f64,
    ) -> Self {
        Self::design_with_ceiling(
            filter_type,
            freq,
            q,
            gain_db,
            sample_rate,
            DEFAULT_RATE_CEILING,
        )
    }

    pub(crate) fn design_with_ceiling(
        filter_type: FilterType,
        freq: f64,
        q: f64,
        gain_db: f64,
        sample_rate: f64,
        rate_fraction: f64,
    ) -> Self {
        let freq = freq.clamp(20.0, sample_rate * rate_fraction);
        let q = q.max(0.05);
        let w0 = 2.0 * PI * freq / sample_rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q);
        let a = 10.0_f64.powf(gain_db / 40.0); // amplitude for shelving/peak

        let (b0, b1, b2, a0, a1, a2) = match filter_type {
            FilterType::LowPass => (
                (1.0 - cos_w0) / 2.0,
                1.0 - cos_w0,
                (1.0 - cos_w0) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            FilterType::HighPass => (
                (1.0 + cos_w0) / 2.0,
                -(1.0 + cos_w0),
                (1.0 + cos_w0) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            FilterType::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha),
            FilterType::Notch => (
                1.0,
                -2.0 * cos_w0,
                1.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            FilterType::Peak => {
                let alpha_a = alpha * a;
                let alpha_div_a = alpha / a;
                (
                    1.0 + alpha_a,
                    -2.0 * cos_w0,
                    1.0 - alpha_a,
                    1.0 + alpha_div_a,
                    -2.0 * cos_w0,
                    1.0 - alpha_div_a,
                )
            }
            FilterType::LowShelf => {
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            FilterType::HighShelf => {
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            FilterType::TiltShelf => {
                let centring = 10.0_f64.powf(-gain_db / 40.0);
                let low = (w0 * centring * 0.5).tan();
                let high = (w0 / centring * 0.5).tan();
                let scale = centring * high / low;
                (
                    scale * (1.0 + low) / (1.0 + high),
                    scale * (low - 1.0) / (1.0 + high),
                    0.0,
                    1.0,
                    (high - 1.0) / (1.0 + high),
                    0.0,
                )
            }
        };

        Self::from_raw(b0, b1, b2, a0, a1, a2)
    }

    /// Normalize predesigned coefficients by a nonzero `a0`.
    #[inline]
    pub fn from_raw(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    /// Precompute `(z^-1_re, z^-1_im, z^-2_re, z^-2_im)` on the unit circle for
    /// repeated magnitude evaluations at fixed frequencies.
    #[inline]
    pub(crate) fn precompute_response_point(
        freq_hz: f64,
        sample_rate: f64,
    ) -> (f64, f64, f64, f64) {
        let w = 2.0 * PI * freq_hz.clamp(0.0, sample_rate * 0.5) / sample_rate;
        let (sin, cos) = w.sin_cos();
        (cos, -sin, cos * cos - sin * sin, -2.0 * sin * cos)
    }

    /// Magnitude response in dB at a precomputed unit-circle point `(z1r, z1i, z2r, z2i)`.
    #[inline]
    pub(crate) fn response_db_precomputed(&self, point: (f64, f64, f64, f64)) -> f64 {
        let (z1r, z1i, z2r, z2i) = point;
        let num_r = self.b0 + self.b1 * z1r + self.b2 * z2r;
        let num_i = self.b1 * z1i + self.b2 * z2i;
        let den_r = 1.0 + self.a1 * z1r + self.a2 * z2r;
        let den_i = self.a1 * z1i + self.a2 * z2i;
        let num = (num_r * num_r + num_i * num_i).sqrt();
        let den = (den_r * den_r + den_i * den_i).sqrt();
        if den <= f64::MIN_POSITIVE || !num.is_finite() {
            return 0.0;
        }
        20.0 * (num / den).log10()
    }

    /// Magnitude response at `freq_hz`, in dB.
    pub fn response_db(&self, freq_hz: f64, sample_rate: f64) -> f64 {
        self.response_db_precomputed(Self::precompute_response_point(freq_hz, sample_rate))
    }

    /// Coefficient delta that reaches `target` after `samples` updates.
    pub fn step_toward(&self, target: &Self, samples: f64) -> Self {
        let inv = 1.0 / samples.max(1.0);
        Self {
            b0: (target.b0 - self.b0) * inv,
            b1: (target.b1 - self.b1) * inv,
            b2: (target.b2 - self.b2) * inv,
            a1: (target.a1 - self.a1) * inv,
            a2: (target.a2 - self.a2) * inv,
        }
    }

    /// Move the coefficients one smoothing step toward a target.
    pub fn advance(&mut self, step: &Self) {
        self.b0 += step.b0;
        self.b1 += step.b1;
        self.b2 += step.b2;
        self.a1 += step.a1;
        self.a2 += step.a2;
    }
}

/// Direct Form II transposed state, one instance per channel.
#[derive(Debug, Clone, Copy, Default)]
pub struct BiquadState {
    z1: f64,
    z2: f64,
}

impl BiquadState {
    #[inline]
    /// Filter one sample and update the state.
    pub fn process(&mut self, coefficients: &BiquadCoefficients, input: f64) -> f64 {
        let output = coefficients.b0 * input + self.z1;
        self.z1 = coefficients.b1 * input - coefficients.a1 * output + self.z2;
        self.z2 = coefficients.b2 * input - coefficients.a2 * output;
        output
    }

    /// Clear the state to silence.
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    /// Flush denormal or non-finite delay elements to exact zero so silent
    /// tails cannot stall CPU pipelines or poison feedback loops.
    #[inline]
    pub fn flush_denormals(&mut self) {
        if !self.z1.is_finite() || self.z1.abs() < 1e-25 {
            self.z1 = 0.0;
        }
        if !self.z2.is_finite() || self.z2.abs() < 1e-25 {
            self.z2 = 0.0;
        }
    }
}

/// One channel of a biquad whose coefficients can change between samples.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BiquadHistory {
    input: [f64; 2],
    output: [f64; 2],
}

impl BiquadHistory {
    #[inline]
    pub(crate) fn process(&mut self, coefficients: &BiquadCoefficients, input: f64) -> f64 {
        // Direct form I keeps histories independent of the coefficients, so a
        // retune uses the actual preceding samples with the new response.
        // Pair corresponding terms so a unity response stays transparent.
        let first = coefficients.b1 * self.input[0] - coefficients.a1 * self.output[0];
        let second = coefficients.b2 * self.input[1] - coefficients.a2 * self.output[1];
        let output = coefficients.b0 * input + (first + second);
        self.input = [input, self.input[0]];
        self.output = [output, self.output[0]];
        output
    }
}

/// A two-channel biquad section with its coefficients and per-channel state.
#[derive(Debug, Clone)]
pub struct BiquadFilter {
    coefficients: BiquadCoefficients,
    // State (per channel)
    z1: [f64; 2],
    z2: [f64; 2],
    // Parameters
    filter_type: FilterType,
    freq: f64,
    q: f64,
    gain_db: f64,
    sample_rate: f64,
    rate_ceiling: f64,
}

impl BiquadFilter {
    pub(crate) fn audition_history(&self) -> Option<u64> {
        self.coefficients.audition_history()
    }

    /// Build a two-channel filter with clamped frequency and Q.
    pub fn new(filter_type: FilterType, freq: f64, q: f64, gain_db: f64, sample_rate: u32) -> Self {
        Self::with_rate_ceiling(
            filter_type,
            freq,
            q,
            gain_db,
            sample_rate,
            DEFAULT_RATE_CEILING,
        )
    }

    pub(crate) fn with_rate_ceiling(
        filter_type: FilterType,
        freq: f64,
        q: f64,
        gain_db: f64,
        sample_rate: u32,
        rate_ceiling: f64,
    ) -> Self {
        let mut f = Self {
            coefficients: BiquadCoefficients::default(),
            z1: [0.0; 2],
            z2: [0.0; 2],
            filter_type,
            rate_ceiling,
            freq: freq.clamp(20.0, sample_rate as f64 * rate_ceiling),
            q: q.max(0.1),
            gain_db,
            sample_rate: sample_rate as f64,
        };
        f.calculate_coefficients();
        f
    }

    /// Set frequency, Q and shelf/peak gain, then redesign.
    pub fn set_params(&mut self, freq: f64, q: f64, gain_db: f64) {
        self.freq = freq.clamp(20.0, self.sample_rate * self.rate_ceiling);
        self.q = q.max(0.1);
        self.gain_db = gain_db;
        self.calculate_coefficients();
    }

    /// Change the response shape and redesign from the current parameters.
    pub fn set_type(&mut self, filter_type: FilterType) {
        self.filter_type = filter_type;
        self.calculate_coefficients();
    }

    /// Effective coefficients' parameter state, including any safety bounds.
    pub fn params(&self) -> (f64, f64, f64) {
        (self.freq, self.q, self.gain_db)
    }

    /// Process stereo interleaved buffer in-place.
    pub fn process_stereo(&mut self, buffer: &mut [f32]) {
        let len = buffer.len();
        let mut i = 0;
        while i + 1 < len {
            for ch in 0..2 {
                let x = buffer[i + ch] as f64;
                let y = self.coefficients.b0 * x + self.z1[ch];
                self.z1[ch] = self.coefficients.b1 * x - self.coefficients.a1 * y + self.z2[ch];
                self.z2[ch] = self.coefficients.b2 * x - self.coefficients.a2 * y;
                buffer[i + ch] = y as f32;
            }
            i += 2;
        }
    }

    /// Process one sample of one channel (0 or 1).
    /// Filter one sample on `channel` and update its state.
    pub fn process_sample(&mut self, channel: usize, input: f64) -> f64 {
        let coefficients = &self.coefficients;
        let output = coefficients.b0 * input + self.z1[channel];
        self.z1[channel] = coefficients.b1 * input - coefficients.a1 * output + self.z2[channel];
        self.z2[channel] = coefficients.b2 * input - coefficients.a2 * output;
        output
    }

    /// Clear both channels to silence without changing coefficients.
    pub fn reset(&mut self) {
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
    }

    fn calculate_coefficients(&mut self) {
        self.coefficients = BiquadCoefficients::design_with_ceiling(
            self.filter_type,
            self.freq,
            self.q,
            self.gain_db,
            self.sample_rate,
            self.rate_ceiling,
        );
    }
}
