//! Compact synth-level FX rack.
//!
//! The rack runs after the voice sum and before the output soft clip. It holds
//! at most [`MAX_SYNTH_FX`] modules with a fixed parameter palette per type.
//! A patch stores the tree in preorder: serial nodes, and split or parallel
//! nodes whose child chains follow them. [`SynthFxChain`] resolves that tree
//! into branch spans when the patch loads, so processing never allocates.
//!
//! Every time-based module owns an independent state, up to the rack capacity.
//! Two states per type are initially prepared; additional states are allocated
//! only by topology preparation in [`SynthFxChain::sync_from_patch`]. Buffers
//! are sized for [`MAX_FX_SAMPLE_RATE`]; higher rates clamp delay times to the
//! available storage instead of allocating on the audio thread.

use oc_dsp::AudioEffect;
use oc_dsp::biquad::{BiquadCoefficients, BiquadState};
use oc_dsp::compander::{Compander, lookahead_samples};
use oc_dsp::delay_line::{
    SINC_INTERP_PHASES, SINC_INTERP_TAPS, read_hermite_f64 as hermite_read,
    read_sinc_f64 as sinc_read, sinc_interp_table,
};
use oc_dsp::fdn::{hadamard_normalized_f64, rt60_loop_gain};
use oc_dsp::fft::{Complex, Fft};
use oc_dsp::frequency_shift::{QUADRATURE_LATENCY, StereoQuadrature};
use oc_dsp::kernel::{HALF_BAND_CENTER, HALF_BAND_TAPS, half_band_kernel, true_half_band_kernel};
use oc_dsp::multiband::MultibandCompressor;
use oc_dsp::oversampler::{LATENCY as DRIVE_LATENCY, Oversampler4x};
use serde::{Deserialize, Serialize};
use std::f64::consts::{LN_2, PI, SQRT_2, TAU};
use std::sync::OnceLock;

/// Largest number of modules one synth rack can hold.
pub const MAX_SYNTH_FX: usize = 16;
/// Sub-block frame count processed per module in block mode, matching the
/// synth's 32-sample FX modulation control tick.
pub const FX_BLOCK_SIZE: usize = 32;
pub(crate) const MAX_FX_VALUE_SLOTS: usize = 44;
/// Neutral position of the rack multiband downward threshold fader.
pub const MULTIBAND_THRESHOLD_MIDPOINT: f64 = 0.5;
/// Largest sample rate the preallocated time-effect buffers are sized for.
pub const MAX_FX_SAMPLE_RATE: f64 = 96_000.0;
/// Shortest rack Delay time exposed in seconds.
pub const MIN_DELAY_SECONDS: f64 = oc_dsp::schema::delay::SYNTH_MIN_SECONDS;
/// Longest rack Delay time exposed in seconds.
pub const MAX_DELAY_SECONDS: f64 = oc_dsp::schema::delay::SYNTH_MAX_SECONDS;
const MAX_DELAY_SAMPLES: usize = 115_204; // 1.2 s at 96 kHz
/// Cover the highest export rate without allocating when the rate changes.
const DELAY_MAX_RATE: usize = 192_000;
const DELAY_INTERP_TAPS: usize = SINC_INTERP_TAPS;
const DELAY_QUARTERS_SLOT: usize = 5;
const DELAY_RIGHT_TIME_SLOT: usize = 6;
const DELAY_RIGHT_QUARTERS_SLOT: usize = 7;
const DELAY_LEFT_SCALE_SLOT: usize = 8;
const DELAY_RIGHT_SCALE_SLOT: usize = 9;
const DELAY_PING_PONG_SLOT: usize = 10;
const DELAY_BW_SLOT: usize = 11;
const DELAY_LINK_SLOT: usize = 12;
const REVERB_PREDELAY_QUARTERS_SLOT: usize = 8;
const REVERB_LOW_FREQ_SLOT: usize = 9;
const REVERB_HIGH_FREQ_SLOT: usize = 10;
const REVERB_FEEDBACK_SLOT: usize = 11;
const REVERB_MODE_SLOT: usize = 12;
const REVERB_VINTAGE_SLOT: usize = 13;
const CHORUS_LPF_SLOT: usize = 7;
const PHASER_CUTOFF_SLOT: usize = 5;
const PHASER_POLES_SLOT: usize = 6;
const PHASER_DEPTH2_SLOT: usize = 7;
const HYPERD_DIM_SIZE_SLOT: usize = 6;
const HYPERD_DIM_WET_SLOT: usize = 7;
const HYPERD_UNISON_SLOT: usize = 8;
const CONV_DECAY_SLOT: usize = 8;
const DEFAULT_DELAY_TEMPO: f64 = 120.0;
const DELAY_LINE_SAMPLES: usize =
    (MAX_DELAY_SECONDS * DELAY_MAX_RATE as f64) as usize + DELAY_INTERP_TAPS;
const MAX_PREDELAY_SAMPLES: usize = 19_204; // 0.2 s at 96 kHz
const MAX_CHORUS_SAMPLES: usize = 5_764; // 60 ms at 96 kHz
const MAX_FLANGER_SAMPLES: usize = 1_536; // 16 ms at 96 kHz
const MAX_PHASER_STAGES: usize = 12;
const TAIL_CAP_SECONDS: f64 = 30.0;
/// Highest single-band threshold the measured import law produces, in dB.
pub const COMPRESSOR_KNEE_OFFSET_DB: f64 = 13.50;

/// One synth-level FX module type; its wire spelling is the snake_case name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SynthFxType {
    Drive,
    Compressor,
    Eq3,
    Delay,
    Reverb,
    Chorus,
    Distortion,
    Phaser,
    Flanger,
    Filter,
    Utils,
    Split,
    Split3,
    SplitMs,
    Bode,
    ParallelRack,
    HyperD,
    Conv,
    Multiband,
}

impl SynthFxType {
    /// Every module type in numeric selector order.
    pub const ALL: [SynthFxType; 19] = [
        SynthFxType::Drive,
        SynthFxType::Compressor,
        SynthFxType::Eq3,
        SynthFxType::Delay,
        SynthFxType::Reverb,
        SynthFxType::Chorus,
        SynthFxType::Distortion,
        SynthFxType::Phaser,
        SynthFxType::Flanger,
        SynthFxType::Filter,
        SynthFxType::Utils,
        SynthFxType::Split,
        SynthFxType::Split3,
        SynthFxType::SplitMs,
        SynthFxType::Bode,
        SynthFxType::ParallelRack,
        SynthFxType::HyperD,
        SynthFxType::Conv,
        SynthFxType::Multiband,
    ];

    /// Project-file spelling used by `fx.N.type` (also the serde form).
    pub fn label(self) -> &'static str {
        match self {
            SynthFxType::Drive => "drive",
            SynthFxType::Compressor => "compressor",
            SynthFxType::Eq3 => "eq3",
            SynthFxType::Delay => "delay",
            SynthFxType::Reverb => "reverb",
            SynthFxType::Chorus => "chorus",
            SynthFxType::Distortion => "distortion",
            SynthFxType::Phaser => "phaser",
            SynthFxType::Flanger => "flanger",
            SynthFxType::Filter => "filter",
            SynthFxType::Utils => "utils",
            SynthFxType::Split => "split",
            SynthFxType::Split3 => "split3",
            SynthFxType::SplitMs => "split_ms",
            SynthFxType::Bode => "bode",
            SynthFxType::ParallelRack => "parallel",
            SynthFxType::HyperD => "hyperd",
            SynthFxType::Conv => "conv",
            SynthFxType::Multiband => "multiband",
        }
    }

    /// Numeric `fx.N.type` encoding. Keep this order stable: it is part of the
    /// preset ABI. The imported preset has its own FX enum; `foreign_preset.rs` keeps it
    /// provisional table instead of reusing this one.
    pub fn index(self) -> usize {
        match self {
            SynthFxType::Drive => 0,
            SynthFxType::Compressor => 1,
            SynthFxType::Eq3 => 2,
            SynthFxType::Delay => 3,
            SynthFxType::Reverb => 4,
            SynthFxType::Chorus => 5,
            SynthFxType::Distortion => 6,
            SynthFxType::Phaser => 7,
            SynthFxType::Flanger => 8,
            SynthFxType::Filter => 9,
            SynthFxType::Utils => 10,
            SynthFxType::Split => 11,
            SynthFxType::Split3 => 12,
            SynthFxType::SplitMs => 13,
            SynthFxType::Bode => 14,
            SynthFxType::ParallelRack => 15,
            SynthFxType::HyperD => 16,
            SynthFxType::Conv => 17,
            SynthFxType::Multiband => 18,
        }
    }

    /// Resolve a user-facing or patch label, ignoring case and separators.
    pub fn from_label(label: &str) -> Option<Self> {
        let normalized = label
            .trim()
            .to_ascii_lowercase()
            .replace([' ', '-', '_'], "");
        match normalized.as_str() {
            "drive" | "overdrive" => Some(SynthFxType::Drive),
            "distortion" | "dist" | "saturation" | "saturator" => Some(SynthFxType::Distortion),
            "compressor" | "comp" => Some(SynthFxType::Compressor),
            "eq" | "eq3" | "equalizer" => Some(SynthFxType::Eq3),
            "delay" | "echo" => Some(SynthFxType::Delay),
            "reverb" | "verb" => Some(SynthFxType::Reverb),
            "chorus" => Some(SynthFxType::Chorus),
            "phaser" => Some(SynthFxType::Phaser),
            "flanger" => Some(SynthFxType::Flanger),
            "filter" => Some(SynthFxType::Filter),
            "utils" => Some(SynthFxType::Utils),
            "split" => Some(SynthFxType::Split),
            "split3" => Some(SynthFxType::Split3),
            "splitms" => Some(SynthFxType::SplitMs),
            "bode" => Some(SynthFxType::Bode),
            "parallel" | "parallelrack" => Some(SynthFxType::ParallelRack),
            "hyperd" | "dimension" => Some(SynthFxType::HyperD),
            "conv" | "convolution" | "ir" => Some(SynthFxType::Conv),
            "multiband" | "mbcomp" | "multibandcomp" => Some(SynthFxType::Multiband),
            _ => None,
        }
    }

    /// Resolve the numeric selector stored in a patch; non-integral values
    /// round to the nearest selector.
    pub fn from_index(index: f64) -> Option<Self> {
        match index.round() as i32 {
            0 => Some(SynthFxType::Drive),
            1 => Some(SynthFxType::Compressor),
            2 => Some(SynthFxType::Eq3),
            3 => Some(SynthFxType::Delay),
            4 => Some(SynthFxType::Reverb),
            5 => Some(SynthFxType::Chorus),
            6 => Some(SynthFxType::Distortion),
            7 => Some(SynthFxType::Phaser),
            8 => Some(SynthFxType::Flanger),
            9 => Some(SynthFxType::Filter),
            10 => Some(SynthFxType::Utils),
            11 => Some(SynthFxType::Split),
            12 => Some(SynthFxType::Split3),
            13 => Some(SynthFxType::SplitMs),
            14 => Some(SynthFxType::Bode),
            15 => Some(SynthFxType::ParallelRack),
            16 => Some(SynthFxType::HyperD),
            17 => Some(SynthFxType::Conv),
            18 => Some(SynthFxType::Multiband),
            _ => None,
        }
    }

    /// The preset parameter palette for this type.
    pub fn default_params(self) -> &'static [(&'static str, f64)] {
        match self {
            SynthFxType::Drive => &[
                ("drive", 0.35),
                ("tone", 0.55),
                ("level", 0.8),
                ("mix", 1.0),
                ("level_out", 1.0),
            ],
            SynthFxType::Compressor => &[
                ("crossover_low", 120.0),
                ("crossover_high", 2_500.0),
                ("threshold", -18.0),
                ("ratio", 4.0),
                ("threshold_below", -30.0),
                ("ratio_below", 1.0),
                ("attack", 10.0),
                ("release", 100.0),
                ("band1_gain", 0.0),
                ("band2_gain", 0.0),
                ("band3_gain", 0.0),
                ("makeup", 0.0),
                ("mix", 1.0),
                ("limiter", 1.0),
                ("level_out", 1.0),
                ("extended_gain_range", 0.0),
            ],
            SynthFxType::Eq3 => &[
                ("low_freq", 250.0),
                ("high_freq", 4_000.0),
                ("low", 0.0),
                ("mid", 0.0),
                ("high", 0.0),
                // Negative means no band-type data: keep the legacy shelves.
                ("type1", -1.0),
                ("type2", -1.0),
                ("reso1", 60.0),
                ("reso2", 60.0),
                ("level_out", 1.0),
            ],
            SynthFxType::Delay => &[
                ("time", 0.25),
                ("feedback", 0.35),
                ("tone", 0.55),
                ("mix", 0.3),
                ("level_out", 1.0),
                ("quarters", 0.0),
                ("time_right", 0.0),
                ("quarters_right", 0.0),
                ("time_scale", 1.0),
                ("time_scale_right", 1.0),
                ("ping_pong", 0.0),
                // Feedback bandpass bandwidth in octaves; 0 keeps the one-pole tone.
                ("bw", 0.0),
                ("link", 0.0),
            ],
            SynthFxType::Reverb => &[
                ("size", 0.5),
                ("damp", 0.4),
                ("predelay", 0.02),
                ("width", 0.8),
                ("mix", 0.25),
                ("low", 0.5),
                ("high", 0.5),
                ("level_out", 1.0),
                ("predelay_quarters", 0.0),
                ("low_freq", 250.0),
                ("high_freq", 4_000.0),
                ("feedback", 0.5),
                ("mode", 0.0),
                ("vintage", 0.0),
            ],
            SynthFxType::Chorus => &[
                ("rate", 0.6),
                ("depth", 0.35),
                ("feedback", 0.1),
                ("mix", 0.35),
                ("level_out", 1.0),
                ("delay", 7.0),
                ("delay2", 13.0),
                ("lpf", 20_000.0),
            ],
            SynthFxType::Distortion => &[
                ("drive", 0.4),
                // A fully open tone control leaves the default distortion unfiltered.
                ("tone", 1.0),
                ("level", 0.7),
                ("mix", 1.0),
                ("level_out", 1.0),
                // Tone-filter bandwidth in octaves; 0 keeps the one-pole tone.
                ("bw", 0.0),
                // Shaper family (0 = soft clip) and cascade length 2..=16.
                ("mode", 0.0),
                ("stages", 2.0),
                // Filter position (0 = post, 1 = pre, 2 = off) and LP->BP->HP morph.
                ("filter_pos", 0.0),
                ("filter_shape", 0.0),
            ],
            SynthFxType::Phaser => &[
                ("rate", 0.5),
                ("depth", 0.7),
                ("feedback", 0.35),
                ("mix", 0.5),
                ("level_out", 1.0),
                ("cutoff", 700.0),
                ("poles", 4.0),
                ("depth2", 0.0),
            ],
            SynthFxType::Flanger => &[
                ("rate", 0.25),
                ("depth", 0.7),
                ("feedback", 0.5),
                ("mix", 0.5),
                ("level_out", 1.0),
            ],
            SynthFxType::Filter => &[
                ("cutoff", 2_000.0),
                ("resonance", 0.2),
                ("mode", 0.0),
                ("mix", 1.0),
                ("level_out", 1.0),
                ("drive", 0.0),
                ("variation", 0.5),
            ],
            // HPF is 24 dB/oct (LR4), LPF 12 dB/oct (Butterworth); see
            // docs/fx-utils-split-bode.md. Width is a percentage, 100 = neutral.
            SynthFxType::Utils => &[
                ("hpf", 20.0),
                ("lpf", 20_000.0),
                ("lf_mono", 0.0),
                ("lf_xover", 120.0),
                ("width", 100.0),
                ("balance", 0.0),
                ("polarity_l", 0.0),
                ("polarity_r", 0.0),
                ("mix", 1.0),
                ("level_out", 1.0),
            ],
            // Counts are the number of following serial modules in each band.
            // The band gains are ours: unity keeps the split magnitude-flat.
            SynthFxType::Split => &[
                ("freq", 500.0),
                ("count1", 0.0),
                ("count2", 0.0),
                ("bypass1", 0.0),
                ("bypass2", 0.0),
                ("level_out", 1.0),
                ("gain1", 1.0),
                ("gain2", 1.0),
            ],
            SynthFxType::Split3 => &[
                ("freq", 300.0),
                ("freq2", 2_000.0),
                ("count1", 0.0),
                ("count2", 0.0),
                ("count3", 0.0),
                ("bypass1", 0.0),
                ("bypass2", 0.0),
                ("bypass3", 0.0),
                ("level_out", 1.0),
                ("gain1", 1.0),
                ("gain2", 1.0),
                ("gain3", 1.0),
            ],
            SynthFxType::SplitMs => &[
                ("count1", 0.0),
                ("count2", 0.0),
                ("bypass1", 0.0),
                ("bypass2", 0.0),
                ("level_out", 1.0),
                ("gain1", 1.0),
                ("gain2", 1.0),
            ],
            // Parallel rack: three branches fed the same input and summed with
            // their own gains. The default is a single dry branch.
            SynthFxType::ParallelRack => &[
                ("count1", 0.0),
                ("count2", 0.0),
                ("count3", 0.0),
                ("gain1", 1.0),
                ("gain2", 0.0),
                ("gain3", 0.0),
                ("level_out", 1.0),
                ("return2", 1.0),
                ("return3", 1.0),
            ],
            // `shift` is a percentage of `range`; both sidebands are summed at
            // output mix 0 and output width spreads them across the stereo field.
            SynthFxType::Bode => &[
                ("shift", 0.0),
                ("range", 22.4),
                ("feedback", 0.0),
                ("delay", 0.0),
                ("output_mix", 0.0),
                ("output_width", 100.0),
                ("mono_input", 0.0),
                ("mix", 1.0),
                ("level_out", 1.0),
                // Swap the two single-sideband outputs.
                ("swap_ab", 0.0),
                ("blur", 0.0),
            ],
            // `spread` scales the short allpass network; `feedback` is the
            // allpass coefficient (diffusion depth), not a delay loop.
            SynthFxType::HyperD => &[
                ("rate", 0.35),
                ("depth", 0.35),
                ("feedback", 0.5),
                ("spread", 1.0),
                ("mix", 0.5),
                ("level_out", 1.0),
                ("dim_size", 0.5),
                ("dim_wet", 0.0),
                ("unison", 4.0),
            ],
            // `size` selects one of four generated rooms/plates; `damp` is a
            // one-pole low-pass on the wet path, `predelay` is pre-convolution.
            SynthFxType::Conv => &[
                ("size", 0.5),
                ("damp", 0.3),
                ("predelay", 0.02),
                ("width", 0.8),
                ("mix", 0.25),
                ("level_out", 1.0),
                ("input_gain", 1.0),
                ("tone", 0.0),
                ("decay", 1.0),
            ],
            // Three-band compander over the oc-dsp device. `range` stays 0 so a
            // freshly inserted band is neutral.
            SynthFxType::Multiband => &[
                ("band_count", 1.0),
                ("slope", 1.0),
                ("phase_mode", 0.0),
                ("crossover_1", 125.0),
                ("crossover_2", 2_500.0),
                ("mix", 1.0),
                ("detector_link", 1.0),
                ("makeup", 0.0),
                ("level_out", 1.0),
                ("band1_enabled", 1.0),
                ("band1_threshold", 0.0),
                ("band1_threshold_below", -60.0),
                ("band1_range", 0.0),
                ("band1_ratio", 1.0),
                ("band1_ratio_below", 1.0),
                ("band1_attack", 10.0),
                ("band1_release", 100.0),
                ("band1_knee", 6.0),
                ("band1_makeup", 0.0),
                ("band2_enabled", 1.0),
                ("band2_threshold", 0.0),
                ("band2_threshold_below", -60.0),
                ("band2_range", 0.0),
                ("band2_ratio", 1.0),
                ("band2_ratio_below", 1.0),
                ("band2_attack", 10.0),
                ("band2_release", 100.0),
                ("band2_knee", 6.0),
                ("band2_makeup", 0.0),
                ("band3_enabled", 1.0),
                ("band3_threshold", 0.0),
                ("band3_threshold_below", -60.0),
                ("band3_range", 0.0),
                ("band3_ratio", 1.0),
                ("band3_ratio_below", 1.0),
                ("band3_attack", 10.0),
                ("band3_release", 100.0),
                ("band3_knee", 6.0),
                ("band3_makeup", 0.0),
                ("global_threshold", MULTIBAND_THRESHOLD_MIDPOINT),
                ("extended_gain_range", 0.0),
            ],
        }
    }
}

fn default_enabled() -> bool {
    true
}

/// A user-supplied response for a convolution effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "ImpulseData")]
pub struct ConvolutionImpulse {
    rate: u32,
    left: Vec<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    right: Vec<f32>,
    #[serde(skip_serializing_if = "impulse_scale_is_unity")]
    duration_scale: f64,
}

fn unit_impulse_scale() -> f64 {
    1.0
}

fn impulse_scale_is_unity(scale: &f64) -> bool {
    *scale == 1.0
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImpulseData {
    rate: u32,
    #[serde(deserialize_with = "impulse_channel")]
    left: Vec<f32>,
    #[serde(default, deserialize_with = "impulse_channel")]
    right: Vec<f32>,
    #[serde(default = "unit_impulse_scale")]
    duration_scale: f64,
}

fn impulse_channel<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<f32>, D::Error> {
    struct ChannelVisitor;

    impl<'de> serde::de::Visitor<'de> for ChannelVisitor {
        type Value = Vec<f32>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                formatter,
                "an impulse channel of at most {MAX_IR_SAMPLES} samples"
            )
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut values: A,
        ) -> Result<Self::Value, A::Error> {
            let mut result =
                Vec::with_capacity(values.size_hint().unwrap_or(0).min(MAX_IR_SAMPLES));
            while let Some(sample) = values.next_element()? {
                if result.len() == MAX_IR_SAMPLES {
                    return Err(serde::de::Error::invalid_length(result.len() + 1, &self));
                }
                result.push(sample);
            }
            Ok(result)
        }
    }

    d.deserialize_seq(ChannelVisitor)
}

impl TryFrom<ImpulseData> for ConvolutionImpulse {
    type Error = &'static str;

    fn try_from(data: ImpulseData) -> Result<Self, Self::Error> {
        if !data.duration_scale.is_finite() {
            return Err("invalid convolution impulse duration scale");
        }
        Ok(Self::new(data.rate, data.left, data.right)?.with_duration_scale(data.duration_scale))
    }
}

impl ConvolutionImpulse {
    /// Maximum stored samples per channel, matching the prepared convolution.
    pub const MAX_FRAMES: usize = MAX_IR_SAMPLES;

    /// An empty right channel uses the left response for both inputs.
    pub fn new(rate: u32, left: Vec<f32>, right: Vec<f32>) -> Result<Self, &'static str> {
        if !(1..=384_000).contains(&rate)
            || !(1..=MAX_IR_SAMPLES).contains(&left.len())
            || (!right.is_empty() && right.len() != left.len())
            || left
                .iter()
                .chain(&right)
                .any(|sample| !sample.is_finite() || sample.abs() > 1.0)
        {
            return Err("invalid convolution impulse sample rate, channels, or samples");
        }
        Ok(Self {
            rate,
            left,
            right,
            duration_scale: 1.0,
        })
    }

    /// Scale playback duration without replacing or duplicating the stored samples.
    pub fn with_duration_scale(mut self, scale: f64) -> Self {
        if scale.is_finite() {
            self.duration_scale = scale.clamp(0.1, 5.0);
        }
        self
    }

    /// Total stored mono/stereo samples retained by this impulse response.
    pub fn sample_count(&self) -> usize {
        self.left.len() + self.right.len()
    }

    fn timing(&self) -> ImpulseTiming {
        ImpulseTiming {
            effective_rate: f64::from(self.rate) / self.duration_scale,
            frames: self.left.len(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ImpulseTiming {
    effective_rate: f64,
    frames: usize,
}

impl ImpulseTiming {
    fn frames_at(self, rate: f64) -> usize {
        ((self.frames as f64 * rate / self.effective_rate).ceil() as usize).clamp(1, MAX_IR_SAMPLES)
    }
}

/// Modulation control domain prepared with a rack filter or EQ.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RackFilterCutoff {
    #[default]
    Native,
    FullRange,
}

impl RackFilterCutoff {
    const MIN_HZ: f64 = 8.175_798_915_643_707;
    const MAX_HZ: f64 = 22_050.0;

    fn is_native(&self) -> bool {
        *self == Self::Native
    }

    fn bounds(self) -> (f64, f64) {
        match self {
            Self::Native => (20.0, 20_000.0),
            Self::FullRange => (Self::MIN_HZ, Self::MAX_HZ),
        }
    }

    /// Modulate in logarithmic fader coordinates and clamp the final sum.
    pub fn modulated_cutoff(self, base: f64, offset: f64) -> f64 {
        let (min, max) = self.bounds();
        let ratio = match self {
            Self::Native => 16.0,
            Self::FullRange => max / min,
        };
        (base.clamp(min, max) * ratio.powf(offset)).clamp(min, max)
    }
}

/// Loop feedback at the knob position. Four times resonance is the oscillation
/// threshold; the margin keeps even the full-resonance loop strictly decaying.
#[inline]
pub fn moog_feedback(resonance: f64) -> f64 {
    4.0 * resonance.clamp(0.0, 1.0) * MOOG_FEEDBACK_MARGIN
}

/// Fraction of the four-times-resonance oscillation threshold we allow; the
/// same margin as the TPT ladder, so the full-resonance loop strictly decays.
const MOOG_FEEDBACK_MARGIN: f64 = 0.875;

/// Wet passband loss for a resonant imported response. Variation blends in
/// makeup without changing the filter poles or the dry path.
#[inline]
pub fn resonant_passband_gain(resonance: f64, variation: f64) -> f64 {
    let loss = (1.0 + 4.0 * resonance.clamp(0.0, 1.0)).recip();
    loss + (1.0 - loss) * variation.clamp(0.0, 1.0)
}

/// Linear amplitude ratio for the wide-headroom voice and rack drive stages.
pub const FILTER_HEADROOM: f64 = 3.162_277_660_168_379_5;

/// Peaking-mode response law for TPT state-variable filters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilterPeakResponse {
    /// Scaled bandpass bell with passband attenuation.
    #[default]
    Bell,
    /// Unit-referenced TPT resonant peak (`input + (1 - k) * band`).
    TptResonant,
}

/// Dynamic range domain for rack compressor and multiband modules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GainRangeMode {
    /// Standard bounded static makeup and trim range (+/-12 dB).
    #[default]
    Standard,
    /// Extended makeup (+36 dB), trim (+/-24 dB) and low-threshold range.
    Extended,
}

/// Imported low-pass, high-pass or peak order. Native modules keep their own Q law.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RackFilterSlope {
    Db6,
    Db12,
    Db18,
    Db24,
}

/// One configured module in a patch's FX tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SynthFx {
    pub fx_type: SynthFxType,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub params: Vec<(String, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impulse: Option<std::sync::Arc<ConvolutionImpulse>>,
    #[serde(default, skip_serializing_if = "RackFilterCutoff::is_native")]
    pub filter_cutoff: RackFilterCutoff,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_slope: Option<RackFilterSlope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_peak_response: Option<FilterPeakResponse>,
}

impl SynthFx {
    /// A module of this type with its default palette.
    pub fn new(fx_type: SynthFxType) -> Self {
        Self {
            fx_type,
            enabled: true,
            impulse: None,
            filter_cutoff: RackFilterCutoff::Native,
            filter_slope: None,
            filter_peak_response: None,
            params: fx_type
                .default_params()
                .iter()
                .map(|(name, value)| ((*name).to_string(), *value))
                .collect(),
        }
    }

    /// Effective peaking-mode response law for a rack Filter module.
    ///
    /// Explicit `filter_peak_response` always wins; when omitted in an older
    /// document, a sloped filter retains the TPT resonant peak response.
    pub fn effective_filter_peak_response(&self) -> FilterPeakResponse {
        self.filter_peak_response
            .unwrap_or(match self.filter_slope {
                Some(_) => FilterPeakResponse::TptResonant,
                None => FilterPeakResponse::Bell,
            })
    }

    /// The stored value of one parameter, if the module declares it.
    pub fn param(&self, name: &str) -> Option<f64> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| *value)
    }

    /// Update an existing parameter in place. Creating new named parameters is
    /// intentionally limited to the load/import path so live automation on the
    /// audio thread never grows this vector.
    pub fn set_param(&mut self, name: &str, value: f64) {
        if !value.is_finite() {
            return;
        }
        if let Some(entry) = self.params.iter_mut().find(|(key, _)| key == name) {
            entry.1 = value;
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FxModule {
    fx_type: SynthFxType,
    enabled: bool,
    values: [f64; MAX_FX_VALUE_SLOTS],
    /// Unmodulated values. `values` is reset from this on every FX-modulation
    /// control tick so a removed route leaves no residue.
    base_values: [f64; MAX_FX_VALUE_SLOTS],
    /// Restoring the base values can change the cached timing profile.
    timing_modulated: bool,
    /// Occurrence index in this type's retained pool of prepared time-effect states.
    time_slot: usize,
    seconds_per_quarter: f64,
    /// Slot of the post-mix imported output trim; [`usize::MAX`] means unity.
    level_out_slot: usize,
    impulse_timing: Option<ImpulseTiming>,
    filter_cutoff: RackFilterCutoff,
    filter_slope: Option<RackFilterSlope>,
    filter_peak_response: FilterPeakResponse,
}

impl FxModule {
    fn from_patch(fx: &SynthFx, time_slot: usize) -> Self {
        // Start from this type's defaults so a patch that omits a key cannot
        // inherit an unrelated module's slot value.
        let mut values = [0.0; MAX_FX_VALUE_SLOTS];
        for (name, value) in fx.fx_type.default_params() {
            if let Some(slot) = fx_param_slot(fx.fx_type, name) {
                values[slot] = *value;
            }
        }
        for (name, value) in &fx.params {
            if !value.is_finite() {
                continue;
            }
            if let Some(slot) = fx_param_slot(fx.fx_type, name) {
                values[slot] = *value;
            }
        }
        Self {
            fx_type: fx.fx_type,
            enabled: fx.enabled,
            values,
            base_values: values,
            timing_modulated: false,
            time_slot,
            seconds_per_quarter: 60.0 / DEFAULT_DELAY_TEMPO,
            level_out_slot: fx_param_slot(fx.fx_type, "level_out").unwrap_or(usize::MAX),
            impulse_timing: fx.impulse.as_deref().map(ConvolutionImpulse::timing),
            filter_cutoff: fx.filter_cutoff,
            filter_slope: fx.filter_slope,
            filter_peak_response: fx.effective_filter_peak_response(),
        }
    }

    fn delay_samples(&self, sr: f64) -> [f64; 2] {
        let quarters = self.values[DELAY_QUARTERS_SLOT];
        let right_quarters = self.values[DELAY_RIGHT_QUARTERS_SLOT];
        let seconds = |quarters: f64| {
            quarters.min(oc_dsp::schema::delay::MAX_QUARTERS) * self.seconds_per_quarter
        };
        let left = if quarters > 0.0 {
            seconds(quarters)
        } else {
            self.values[0]
        };
        let scaled_samples = |time, slot: usize| {
            let scale = self.values[slot].clamp(0.0, oc_dsp::schema::delay::SYNTH_MAX_SCALE);
            delay_time_samples(time * scale, sr)
        };
        let left_samples = scaled_samples(left, DELAY_LEFT_SCALE_SLOT);
        if self.values[DELAY_LINK_SLOT] >= 0.5 {
            return [left_samples, left_samples];
        }
        let right = if right_quarters > 0.0 {
            seconds(right_quarters)
        } else if self.values[DELAY_RIGHT_TIME_SLOT] > 0.0 {
            self.values[DELAY_RIGHT_TIME_SLOT]
        } else {
            left
        };
        [left_samples, scaled_samples(right, DELAY_RIGHT_SCALE_SLOT)]
    }

    fn delay_ping_pong(&self) -> bool {
        self.values[DELAY_PING_PONG_SLOT] >= 0.5
    }

    fn reverb_predelay_seconds(&self) -> f64 {
        let quarters = self.values[REVERB_PREDELAY_QUARTERS_SLOT];
        let raw = if quarters > 0.0 {
            quarters.clamp(0.0, 1.0) * self.seconds_per_quarter
        } else {
            self.values[2]
        };
        raw.clamp(0.0, REVERB_PREDELAY_SECONDS)
    }
}

impl Default for FxModule {
    fn default() -> Self {
        let mut values = [0.0; MAX_FX_VALUE_SLOTS];
        for (slot, (_, value)) in SynthFxType::Drive.default_params().iter().enumerate() {
            values[slot] = *value;
        }
        Self {
            fx_type: SynthFxType::Drive,
            enabled: false,
            values,
            base_values: values,
            timing_modulated: false,
            time_slot: 0,
            seconds_per_quarter: 60.0 / DEFAULT_DELAY_TEMPO,
            level_out_slot: usize::MAX,
            impulse_timing: None,
            filter_cutoff: RackFilterCutoff::Native,
            filter_slope: None,
            filter_peak_response: FilterPeakResponse::Bell,
        }
    }
}

fn fx_param_slot(fx_type: SynthFxType, name: &str) -> Option<usize> {
    fx_type
        .default_params()
        .iter()
        .position(|(key, _)| *key == name)
}

enum LiveFxParameter {
    Enabled,
    Scalar(usize),
}

fn live_fx_parameter(fx_type: SynthFxType, name: &str) -> Option<LiveFxParameter> {
    if name == "enabled" {
        return Some(LiveFxParameter::Enabled);
    }
    // These controls rebuild a layout, an impulse response or crossover filters.

    if matches!(
        (fx_type, name),
        (SynthFxType::Conv, "size" | "decay")
            | (
                SynthFxType::Multiband,
                "band_count" | "slope" | "phase_mode" | "crossover_1" | "crossover_2"
            )
            | (_, "count1" | "count2" | "count3" | "extended_gain_range")
    ) {
        return None;
    }
    fx_param_slot(fx_type, name).map(LiveFxParameter::Scalar)
}

/// Algorithmic latency of an enabled FX rack, in samples. This is the value the
/// render graph uses for source delay compensation; it must match
/// [`SynthFxChain::latency_samples`] for the same modules.
pub fn fx_rack_latency(fx: &[SynthFx], sample_rate: f64) -> usize {
    patch_timing(fx, sample_rate).latency
}

/// Frames needed after the last sample enters the rack, including its latency.
pub fn fx_rack_drain_samples(fx: &[SynthFx], sample_rate: f64) -> usize {
    patch_timing(fx, sample_rate).bounded_duration(sample_rate.max(8_000.0))
}

fn patch_timing(fx: &[SynthFx], sample_rate: f64) -> FxTiming {
    let mut modules = [FxModule::default(); MAX_SYNTH_FX];
    let count = fx.len().min(MAX_SYNTH_FX);
    for (module, source) in modules.iter_mut().zip(fx) {
        *module = FxModule::from_patch(source, 0);
        // Source admission needs a tail bound before transport tempo is known.
        module.seconds_per_quarter = 60.0 / oc_dsp::schema::PROJECT_TEMPO_BPM.start();
    }
    let modules = &modules[..count];
    RackLayout::new(modules)
        .measure(modules, sample_rate.max(8_000.0), TimingMode::Active)
        .total
}

fn branch_size(module: &FxModule, band: usize) -> usize {
    let slots: &[usize] = match module.fx_type {
        SynthFxType::Split => &[SPLIT_COUNT1, SPLIT_COUNT2],
        SynthFxType::Split3 => &[SPLIT3_COUNT1, SPLIT3_COUNT2, SPLIT3_COUNT3],
        SynthFxType::SplitMs => &[SPLIT_MS_COUNT1, SPLIT_MS_COUNT2],
        SynthFxType::ParallelRack => &[PARALLEL_COUNT1, PARALLEL_COUNT2, PARALLEL_COUNT3],
        _ => return 0,
    };
    let Some(slot) = slots.get(band) else {
        return 0;
    };
    (module.values[*slot].round().max(0.0) as usize).min(MAX_SYNTH_FX)
}

/// Fast sine over turns (`turns = phase` in `[0, 1)`, period 1.0): quarter-turn
/// fold onto `[-0.25, 0.25]` followed by a 9th-order odd Taylor polynomial
/// (max error < 3.5e-6, pure function of phase, zero LUT memory).
#[inline]
fn fast_sin_turns(turns: f64) -> f64 {
    let wrapped = turns - turns.floor();
    let u = if wrapped <= 0.25 {
        wrapped
    } else if wrapped <= 0.75 {
        0.5 - wrapped
    } else {
        wrapped - 1.0
    };
    let x = TAU * u;
    let x2 = x * x;
    x * (1.0 + x2 * (-1.0 / 6.0 + x2 * (1.0 / 120.0 + x2 * (-1.0 / 5_040.0 + x2 / 362_880.0))))
}

/// Flush IEEE-754 subnormals and non-finite values to exact zero so decaying
/// IIR/feedback states never stall CPU pipelines or propagate NaN.
#[inline]
fn flush_denormal(x: f64) -> f64 {
    if x.is_finite() && x.abs() >= 1e-25 {
        x
    } else {
        0.0
    }
}

/// One-pole exponential parameter smoother that snaps on the first processed
/// frame after construction or reset so static settings and note onsets start
/// bit-exact, while live automation or modulation glides without zipper noise.
#[derive(Debug, Clone, Copy, Default)]
struct ParamSmoother {
    current: f64,
    initialized: bool,
}

impl ParamSmoother {
    #[inline]
    fn reset(&mut self) {
        self.current = 0.0;
        self.initialized = false;
    }

    #[inline]
    fn next(&mut self, target: f64, tau_s: f64, sr: f64) -> f64 {
        if !self.initialized || !self.current.is_finite() {
            self.current = target;
            self.initialized = true;
            return target;
        }
        let diff = target - self.current;
        if diff.abs() <= 1e-12 * target.abs().max(1.0) {
            self.current = target;
            return target;
        }
        let alpha = 1.0 - (-1.0 / (tau_s * sr.max(8_000.0))).exp();
        self.current += alpha * diff;
        self.current
    }

    #[inline]
    fn next_log(&mut self, target: f64, tau_s: f64, sr: f64) -> f64 {
        let target = target.max(1.0);
        if !self.initialized || !self.current.is_finite() || self.current <= 0.0 {
            self.current = target;
            self.initialized = true;
            return target;
        }
        let ratio = target / self.current;
        if (ratio - 1.0).abs() <= 1e-12 {
            self.current = target;
            return target;
        }
        let alpha = 1.0 - (-1.0 / (tau_s * sr.max(8_000.0))).exp();
        self.current *= ratio.powf(alpha);
        self.current
    }
}

/// Fixed-duration linear ramp smoother for output trims (`level_out`).
/// Snaps on frame 0 after construction or reset so static settings stay exact,
/// de-zippers abrupt steps over 2 ms, and reaches the exact target without an
/// exponential tail so envelope-driven VCA modulation preserves fast attacks.
#[derive(Debug, Clone, Copy, Default)]
struct LinearSmoother {
    current: f64,
    target: f64,
    step: f64,
    remaining: u32,
    initialized: bool,
}

impl LinearSmoother {
    #[inline]
    fn reset(&mut self) {
        *self = Self::default();
    }

    #[inline]
    fn is_settled(&self, target: f64) -> bool {
        self.initialized && self.remaining == 0 && target == self.target
    }

    #[inline]
    fn next(&mut self, target: f64, ramp_s: f64, sr: f64) -> f64 {
        if !target.is_finite() {
            return self.current;
        }
        if !self.initialized || !self.current.is_finite() {
            self.current = target;
            self.target = target;
            self.step = 0.0;
            self.remaining = 0;
            self.initialized = true;
            return target;
        }
        if target != self.target {
            let samples = (ramp_s * sr.max(8_000.0)).round().clamp(1.0, 4096.0) as u32;
            self.target = target;
            self.step = (target - self.current) / f64::from(samples);
            self.remaining = samples;
        }
        if self.remaining > 0 {
            self.remaining -= 1;
            if self.remaining == 0 {
                self.current = self.target;
            } else {
                self.current += self.step;
            }
        }
        self.current
    }
}

/// Replace non-finite samples with silence at rack boundaries so a single
/// upstream NaN or infinity cannot latch inside delay lines or IIR states.
#[inline]
fn sanitize_frame(frame: [f64; 2]) -> [f64; 2] {
    [
        if frame[0].is_finite() { frame[0] } else { 0.0 },
        if frame[1].is_finite() { frame[1] } else { 0.0 },
    ]
}

/// Time constants for click-free live modulation smoothing.
/// Gains and dry/wet mixes use a 2 ms linear ramp so transitions settle to exact
/// endpoints without lingering wet bleed; filter cutoffs and delay times use
/// exponential glides matching classic analog/tape motion.
const SMOOTH_GAIN_S: f64 = 0.002;
const SMOOTH_CUTOFF_S: f64 = 0.005;
const SMOOTH_DELAY_S: f64 = 0.015;

struct DriveState {
    oversampler: Oversampler4x,
    dry_left: [f64; DRIVE_LATENCY],
    dry_right: [f64; DRIVE_LATENCY],
    dry_write: usize,
    tone_left: f64,
    tone_right: f64,
    mix_smooth: LinearSmoother,
    cached_drive_param: f64,
    cached_tone_param: f64,
    cached_sr: f64,
    cached_drive: f64,
    cached_compensation: f64,
    cached_tone_coeff: f64,
    cached: bool,
}

impl DriveState {
    fn new() -> Self {
        Self {
            oversampler: Oversampler4x::new(),
            dry_left: [0.0; DRIVE_LATENCY],
            dry_right: [0.0; DRIVE_LATENCY],
            dry_write: 0,
            tone_left: 0.0,
            tone_right: 0.0,
            mix_smooth: LinearSmoother::default(),
            cached_drive_param: 0.0,
            cached_tone_param: 0.0,
            cached_sr: 0.0,
            cached_drive: 1.0,
            cached_compensation: 1.0,
            cached_tone_coeff: 0.0,
            cached: false,
        }
    }

    fn reset(&mut self) {
        self.oversampler.reset();
        self.dry_left.fill(0.0);
        self.dry_right.fill(0.0);
        self.dry_write = 0;
        self.tone_left = 0.0;
        self.tone_right = 0.0;
        self.mix_smooth.reset();
    }

    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        let drive_param = values[0].clamp(0.0, 1.0);
        let tone_param = values[1].clamp(0.0, 1.0);
        if !self.cached
            || self.cached_drive_param != drive_param
            || self.cached_tone_param != tone_param
            || self.cached_sr != sr
        {
            let drive = 1.0 + drive_param * 24.0;
            let cutoff = 250.0 * (20_000.0_f64 / 250.0).powf(tone_param);
            self.cached_drive_param = drive_param;
            self.cached_tone_param = tone_param;
            self.cached_sr = sr;
            self.cached_drive = drive;
            self.cached_compensation = drive.sqrt().max(1.0);
            self.cached_tone_coeff = (1.0 - (-TAU * cutoff / sr).exp()).clamp(0.0, 1.0);
            self.cached = true;
        }
        let drive = self.cached_drive;
        let coeff = self.cached_tone_coeff;
        let level = values[2].clamp(0.0, 2.0);
        let mix = self
            .mix_smooth
            .next(values[3].clamp(0.0, 1.0), SMOOTH_GAIN_S, sr);
        let compensation = self.cached_compensation;
        // 4x oversampling suppresses harmonic aliasing from the hard-driven tanh
        // shaper while keeping dry/wet phase-aligned via the 16-sample dry ring.
        let [shaped_left, shaped_right] = self.oversampler.process([left, right], |[l, r]| {
            [
                (l * drive).tanh() / compensation,
                (r * drive).tanh() / compensation,
            ]
        });
        self.tone_left = flush_denormal(self.tone_left + coeff * (shaped_left - self.tone_left));
        self.tone_right =
            flush_denormal(self.tone_right + coeff * (shaped_right - self.tone_right));
        let wet_left = self.tone_left * level;
        let wet_right = self.tone_right * level;
        let dry_left = self.dry_left[self.dry_write];
        let dry_right = self.dry_right[self.dry_write];
        self.dry_left[self.dry_write] = left;
        self.dry_right[self.dry_write] = right;
        self.dry_write = (self.dry_write + 1) % DRIVE_LATENCY;
        mix_stereo(dry_left, dry_right, wet_left, wet_right, mix)
    }
}

/// `bw` slot of the distortion palette (appended after `level_out`).
const DISTORTION_BW: usize = 5;
/// `mode` and `stages` slots of the distortion palette.
const DISTORTION_MODE: usize = 6;
const DISTORTION_STAGES: usize = 7;
/// Pre/post/off filter placement and LP->BP->HP morph shape.
const DISTORTION_FILTER_POS: usize = 8;
const DISTORTION_FILTER_SHAPE: usize = 9;
/// Crossfade length when entering or leaving the zero-drive FIR bypass.
const DISTORTION_BYPASS_XFADE: usize = 64;
/// Eight-times oversampling through three half-band stages each way adds 97
/// base-rate samples of nominal delay.
const DISTORTION_LATENCY: usize = 97;
/// Input-drive curve sampled at 10% control steps. Calibration uses a 0.165
/// reference peak; the separate output curve controls small-signal gain.
const DISTORTION_DRIVE: [f64; 11] = [
    0.5, 1.0706, 1.6409, 2.2154, 2.901, 3.8441, 5.0917, 5.6395, 6.3128, 7.7246, 26.68,
];

/// Reference peak for the drive curve; hotter input receives less drive.
const DISTORTION_REFERENCE_PEAK: f64 = 0.165;

/// Small-signal gain: 0.5 (-6 dB) at zero drive rising to 28.6 (+29.1 dB) at
/// full. The 0.9825 keeps the one-pole boost finite at the top of the knob.
fn distortion_gain(amount: f64) -> f64 {
    0.5 / (1.0 - 0.9825 * amount)
}

/// Post-shaper trim: the small-signal gain law divided by the input drive.
#[cfg(test)]
fn distortion_trim(amount: f64) -> f64 {
    distortion_gain(amount) / table_lerp(&DISTORTION_DRIVE, amount)
}

/// Linear interpolation over a uniform 0..1 table.
fn table_lerp(table: &[f64; 11], amount: f64) -> f64 {
    let position = amount.clamp(0.0, 1.0) * 10.0;
    let index = (position.floor() as usize).min(9);
    let fraction = position - index as f64;
    table[index] + (table[index + 1] - table[index]) * fraction
}

/// Two cascaded 2x interpolators built from the synth's existing 113-tap
/// half-band kernel. The same kernel decimates back to the base rate.
const HALF_BAND_HISTORY: usize = HALF_BAND_TAPS;

/// Mirrored ring buffers allow contiguous symmetric-pair FIR reads with zero
/// modulo divisions and half the multiplications of a naive convolution.
struct HalfBandUp {
    history: [f64; 2 * HALF_BAND_HISTORY],
    write: usize,
}

impl HalfBandUp {
    fn new() -> Self {
        Self {
            history: [0.0; 2 * HALF_BAND_HISTORY],
            write: 0,
        }
    }

    /// Push one sample at the input rate; return its two interpolated samples.
    fn push(&mut self, input: f64) -> [f64; 2] {
        let w = self.write;
        self.history[w] = input;
        self.history[w + HALF_BAND_HISTORY] = input;
        let base = w + HALF_BAND_HISTORY;
        let kernel = half_band_kernel();
        let mut even = kernel[HALF_BAND_CENTER] * self.history[base - HALF_BAND_CENTER / 2];
        let mut odd = 0.0;
        // Kernel symmetry (`kernel[k] == kernel[112 - k]`) pairs even indices
        // `i` with `56 - i` and odd indices `i` with `55 - i`.
        for index in 0..(HALF_BAND_CENTER / 2) {
            even += kernel[2 * index]
                * (self.history[base - index] + self.history[base - (HALF_BAND_CENTER - index)]);
            odd += kernel[2 * index + 1]
                * (self.history[base - index]
                    + self.history[base - (HALF_BAND_CENTER - 1 - index)]);
        }
        self.write = if w + 1 == HALF_BAND_HISTORY { 0 } else { w + 1 };
        [2.0 * even, 2.0 * odd]
    }
}

struct HalfBandDown {
    history: [f64; 2 * HALF_BAND_HISTORY],
    write: usize,
    next: bool,
}

impl HalfBandDown {
    fn new() -> Self {
        Self {
            history: [0.0; 2 * HALF_BAND_HISTORY],
            write: 0,
            next: false,
        }
    }

    /// Push one sample at the input rate; return every second sample.
    fn push(&mut self, input: f64) -> Option<f64> {
        let w = self.write;
        self.history[w] = input;
        self.history[w + HALF_BAND_HISTORY] = input;
        self.write = if w + 1 == HALF_BAND_HISTORY { 0 } else { w + 1 };
        let output = self.next.then(|| {
            let base = w + HALF_BAND_HISTORY;
            let kernel = half_band_kernel();
            let mut sum = kernel[HALF_BAND_CENTER] * self.history[base - HALF_BAND_CENTER];
            for (tap, &coeff) in kernel.iter().enumerate().take(HALF_BAND_CENTER) {
                sum += coeff
                    * (self.history[base - tap]
                        + self.history[base - (HALF_BAND_HISTORY - 1 - tap)]);
            }
            sum
        });
        self.next = !self.next;
        output
    }
}

/// Fast 2x interpolator using [`true_half_band_kernel`], where every non-center
/// even tap is identically zero. Used on outer oversampling stages (2x->4x->8x)
/// whose wide transition bands keep alias rejection well below -90 dB while
/// halving FIR work and preserving the 56-sample half-band group delay.
struct FastHalfBandUp {
    history: [f64; 2 * HALF_BAND_HISTORY],
    write: usize,
}

impl FastHalfBandUp {
    fn new() -> Self {
        Self {
            history: [0.0; 2 * HALF_BAND_HISTORY],
            write: 0,
        }
    }

    #[inline]
    fn push(&mut self, input: f64) -> [f64; 2] {
        let w = self.write;
        self.history[w] = input;
        self.history[w + HALF_BAND_HISTORY] = input;
        let base = w + HALF_BAND_HISTORY;
        let kernel = true_half_band_kernel();
        // Center tap is 0.5 and all other even taps are 0, so `2 * even` is
        // an exact pass-through of the center history sample.
        let even = self.history[base - HALF_BAND_CENTER / 2];
        let mut odd = 0.0;
        for index in 0..(HALF_BAND_CENTER / 2) {
            odd += kernel[2 * index + 1]
                * (self.history[base - index]
                    + self.history[base - (HALF_BAND_CENTER - 1 - index)]);
        }
        self.write = if w + 1 == HALF_BAND_HISTORY { 0 } else { w + 1 };
        [even, 2.0 * odd]
    }
}

/// Fast 2x decimator paired with [`FastHalfBandUp`]: skips zero even taps.
struct FastHalfBandDown {
    history: [f64; 2 * HALF_BAND_HISTORY],
    write: usize,
    next: bool,
}

impl FastHalfBandDown {
    fn new() -> Self {
        Self {
            history: [0.0; 2 * HALF_BAND_HISTORY],
            write: 0,
            next: false,
        }
    }

    #[inline]
    fn push(&mut self, input: f64) -> Option<f64> {
        let w = self.write;
        self.history[w] = input;
        self.history[w + HALF_BAND_HISTORY] = input;
        self.write = if w + 1 == HALF_BAND_HISTORY { 0 } else { w + 1 };
        let output = self.next.then(|| {
            let base = w + HALF_BAND_HISTORY;
            let kernel = true_half_band_kernel();
            let mut sum = 0.5 * self.history[base - HALF_BAND_CENTER];
            for index in 0..(HALF_BAND_CENTER / 2) {
                let tap = 2 * index + 1;
                sum += kernel[tap]
                    * (self.history[base - tap]
                        + self.history[base - (HALF_BAND_HISTORY - 1 - tap)]);
            }
            sum
        });
        self.next = !self.next;
        output
    }
}

/// 8x shaper path: Stage 1 uses the steep 0.239 fs kernel for base-rate alias
/// rejection, while Stages 2 and 3 use the zero-even-tap Nyquist half-band
/// kernel. Preserves exact [`DISTORTION_LATENCY`] samples of nominal latency.
struct Oversampler8x {
    up_first: HalfBandUp,
    up_second: FastHalfBandUp,
    up_third: FastHalfBandUp,
    down_first: FastHalfBandDown,
    down_second: FastHalfBandDown,
    down_third: HalfBandDown,
}

impl Oversampler8x {
    fn new() -> Self {
        Self {
            up_first: HalfBandUp::new(),
            up_second: FastHalfBandUp::new(),
            up_third: FastHalfBandUp::new(),
            down_first: FastHalfBandDown::new(),
            down_second: FastHalfBandDown::new(),
            down_third: HalfBandDown::new(),
        }
    }

    fn reset(&mut self) {
        self.up_first.history.fill(0.0);
        self.up_first.write = 0;
        for state in [&mut self.up_second, &mut self.up_third] {
            state.history.fill(0.0);
            state.write = 0;
        }
        for state in [&mut self.down_first, &mut self.down_second] {
            state.history.fill(0.0);
            state.write = 0;
            state.next = false;
        }
        self.down_third.history.fill(0.0);
        self.down_third.write = 0;
        self.down_third.next = false;
    }

    fn process(&mut self, input: f64, mut shape: impl FnMut(f64) -> f64) -> f64 {
        let mut shaped = [0.0; 8];
        for (first, intermediate) in self.up_first.push(input).into_iter().enumerate() {
            for (second, half) in self.up_second.push(intermediate).into_iter().enumerate() {
                for (third, high) in self.up_third.push(half).into_iter().enumerate() {
                    shaped[first * 4 + second * 2 + third] = shape(high);
                }
            }
        }
        let mut output = 0.0;
        for high in shaped {
            if let Some(quarter) = self.down_first.push(high)
                && let Some(half) = self.down_second.push(quarter)
                && let Some(base) = self.down_third.push(half)
            {
                output = base;
            }
        }
        output
    }
}

/// Shaper families. The numeric value is the project-file `mode` parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShaperMode {
    Soft,
    Hard,
    Fold,
    Asymmetric,
    Diode,
    Crush,
}

impl ShaperMode {
    fn from_value(value: f64) -> Self {
        match value.round() as i64 {
            1 => Self::Hard,
            2 => Self::Fold,
            3 => Self::Asymmetric,
            4 => Self::Diode,
            5 => Self::Crush,
            _ => Self::Soft,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Soft => 0,
            Self::Hard => 1,
            Self::Fold => 2,
            Self::Asymmetric => 3,
            Self::Diode => 4,
            Self::Crush => 5,
        }
    }
}

/// Asymmetric bias and the small-signal gain `1 + b*sech^2(b)` it introduces.
const ASYMMETRIC_BIAS: f64 = 0.35;
const ASYMMETRIC_GAIN: f64 = 1.310_402;
/// Diode rectified-blend boost and the mean slope `1 + boost/2`.
const DIODE_BOOST: f64 = 0.6;
const DIODE_GAIN: f64 = 1.3;
/// Quantise blend, the staircase resolution and the slope `1 + blend`.
const CRUSH_BLEND: f64 = 0.7;
const CRUSH_STEPS: f64 = 8.0;
const CRUSH_GAIN: f64 = 1.7;

/// One stage law, normalized to unit small-signal slope at zero.
fn shaper_stage(law: usize, input: f64) -> f64 {
    match law {
        0 => input.tanh(),
        1 => input.clamp(-1.0, 1.0),
        2 => input.sin(),
        3 => {
            let curved = input.tanh()
                + ASYMMETRIC_BIAS * ((input + ASYMMETRIC_BIAS).tanh() - ASYMMETRIC_BIAS.tanh());
            curved / ASYMMETRIC_GAIN
        }
        4 => (input.tanh() + DIODE_BOOST * input.tanh().max(0.0)) / DIODE_GAIN,
        _ => {
            let staircase = (1.0 + CRUSH_BLEND) * input
                - CRUSH_BLEND * (input * CRUSH_STEPS).round() / CRUSH_STEPS;
            (staircase / CRUSH_GAIN).clamp(-1.0, 1.0)
        }
    }
}

/// Cascade `stages` laws, rotating through the palette from the mode's law.
/// Stages are distinct: after the sixth the knee scale changes.
fn shaper_cascade(mode: ShaperMode, stages: usize, input: f64) -> f64 {
    let mut value = input;
    for stage in 0..stages.clamp(2, 16) {
        let law = (mode.index() + stage) % 6;
        let scale = 1.0 + 0.12 * (stage / 6) as f64;
        value = shaper_stage(law, value * scale) / scale;
    }
    value
}

/// One-pole DC blocker for the asymmetric laws; corner at 10 Hz.
#[derive(Debug, Clone, Copy, Default)]
struct DcBlocker {
    input: f64,
    output: f64,
}

impl DcBlocker {
    #[inline]
    fn process_with_pole(&mut self, input: f64, pole: f64) -> f64 {
        let output = flush_denormal(input - self.input + pole * self.output);
        self.input = input;
        self.output = output;
        output
    }
}

struct DistortionState {
    tone_left: f64,
    tone_right: f64,
    svf_ic1: [f64; 2],
    svf_ic2: [f64; 2],
    shaper_left: Box<Oversampler8x>,
    shaper_right: Box<Oversampler8x>,
    dc_left: DcBlocker,
    dc_right: DcBlocker,
    dry_left: [f64; DISTORTION_LATENCY],
    dry_right: [f64; DISTORTION_LATENCY],
    dry_write: usize,
    /// True while the 8x oversampler is bypassed at zero drive (and empty).
    shaper_idle: bool,
    /// Remaining crossfade samples after waking the oversampler from idle.
    wake_fade: usize,
    /// Program peak for the level-compensated drive, 50 ms release.
    peak: f64,
    mix_smooth: LinearSmoother,
    cached_sr: f64,
    cached_tone: f64,
    cached_bw: f64,
    peak_attack_coeff: f64,
    peak_release_coeff: f64,
    dc_pole: f64,
    tone_coeff: f64,
    svf_a1: f64,
    svf_a2: f64,
    svf_a3: f64,
    svf_k: f64,
}

impl DistortionState {
    fn reset(&mut self) {
        self.tone_left = 0.0;
        self.tone_right = 0.0;
        self.svf_ic1 = [0.0; 2];
        self.svf_ic2 = [0.0; 2];
        self.shaper_left.reset();
        self.shaper_right.reset();
        self.dc_left = DcBlocker::default();
        self.dc_right = DcBlocker::default();
        self.dry_left.fill(0.0);
        self.dry_right.fill(0.0);
        self.dry_write = 0;
        self.shaper_idle = true;
        self.wake_fade = 0;
        self.peak = 0.0;
        self.mix_smooth.reset();
    }

    fn new() -> Self {
        Self {
            tone_left: 0.0,
            tone_right: 0.0,
            svf_ic1: [0.0; 2],
            svf_ic2: [0.0; 2],
            shaper_left: Box::new(Oversampler8x::new()),
            shaper_right: Box::new(Oversampler8x::new()),
            dc_left: DcBlocker::default(),
            dc_right: DcBlocker::default(),
            dry_left: [0.0; DISTORTION_LATENCY],
            dry_right: [0.0; DISTORTION_LATENCY],
            dry_write: 0,
            shaper_idle: true,
            wake_fade: 0,
            peak: 0.0,
            mix_smooth: LinearSmoother::default(),
            cached_sr: 0.0,
            cached_tone: f64::NAN,
            cached_bw: f64::NAN,
            peak_attack_coeff: 0.0,
            peak_release_coeff: 0.0,
            dc_pole: 0.0,
            tone_coeff: 0.0,
            svf_a1: 1.0,
            svf_a2: 0.0,
            svf_a3: 0.0,
            svf_k: SQRT_2,
        }
    }

    #[inline]
    fn step_svf(&mut self, channel: usize, input: f64, shape: f64) -> f64 {
        let (lp, bp, hp) = FilterState::step_tpt(
            &mut self.svf_ic1[channel],
            &mut self.svf_ic2[channel],
            input,
            self.svf_a1,
            self.svf_a2,
            self.svf_a3,
            self.svf_k,
        );
        // Scale bandpass by `k` so the center of `LpBpHp` stays at 0 dB peak.
        svf_morph_blend(
            lp,
            self.svf_k * bp,
            hp,
            input,
            self.svf_k,
            shape,
            SvfMorphKind::LpBpHp,
        )
    }

    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        let rate = sr.max(1.0);
        let tone = values[1].clamp(0.0, 1.0);
        let bw = values[DISTORTION_BW].clamp(0.0, 8.0);
        let filter_pos = values[DISTORTION_FILTER_POS].round() as i32;
        let filter_shape = values[DISTORTION_FILTER_SHAPE].clamp(0.0, 1.0);
        if self.cached_sr != rate {
            self.cached_sr = rate;
            self.peak_attack_coeff = 1.0 - (-1.0 / (0.001 * rate)).exp();
            self.peak_release_coeff = 1.0 - (-1.0 / (0.05 * rate)).exp();
            self.dc_pole = (-TAU * 10.0 / sr.max(8_000.0)).exp();
            self.cached_tone = f64::NAN;
        }
        if self.cached_tone != tone || self.cached_bw != bw {
            self.cached_tone = tone;
            self.cached_bw = bw;
            let cutoff = (250.0 * (18_000.0_f64 / 250.0).powf(tone)).min(sr * 0.45);
            self.tone_coeff = (1.0 - (-TAU * cutoff / sr).exp()).clamp(0.0, 1.0);
            let g = (PI * cutoff / sr).tan();
            // `bw = 0` keeps a flat Butterworth SVF (`k = sqrt(2)`), and higher
            // values tighten focus monotonically without self-oscillating on small
            // imported default values (`~0.075`).
            let k = (SQRT_2 / (1.0 + 0.25 * bw)).clamp(0.5, SQRT_2);
            let a1 = 1.0 / (1.0 + g * (g + k));
            let a2 = g * a1;
            self.svf_a1 = a1;
            self.svf_a2 = a2;
            self.svf_a3 = g * a2;
            self.svf_k = k;
        }
        let dry_left = self.dry_left[self.dry_write];
        let dry_right = self.dry_right[self.dry_write];
        self.dry_left[self.dry_write] = left;
        self.dry_right[self.dry_write] = right;
        self.dry_write = (self.dry_write + 1) % DISTORTION_LATENCY;

        let amount = values[0].clamp(0.0, 1.0);
        let linear = amount <= f64::EPSILON;
        let (in_left, in_right) = if filter_pos == 1 {
            (
                self.step_svf(0, left, filter_shape),
                self.step_svf(1, right, filter_shape),
            )
        } else {
            (left, right)
        };
        let sample_peak = in_left.abs().max(in_right.abs());
        if linear {
            self.peak = 0.0;
        } else {
            let coefficient = if sample_peak > self.peak {
                self.peak_attack_coeff
            } else {
                self.peak_release_coeff
            };
            self.peak += coefficient * (sample_peak - self.peak);
        }
        // Keep the shaper at the measured 0.165-peak operating point so the
        // harmonic profile does not turn into peak clamping on hot material.
        let reference = self.peak.max(DISTORTION_REFERENCE_PEAK);
        let drive = if linear {
            table_lerp(&DISTORTION_DRIVE, amount)
        } else {
            table_lerp(&DISTORTION_DRIVE, amount) * (DISTORTION_REFERENCE_PEAK / reference)
        };
        let mode = ShaperMode::from_value(values[DISTORTION_MODE]);
        let stages = values[DISTORTION_STAGES].round().clamp(2.0, 16.0) as usize;
        // Bypass the 8x FIR bank when drive is zero and no pre-filter alters the
        // dry path, reusing the latency-aligned dry ring so latency stays exact.
        let (shaped_left, shaped_right) = if linear && filter_pos != 1 && self.shaper_idle {
            (dry_left * drive, dry_right * drive)
        } else {
            if self.shaper_idle {
                self.shaper_left.reset();
                self.shaper_right.reset();
                self.shaper_idle = false;
                self.wake_fade = DISTORTION_BYPASS_XFADE;
            }
            let mut sl = self.shaper_left.process(in_left * drive, |input| {
                if linear {
                    input
                } else {
                    shaper_cascade(mode, stages, input)
                }
            });
            let mut sr_out = self.shaper_right.process(in_right * drive, |input| {
                if linear {
                    input
                } else {
                    shaper_cascade(mode, stages, input)
                }
            });
            if self.wake_fade > 0 {
                let u = 1.0 - self.wake_fade as f64 / DISTORTION_BYPASS_XFADE as f64;
                sl = dry_left * drive + (sl - dry_left * drive) * u;
                sr_out = dry_right * drive + (sr_out - dry_right * drive) * u;
                self.wake_fade -= 1;
            }
            (sl, sr_out)
        };
        let (filtered_left, filtered_right) = if filter_pos == 2 || filter_pos == 1 {
            (shaped_left, shaped_right)
        } else if filter_shape > 1e-9 {
            (
                self.step_svf(0, shaped_left, filter_shape),
                self.step_svf(1, shaped_right, filter_shape),
            )
        } else {
            let coeff = self.tone_coeff;
            self.tone_left =
                flush_denormal(self.tone_left + coeff * (shaped_left - self.tone_left));
            self.tone_right =
                flush_denormal(self.tone_right + coeff * (shaped_right - self.tone_right));
            let filter_amount = (1.0 - bw / 8.0).clamp(0.0, 1.0);
            (
                shaped_left + (self.tone_left - shaped_left) * filter_amount,
                shaped_right + (self.tone_right - shaped_right) * filter_amount,
            )
        };
        let level = values[2].clamp(0.0, 2.0);
        let trim = distortion_gain(amount) / drive;
        let wet_left = self.dc_left.process_with_pole(filtered_left, self.dc_pole) * level * trim;
        let wet_right = self
            .dc_right
            .process_with_pole(filtered_right, self.dc_pole)
            * level
            * trim;

        let mix = self
            .mix_smooth
            .next(values[3].clamp(0.0, 1.0), SMOOTH_GAIN_S, sr);
        mix_stereo(dry_left, dry_right, wet_left, wet_right, mix)
    }
}

const PHASER_CONTROL_INTERVAL: usize = 8;

#[derive(Debug, Clone, Copy, Default)]
struct PhaserState {
    x1: [[f64; MAX_PHASER_STAGES]; 2],
    y1: [[f64; MAX_PHASER_STAGES]; 2],
    feedback: [f64; 2],
    phase: f64,
    coeff: [f64; 2],
    coeff_step: [f64; 2],
    coeff2: [f64; 2],
    coeff2_step: [f64; 2],
    countdown: usize,
    initialized: bool,
    mix_smooth: LinearSmoother,
}

impl PhaserState {
    #[inline]
    fn target_coeff(base_hz: f64, depth: f64, lfo: f64, sr: f64) -> f64 {
        let frequency = (base_hz * 8.0_f64.powf(depth * lfo)).clamp(20.0, sr * 0.45);
        let tangent = (PI * frequency / sr).tan();
        (tangent - 1.0) / (tangent + 1.0)
    }

    fn process_channel(
        &mut self,
        channel: usize,
        input: f64,
        feedback: f64,
        poles: usize,
        dual_bank: bool,
        coeffs: [f64; 2],
    ) -> f64 {
        // Inverting feedback prevents DC and even-order 0-degree passband
        // blowups (`1/(1 - fb)`) while sharpening the 180-degree notch pairs.
        // Negative `feedback` values flip to non-inverting feedback.
        let mut signal = feedback_guard(input - self.feedback[channel] * feedback);
        for stage in 0..poles {
            let coefficient = if dual_bank && stage % 2 == 1 {
                coeffs[1]
            } else {
                coeffs[0]
            };
            let x = signal;
            let y = flush_denormal(
                coefficient * x + self.x1[channel][stage] - coefficient * self.y1[channel][stage],
            );
            self.x1[channel][stage] = x;
            self.y1[channel][stage] = y;
            signal = y;
        }
        self.feedback[channel] = flush_denormal(signal);
        signal
    }

    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        let rate = values[0].clamp(0.05, 8.0);
        let depth = values[1].clamp(0.0, 1.0);
        let feedback = values[2].clamp(-0.95, 0.95);
        let mix = self
            .mix_smooth
            .next(values[3].clamp(0.0, 1.0), SMOOTH_GAIN_S, sr);
        let cutoff = values[PHASER_CUTOFF_SLOT].clamp(20.0, 20_000.0);
        let poles = (values[PHASER_POLES_SLOT].round() as usize).clamp(2, MAX_PHASER_STAGES);
        let depth2 = values[PHASER_DEPTH2_SLOT].clamp(0.0, 1.0);
        let dual_bank = depth2 > 0.0;
        // Secondary notch bank tracks the same LFO shifted upward by up to 2 octaves.
        let cutoff2 = (cutoff * 2.0_f64.powf(depth2 * 2.0)).clamp(20.0, 20_000.0);
        let step_phase = rate / sr;
        self.phase = (self.phase + step_phase).fract();
        // Refresh all-pass coefficients every 8 samples (6 kHz at 48 kHz) and
        // linearly ramp across the span so sweeps stay zipper-free with 8x less trig.
        if !self.initialized {
            let lfo_l = 0.5 + 0.5 * fast_sin_turns(self.phase);
            let lfo_r = 0.5 + 0.5 * fast_sin_turns(self.phase + 0.25);
            self.coeff = [
                Self::target_coeff(cutoff, depth, lfo_l, sr),
                Self::target_coeff(cutoff, depth, lfo_r, sr),
            ];
            self.coeff2 = [
                Self::target_coeff(cutoff2, depth, lfo_l, sr),
                Self::target_coeff(cutoff2, depth, lfo_r, sr),
            ];
            let next_phase = (self.phase + step_phase * PHASER_CONTROL_INTERVAL as f64).fract();
            let nl = 0.5 + 0.5 * fast_sin_turns(next_phase);
            let nr = 0.5 + 0.5 * fast_sin_turns(next_phase + 0.25);
            let inv = 1.0 / PHASER_CONTROL_INTERVAL as f64;
            self.coeff_step = [
                (Self::target_coeff(cutoff, depth, nl, sr) - self.coeff[0]) * inv,
                (Self::target_coeff(cutoff, depth, nr, sr) - self.coeff[1]) * inv,
            ];
            self.coeff2_step = [
                (Self::target_coeff(cutoff2, depth, nl, sr) - self.coeff2[0]) * inv,
                (Self::target_coeff(cutoff2, depth, nr, sr) - self.coeff2[1]) * inv,
            ];
            self.countdown = PHASER_CONTROL_INTERVAL;
            self.initialized = true;
        } else if self.countdown == 0 {
            let next_phase = (self.phase + step_phase * PHASER_CONTROL_INTERVAL as f64).fract();
            let nl = 0.5 + 0.5 * fast_sin_turns(next_phase);
            let nr = 0.5 + 0.5 * fast_sin_turns(next_phase + 0.25);
            let inv = 1.0 / PHASER_CONTROL_INTERVAL as f64;
            self.coeff_step = [
                (Self::target_coeff(cutoff, depth, nl, sr) - self.coeff[0]) * inv,
                (Self::target_coeff(cutoff, depth, nr, sr) - self.coeff[1]) * inv,
            ];
            if dual_bank {
                self.coeff2_step = [
                    (Self::target_coeff(cutoff2, depth, nl, sr) - self.coeff2[0]) * inv,
                    (Self::target_coeff(cutoff2, depth, nr, sr) - self.coeff2[1]) * inv,
                ];
            }
            self.countdown = PHASER_CONTROL_INTERVAL;
        }
        let wet_left = self.process_channel(
            0,
            left,
            feedback,
            poles,
            dual_bank,
            [self.coeff[0], self.coeff2[0]],
        );
        let wet_right = self.process_channel(
            1,
            right,
            feedback,
            poles,
            dual_bank,
            [self.coeff[1], self.coeff2[1]],
        );
        self.coeff[0] += self.coeff_step[0];
        self.coeff[1] += self.coeff_step[1];
        if dual_bank {
            self.coeff2[0] += self.coeff2_step[0];
            self.coeff2[1] += self.coeff2_step[1];
        }
        self.countdown -= 1;
        mix_stereo(left, right, wet_left, wet_right, mix)
    }
}

struct FlangerState {
    left: Box<[f64]>,
    right: Box<[f64]>,
    write: usize,
    phase: f64,
    staging: PowerSplit,
    mix_smooth: LinearSmoother,
}

impl FlangerState {
    fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.write = 0;
        self.phase = 0.0;
        self.staging.reset();
        self.mix_smooth.reset();
    }

    fn new() -> Self {
        Self {
            left: vec![0.0; MAX_FLANGER_SAMPLES].into_boxed_slice(),
            right: vec![0.0; MAX_FLANGER_SAMPLES].into_boxed_slice(),
            write: 0,
            phase: 0.0,
            staging: PowerSplit::new(48_000.0),
            mix_smooth: LinearSmoother::default(),
        }
    }

    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        let rate = values[0].clamp(0.05, 8.0);
        let depth = values[1].clamp(0.0, 1.0);
        let feedback = values[2].clamp(-0.95, 0.95);
        let mix = self
            .mix_smooth
            .next(values[3].clamp(0.0, 1.0), SMOOTH_GAIN_S, sr);
        self.phase = (self.phase + rate / sr).fract();
        let lfo_left = 0.5 + 0.5 * fast_sin_turns(self.phase);
        let lfo_right = 0.5 + 0.5 * fast_sin_turns(self.phase + 0.25);
        // Hermite interpolation reads up to `i1 + 2`; clamping delay >= 2.0
        // keeps `i3` strictly behind the unwritten `write` slot.
        let max_delay = (self.left.len() - 3) as f64;
        let delay_left = ((0.0005 + depth * 0.0045 * lfo_left) * sr).clamp(2.0, max_delay);
        let delay_right = ((0.0005 + depth * 0.0045 * lfo_right) * sr).clamp(2.0, max_delay);
        let delayed_left = hermite_read(&self.left, self.write, delay_left);
        let delayed_right = hermite_read(&self.right, self.write, delay_right);
        self.left[self.write] = feedback_guard(left + delayed_left * feedback);
        self.right[self.write] = feedback_guard(right + delayed_right * feedback);
        self.write = (self.write + 1) % self.left.len();
        self.staging.prepare(sr);
        let share = self
            .staging
            .share([left, right], [delayed_left, delayed_right], mix);
        let dry_gain = 1.0 - share;
        let wet_gain = mix;
        (
            left * dry_gain + delayed_left * wet_gain,
            right * dry_gain + delayed_right * wet_gain,
        )
    }
}

/// Signed contribution of the normalized band in a peak filter.
pub fn peak_band_gain(resonance: f64) -> f64 {
    4.0 * resonance.clamp(0.0, 1.0) - 1.0
}

/// Parallel vocal-tract resonator weights (0 dB, -3 dB, -9 dB) with alternating
/// polarity (`+F1 - F2 + F3`) to avoid phase-cancellation notches between
/// adjacent second-order bandpass sections (Klatt 1980 Section II.B).
pub const FORMANT_WEIGHTS: [f64; 3] = [
    1.0,
    -std::f64::consts::FRAC_1_SQRT_2,
    0.5 * std::f64::consts::FRAC_1_SQRT_2,
];

/// Precomputed TPT SVF bandpass coefficients and Parseval constant-energy scale
/// for one vocal-tract formant resonator.
#[derive(Debug, Clone, Copy, Default)]
pub struct FormantBandCoeffs {
    pub a1: f64,
    pub a2: f64,
    pub a3: f64,
    pub k: f64,
    pub norm: f64,
}

/// Three-formant vowel tract frequencies (F1, F2, F3 in Hz) parameterized over
/// the two-dimensional IPA vowel quadrilateral (Peterson & Barney 1952;
/// Fant 1960; Klatt 1980):
///
/// - `u` in `[0, 1]` (normalized cutoff) sweeps the primary jaw-opening axis
///   `F1` from close-mid vowels (~360 Hz) through open vowels (~740 Hz) and
///   back toward close vowels, with mild F2 coupling.
/// - `variation` in `[0, 1]` sweeps the tongue-fronting / tract-brightness axis
///   `F2` logarithmically from back vowels (~720 Hz) to front vowels (~2150 Hz)
///   and scales `F3` across the natural 2.4..3.1 kHz vocal presence region.
fn formant_frequencies(u: f64, variation: f64) -> [f64; 3] {
    let u = u.clamp(0.0, 1.0);
    let v = variation.clamp(0.0, 1.0);
    let openness = (PI * (0.2 + 0.7 * u)).sin().max(0.0);
    let f1 = 360.0 + 380.0 * openness;
    let f2 = 720.0 * (2_150.0 / 720.0_f64).powf(v) * (1.12 - 0.24 * u);
    let f3 = 2_400.0 + 680.0 * v;
    [f1, f2.max(f1 * 1.35), f3.max(f2 * 1.2)]
}

/// Compute Klatt three-formant parallel TPT bandpass coefficients shared by
/// both voice and rack formant filters.
pub fn formant_band_coeffs(
    u: f64,
    variation: f64,
    resonance: f64,
    sample_rate: f64,
) -> [FormantBandCoeffs; 3] {
    let freqs = formant_frequencies(u, variation);
    let r = resonance.clamp(0.0, 0.95);
    // Human vowel formants span Q ~= 4..18 with progressively narrower relative
    // bandwidth at F2 and F3 (Klatt 1980 Table I).
    let base_k = 0.28 - 0.22 * r;
    let dampings = [
        base_k.max(0.07),
        (base_k * 0.78).max(0.06),
        (base_k * 0.65).max(0.05),
    ];
    std::array::from_fn(|band| {
        let f = freqs[band].clamp(60.0, sample_rate * 0.45);
        let g = (PI * f / sample_rate).tan();
        let k = dampings[band];
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        // TPT SVF bandpass peak gain is 1/k = Q while equivalent noise bandwidth
        // scales with k; scaling by sqrt(k) preserves constant broadband energy
        // across resonance sweeps (Parseval normalization).
        FormantBandCoeffs {
            a1,
            a2,
            a3: g * a2,
            k,
            norm: k.sqrt(),
        }
    })
}

/// Continuous SVF response morph families shared by voice and rack filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvfMorphKind {
    LpHp,
    LpBpHp,
    LpNotchHp,
    LpPeakHp,
    BpPeakNotch,
}

/// Linearly blend simultaneous TPT SVF outputs along a 2-way or 3-way morph
/// path parameterized by `variation` in `[0, 1]`.
#[inline]
pub fn svf_morph_blend(
    low: f64,
    band: f64,
    high: f64,
    input: f64,
    damping: f64,
    variation: f64,
    kind: SvfMorphKind,
) -> f64 {
    let v = variation.clamp(0.0, 1.0);
    let notch = low + high;
    let peak = input + (1.0 - damping) * band;
    let three_way = |a: f64, b: f64, c: f64| {
        if v <= 0.5 {
            let t = 2.0 * v;
            a + (b - a) * t
        } else {
            let t = 2.0 * (v - 0.5);
            b + (c - b) * t
        }
    };
    match kind {
        SvfMorphKind::LpHp => low + (high - low) * v,
        SvfMorphKind::LpBpHp => three_way(low, band, high),
        SvfMorphKind::LpNotchHp => three_way(low, notch, high),
        SvfMorphKind::LpPeakHp => three_way(low, peak, high),
        SvfMorphKind::BpPeakNotch => three_way(band, peak, notch),
    }
}

/// Bipolar DJ crossover filter mapping over normalized log cutoff `u` in `[0, 1]`:
/// below 0.5 sweeps a 12 dB/oct low-pass up to `max_hz`, at 0.5 fades smoothly
/// through a flat unity deadband, and above 0.5 sweeps a 12 dB/oct high-pass
/// from `min_hz` up to `max_hz`.
#[inline]
pub fn dj_mixer_remap(u: f64, min_hz: f64, max_hz: f64) -> (bool, f64, f64) {
    let u = u.clamp(0.0, 1.0);
    let dist = (u - 0.5).abs();
    // Narrow linear crossfade around center guarantees click-free flat bypass at u = 0.5.
    let wet_blend = (dist / 0.02).clamp(0.0, 1.0);
    let ratio = (max_hz / min_hz.max(1.0)).max(1.0);
    if u < 0.5 {
        (false, min_hz * ratio.powf(2.0 * u), wet_blend)
    } else {
        (true, min_hz * ratio.powf(2.0 * (u - 0.5)), wet_blend)
    }
}

const RACK_COMB_HISTORY_LEN: usize = 32_768;
const RACK_COMB_HISTORY_MASK: usize = RACK_COMB_HISTORY_LEN - 1;
const RACK_COMB_MAX_FEEDBACK: f64 = 0.96;
const RACK_COMB_HEADROOM: f64 = 16.0;

#[derive(Debug, Clone)]
struct RackCombState {
    history: Box<[[f32; 2]]>,
    cursor: usize,
    written: usize,
    low_edge: [f64; 2],
    high_edge: [f64; 2],
    delay: f64,
}

impl RackCombState {
    fn new() -> Self {
        Self {
            history: vec![[0.0; 2]; RACK_COMB_HISTORY_LEN].into_boxed_slice(),
            cursor: 0,
            written: 0,
            low_edge: [0.0; 2],
            high_edge: [0.0; 2],
            delay: 0.0,
        }
    }

    fn reset(&mut self) {
        self.written = 0;
        self.cursor = 0;
        self.delay = 0.0;
        self.low_edge = [0.0; 2];
        self.high_edge = [0.0; 2];
    }

    #[inline]
    fn read(&self, offset: usize) -> [f64; 2] {
        if offset <= self.written {
            let frame = self.history[(self.cursor.wrapping_sub(offset)) & RACK_COMB_HISTORY_MASK];
            [f64::from(frame[0]), f64::from(frame[1])]
        } else {
            [0.0; 2]
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn process(
        &mut self,
        left: f64,
        right: f64,
        target_delay: f64,
        feedback: f64,
        direct: f64,
        tap: f64,
        highpass: f64,
        lowpass: f64,
        smooth: f64,
    ) -> (f64, f64) {
        if self.delay == 0.0 {
            self.delay = target_delay;
        }
        self.delay += (target_delay - self.delay) * smooth;
        let offset = self.delay as usize;
        let frac = self.delay - offset as f64;
        let a = self.read(offset);
        let b = self.read(offset + 1);
        let inputs = [left, right];
        let mut out = [0.0; 2];
        let mut write = [0.0_f32; 2];
        for ch in 0..2 {
            let delayed = a[ch] + frac * (b[ch] - a[ch]);
            self.low_edge[ch] += (delayed - self.low_edge[ch]) * highpass;
            let hp = delayed - self.low_edge[ch];
            self.high_edge[ch] += (hp - self.high_edge[ch]) * lowpass;
            let fb = self.high_edge[ch];
            let loop_sample = inputs[ch] + feedback * fb;
            write[ch] = loop_sample.clamp(-RACK_COMB_HEADROOM, RACK_COMB_HEADROOM) as f32;
            out[ch] = direct * loop_sample + tap * fb;
        }
        self.history[self.cursor] = write;
        self.cursor = (self.cursor + 1) & RACK_COMB_HISTORY_MASK;
        self.written = (self.written + 1).min(RACK_COMB_HISTORY_MASK);
        (out[0], out[1])
    }
}

#[derive(Debug, Clone, Copy)]
enum RackFilterCachedKind {
    Svf {
        g: f64,
        k: f64,
        a1: f64,
        a2: f64,
        a3: f64,
        skirt: Option<(f64, f64, f64, f64)>,
        trim: f64,
    },
    Formant([FormantBandCoeffs; 3]),
    DualSvf {
        a1: f64,
        a2: f64,
        a3: f64,
        k: f64,
        aux_a1: f64,
        aux_a2: f64,
        aux_a3: f64,
        aux_k: f64,
        aux_gain: f64,
    },
    Dj {
        a1: f64,
        a2: f64,
        a3: f64,
        k: f64,
        is_hp: bool,
        wet: f64,
    },
    Phase {
        reflection: f64,
        transmission: f64,
        resonance: f64,
        sign: f64,
        trim: f64,
    },
    Comb {
        delay: f64,
        feedback: f64,
        direct: f64,
        tap: f64,
        hp: f64,
        lp: f64,
        smooth: f64,
    },
}

impl Default for RackFilterCachedKind {
    fn default() -> Self {
        Self::Svf {
            g: 0.0,
            k: 2.0,
            a1: 1.0,
            a2: 0.0,
            a3: 0.0,
            skirt: None,
            trim: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct FilterCoeffsCache {
    valid: bool,
    cutoff: f64,
    resonance: f64,
    variation: f64,
    mode: i32,
    slope: Option<RackFilterSlope>,
    sr: f64,
    min: f64,
    max: f64,
    kind: RackFilterCachedKind,
}

#[derive(Debug, Clone, Default)]
struct FilterState {
    extra: [[f64; 2]; 2],
    /// Third resonator state for formant mode (also stages 4..5 of lattice phaser).
    formant3: [[f64; 2]; 2],
    ic1: [f64; 2],
    ic2: [f64; 2],
    phase_feedback: [f64; 2],
    /// Optional stereo comb delay line, prepared on the control plane only for modes 16..=19.
    comb: Option<Box<RackCombState>>,
    cutoff_smooth: ParamSmoother,
    cache: FilterCoeffsCache,
}

impl FilterState {
    fn reset(&mut self) {
        self.extra = [[0.0; 2]; 2];
        self.formant3 = [[0.0; 2]; 2];
        self.ic1 = [0.0; 2];
        self.ic2 = [0.0; 2];
        self.phase_feedback = [0.0; 2];
        if let Some(comb) = self.comb.as_mut() {
            comb.reset();
        }
        self.cutoff_smooth.reset();
        self.cache.valid = false;
    }

    fn prepare_comb(&mut self) {
        if self.comb.is_none() {
            self.comb = Some(Box::new(RackCombState::new()));
        }
    }

    #[inline]
    fn step_tpt(
        ic1: &mut f64,
        ic2: &mut f64,
        input: f64,
        a1: f64,
        a2: f64,
        a3: f64,
        k: f64,
    ) -> (f64, f64, f64) {
        let v3 = input - *ic2;
        let v1 = a1 * *ic1 + a2 * v3;
        let v2 = *ic2 + a2 * *ic1 + a3 * v3;
        *ic1 = flush_denormal(2.0 * v1 - *ic1);
        *ic2 = flush_denormal(2.0 * v2 - *ic2);
        let hp = input - k * v1 - v2;
        (v2, v1, hp)
    }

    // DSP hot path; a parameter struct would be rebuilt per call.
    #[allow(clippy::too_many_arguments)]
    fn process_section(
        ic1: &mut f64,
        ic2: &mut f64,
        input: f64,
        a1: f64,
        a2: f64,
        a3: f64,
        k: f64,
        mode: i32,
        variation: f64,
    ) -> f64 {
        let (lp, bp, hp) = Self::step_tpt(ic1, ic2, input, a1, a2, a3, k);
        match mode {
            1 => hp,
            2 | 4 => bp,
            3 => lp + hp,
            6 => svf_morph_blend(lp, bp, hp, input, k, variation, SvfMorphKind::LpHp),
            7 => svf_morph_blend(lp, bp, hp, input, k, variation, SvfMorphKind::LpBpHp),
            8 => svf_morph_blend(lp, bp, hp, input, k, variation, SvfMorphKind::LpNotchHp),
            9 => svf_morph_blend(lp, bp, hp, input, k, variation, SvfMorphKind::LpPeakHp),
            10 => svf_morph_blend(lp, bp, hp, input, k, variation, SvfMorphKind::BpPeakNotch),
            _ => lp,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn refresh_cache(
        &mut self,
        cutoff: f64,
        resonance: f64,
        variation: f64,
        mode: i32,
        slope: Option<RackFilterSlope>,
        sr: f64,
        min: f64,
        max: f64,
    ) {
        let c = &mut self.cache;
        if c.valid
            && c.cutoff == cutoff
            && c.resonance == resonance
            && c.variation == variation
            && c.mode == mode
            && c.slope == slope
            && c.sr == sr
            && c.min == min
            && c.max == max
        {
            return;
        }
        c.valid = true;
        c.cutoff = cutoff;
        c.resonance = resonance;
        c.variation = variation;
        c.mode = mode;
        c.slope = slope;
        c.sr = sr;
        c.min = min;
        c.max = max;

        let u = ((cutoff / min).max(1.0).ln() / (max / min).ln()).clamp(0.0, 1.0);
        c.kind = match mode {
            5 => RackFilterCachedKind::Formant(formant_band_coeffs(u, variation, resonance, sr)),
            11 => {
                // Dual-band HP12: 12 dB resonant HP at `cutoff` with unity passband
                // followed by a variation-swept secondary peaking biquad.
                let g = (PI * cutoff / sr).tan();
                let k = (2.0 - 2.0 * resonance.sqrt().sqrt()).max(0.1);
                let a1 = 1.0 / (1.0 + g * (g + k));
                let a2 = g * a1;
                let f_peak = (cutoff * 2f64.powf(8.0 * (variation - 0.5))).clamp(20.0, sr * 0.45);
                let gp = (PI * f_peak / sr).tan();
                let kp = (2.0 - 1.5 * resonance.sqrt()).max(0.25);
                let pa1 = 1.0 / (1.0 + gp * (gp + kp));
                let pa2 = gp * pa1;
                RackFilterCachedKind::DualSvf {
                    a1,
                    a2,
                    a3: g * a2,
                    k,
                    aux_a1: pa1,
                    aux_a2: pa2,
                    aux_a3: gp * pa2,
                    aux_k: kp,
                    // Zero boost at r = 0 preserves pure 12 dB HP; +4.7 dB at r = 0.65.
                    aux_gain: 1.1 * resonance,
                }
            }
            12 => {
                let (is_hp, f_eff, wet) = dj_mixer_remap(u, min, max);
                let f_eff = f_eff.clamp(20.0, sr * 0.45);
                let g = (PI * f_eff / sr).tan();
                let k = (2.0 - 1.9 * resonance).max(0.15);
                let a1 = 1.0 / (1.0 + g * (g + k));
                let a2 = g * a1;
                RackFilterCachedKind::Dj {
                    a1,
                    a2,
                    a3: g * a2,
                    k,
                    is_hp,
                    wet,
                }
            }
            13 => {
                // 4-pole spread band-reject: two cascaded 2-pole notches spaced
                // symmetrically around `cutoff` by +/-1.5 * variation octaves.
                let spread = 2f64.powf(1.5 * variation);
                let f1 = (cutoff / spread).clamp(20.0, sr * 0.45);
                let f2 = (cutoff * spread).clamp(20.0, sr * 0.45);
                let k = (2.0 - 1.8 * resonance).max(0.15);
                let g1 = (PI * f1 / sr).tan();
                let a1 = 1.0 / (1.0 + g1 * (g1 + k));
                let a2 = g1 * a1;
                let g2 = (PI * f2 / sr).tan();
                let b1 = 1.0 / (1.0 + g2 * (g2 + k));
                let b2 = g2 * b1;
                RackFilterCachedKind::DualSvf {
                    a1,
                    a2,
                    a3: g1 * a2,
                    k,
                    aux_a1: b1,
                    aux_a2: b2,
                    aux_a3: g2 * b2,
                    aux_k: k,
                    aux_gain: 0.0,
                }
            }
            14 | 15 => {
                // Normalized Givens-rotation lattice all-pass / phaser: strictly
                // unity magnitude across all frequencies for mode 14 (all-pass)
                // and dry+shifted cancellation notches for mode 15 (phaser).
                let angle = PI * cutoff / sr;
                let pivot = if mode == 14 { angle } else { angle * 0.5 };
                let g = pivot.tan();
                let reflection = (g - 1.0) / (g + 1.0);
                let res = if mode == 14 { 0.0 } else { resonance };
                RackFilterCachedKind::Phase {
                    reflection,
                    transmission: (1.0 - reflection * reflection).max(0.0).sqrt(),
                    resonance: res,
                    sign: if variation >= 0.5 { -1.0 } else { 1.0 },
                    trim: (1.0 + res).recip(),
                }
            }
            16..=19 => {
                let sign = if matches!(mode, 16 | 18) { 1.0 } else { -1.0 };
                let damped = matches!(mode, 18 | 19);
                let one_pole = |hz: f64| -(-TAU * hz / sr).exp_m1();
                let (hp, lp) = if damped {
                    let high_edge = 180.0 * 2f64.powf(-10.0 * variation);
                    let low_edge = (2400.0 * 2f64.powf(6.0 * variation)).min(sr * 0.45);
                    (one_pole(high_edge), one_pole(low_edge))
                } else {
                    (0.0, 1.0)
                };
                let fb = (resonance * (1.0 + resonance * (0.6 - 0.6 * resonance)))
                    .min(RACK_COMB_MAX_FEEDBACK);
                RackFilterCachedKind::Comb {
                    delay: (sr / cutoff).clamp(2.0, (RACK_COMB_HISTORY_LEN - 2) as f64),
                    feedback: sign * fb,
                    direct: 0.5 / (1.0 + resonance),
                    tap: sign * (0.34 * resonance * (1.0 - resonance)),
                    hp,
                    lp,
                    smooth: one_pole(125.0),
                }
            }
            _ => {
                let g = (PI * cutoff / sr).tan();
                let k = if slope.is_some() {
                    (2.0 - 2.0 * resonance.sqrt().sqrt()).max(0.1)
                } else if mode == 4 {
                    (2.0 * (1.0 - resonance).powi(2)).max(0.10)
                } else {
                    2.0 - 1.9 * resonance
                };
                let a1 = 1.0 / (1.0 + g * (g + k));
                let a2 = g * a1;
                let a3 = g * a2;
                let skirt = (slope == Some(RackFilterSlope::Db24)).then(|| {
                    let skirt_damping = 1.0 + (0.5 * k).powi(2);
                    let sa1 = 1.0 / (1.0 + g * (g + skirt_damping));
                    let sa2 = g * sa1;
                    (sa1, sa2, g * sa2, skirt_damping)
                });
                let trim = if slope.is_some()
                    && slope != Some(RackFilterSlope::Db6)
                    && matches!(mode, 0 | 1 | 4)
                {
                    resonant_passband_gain(resonance, variation)
                } else {
                    1.0
                };
                RackFilterCachedKind::Svf {
                    g,
                    k,
                    a1,
                    a2,
                    a3,
                    skirt,
                    trim,
                }
            }
        };
    }

    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
        module: &FxModule,
    ) -> (f64, f64) {
        let (min, max) = module.filter_cutoff.bounds();
        let target_cutoff = values[0].clamp(min, max).min(sr * 0.45);
        let cutoff = self
            .cutoff_smooth
            .next_log(target_cutoff, SMOOTH_CUTOFF_S, sr)
            .clamp(min, max)
            .min(sr * 0.45);
        let resonance = values[1].clamp(0.0, 0.95);
        let mode = values[2].round() as i32;
        let mix = values[3].clamp(0.0, 1.0);
        let drive = values[5].clamp(0.0, 1.0);
        let variation = values[6].clamp(0.0, 1.0);
        let slope = module
            .filter_slope
            .filter(|_| matches!(mode, 0 | 1 | 4 | 6..=10));
        let tpt_peak = mode == 4 && module.filter_peak_response == FilterPeakResponse::TptResonant;
        let headroom = if slope.is_some() && !tpt_peak {
            FILTER_HEADROOM
        } else {
            1.0
        };
        // Match the voice filter's bounded cubic input stage. Apply it only to
        // the wet path and keep legacy zero-drive patches transparent here.
        let (driven_left, driven_right) = if drive > f64::EPSILON {
            let gain = (1.0 + drive).powi(4);
            let shape = |input: f64| {
                let x = (input * gain / headroom).clamp(-1.5, 1.5);
                headroom * (x - (4.0 / 27.0) * x * x * x)
            };
            (shape(left), shape(right))
        } else {
            (left, right)
        };
        self.refresh_cache(cutoff, resonance, variation, mode, slope, sr, min, max);
        match self.cache.kind {
            RackFilterCachedKind::Formant(formant) => {
                let mut formant_ch = |ch: usize, input: f64| {
                    let b0 = formant[0];
                    let f1 = b0.norm
                        * Self::step_tpt(
                            &mut self.ic1[ch],
                            &mut self.ic2[ch],
                            input,
                            b0.a1,
                            b0.a2,
                            b0.a3,
                            b0.k,
                        )
                        .1;
                    let b1 = formant[1];
                    let [e1, e2] = &mut self.extra[ch];
                    let f2 = b1.norm * Self::step_tpt(e1, e2, input, b1.a1, b1.a2, b1.a3, b1.k).1;
                    let b2 = formant[2];
                    let [t1, t2] = &mut self.formant3[ch];
                    let f3 = b2.norm * Self::step_tpt(t1, t2, input, b2.a1, b2.a2, b2.a3, b2.k).1;
                    FORMANT_WEIGHTS[0] * f1 + FORMANT_WEIGHTS[1] * f2 + FORMANT_WEIGHTS[2] * f3
                };
                let (wet_left, wet_right) =
                    (formant_ch(0, driven_left), formant_ch(1, driven_right));
                mix_stereo(left, right, wet_left, wet_right, mix)
            }
            RackFilterCachedKind::DualSvf {
                a1,
                a2,
                a3,
                k,
                aux_a1,
                aux_a2,
                aux_a3,
                aux_k,
                aux_gain,
            } => {
                let mut dual = |ch: usize, input: f64| {
                    let (lp1, _, hp1) =
                        Self::step_tpt(&mut self.ic1[ch], &mut self.ic2[ch], input, a1, a2, a3, k);
                    let [e1, e2] = &mut self.extra[ch];
                    if mode == 11 {
                        let bp2 = Self::step_tpt(e1, e2, hp1, aux_a1, aux_a2, aux_a3, aux_k).1;
                        hp1 + aux_gain * aux_k * bp2
                    } else {
                        let (lp2, _, hp2) =
                            Self::step_tpt(e1, e2, lp1 + hp1, aux_a1, aux_a2, aux_a3, aux_k);
                        lp2 + hp2
                    }
                };
                let (wet_left, wet_right) = (dual(0, driven_left), dual(1, driven_right));
                mix_stereo(left, right, wet_left, wet_right, mix)
            }
            RackFilterCachedKind::Dj {
                a1,
                a2,
                a3,
                k,
                is_hp,
                wet,
            } => {
                let mut dj = |ch: usize, input: f64| {
                    let (lp, _, hp) =
                        Self::step_tpt(&mut self.ic1[ch], &mut self.ic2[ch], input, a1, a2, a3, k);
                    let filtered = if is_hp { hp } else { lp };
                    input + wet * (filtered - input)
                };
                let (wet_left, wet_right) = (dj(0, driven_left), dj(1, driven_right));
                mix_stereo(left, right, wet_left, wet_right, mix)
            }
            RackFilterCachedKind::Phase {
                reflection,
                transmission,
                resonance: phase_res,
                sign,
                trim,
            } => {
                let stages = if mode == 14 { 4 } else { 6 };
                let mut lattice = |ch: usize, input: f64| {
                    let scaled = input * trim;
                    let dry = if mode == 14 {
                        scaled
                    } else {
                        scaled + phase_res * self.phase_feedback[ch]
                    };
                    let mut wet = dry;
                    let mut step = |state: &mut f64| {
                        let next = reflection * wet + transmission * *state;
                        *state = transmission * wet - reflection * *state;
                        wet = next;
                    };
                    step(&mut self.ic1[ch]);
                    step(&mut self.ic2[ch]);
                    step(&mut self.extra[ch][0]);
                    step(&mut self.extra[ch][1]);
                    if stages == 6 {
                        step(&mut self.formant3[ch][0]);
                        step(&mut self.formant3[ch][1]);
                    }
                    if mode == 14 {
                        wet
                    } else {
                        self.phase_feedback[ch] = sign * wet;
                        0.5 * (dry + self.phase_feedback[ch])
                    }
                };
                let (wet_left, wet_right) = (lattice(0, driven_left), lattice(1, driven_right));
                mix_stereo(left, right, wet_left, wet_right, mix)
            }
            RackFilterCachedKind::Comb {
                delay,
                feedback,
                direct,
                tap,
                hp,
                lp,
                smooth,
            } => {
                let (wet_left, wet_right) = if let Some(comb) = self.comb.as_mut() {
                    comb.process(
                        driven_left,
                        driven_right,
                        delay,
                        feedback,
                        direct,
                        tap,
                        hp,
                        lp,
                        smooth,
                    )
                } else {
                    (driven_left, driven_right)
                };
                mix_stereo(left, right, wet_left, wet_right, mix)
            }
            RackFilterCachedKind::Svf {
                g,
                k,
                a1,
                a2,
                a3,
                skirt,
                trim,
            } => {
                let mut channel = |ch: usize, input: f64| {
                    let mut wet = if slope == Some(RackFilterSlope::Db6) {
                        input
                    } else {
                        let response = Self::process_section(
                            &mut self.ic1[ch],
                            &mut self.ic2[ch],
                            input,
                            a1,
                            a2,
                            a3,
                            k,
                            mode,
                            variation,
                        );
                        if tpt_peak {
                            input + (1.0 - k) * response
                        } else {
                            response
                        }
                    };
                    if let Some((sa1, sa2, sa3, sk)) = skirt {
                        let [ic1, ic2] = &mut self.extra[ch];
                        let response = Self::process_section(
                            ic1, ic2, wet, sa1, sa2, sa3, sk, mode, variation,
                        );
                        wet = if tpt_peak {
                            wet + (1.0 - sk) * response
                        } else {
                            response
                        };
                    } else if matches!(slope, Some(RackFilterSlope::Db6 | RackFilterSlope::Db18)) {
                        let state = &mut self.extra[ch][0];
                        let delta = (wet - *state) * (g / (1.0 + g));
                        let low = *state + delta;
                        *state = low + delta;
                        wet = if mode == 1 {
                            wet - low
                        } else if mode == 6 {
                            low + ((wet - low) - low) * variation
                        } else {
                            low
                        };
                    }
                    wet * trim
                };
                let (wet_left, wet_right) = (channel(0, driven_left), channel(1, driven_right));
                let (wet_left, wet_right) = if mode == 4 && !tpt_peak {
                    let passband = 1.0 - 0.95 * resonance.sqrt() * (1.0 - variation);
                    let band_gain = peak_band_gain(resonance);
                    (
                        passband * (driven_left + band_gain * wet_left),
                        passband * (driven_right + band_gain * wet_right),
                    )
                } else {
                    (wet_left, wet_right)
                };
                mix_stereo(left, right, wet_left, wet_right, mix)
            }
        }
    }
}

/// Three-band RMS compander with an output lookahead limiter. `prepare` runs
/// on the load path; `process` never allocates, locks or spawns.
struct CompressorState {
    compander: Option<Box<Compander>>,
    cached: [f64; MAX_FX_VALUE_SLOTS],
    cached_sr: u32,
    configured: bool,
}

impl Default for CompressorState {
    fn default() -> Self {
        Self {
            compander: None,
            cached: [0.0; MAX_FX_VALUE_SLOTS],
            cached_sr: 0,
            configured: false,
        }
    }
}

impl CompressorState {
    fn prepare(&mut self, sr: u32) {
        if let Some(compander) = self.compander.as_mut() {
            if self.cached_sr != sr {
                self.cached_sr = sr;
                compander.set_sample_rate_rt(sr);
                self.configured = false;
            }
        } else {
            self.cached_sr = sr;
            self.compander = Some(Box::new(Compander::new(sr)));
            self.configured = false;
        }
    }

    fn set_sample_rate_rt(&mut self, sr: u32) {
        if let Some(compander) = self.compander.as_mut()
            && self.cached_sr != sr
        {
            self.cached_sr = sr;
            compander.set_sample_rate_rt(sr);
            self.configured = false;
        }
    }

    fn configure(&mut self, values: &[f64; MAX_FX_VALUE_SLOTS]) {
        let Some(compander) = self.compander.as_mut() else {
            return;
        };
        if self.configured && self.cached == *values {
            return;
        }
        self.cached = *values;
        self.configured = true;
        let gain_range = gain_range_mode(SynthFxType::Compressor, values);
        for (slot, (name, _)) in SynthFxType::Compressor.default_params().iter().enumerate() {
            if matches!(*name, "level_out" | "extended_gain_range") {
                continue;
            }
            let value = values[slot];
            if gain_range == GainRangeMode::Extended {
                match *name {
                    "threshold" => compander.set_synth_threshold_db(value),
                    "threshold_below" => compander.set_synth_threshold_below_db(value),
                    "makeup" => compander.set_synth_makeup_db(value),
                    _ => compander.set_param(name, value),
                }
            } else {
                compander.set_param(name, clamp_static_gain(name, value));
            }
        }
    }

    fn process(&mut self, left: f64, right: f64, values: &[f64; MAX_FX_VALUE_SLOTS]) -> (f64, f64) {
        if !self.configured || self.cached != *values {
            self.configure(values);
        }
        let Some(compander) = self.compander.as_mut() else {
            return (left, right);
        };
        compander.process_frame(left, right)
    }

    fn process_block(&mut self, block: &mut [[f64; 2]], values: &[f64; MAX_FX_VALUE_SLOTS]) {
        if !self.configured || self.cached != *values {
            self.configure(values);
        }
        let Some(compander) = self.compander.as_mut() else {
            return;
        };
        for frame in block.iter_mut() {
            let (l, r) = compander.process_frame(frame[0], frame[1]);
            frame[0] = l;
            frame[1] = r;
        }
    }
}

/// Three-band compander from `oc-dsp`, configured from the module palette.
/// The compressor allocates its crossover state on first use; that happens on
/// the load path (`sync_from_patch`), never inside the audio callback.
struct MultibandState {
    compressor: Option<Box<MultibandCompressor>>,
    cached: [f64; MAX_FX_VALUE_SLOTS],
    cached_sr: u32,
    configured: bool,
}

impl Default for MultibandState {
    fn default() -> Self {
        Self {
            compressor: None,
            cached: [0.0; MAX_FX_VALUE_SLOTS],
            cached_sr: 0,
            configured: false,
        }
    }
}

impl MultibandState {
    fn ensure(&mut self, sr: u32) {
        if let Some(compressor) = self.compressor.as_mut() {
            if self.cached_sr != sr {
                self.cached_sr = sr;
                compressor.set_sample_rate_rt(sr);
                self.configured = false;
            }
        } else {
            self.cached_sr = sr;
            let mut compressor = MultibandCompressor::new(sr);
            // Linear-domain peak envelope avoids log-domain zero-crossing droop
            // on high-crest HF bands (Giannoulis et al. 2012 Fig. 7).
            compressor.set_linear_peak_detector(true);
            self.compressor = Some(Box::new(compressor));
            self.configured = false;
        }
    }

    fn set_sample_rate_rt(&mut self, sr: u32) {
        if let Some(compressor) = self.compressor.as_mut()
            && self.cached_sr != sr
        {
            self.cached_sr = sr;
            compressor.set_sample_rate_rt(sr);
            self.configured = false;
        }
    }

    /// Push the palette into the device when any value changed. The rack runs
    /// per sample, so this only does work on a control-tick change.
    fn configure(&mut self, values: &[f64; MAX_FX_VALUE_SLOTS]) {
        let Some(compressor) = self.compressor.as_mut() else {
            return;
        };
        if self.configured && self.cached == *values {
            return;
        }
        self.cached = *values;
        self.configured = true;
        let extended = gain_range_mode(SynthFxType::Multiband, values) == GainRangeMode::Extended;
        let threshold_slot = fx_param_slot(SynthFxType::Multiband, "global_threshold")
            .expect("multiband defines a global threshold");
        // Scale downward knees across the full fader range. Scale upward knees
        // downward alongside them only above midpoint (threshold_scale > 1.0);
        // below midpoint, keep upward knees at their authored thresholds so
        // backing off global threshold toward zero never lifts upward expansion
        // above 0 dBFS.
        let threshold_scale =
            (values[threshold_slot].clamp(0.0, 1.0) / MULTIBAND_THRESHOLD_MIDPOINT).powi(2);
        let threshold_ceiling = oc_dsp::multiband::MAX_THRESHOLD_DB;
        let scale_down_knee = |knee: f64| {
            if threshold_scale == 1.0 {
                knee
            } else {
                threshold_ceiling - (threshold_ceiling - knee) * threshold_scale
            }
        };
        let scale_up_knee = |knee: f64| {
            if threshold_scale > 1.0 {
                threshold_ceiling - (threshold_ceiling - knee) * threshold_scale
            } else {
                knee
            }
        };
        for (slot, (name, _)) in SynthFxType::Multiband.default_params().iter().enumerate() {
            match *name {
                "level_out"
                | "global_threshold"
                | "extended_gain_range"
                | "band1_threshold"
                | "band1_threshold_below"
                | "band2_threshold"
                | "band2_threshold_below"
                | "band3_threshold"
                | "band3_threshold_below" => {}
                "makeup" => {
                    let limit = if extended {
                        36.0
                    } else {
                        MAX_FX_STATIC_GAIN_DB
                    };
                    let floor = if extended {
                        -24.0
                    } else {
                        -MAX_FX_STATIC_GAIN_DB
                    };
                    compressor.set_wet_makeup_db(values[slot].clamp(floor, limit));
                }
                "band1_ratio" | "band2_ratio" | "band3_ratio" | "band1_ratio_below"
                | "band2_ratio_below" | "band3_ratio_below" | "band1_makeup" | "band2_makeup"
                | "band3_makeup"
                    if extended => {}
                _ => compressor.set_param(name, clamp_static_gain(name, values[slot])),
            }
        }
        // Apply per-band thresholds (and imported extended ratios/makeups) after
        // general params so global scaling and extended bounds win.
        const BAND_SLOTS: [(usize, usize, usize, usize, usize); 3] = [
            (10, 11, 13, 14, 18),
            (20, 21, 23, 24, 28),
            (30, 31, 33, 34, 38),
        ];
        const BAND_THRESHOLD_NAMES: [(&str, &str); 3] = [
            ("band1_threshold", "band1_threshold_below"),
            ("band2_threshold", "band2_threshold_below"),
            ("band3_threshold", "band3_threshold_below"),
        ];
        for (band, (down_slot, up_slot, ratio_slot, ratio_below_slot, makeup_slot)) in
            BAND_SLOTS.into_iter().enumerate()
        {
            let down = scale_down_knee(values[down_slot]);
            let up = scale_up_knee(values[up_slot]).min(down);
            if extended {
                compressor.set_synth_band_thresholds_db(band, down, up);
                compressor.set_synth_band_ratio(band, values[ratio_slot], values[ratio_below_slot]);
                compressor.set_synth_band_makeup_db(band, values[makeup_slot]);
            } else {
                let (down_name, up_name) = BAND_THRESHOLD_NAMES[band];
                let min_t = oc_dsp::multiband::MIN_THRESHOLD_DB;
                let down_c = down.clamp(min_t, threshold_ceiling);
                let up_c = up.clamp(min_t, down_c);
                compressor.set_param(down_name, down_c);
                compressor.set_param(up_name, up_c);
            }
        }
    }

    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        let rate = sr.max(8_000.0).round() as u32;
        if self.cached_sr != rate {
            self.set_sample_rate_rt(rate);
        }
        if !self.configured || self.cached != *values {
            self.configure(values);
        }
        let Some(compressor) = self.compressor.as_mut() else {
            return (left, right);
        };
        compressor.process_frame(left, right)
    }

    fn process_block(
        &mut self,
        block: &mut [[f64; 2]],
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) {
        let rate = sr.max(8_000.0).round() as u32;
        if self.cached_sr != rate {
            self.set_sample_rate_rt(rate);
        }
        if !self.configured || self.cached != *values {
            self.configure(values);
        }
        let Some(compressor) = self.compressor.as_mut() else {
            return;
        };
        compressor.process_block_f64(block);
    }
}

fn gain_range_mode(fx_type: SynthFxType, values: &[f64; MAX_FX_VALUE_SLOTS]) -> GainRangeMode {
    if fx_param_slot(fx_type, "extended_gain_range").is_some_and(|slot| values[slot] >= 0.5) {
        GainRangeMode::Extended
    } else {
        GainRangeMode::Standard
    }
}

/// Largest static gain a native rack compressor may add per gain control
/// (+12 dB). The ceiling bounds what each stage adds to a series of effects.
const MAX_FX_STATIC_GAIN_DB: f64 = 12.0;

/// Clamp the gain-bearing compressor parameters. `makeup` is a make-up gain and
/// `band*_gain` a static band trim; every other parameter keeps its own range.
fn clamp_static_gain(name: &str, value: f64) -> f64 {
    let gain_bearing = name == "makeup" || name.ends_with("_gain") || name.ends_with("_makeup");
    if gain_bearing {
        value.clamp(-MAX_FX_STATIC_GAIN_DB, MAX_FX_STATIC_GAIN_DB)
    } else {
        value
    }
}

// Imported FXEQ band slots. Types are 0 = shelf, 1 = bell, 2 = cut and -1 means
// the patch carries no type data, which keeps the pre-import shelves.
const EQ_LOW_FREQ: usize = 0;
const EQ_HIGH_FREQ: usize = 1;
const EQ_LOW_GAIN: usize = 2;
const EQ_MID_GAIN: usize = 3;
const EQ_HIGH_GAIN: usize = 4;
const EQ_TYPE1: usize = 5;
const EQ_TYPE2: usize = 6;
const EQ_RESO1: usize = 7;
const EQ_RESO2: usize = 8;

/// Band shapes are selected by a numeric shelf, bell or cut value.
const EQ_TYPE_SHELF: i32 = 0;
const EQ_TYPE_BELL: i32 = 1;
const EQ_TYPE_CUT: i32 = 2;

/// RBJ shelf/bell amplitude term `A = 10^(dB/40)`: the section peak gain is
/// then the requested dB instead of its square.
fn eq_amplitude(gain_db: f64) -> f64 {
    10f64.powf(gain_db.clamp(-24.0, 24.0) / 40.0)
}

fn normalized_biquad(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> BiquadCoefficients {
    if !a0.is_finite() || a0.abs() < 1e-12 {
        return BiquadCoefficients::default();
    }
    BiquadCoefficients::from_raw(b0, b1, b2, a0, a1, a2)
}

/// RBJ peaking EQ. `q` is the imported resonance mapping.
fn peaking(freq: f64, gain_db: f64, q: f64, sr: f64) -> BiquadCoefficients {
    let (sin, cos) = eq_angle(freq, sr);
    let a = eq_amplitude(gain_db);
    let alpha = sin / (2.0 * q.max(1e-3));
    normalized_biquad(
        1.0 + alpha * a,
        -2.0 * cos,
        1.0 - alpha * a,
        1.0 + alpha / a,
        -2.0 * cos,
        1.0 - alpha / a,
    )
}

fn high_pass(freq: f64, q: f64, sr: f64) -> BiquadCoefficients {
    let (sin, cos) = eq_angle(freq, sr);
    let alpha = sin / (2.0 * q.max(1e-3));
    normalized_biquad(
        (1.0 + cos) * 0.5,
        -(1.0 + cos),
        (1.0 + cos) * 0.5,
        1.0 + alpha,
        -2.0 * cos,
        1.0 - alpha,
    )
}

fn low_pass(freq: f64, q: f64, sr: f64) -> BiquadCoefficients {
    let (sin, cos) = eq_angle(freq, sr);
    let alpha = sin / (2.0 * q.max(1e-3));
    normalized_biquad(
        (1.0 - cos) * 0.5,
        1.0 - cos,
        (1.0 - cos) * 0.5,
        1.0 + alpha,
        -2.0 * cos,
        1.0 - alpha,
    )
}

fn low_shelf(freq: f64, gain_db: f64, slope: f64, sr: f64) -> BiquadCoefficients {
    let (sin, cos) = eq_angle(freq, sr);
    let a = eq_amplitude(gain_db);
    let alpha = eq_shelf_alpha(a, sin, slope);
    let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
    normalized_biquad(
        a * ((a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha),
        2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
        a * ((a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha),
        (a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha,
        -2.0 * ((a - 1.0) + (a + 1.0) * cos),
        (a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha,
    )
}

fn high_shelf(freq: f64, gain_db: f64, slope: f64, sr: f64) -> BiquadCoefficients {
    let (sin, cos) = eq_angle(freq, sr);
    let a = eq_amplitude(gain_db);
    let alpha = eq_shelf_alpha(a, sin, slope);
    let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
    normalized_biquad(
        a * ((a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha),
        -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
        a * ((a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha),
        (a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha,
        2.0 * ((a - 1.0) - (a + 1.0) * cos),
        (a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha,
    )
}

fn eq_angle(freq: f64, sr: f64) -> (f64, f64) {
    let w0 = TAU * freq.clamp(10.0, sr * 0.45) / sr;
    (w0.sin(), w0.cos())
}

/// RBJ shelf alpha for the band's slope.
fn eq_shelf_alpha(a: f64, sin: f64, slope: f64) -> f64 {
    let argument = (a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0;
    sin * 0.5 * argument.max(0.01).sqrt()
}

/// Map the resonance control (0..100) to bell or cut Q.
fn eq_q(reso: f64) -> f64 {
    let x = (reso / 100.0).clamp(0.0, 1.0);
    0.1 + 18.75 * x * x * x * x
}

/// Map the resonance control (0..100) to shelf transition steepness.
fn eq_shelf_slope(reso: f64) -> f64 {
    let x = (reso / 100.0).clamp(0.0, 1.0);
    0.37 + 3.13 * x * x * x
}

#[derive(Debug, Clone, Copy, Default)]
struct EqChannelState {
    legacy_low: f64,
    legacy_high_lowpass: f64,
    band1: BiquadState,
    mid: BiquadState,
    band2: BiquadState,
}

#[derive(Debug, Clone, Copy)]
struct EqState {
    left: EqChannelState,
    right: EqChannelState,
    band1: BiquadCoefficients,
    mid_band: BiquadCoefficients,
    mid_active: bool,
    band2: BiquadCoefficients,
    legacy_low_coeff: f64,
    legacy_high_coeff: f64,
    legacy_low_gain: f64,
    legacy_mid_gain: f64,
    legacy_high_gain: f64,
    cached: [f64; MAX_FX_VALUE_SLOTS],
    cached_sr: f64,
    configured: bool,
}

impl Default for EqState {
    fn default() -> Self {
        Self {
            left: EqChannelState::default(),
            right: EqChannelState::default(),
            band1: BiquadCoefficients::default(),
            mid_band: BiquadCoefficients::default(),
            mid_active: false,
            band2: BiquadCoefficients::default(),
            legacy_low_coeff: 0.0,
            legacy_high_coeff: 0.0,
            legacy_low_gain: 1.0,
            legacy_mid_gain: 1.0,
            legacy_high_gain: 1.0,
            cached: [0.0; MAX_FX_VALUE_SLOTS],
            cached_sr: 0.0,
            configured: false,
        }
    }
}

impl EqState {
    fn band_coefficients(
        band: usize,
        freq: f64,
        gain_db: f64,
        kind: f64,
        reso: f64,
        sr: f64,
    ) -> BiquadCoefficients {
        match kind.round() as i32 {
            EQ_TYPE_SHELF if band == 0 => low_shelf(freq, gain_db, eq_shelf_slope(reso), sr),
            EQ_TYPE_SHELF => high_shelf(freq, gain_db, eq_shelf_slope(reso), sr),
            EQ_TYPE_BELL => peaking(freq, gain_db, eq_q(reso), sr),
            EQ_TYPE_CUT if band == 0 => high_pass(freq, eq_q(reso), sr),
            EQ_TYPE_CUT => low_pass(freq, eq_q(reso), sr),
            _ => BiquadCoefficients::default(),
        }
    }

    fn update(&mut self, values: &[f64; MAX_FX_VALUE_SLOTS], sr: f64) {
        if self.configured && self.cached_sr == sr && self.cached == *values {
            return;
        }
        self.cached = *values;
        self.cached_sr = sr;
        self.configured = true;
        let low_freq = values[EQ_LOW_FREQ].clamp(20.0, 20_000.0);
        let high_freq = values[EQ_HIGH_FREQ].clamp(20.0, 20_000.0);
        self.legacy_low_coeff = 1.0 - (-TAU * low_freq / sr).exp();
        self.legacy_high_coeff = 1.0 - (-TAU * high_freq / sr).exp();
        self.legacy_low_gain = db_to_gain(values[EQ_LOW_GAIN]);
        self.legacy_mid_gain = db_to_gain(values[EQ_MID_GAIN]);
        self.legacy_high_gain = db_to_gain(values[EQ_HIGH_GAIN]);
        self.band1 = Self::band_coefficients(
            0,
            values[EQ_LOW_FREQ],
            values[EQ_LOW_GAIN],
            values[EQ_TYPE1],
            values[EQ_RESO1],
            sr,
        );
        self.band2 = Self::band_coefficients(
            1,
            values[EQ_HIGH_FREQ],
            values[EQ_HIGH_GAIN],
            values[EQ_TYPE2],
            values[EQ_RESO2],
            sr,
        );
        let kind1 = values[EQ_TYPE1].round() as i32;
        let kind2 = values[EQ_TYPE2].round() as i32;
        let mid_db = values[EQ_MID_GAIN];
        // In biquad mode, insert a geometric-center peaking bell only when mid
        // gain is nonzero so 2-band imported FXEQ presets stay bit-identical.
        self.mid_active = (kind1 >= 0 || kind2 >= 0) && mid_db.abs() > 1e-9;
        if self.mid_active {
            let f_lo = low_freq.min(high_freq).max(20.0);
            let f_hi = low_freq.max(high_freq).max(f_lo * 1.05);
            let f_mid = (f_lo * f_hi).sqrt().clamp(20.0, sr * 0.45);
            let bw_oct = (f_hi / f_lo).log2().max(0.25);
            let q = (1.0 / (2.0 * (0.5 * std::f64::consts::LN_2 * bw_oct).sinh())).clamp(0.4, 2.0);
            self.mid_band = peaking(f_mid, mid_db, q, sr);
        } else {
            self.mid_band = BiquadCoefficients::default();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn process_channel(
        state: &mut EqChannelState,
        band1: &BiquadCoefficients,
        mid_band: &BiquadCoefficients,
        mid_active: bool,
        band2: &BiquadCoefficients,
        legacy_low_coeff: f64,
        legacy_high_coeff: f64,
        legacy_low_gain: f64,
        legacy_mid_gain: f64,
        legacy_high_gain: f64,
        input: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
    ) -> f64 {
        let kind1 = values[EQ_TYPE1].round() as i32;
        let kind2 = values[EQ_TYPE2].round() as i32;
        if kind1 < 0 && kind2 < 0 {
            state.legacy_low =
                flush_denormal(state.legacy_low + legacy_low_coeff * (input - state.legacy_low));
            state.legacy_high_lowpass = flush_denormal(
                state.legacy_high_lowpass + legacy_high_coeff * (input - state.legacy_high_lowpass),
            );
            let low = state.legacy_low;
            let high = input - state.legacy_high_lowpass;
            let mid = input - low - high;
            return low * legacy_low_gain + mid * legacy_mid_gain + high * legacy_high_gain;
        }
        let mut signal = input;
        if (EQ_TYPE_SHELF..=EQ_TYPE_CUT).contains(&kind1) {
            signal = state.band1.process(band1, signal);
            state.band1.flush_denormals();
        } else {
            state.legacy_low =
                flush_denormal(state.legacy_low + legacy_low_coeff * (signal - state.legacy_low));
            signal += (legacy_low_gain - 1.0) * state.legacy_low;
        }
        if mid_active {
            signal = state.mid.process(mid_band, signal);
            state.mid.flush_denormals();
        }
        if (EQ_TYPE_SHELF..=EQ_TYPE_CUT).contains(&kind2) {
            signal = state.band2.process(band2, signal);
            state.band2.flush_denormals();
        } else {
            state.legacy_high_lowpass = flush_denormal(
                state.legacy_high_lowpass
                    + legacy_high_coeff * (signal - state.legacy_high_lowpass),
            );
            let high = signal - state.legacy_high_lowpass;
            signal += (legacy_high_gain - 1.0) * high;
        }
        signal
    }

    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        self.update(values, sr);
        (
            Self::process_channel(
                &mut self.left,
                &self.band1,
                &self.mid_band,
                self.mid_active,
                &self.band2,
                self.legacy_low_coeff,
                self.legacy_high_coeff,
                self.legacy_low_gain,
                self.legacy_mid_gain,
                self.legacy_high_gain,
                left,
                values,
            ),
            Self::process_channel(
                &mut self.right,
                &self.band1,
                &self.mid_band,
                self.mid_active,
                &self.band2,
                self.legacy_low_coeff,
                self.legacy_high_coeff,
                self.legacy_low_gain,
                self.legacy_mid_gain,
                self.legacy_high_gain,
                right,
                values,
            ),
        )
    }
}

fn db_to_gain(db: f64) -> f64 {
    10f64.powf(db.clamp(-24.0, 24.0) / 20.0)
}

/// The FX wet control is an amplitude crossfade: both paths sum to unity,
/// so a module whose wet equals its dry stays level-neutral.
fn wet_dry_gains(mix: f64) -> (f64, f64) {
    let mix = mix.clamp(0.0, 1.0);
    (1.0 - mix, mix)
}

/// Settled staging for a decorrelated wet path: dry and wet powers add, so the
/// constant-power split `sqrt(1 - w)` / `sqrt(w)` keeps the module neutral.
#[cfg(test)]
fn wet_dry_power(mix: f64) -> (f64, f64) {
    let mix = mix.clamp(0.0, 1.0);
    ((1.0 - mix).sqrt(), mix.sqrt())
}

/// Time constant of the wet/dry power estimate, long enough that the ratio
/// follows the programme envelope rather than the waveform.
const POWER_SPLIT_SECONDS: f64 = 0.02;

/// Digital-silence power (below -200 dBFS) where the split re-arms.
const POWER_SILENCE: f64 = 1e-20;

/// Power split for a wet path that arrives later than the dry. The split is
/// primed by the wet's first arrival: until then the dry keeps its level, and
/// once the wet has carried programme the settled constant-power pair applies.
#[derive(Debug, Clone, Copy)]
struct PowerSplit {
    dry_power: f64,
    wet_power: f64,
    ratio: f64,
    rate: f64,
    coefficient: f64,
}

impl PowerSplit {
    fn reset(&mut self) {
        self.dry_power = 0.0;
        self.wet_power = 0.0;
        self.ratio = 0.0;
    }

    fn new(sr: f64) -> Self {
        let mut split = Self {
            dry_power: 0.0,
            wet_power: 0.0,
            ratio: 0.0,
            rate: 0.0,
            coefficient: 0.0,
        };
        split.prepare(sr);
        split
    }

    fn prepare(&mut self, sr: f64) {
        let rate = sr.max(8_000.0);
        if (self.rate - rate).abs() < 0.5 {
            return;
        }
        self.rate = rate;
        self.coefficient = 1.0 - (-1.0 / (POWER_SPLIT_SECONDS * rate)).exp();
    }

    /// Share of the dry that the wet compensates this frame: the primed wet
    /// power share, plus the share the control commits while the wet is still
    /// absent, so the dry vanishes at full wet and not before.
    fn share(&mut self, dry: [f64; 2], wet: [f64; 2], mix: f64) -> f64 {
        let mix = mix.clamp(0.0, 1.0);
        let dry_power = 0.5 * (dry[0] * dry[0] + dry[1] * dry[1]);
        let wet_power = 0.5 * (wet[0] * wet[0] + wet[1] * wet[1]);
        self.dry_power += self.coefficient * (dry_power - self.dry_power);
        self.wet_power += self.coefficient * (wet_power - self.wet_power);
        let measured = if self.dry_power > POWER_SILENCE {
            (self.wet_power / self.dry_power).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.ratio = self.ratio.max(measured);
        if self.dry_power < POWER_SILENCE && self.wet_power < POWER_SILENCE {
            self.ratio = 0.0;
        }
        (mix * (self.ratio + (1.0 - self.ratio) * mix * mix)).clamp(0.0, 1.0)
    }
}

fn mix_stereo(left: f64, right: f64, wet_left: f64, wet_right: f64, mix: f64) -> (f64, f64) {
    let (dry_gain, wet_gain) = wet_dry_gains(mix);
    (
        left * dry_gain + wet_left * wet_gain,
        right * dry_gain + wet_right * wet_gain,
    )
}

/// Native patches, live controls and the editor all store seconds.
fn delay_time_seconds(seconds: f64) -> f64 {
    seconds.clamp(MIN_DELAY_SECONDS, MAX_DELAY_SECONDS)
}

/// Time control in samples, leaving room for the fractional read kernel.
fn delay_time_samples(control: f64, sr: f64) -> f64 {
    let maximum = (DELAY_LINE_SAMPLES - DELAY_INTERP_TAPS) as f64;
    (delay_time_seconds(control) * sr).clamp(DELAY_INTERP_TAPS as f64, maximum)
}

/// Reported module latency in samples: zero, because the 8-tap sinc read
/// operates strictly inside the >= 1 ms delay line without buffering dry audio.
fn delay_latency_samples(_sr: f64) -> usize {
    0
}

/// ZDF one-pole low-pass coefficient `k = g / (1 + g)` with
/// `g = tan(pi * cutoff / sr)`.
fn damping_coefficient(cutoff: f64, sr: f64) -> f64 {
    let g = (PI * cutoff.clamp(20.0, sr * 0.49) / sr).tan();
    g / (1.0 + g)
}

/// Trapezoidal one-pole low-pass used in the delay feedback path.
#[derive(Debug, Clone, Copy, Default)]
struct ZdfDamping {
    state: f64,
}

impl ZdfDamping {
    fn process(&mut self, input: f64, coefficient: f64) -> f64 {
        let v = (input - self.state) * coefficient;
        let output = v + self.state;
        self.state = flush_denormal(output + v);
        output
    }
}

/// Transparent C1 soft guard above +/-2.0 (asymptotic ceiling +/-4.0) so linear
/// feedback loops remain exact while high or inverted feedback stays finite.
#[inline]
fn feedback_guard(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    let a = x.abs();
    if a <= 2.0 {
        x
    } else {
        x.signum() * (2.0 + 2.0 * ((a - 2.0) * 0.5).tanh())
    }
}

struct DelayState {
    left: Box<[f64]>,
    right: Box<[f64]>,
    write: usize,
    sample_rate: f64,
    cached_tone: f64,
    cached_bw: f64,
    cached_sr: f64,
    cached_damping_coeff: f64,
    bp_a1: f64,
    bp_a2: f64,
    bp_a3: f64,
    bp_k: f64,
    bp_ic1: [f64; 2],
    bp_ic2: [f64; 2],
    damping_left: ZdfDamping,
    damping_right: ZdfDamping,
    time_smooth: [ParamSmoother; 2],
    mix_smooth: LinearSmoother,
    taps: Option<&'static [[f64; SINC_INTERP_TAPS]; SINC_INTERP_PHASES]>,
    staging: PowerSplit,
}

impl DelayState {
    fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.write = 0;
        self.bp_ic1 = [0.0; 2];
        self.bp_ic2 = [0.0; 2];
        self.damping_left = ZdfDamping::default();
        self.damping_right = ZdfDamping::default();
        self.time_smooth = [ParamSmoother::default(); 2];
        self.mix_smooth.reset();
        self.staging.reset();
    }

    fn new() -> Self {
        Self {
            left: Vec::new().into_boxed_slice(),
            right: Vec::new().into_boxed_slice(),
            write: 0,
            sample_rate: 48_000.0,
            cached_tone: f64::NAN,
            cached_bw: f64::NAN,
            cached_sr: 0.0,
            cached_damping_coeff: 0.0,
            bp_a1: 1.0,
            bp_a2: 0.0,
            bp_a3: 0.0,
            bp_k: 1.0,
            bp_ic1: [0.0; 2],
            bp_ic2: [0.0; 2],
            damping_left: ZdfDamping::default(),
            damping_right: ZdfDamping::default(),
            time_smooth: [ParamSmoother::default(); 2],
            mix_smooth: LinearSmoother::default(),
            taps: None,
            staging: PowerSplit::new(48_000.0),
        }
    }

    /// Allocate the delay line on the load path.
    fn prepare(&mut self, sr: f64) {
        self.sample_rate = sr;
        self.staging.prepare(sr);
        if self.left.is_empty() {
            self.taps = Some(sinc_interp_table());
            self.left = vec![0.0; DELAY_LINE_SAMPLES].into_boxed_slice();
            self.right = vec![0.0; DELAY_LINE_SAMPLES].into_boxed_slice();
        }
    }

    fn set_sample_rate_rt(&mut self, sr: f64) {
        self.sample_rate = sr;
        self.staging.prepare(sr);
    }

    fn process(&mut self, left: f64, right: f64, module: &FxModule, sr: f64) -> (f64, f64) {
        if self.left.is_empty() {
            return (left, right);
        }
        if (self.sample_rate - sr).abs() > 0.5 {
            self.sample_rate = sr;
            self.staging.prepare(sr);
        }
        let len = self.left.len();
        let values = &module.values;
        let [target_left, target_right] = module.delay_samples(sr);
        let time_left = self.time_smooth[0].next(target_left, SMOOTH_DELAY_S, sr);
        let time_right = self.time_smooth[1].next(target_right, SMOOTH_DELAY_S, sr);
        let taps = self.taps.expect("prepared delay table");
        let delayed_left = sinc_read(&self.left, self.write as f64 - time_left, taps);
        let delayed_right = sinc_read(&self.right, self.write as f64 - time_right, taps);

        let tone = values[2].clamp(0.0, 1.0);
        let bw = values[DELAY_BW_SLOT].clamp(0.0, 8.0);
        if self.cached_tone != tone || self.cached_bw != bw || self.cached_sr != sr {
            self.cached_tone = tone;
            self.cached_bw = bw;
            self.cached_sr = sr;
            let cutoff = 250.0 * (18_000.0_f64 / 250.0).powf(tone);
            self.cached_damping_coeff = damping_coefficient(cutoff, sr);
            if bw > 0.0 {
                // Passive unity-peak TPT SVF bandpass (`|k * H_bp| <= 1`) keeps
                // feedback <= 1.0 strictly non-expanding at every frequency.
                let g = (PI * cutoff.min(sr * 0.45) / sr).tan();
                let k = (2.0 * (0.5 * LN_2 * bw).sinh()).clamp(0.05, 8.0);
                let a1 = 1.0 / (1.0 + g * (g + k));
                let a2 = g * a1;
                self.bp_a1 = a1;
                self.bp_a2 = a2;
                self.bp_a3 = g * a2;
                self.bp_k = k;
            }
        }
        let coefficient = self.cached_damping_coeff;
        let feedback = values[1].clamp(0.0, 1.0);
        let filter_fb = |ch: usize,
                         sample: f64,
                         damping: &mut ZdfDamping,
                         ic1: &mut [f64; 2],
                         ic2: &mut [f64; 2]| {
            if bw > 0.0 {
                let (_, bp, _) = FilterState::step_tpt(
                    &mut ic1[ch],
                    &mut ic2[ch],
                    sample,
                    self.bp_a1,
                    self.bp_a2,
                    self.bp_a3,
                    self.bp_k,
                );
                self.bp_k * bp
            } else {
                damping.process(sample, coefficient)
            }
        };
        let damped_right = filter_fb(
            1,
            delayed_right,
            &mut self.damping_right,
            &mut self.bp_ic1,
            &mut self.bp_ic2,
        );
        if module.delay_ping_pong() {
            self.left[self.write] = feedback_guard((left + right) * 0.5 + damped_right * feedback);
            self.right[self.write] = delayed_left;
        } else {
            let damped_left = filter_fb(
                0,
                delayed_left,
                &mut self.damping_left,
                &mut self.bp_ic1,
                &mut self.bp_ic2,
            );
            self.left[self.write] = feedback_guard(left + damped_left * feedback);
            self.right[self.write] = feedback_guard(right + damped_right * feedback);
        }
        self.write = (self.write + 1) % len;

        let mix = self
            .mix_smooth
            .next(values[3].clamp(0.0, 1.0), SMOOTH_GAIN_S, sr);
        if mix <= 0.0 {
            return (left, right);
        }
        let share = self
            .staging
            .share([left, right], [delayed_left, delayed_right], mix);
        let dry_gain = (1.0 - share).sqrt();
        let wet_gain = mix.sqrt();
        (
            left * dry_gain + delayed_left * wet_gain,
            right * dry_gain + delayed_right * wet_gain,
        )
    }
}

/// Four tanks of eight lines. The 32-line feedback matrix is
/// `(H8/√8) ⊗ (H4/2)`, a normalised Hadamard matrix over all lines.
const REVERB_TANKS: usize = 4;
const REVERB_LINES: usize = 8;
const REVERB_TOTAL_LINES: usize = REVERB_TANKS * REVERB_LINES;

/// Line lengths at 48 kHz, tank-major. Every value is prime, so no two loops
/// share a period.
const REVERB_LINE_SAMPLES_48K: [usize; REVERB_TOTAL_LINES] = [
    907, 1109, 1321, 1567, 1789, 2039, 2281, 2531, 967, 1171, 1423, 1613, 1871, 2089, 2341, 2593,
    1013, 1229, 1459, 1667, 1913, 2143, 2389, 2659, 1061, 1289, 1499, 1733, 1993, 2237, 2441, 2699,
];

/// Guard samples so a prime snapped near 96 kHz always fits its buffer.
const REVERB_LINE_GUARD: usize = 16;
/// Shelf corners for the frequency-dependent decay: low and high.
const REVERB_BAND_HZ: [f64; 2] = [250.0, 4_000.0];
/// Band RT60 ratios against the mid band; the controls trim them.
const REVERB_LOW_RATIO: f64 = 1.10;
const REVERB_HIGH_RATIO: f64 = 0.55;
/// Mid-band RT60 at size 0 and the octave span of the size control.
const REVERB_RT60_BASE: f64 = 0.585;
const REVERB_RT60_OCTAVES: f64 = 4.0;
/// Damping corner at full damping; zero is an exact bypass.
const REVERB_DAMP_HZ: f64 = 1_500.0;
const REVERB_PREDELAY_SECONDS: f64 = 0.2;
/// Wet tap gain; a steady noise at the default size reads -6 dB against dry.
const REVERB_WET_GAIN: f64 = 4.0;
/// Unit decay calibration: Jot's monotonic 1st-order bilinear shelves have no
/// mid-band overshoot, so the analytical RT60 law applies directly.
const REVERB_DECAY_CALIBRATION: f64 = 1.0;
/// Safety cap: every band gain stays below one at every setting.
const REVERB_MAX_GAIN: f64 = 0.999;

/// Orthogonal ±1 input and output taps over the 32 lines.
const REVERB_IN_L: [f64; REVERB_TOTAL_LINES] = [
    1.0, 1.0, 1.0, 1.0, -1.0, 1.0, 1.0, 1.0, 1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, 1.0, 1.0, -1.0,
    1.0, -1.0, -1.0, 1.0, -1.0, -1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0, 1.0, -1.0,
];
const REVERB_IN_R: [f64; REVERB_TOTAL_LINES] = [
    1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0, 1.0, -1.0,
    -1.0, 1.0, 1.0, 1.0, -1.0, 1.0, 1.0, 1.0, -1.0, 1.0, -1.0, -1.0, -1.0, 1.0, 1.0,
];
const REVERB_OUT_L: [f64; REVERB_TOTAL_LINES] = [
    1.0, 1.0, -1.0, -1.0, -1.0, 1.0, 1.0, 1.0, -1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, -1.0,
    1.0, -1.0, -1.0, 1.0, 1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0,
];
const REVERB_OUT_R: [f64; REVERB_TOTAL_LINES] = [
    -1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0, 1.0, 1.0, 1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0,
    1.0, 1.0, 1.0, -1.0, -1.0, -1.0, 1.0, 1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0, 1.0,
];

fn is_prime(value: usize) -> bool {
    if value < 2 {
        return false;
    }
    if value.is_multiple_of(2) {
        return value == 2;
    }
    let mut divisor = 3;
    while divisor * divisor <= value {
        if value.is_multiple_of(divisor) {
            return false;
        }
        divisor += 2;
    }
    true
}

fn nearest_prime(value: usize) -> usize {
    if value <= 2 {
        return 2;
    }
    let mut offset = 0;
    loop {
        if offset <= value && is_prime(value - offset) {
            return value - offset;
        }
        if is_prime(value + offset) {
            return value + offset;
        }
        offset += 1;
    }
}

fn reverb_line_capacity(line: usize) -> usize {
    REVERB_LINE_SAMPLES_48K[line] * (MAX_FX_SAMPLE_RATE as usize / 48_000) + REVERB_LINE_GUARD
}

/// Mid-band RT60 in seconds; size 0.6 is the 3.1 s hall setting.
fn reverb_rt60_mid(size: f64) -> f64 {
    REVERB_RT60_BASE * 2f64.powf(REVERB_RT60_OCTAVES * size.clamp(0.0, 1.0))
}

/// Amplitude lost per line loop so a band reaches -60 dB in `rt60` seconds.
fn reverb_band_gain(rt60: f64, line_delay: f64) -> f64 {
    let decay = (rt60 * REVERB_DECAY_CALIBRATION).max(1e-3);
    rt60_loop_gain(line_delay, decay).min(REVERB_MAX_GAIN)
}

fn reverb_feedback_scale(feedback: f64) -> f64 {
    2.0_f64.powf(2.0 * (feedback.clamp(0.0, 1.0) - 0.5))
}

fn reverb_tail_seconds(size: f64, predelay: f64, feedback: f64) -> f64 {
    reverb_rt60_mid(size) * reverb_feedback_scale(feedback) * REVERB_LOW_RATIO + predelay
}

/// Low-rate incommensurate tank modulation rates (Hz) across 8 lines (2 per
/// tank), keeping pitch deviation below 0.08 cents while dispersing metallic modes.
const REVERB_MOD_RATES_HZ: [f64; 8] = [0.17, 0.21, 0.23, 0.27, 0.29, 0.31, 0.35, 0.37];

struct ReverbState {
    lines: [Box<[f64]>; REVERB_TOTAL_LINES],
    positions: [usize; REVERB_TOTAL_LINES],
    damping: [f64; REVERB_TOTAL_LINES],
    lengths: [usize; REVERB_TOTAL_LINES],
    /// Jot (1991) 1st-order bilinear shelf states: strictly monotonic magnitude
    /// guarantees |g_mid * H_LS1 * H_HS1| <= max(g_low, g_mid, g_high) < 1.
    shelf_low: [f64; REVERB_TOTAL_LINES],
    shelf_high: [f64; REVERB_TOTAL_LINES],
    low_k: f64,
    low_inv: f64,
    low_a1: f64,
    high_k: f64,
    high_inv: f64,
    high_a1: f64,
    low_b0: [f64; REVERB_TOTAL_LINES],
    low_b1: [f64; REVERB_TOTAL_LINES],
    high_b0: [f64; REVERB_TOTAL_LINES],
    high_b1: [f64; REVERB_TOTAL_LINES],
    damp_base_pole: f64,
    mod_phases: [f64; 8],
    cached_size: f64,
    cached_low: f64,
    cached_high: f64,
    cached_low_freq: f64,
    cached_high_freq: f64,
    cached_feedback: f64,
    cached_mode: i32,
    vintage_lp: [f64; 2],
    vintage_dc: [DcBlocker; 2],
    vintage_dc_pole: f64,
    line_gain_low: [f64; REVERB_TOTAL_LINES],
    line_gain_mid: [f64; REVERB_TOTAL_LINES],
    line_gain_high: [f64; REVERB_TOTAL_LINES],
    predelay_left: Box<[f64]>,
    predelay_right: Box<[f64]>,
    predelay_write: usize,
    predelay_smooth: ParamSmoother,
    mix_smooth: LinearSmoother,
    sample_rate: f64,
    staging: PowerSplit,
}

impl ReverbState {
    fn reset(&mut self) {
        for line in &mut self.lines {
            line.fill(0.0);
        }
        self.positions.fill(0);
        self.damping.fill(0.0);
        self.shelf_low.fill(0.0);
        self.shelf_high.fill(0.0);
        self.mod_phases.fill(0.0);
        self.vintage_lp = [0.0; 2];
        self.vintage_dc = [DcBlocker::default(); 2];
        self.predelay_left.fill(0.0);
        self.predelay_right.fill(0.0);
        self.predelay_write = 0;
        self.predelay_smooth.reset();
        self.mix_smooth.reset();
        self.staging.reset();
    }

    fn new() -> Self {
        let mut state = Self {
            lines: std::array::from_fn(|line| {
                vec![0.0; reverb_line_capacity(line)].into_boxed_slice()
            }),
            positions: [0; REVERB_TOTAL_LINES],
            damping: [0.0; REVERB_TOTAL_LINES],
            lengths: REVERB_LINE_SAMPLES_48K,
            shelf_low: [0.0; REVERB_TOTAL_LINES],
            shelf_high: [0.0; REVERB_TOTAL_LINES],
            low_k: 0.0,
            low_inv: 1.0,
            low_a1: 0.0,
            high_k: 0.0,
            high_inv: 1.0,
            high_a1: 0.0,
            low_b0: [1.0; REVERB_TOTAL_LINES],
            low_b1: [0.0; REVERB_TOTAL_LINES],
            high_b0: [1.0; REVERB_TOTAL_LINES],
            high_b1: [0.0; REVERB_TOTAL_LINES],
            damp_base_pole: 0.0,
            mod_phases: [0.0; 8],
            cached_size: f64::NAN,
            cached_low: f64::NAN,
            cached_high: f64::NAN,
            cached_low_freq: f64::NAN,
            cached_high_freq: f64::NAN,
            cached_feedback: f64::NAN,
            cached_mode: 0,
            vintage_lp: [0.0; 2],
            vintage_dc: [DcBlocker::default(); 2],
            vintage_dc_pole: 0.0,
            line_gain_low: [0.0; REVERB_TOTAL_LINES],
            line_gain_mid: [0.0; REVERB_TOTAL_LINES],
            line_gain_high: [0.0; REVERB_TOTAL_LINES],
            predelay_left: vec![0.0; MAX_PREDELAY_SAMPLES].into_boxed_slice(),
            predelay_right: vec![0.0; MAX_PREDELAY_SAMPLES].into_boxed_slice(),
            predelay_write: 0,
            predelay_smooth: ParamSmoother::default(),
            mix_smooth: LinearSmoother::default(),
            sample_rate: 48_000.0,
            staging: PowerSplit::new(48_000.0),
        };
        state.prepare(48_000.0);
        state
    }

    fn update_line_lengths(&mut self, sr: f64, mode: i32) {
        let mode_scale = if mode == 1 { 0.65 } else { 1.0 };
        let scale = (sr / 48_000.0) * mode_scale;
        for (line, &samples) in REVERB_LINE_SAMPLES_48K.iter().enumerate() {
            let target = (samples as f64 * scale).round() as usize;
            let length = nearest_prime(target.max(16)).min(self.lines[line].len());
            if self.lengths[line] != length {
                self.lengths[line] = length;
                self.lines[line].fill(0.0);
                self.positions[line] = 0;
            }
        }
    }

    /// Snap every line to a prime length for the current rate and update cached
    /// bilinear shelf and damping constants without heap allocations.
    fn prepare(&mut self, sr: f64) {
        let sr = sr.max(8_000.0);
        self.update_line_lengths(sr, self.cached_mode);
        if (self.sample_rate - sr).abs() > 0.5 {
            self.shelf_low = [0.0; REVERB_TOTAL_LINES];
            self.shelf_high = [0.0; REVERB_TOTAL_LINES];
            self.damping = [0.0; REVERB_TOTAL_LINES];
            self.vintage_lp = [0.0; 2];
            self.vintage_dc = [DcBlocker::default(); 2];
        }
        self.low_k = (PI * REVERB_BAND_HZ[0].min(sr * 0.45) / sr).tan();
        self.low_inv = 1.0 / (1.0 + self.low_k);
        self.low_a1 = (self.low_k - 1.0) * self.low_inv;
        self.high_k = (PI * REVERB_BAND_HZ[1].min(sr * 0.45) / sr).tan();
        self.high_inv = 1.0 / (1.0 + self.high_k);
        self.high_a1 = (self.high_k - 1.0) * self.high_inv;
        self.cached_low_freq = REVERB_BAND_HZ[0];
        self.cached_high_freq = REVERB_BAND_HZ[1];
        self.damp_base_pole = (-TAU * REVERB_DAMP_HZ / sr).exp();
        self.vintage_dc_pole = (-TAU * 40.0 / sr).exp();
        self.cached_size = f64::NAN;
        self.sample_rate = sr;
        self.staging.prepare(sr);
    }

    #[cfg(test)]
    fn allocated_bytes(&self) -> usize {
        let samples: usize = self.lines.iter().map(|line| line.len()).sum::<usize>()
            + self.predelay_left.len()
            + self.predelay_right.len();
        samples * std::mem::size_of::<f64>()
    }

    fn process(&mut self, left: f64, right: f64, module: &FxModule, sr: f64) -> (f64, f64) {
        let values = &module.values;
        let size = values[0].clamp(0.0, 1.0);
        let damp = values[1].clamp(0.0, 1.0);
        let predelay = module.reverb_predelay_seconds();
        let width = values[3].clamp(0.0, 1.0);
        let mix = self
            .mix_smooth
            .next(values[4].clamp(0.0, 1.0), SMOOTH_GAIN_S, sr);
        let mode = (values[REVERB_MODE_SLOT].round() as i32).clamp(0, 2);
        let feedback = values[REVERB_FEEDBACK_SLOT].clamp(0.0, 1.0);
        let low_freq = values[REVERB_LOW_FREQ_SLOT].clamp(20.0, 2_000.0);
        let high_freq = values[REVERB_HIGH_FREQ_SLOT].clamp(1_000.0, 20_000.0);
        let vintage = values[REVERB_VINTAGE_SLOT].clamp(0.0, 1.0);
        let eff_vintage = if mode == 2 { vintage.max(0.5) } else { vintage };
        let high_boost = if mode == 1 { 1.2 } else { 1.0 };
        let low_ratio = REVERB_LOW_RATIO - 0.40 + 0.80 * values[5].clamp(0.0, 1.0);
        let high_ratio = (REVERB_HIGH_RATIO - 0.35 + 0.70 * values[6].clamp(0.0, 1.0)) * high_boost;

        if self.cached_mode != mode {
            self.cached_mode = mode;
            self.update_line_lengths(sr, mode);
            self.cached_size = f64::NAN;
        }
        if self.cached_low_freq != low_freq {
            self.cached_low_freq = low_freq;
            self.low_k = (PI * low_freq.min(sr * 0.45) / sr).tan();
            self.low_inv = 1.0 / (1.0 + self.low_k);
            self.low_a1 = (self.low_k - 1.0) * self.low_inv;
            self.cached_size = f64::NAN;
        }
        if self.cached_high_freq != high_freq {
            self.cached_high_freq = high_freq;
            self.high_k = (PI * high_freq.min(sr * 0.45) / sr).tan();
            self.high_inv = 1.0 / (1.0 + self.high_k);
            self.high_a1 = (self.high_k - 1.0) * self.high_inv;
            self.cached_size = f64::NAN;
        }
        if self.cached_size != size
            || self.cached_low != low_ratio
            || self.cached_high != high_ratio
            || self.cached_feedback != feedback
        {
            let mid_rt60 = reverb_rt60_mid(size) * reverb_feedback_scale(feedback);
            for line in 0..REVERB_TOTAL_LINES {
                let delay = self.lengths[line] as f64 / sr;
                self.line_gain_mid[line] = reverb_band_gain(mid_rt60, delay);
                self.line_gain_low[line] = reverb_band_gain(mid_rt60 * low_ratio, delay);
                self.line_gain_high[line] = reverb_band_gain(mid_rt60 * high_ratio, delay);
                let g_l = self.line_gain_low[line] / self.line_gain_mid[line];
                let g_h = self.line_gain_high[line] / self.line_gain_mid[line];
                // 1st-order bilinear low-shelf: DC gain g_l, Nyquist gain 1.0.
                self.low_b0[line] = (1.0 + self.low_k * g_l) * self.low_inv;
                self.low_b1[line] = (self.low_k * g_l - 1.0) * self.low_inv;
                // 1st-order bilinear high-shelf: DC gain 1.0, Nyquist gain g_h.
                self.high_b0[line] = (g_h + self.high_k) * self.high_inv;
                self.high_b1[line] = (self.high_k - g_h) * self.high_inv;
            }
            self.cached_size = size;
            self.cached_low = low_ratio;
            self.cached_high = high_ratio;
            self.cached_feedback = feedback;
        }
        let damp_pole = damp * self.damp_base_pole;
        let inject = 1.0 / (REVERB_TOTAL_LINES as f64).sqrt();

        let prelen = self.predelay_left.len();
        let target_pre = (predelay * sr).round().clamp(0.0, (prelen - 2) as f64);
        let smooth_pre = self.predelay_smooth.next(target_pre, SMOOTH_DELAY_S, sr);
        self.predelay_left[self.predelay_write] = left;
        self.predelay_right[self.predelay_write] = right;
        let whole = (smooth_pre.floor() as usize).min(prelen - 2);
        let frac = smooth_pre - whole as f64;
        let r0 = (self.predelay_write + prelen - whole) % prelen;
        let (mut input_left, mut input_right) = if frac == 0.0 {
            (self.predelay_left[r0], self.predelay_right[r0])
        } else {
            let r1 = (self.predelay_write + prelen - (whole + 1)) % prelen;
            (
                self.predelay_left[r0] + frac * (self.predelay_left[r1] - self.predelay_left[r0]),
                self.predelay_right[r0]
                    + frac * (self.predelay_right[r1] - self.predelay_right[r0]),
            )
        };
        self.predelay_write = (self.predelay_write + 1) % prelen;
        if eff_vintage > 0.0 {
            // Vintage pre-tank bandwidth limiting (20 kHz -> 6 kHz LP + 40 Hz HP).
            let cutoff = (20_000.0 * (6_000.0 / 20_000.0_f64).powf(eff_vintage)).min(sr * 0.45);
            let lp_c = 1.0 - (-TAU * cutoff / sr).exp();
            self.vintage_lp[0] =
                flush_denormal(self.vintage_lp[0] + lp_c * (input_left - self.vintage_lp[0]));
            self.vintage_lp[1] =
                flush_denormal(self.vintage_lp[1] + lp_c * (input_right - self.vintage_lp[1]));
            input_left =
                self.vintage_dc[0].process_with_pole(self.vintage_lp[0], self.vintage_dc_pole);
            input_right =
                self.vintage_dc[1].process_with_pole(self.vintage_lp[1], self.vintage_dc_pole);
        }

        // Excursion stays strictly inside REVERB_LINE_GUARD (16 samples) so
        // Vintage modulation never grows the pinned tank buffer budget.
        let mod_depth = 1.5 + 4.5 * eff_vintage;
        let mut taps = [[0.0f64; REVERB_LINES]; REVERB_TANKS];
        let mut active = input_left != 0.0 || input_right != 0.0;
        for line in 0..REVERB_TOTAL_LINES {
            let pos = self.positions[line];
            let sample = if line % 4 == 0 {
                let slot = line / 4;
                let phase = self.mod_phases[slot];
                // Starts at 0.0 (exact prime delay on impulse onset) and sweeps
                // gently over [0, 2 * mod_depth] samples.
                let offset = mod_depth * (1.0 - fast_sin_turns(phase + 0.25));
                let len = self.lengths[line];
                let whole = (offset as usize).min(len - 2);
                let frac = offset - whole as f64;
                let mut i0 = pos + whole;
                if i0 >= len {
                    i0 -= len;
                }
                let i1 = if i0 + 1 == len { 0 } else { i0 + 1 };
                let a = self.lines[line][i0];
                a + frac * (self.lines[line][i1] - a)
            } else {
                self.lines[line][pos]
            };
            if sample != 0.0 {
                active = true;
            }
            taps[line / REVERB_LINES][line % REVERB_LINES] = sample;
        }
        // Only advance modulation phases while energy is present so an idle
        // reset tank remains identical to a freshly constructed instance.
        if active {
            let mod_rate_scale = 1.0 + 1.5 * eff_vintage;
            for (slot, &rate_hz) in REVERB_MOD_RATES_HZ.iter().enumerate() {
                self.mod_phases[slot] =
                    (self.mod_phases[slot] + rate_hz * mod_rate_scale / sr).fract();
            }
        }

        let mut wet_left = 0.0;
        let mut wet_right = 0.0;
        for line in 0..REVERB_TOTAL_LINES {
            let value = taps[line / REVERB_LINES][line % REVERB_LINES];
            wet_left += value * REVERB_OUT_L[line];
            wet_right += value * REVERB_OUT_R[line];
        }
        let wet_scale = REVERB_WET_GAIN * inject;
        wet_left *= wet_scale;
        wet_right *= wet_scale;

        for tank in taps.iter_mut() {
            hadamard_normalized_f64(tank);
        }
        let [row0, row1, row2, row3] = &mut taps;
        for (((r0, r1), r2), r3) in row0
            .iter_mut()
            .zip(row1.iter_mut())
            .zip(row2.iter_mut())
            .zip(row3.iter_mut())
        {
            let mut column = [*r0, *r1, *r2, *r3];
            hadamard_normalized_f64(&mut column);
            *r0 = column[0];
            *r1 = column[1];
            *r2 = column[2];
            *r3 = column[3];
        }

        let low_a1 = self.low_a1;
        let high_a1 = self.high_a1;
        for (tank, tap_row) in taps.iter_mut().enumerate() {
            for (offset, &value) in tap_row.iter().enumerate() {
                let line = tank * REVERB_LINES + offset;
                let y_low = self.low_b0[line] * value + self.shelf_low[line];
                self.shelf_low[line] = flush_denormal(self.low_b1[line] * value - low_a1 * y_low);
                let y_high = self.high_b0[line] * y_low + self.shelf_high[line];
                self.shelf_high[line] =
                    flush_denormal(self.high_b1[line] * y_low - high_a1 * y_high);
                let decayed = self.line_gain_mid[line] * y_high;
                let damped =
                    flush_denormal(decayed * (1.0 - damp_pole) + self.damping[line] * damp_pole);
                self.damping[line] = damped;
                let position = self.positions[line];
                let injected = input_left * REVERB_IN_L[line] + input_right * REVERB_IN_R[line];
                let written = damped + injected * inject;
                self.lines[line][position] = if eff_vintage > 0.0 {
                    feedback_guard(written)
                } else {
                    written
                };
                self.positions[line] = if position + 1 == self.lengths[line] {
                    0
                } else {
                    position + 1
                };
            }
        }

        let mid = (wet_left + wet_right) * 0.5;
        let side = (wet_left - wet_right) * 0.5 * width;
        let out_wet = [mid + side, mid - side];
        let share = self.staging.share([left, right], out_wet, mix);
        let dry_gain = (1.0 - share).sqrt();
        let wet_gain = mix.sqrt();
        (
            left * dry_gain + out_wet[0] * wet_gain,
            right * dry_gain + out_wet[1] * wet_gain,
        )
    }
}

/// Conv: uniform partitioned FFT convolution, hop 128, FFT 256.
/// Maximum IR is 0.4 s at 96 kHz (38 400 taps); the state is sized once.
const CONV_BLOCK: usize = 128;
const CONV_BINS: usize = CONV_BLOCK + 1;
const MAX_IR_SAMPLES: usize = 38_400;
const MAX_CONV_PARTITIONS: usize = MAX_IR_SAMPLES / CONV_BLOCK;
const CONV_LATENCY: usize = CONV_BLOCK;
const CONV_IR_PRESETS: usize = 4;

/// One synthetic room/plate. `rt60` is the -60 dB decay time; the IR is stored
/// up to `seconds = 2 * rt60`, so the truncated tail is below -120 dB.
struct ConvIrPreset {
    seconds: f64,
    rt60: f64,
    diffusion: f64,
    damping_hz: f64,
    early: usize,
    seed: u64,
}

const CONV_PRESETS: [ConvIrPreset; CONV_IR_PRESETS] = [
    ConvIrPreset {
        seconds: 0.24,
        rt60: 0.12,
        diffusion: 0.60,
        damping_hz: 7_000.0,
        early: 12,
        seed: 0x6a09_e667_f3bc_c908,
    },
    ConvIrPreset {
        seconds: 0.32,
        rt60: 0.16,
        diffusion: 0.64,
        damping_hz: 5_500.0,
        early: 14,
        seed: 0xbb67_ae85_84ca_a73b,
    },
    ConvIrPreset {
        seconds: 0.40,
        rt60: 0.20,
        diffusion: 0.66,
        damping_hz: 4_500.0,
        early: 16,
        seed: 0x3c6e_f372_fe94_f82b,
    },
    ConvIrPreset {
        seconds: 0.36,
        rt60: 0.18,
        diffusion: 0.72,
        damping_hz: 9_000.0,
        early: 10,
        seed: 0xa54f_f53a_5f1d_36f1,
    },
];

fn conv_preset_for_size(size: f64) -> usize {
    ((size.clamp(0.0, 1.0) * CONV_IR_PRESETS as f64).floor() as usize).min(CONV_IR_PRESETS - 1)
}

/// SplitMix64: fixed seeds make every generated IR reproducible.
struct IrRng(u64);

impl IrRng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^ (value >> 31)
    }

    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn bipolar(&mut self) -> f64 {
        self.unit() * 2.0 - 1.0
    }
}

/// One channel of a partitioned convolver: SoA frequency-domain delay line and
/// IR spectra for contiguous SIMD multiply-adds, plus overlap-add queues.
struct ConvolutionChannel {
    history_re: Box<[f64]>,
    history_im: Box<[f64]>,
    spectra_re: Box<[f64]>,
    spectra_im: Box<[f64]>,
    taps: Box<[f64]>,
    partitions: usize,
    ir_samples: usize,
    write_partition: usize,
    valid_partitions: usize,
    input_block: Box<[f64]>,
    fill: usize,
    output_block: Box<[f64]>,
    output_pos: usize,
    overlap: Box<[f64]>,
    spectrum: Box<[Complex]>,
    accum: Box<[Complex]>,
}

impl ConvolutionChannel {
    fn new() -> Self {
        Self {
            history_re: vec![0.0; MAX_CONV_PARTITIONS * CONV_BINS].into_boxed_slice(),
            history_im: vec![0.0; MAX_CONV_PARTITIONS * CONV_BINS].into_boxed_slice(),
            spectra_re: vec![0.0; MAX_CONV_PARTITIONS * CONV_BINS].into_boxed_slice(),
            spectra_im: vec![0.0; MAX_CONV_PARTITIONS * CONV_BINS].into_boxed_slice(),
            taps: vec![0.0; MAX_IR_SAMPLES].into_boxed_slice(),
            partitions: 1,
            ir_samples: CONV_BLOCK,
            write_partition: 0,
            valid_partitions: 0,
            input_block: vec![0.0; CONV_BLOCK].into_boxed_slice(),
            fill: 0,
            output_block: vec![0.0; CONV_BLOCK].into_boxed_slice(),
            output_pos: CONV_BLOCK,
            overlap: vec![0.0; CONV_BLOCK].into_boxed_slice(),
            spectrum: vec![Complex::default(); 2 * CONV_BLOCK].into_boxed_slice(),
            accum: vec![Complex::default(); 2 * CONV_BLOCK].into_boxed_slice(),
        }
    }

    /// Install the current time-domain IR and precompute its partition spectra.
    fn load(&mut self, fft: &Fft) {
        self.partitions = self.ir_samples.div_ceil(CONV_BLOCK).max(1);
        for partition in 0..self.partitions {
            let start = partition * CONV_BLOCK;
            for index in 0..2 * CONV_BLOCK {
                self.spectrum[index] = if index < CONV_BLOCK && start + index < self.ir_samples {
                    Complex::new(self.taps[start + index], 0.0)
                } else {
                    Complex::default()
                };
            }
            fft.forward(&mut self.spectrum);
            let base = partition * CONV_BINS;
            for bin in 0..CONV_BINS {
                self.spectra_re[base + bin] = self.spectrum[bin].re;
                self.spectra_im[base + bin] = self.spectrum[bin].im;
            }
        }
        self.valid_partitions = 0;
        self.overlap.fill(0.0);
        self.output_block.fill(0.0);
        self.input_block.fill(0.0);
        self.fill = 0;
        self.output_pos = CONV_BLOCK;
        self.write_partition = 0;
    }

    fn reset(&mut self) {
        self.valid_partitions = 0;
        self.spectrum.fill(Complex::default());
        self.accum.fill(Complex::default());
        self.input_block.fill(0.0);
        self.output_block.fill(0.0);
        self.overlap.fill(0.0);
        self.fill = 0;
        self.output_pos = CONV_BLOCK;
        self.write_partition = 0;
    }

    fn push(&mut self, fft: &Fft, input: f64) -> f64 {
        let output = if self.output_pos < CONV_BLOCK {
            self.output_block[self.output_pos]
        } else {
            0.0
        };
        if self.output_pos < CONV_BLOCK {
            self.output_pos += 1;
        }
        self.input_block[self.fill] = input;
        self.fill += 1;
        if self.fill == CONV_BLOCK {
            self.fill = 0;
            self.compute(fft);
        }
        output
    }

    fn compute(&mut self, fft: &Fft) {
        for (index, value) in self.spectrum.iter_mut().enumerate() {
            *value = if index < CONV_BLOCK {
                Complex::new(self.input_block[index], 0.0)
            } else {
                Complex::default()
            };
        }
        fft.forward(&mut self.spectrum);
        let base = self.write_partition * CONV_BINS;
        for bin in 0..CONV_BINS {
            self.history_re[base + bin] = self.spectrum[bin].re;
            self.history_im[base + bin] = self.spectrum[bin].im;
        }
        // The ring's true prefix after reset grows by one partition per
        // hop. Walk the two contiguous runs from newest to oldest, so the
        // inner products keep the original summation order without modulo.
        self.valid_partitions = (self.valid_partitions + 1).min(self.partitions);
        let active_len = self.partitions * CONV_BINS;
        let (newer_re, older_re) = self.history_re[..active_len].split_at(base + CONV_BINS);
        let (newer_im, older_im) = self.history_im[..active_len].split_at(base + CONV_BINS);
        let hist_re = newer_re
            .rchunks_exact(CONV_BINS)
            .chain(older_re.rchunks_exact(CONV_BINS));
        let hist_im = newer_im
            .rchunks_exact(CONV_BINS)
            .chain(older_im.rchunks_exact(CONV_BINS));
        let mut acc_re = [0.0f64; CONV_BINS];
        let mut acc_im = [0.0f64; CONV_BINS];
        for (((ir_re, ir_im), in_re), in_im) in self
            .spectra_re
            .chunks_exact(CONV_BINS)
            .zip(self.spectra_im.chunks_exact(CONV_BINS))
            .zip(hist_re)
            .zip(hist_im)
            .take(self.valid_partitions)
        {
            for bin in 0..CONV_BINS {
                let ar = ir_re[bin];
                let ai = ir_im[bin];
                let br = in_re[bin];
                let bi = in_im[bin];
                acc_re[bin] += ar * br - ai * bi;
                acc_im[bin] += ar * bi + ai * br;
            }
        }
        self.accum[0] = Complex::new(acc_re[0], 0.0);
        self.accum[CONV_BLOCK] = Complex::new(acc_re[CONV_BLOCK], 0.0);
        for bin in 1..CONV_BLOCK {
            let c = Complex::new(acc_re[bin], acc_im[bin]);
            self.accum[bin] = c;
            self.accum[2 * CONV_BLOCK - bin] = c.conj();
        }
        fft.inverse(&mut self.accum);
        for index in 0..CONV_BLOCK {
            self.output_block[index] = self.accum[index].re + self.overlap[index];
            self.overlap[index] = self.accum[CONV_BLOCK + index].re;
        }
        self.write_partition = (self.write_partition + 1) % self.partitions;
        self.output_pos = 0;
    }
}

fn conv_ir_frames(preset: usize, sr: f64) -> usize {
    ((CONV_PRESETS[preset].seconds * sr).round() as usize).clamp(CONV_BLOCK, MAX_IR_SAMPLES)
}

fn conv_predelay_frames(seconds: f64, sr: f64) -> usize {
    ((seconds.clamp(0.0, 0.2) * sr).round() as usize).min(MAX_PREDELAY_SAMPLES - 2)
}

fn conv_damping_coefficient(damping: f64, sr: f64) -> f64 {
    let cutoff = (20_000.0 * (2_000.0f64 / 20_000.0).powf(damping)).min(sr * 0.45);
    1.0 - (-TAU * cutoff / sr).exp()
}

// A centred tone control selects a first-order high-pass or low-pass. Use
// bilinear coefficients so the high-frequency endpoint tracks Nyquist.
fn conv_tone_coefficients(tone: f64, sr: f64) -> (BiquadCoefficients, f64) {
    let amount = tone.abs().min(1.0).powi(10);
    if amount == 0.0 {
        return (
            BiquadCoefficients::from_raw(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
            0.0,
        );
    }
    // As cutoff leaves the usable band, fade the limiting filter to unity.
    // This keeps near-centre settings continuous with a bounded settling time.
    let (warped, blend, high_pass) = if tone > 0.0 {
        let minimum = (PI * 20.0 / sr).tan();
        let maximum = (PI * 20_000.0_f64.min(0.42 * sr) / sr).tan();
        let target = maximum * amount;
        (target.max(minimum), (target / minimum).min(1.0), true)
    } else {
        let maximum = (PI * 0.45).tan();
        let target = (PI * 40.0 / sr).tan() / amount;
        (target.min(maximum), (maximum / target).min(1.0), false)
    };
    let a0 = 1.0 + warped;
    let a1 = warped - 1.0;
    let (b0, b1) = if high_pass {
        (1.0, -1.0)
    } else {
        (warped, warped)
    };
    (
        BiquadCoefficients::from_raw(
            a0 + blend * (b0 - a0),
            a1 + blend * (b1 - a1),
            0.0,
            a0,
            a1,
            0.0,
        ),
        (a1 / a0).abs(),
    )
}

fn interpolate_impulse(source: &[f32], position: f64, step: f64) -> f64 {
    if step <= 1.0 {
        let first = position as usize;
        let fraction = position.fract();
        let current = f64::from(source.get(first).copied().unwrap_or(0.0));
        let next = f64::from(source.get(first + 1).copied().unwrap_or(0.0));
        return current + (next - current) * fraction;
    }

    // Low-pass before downsampling. A finite Lanczos window bounds the work
    // even for a large rate mismatch or a sharply shortened impulse.
    let radius = (8.0 * step).ceil().min(32.0);
    let first = ((position - radius).ceil() as usize).min(source.len());
    let end = ((position + radius).ceil() as usize).min(source.len());
    let sinc = |x: f64| if x == 0.0 { 1.0 } else { x.sin() / x };
    source[first..end]
        .iter()
        .enumerate()
        .map(|(offset, sample)| {
            let distance = (first + offset) as f64 - position;
            f64::from(*sample) * sinc(PI * distance / step) * sinc(PI * distance / radius) / step
        })
        .sum()
}

/// Shared read-only 256-point radix-2 FFT plan for all `ConvState` instances.
fn conv_fft_plan() -> &'static Fft {
    static PLAN: OnceLock<Fft> = OnceLock::new();
    PLAN.get_or_init(|| Fft::new(2 * CONV_BLOCK))
}

/// Conv: true-stereo partitioned convolution of generated or supplied IR channels.
struct ConvState {
    fft: &'static Fft,
    left: ConvolutionChannel,
    right: ConvolutionChannel,
    predelay_left: Box<[f64]>,
    predelay_right: Box<[f64]>,
    predelay_write: usize,
    dry_left: Box<[f64]>,
    dry_right: Box<[f64]>,
    dry_write: usize,
    damp_left: f64,
    damp_right: f64,
    cached_damping: f64,
    cached_damping_sr: f64,
    cached_damping_coeff: f64,
    tone_value: f64,
    tone_sr: f64,
    tone_coefficients: BiquadCoefficients,
    tone: [BiquadState; 2],
    mix_smooth: LinearSmoother,
    ir_rate: f64,
    ir_preset: usize,
    ir_decay: f64,
    impulse: Option<std::sync::Arc<ConvolutionImpulse>>,
    diffusion_lines: Box<[f64]>,
}

impl ConvState {
    /// Allocate the buffers. The IR bank is generated later, when the chain
    /// knows which slots carry a Conv module, so a rack without one pays
    /// nothing for it.
    fn new() -> Self {
        Self {
            fft: conv_fft_plan(),
            left: ConvolutionChannel::new(),
            right: ConvolutionChannel::new(),
            predelay_left: vec![0.0; MAX_PREDELAY_SAMPLES].into_boxed_slice(),
            predelay_right: vec![0.0; MAX_PREDELAY_SAMPLES].into_boxed_slice(),
            predelay_write: 0,
            dry_left: vec![0.0; CONV_LATENCY].into_boxed_slice(),
            dry_right: vec![0.0; CONV_LATENCY].into_boxed_slice(),
            dry_write: 0,
            damp_left: 0.0,
            damp_right: 0.0,
            cached_damping: f64::NAN,
            cached_damping_sr: 0.0,
            cached_damping_coeff: 0.0,
            tone_value: f64::NAN,
            tone_sr: 0.0,
            tone_coefficients: BiquadCoefficients::default(),
            tone: [BiquadState::default(); 2],
            mix_smooth: LinearSmoother::default(),
            ir_rate: 0.0,
            ir_preset: usize::MAX,
            ir_decay: 1.0,
            impulse: None,
            diffusion_lines: vec![0.0; 3 * 320].into_boxed_slice(),
        }
    }

    fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        self.predelay_left.fill(0.0);
        self.predelay_right.fill(0.0);
        self.predelay_write = 0;
        self.dry_left.fill(0.0);
        self.dry_right.fill(0.0);
        self.dry_write = 0;
        self.damp_left = 0.0;
        self.damp_right = 0.0;
        self.tone_value = f64::NAN;
        self.tone = [BiquadState::default(); 2];
        self.mix_smooth.reset();
        self.diffusion_lines.fill(0.0);
    }

    fn set_impulse(&mut self, impulse: Option<&std::sync::Arc<ConvolutionImpulse>>) {
        let changed = match (self.impulse.as_ref(), impulse) {
            (Some(current), Some(next)) => !std::sync::Arc::ptr_eq(current, next),
            (None, None) => false,
            _ => true,
        };
        if changed {
            self.impulse = impulse.cloned();
            self.ir_rate = 0.0;
        }
    }

    /// Regenerate taps within the prepared buffers when the effective IR changes.
    fn prepare(&mut self, sr: f64, preset: usize, decay: f64) {
        let decay = decay.clamp(0.0, 1.0);
        if (self.ir_rate - sr).abs() < 0.5
            && (self.ir_decay - decay).abs() < 1e-9
            && (self.impulse.is_some() || self.ir_preset == preset)
        {
            return;
        }
        self.ir_rate = sr;
        self.ir_preset = preset;
        self.ir_decay = decay;
        if let Some(impulse) = &self.impulse {
            let left = impulse.left.as_slice();
            let right = if impulse.right.is_empty() {
                left
            } else {
                impulse.right.as_slice()
            };
            let timing = impulse.timing();
            let frames = timing.frames_at(sr);
            let step = timing.effective_rate / sr;
            // Keep the response's calibration across rate changes. Energy
            // compensation keeps stretching from adding wet gain by itself.
            let gain = step * impulse.duration_scale.sqrt();
            for (channel, source) in [(&mut self.left, left), (&mut self.right, right)] {
                channel.ir_samples = frames;
                for (index, tap) in channel.taps[..frames].iter_mut().enumerate() {
                    *tap = interpolate_impulse(source, index as f64 * step, step) * gain;
                }
            }
        } else {
            let samples = conv_ir_frames(preset, sr);
            self.left.ir_samples = samples;
            self.right.ir_samples = samples;
            generate_ir(
                preset,
                sr,
                0,
                &mut self.left.taps,
                &mut self.diffusion_lines,
            );
            generate_ir(
                preset,
                sr,
                1,
                &mut self.right.taps,
                &mut self.diffusion_lines,
            );
        }
        // Apply exponential IR decay envelope and prune silent trailing
        // partitions when `decay < 1.0`. Default `decay == 1.0` leaves the IR untouched.
        if decay < 0.999_9 {
            let tau = 0.015 * (2.0 / 0.015_f64).powf(decay);
            let frames = self.left.ir_samples.max(self.right.ir_samples);
            let mut active_end = CONV_BLOCK.min(frames);
            for index in 0..frames {
                let env = (-(index as f64) / (sr * tau)).exp();
                let l = self.left.taps[index] * env;
                let r = self.right.taps[index] * env;
                self.left.taps[index] = l;
                self.right.taps[index] = r;
                if l.abs() > 1e-7 || r.abs() > 1e-7 {
                    active_end = index + 1;
                }
            }
            let fade = ((0.005 * sr).round() as usize).min(active_end / 2);
            if fade > 1 {
                for index in 0..fade {
                    let pos = active_end - fade + index;
                    let w = 0.5 + 0.5 * (PI * index as f64 / fade as f64).cos();
                    self.left.taps[pos] *= w;
                    self.right.taps[pos] *= w;
                }
            }
            self.left.ir_samples = active_end.max(1);
            self.right.ir_samples = active_end.max(1);
        }
        self.left.load(self.fft);
        self.right.load(self.fft);
        self.reset();
    }

    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        // Both paths carry the same one-block delay, so the crossfade aligns.
        let dry_left = self.dry_left[self.dry_write];
        let dry_right = self.dry_right[self.dry_write];
        self.dry_left[self.dry_write] = left;
        self.dry_right[self.dry_write] = right;
        self.dry_write = (self.dry_write + 1) % CONV_LATENCY;

        // IR generation runs only on the control plane (`prepare`); never build
        // an impulse response or run setup FFTs inside the real-time callback.
        if self.ir_rate == 0.0 {
            return (dry_left, dry_right);
        }

        let delay = conv_predelay_frames(values[2], sr);
        let len = self.predelay_left.len();
        let input_gain = values[6].clamp(0.0, 16.0);
        self.predelay_left[self.predelay_write] = left * input_gain;
        self.predelay_right[self.predelay_write] = right * input_gain;
        let read = (self.predelay_write + len - delay) % len;
        let pre_left = self.predelay_left[read];
        let pre_right = self.predelay_right[read];
        self.predelay_write = (self.predelay_write + 1) % len;

        let wet_left = self.left.push(self.fft, pre_left);
        let wet_right = self.right.push(self.fft, pre_right);
        let damping = values[1].clamp(0.0, 1.0);
        if damping > 0.0 {
            if self.cached_damping != damping || self.cached_damping_sr != sr {
                self.cached_damping = damping;
                self.cached_damping_sr = sr;
                self.cached_damping_coeff = conv_damping_coefficient(damping, sr);
            }
            let coefficient = self.cached_damping_coeff;
            self.damp_left =
                flush_denormal(self.damp_left + coefficient * (wet_left - self.damp_left));
            self.damp_right =
                flush_denormal(self.damp_right + coefficient * (wet_right - self.damp_right));
        } else {
            self.damp_left = wet_left;
            self.damp_right = wet_right;
        }
        let tone = values[7];
        if tone != self.tone_value || self.tone_sr != sr {
            self.tone_value = tone;
            self.tone_sr = sr;
            self.tone_coefficients = conv_tone_coefficients(tone, sr).0;
        }
        let wet_left = self.tone[0].process(&self.tone_coefficients, self.damp_left);
        let wet_right = self.tone[1].process(&self.tone_coefficients, self.damp_right);
        self.tone[0].flush_denormals();
        self.tone[1].flush_denormals();
        let width = values[3].clamp(0.0, 2.0);
        let mid = (wet_left + wet_right) * 0.5;
        let side = (wet_left - wet_right) * 0.5 * width;

        let mix = self
            .mix_smooth
            .next(values[4].clamp(0.0, 1.0), SMOOTH_GAIN_S, sr);
        mix_stereo(dry_left, dry_right, mid + side, mid - side, mix)
    }

    #[cfg(test)]
    fn taps(&self, channel: usize) -> &[f64] {
        let state = if channel == 0 {
            &self.left
        } else {
            &self.right
        };
        &state.taps[..state.ir_samples]
    }
}

/// Generate one deterministic IR channel. The law is documented in
/// `docs/fx-hyperd-conv.md`; all buffers are caller-owned.
fn generate_ir(preset: usize, sr: f64, channel: usize, taps: &mut [f64], lines: &mut [f64]) {
    let spec = &CONV_PRESETS[preset];
    let samples = ((spec.seconds * sr).round() as usize).clamp(CONV_BLOCK, MAX_IR_SAMPLES);
    taps.fill(0.0);
    lines.fill(0.0);
    let tau = spec.rt60 / 6.907_755_278_982_137;
    let mut rng = IrRng(spec.seed ^ (channel as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    for _ in 0..spec.early {
        let position = ((0.002 + rng.unit().powf(1.6) * spec.seconds * 0.35) * sr) as usize;
        let position = position.min(samples - 1);
        let decay = (-(position as f64) / (sr * tau)).exp();
        let sign = if rng.unit() < 0.5 { -1.0 } else { 1.0 };
        taps[position] += (0.35 + 0.5 * rng.unit()) * decay * sign;
    }
    let start = (0.002 * sr) as usize;
    let mut lowpass = 0.0;
    for (offset, tap) in taps[start..samples].iter_mut().enumerate() {
        let index = start + offset;
        let progress = offset as f64 / (samples - start).max(1) as f64;
        let cutoff = spec.damping_hz * 0.12f64.powf(progress);
        let coefficient = 1.0 - (-TAU * cutoff / sr).exp();
        lowpass += coefficient * (rng.bipolar() - lowpass);
        let decay = (-(index as f64) / (sr * tau)).exp();
        *tap += lowpass * decay * 0.6;
    }
    // Three Schroeder allpass stages turn the sparse onset into a diffuse field.
    for (stage, delay_ms) in [1.7, 2.3, 3.1].into_iter().enumerate() {
        let delay = ((delay_ms * 0.001 * sr) as usize).clamp(1, 320);
        let line = &mut lines[stage * 320..stage * 320 + delay];
        let mut write = 0;
        for sample in taps[..samples].iter_mut() {
            let delayed = line[write];
            let stored = *sample + spec.diffusion * delayed;
            line[write] = stored;
            *sample = -spec.diffusion * stored + delayed;
            write = (write + 1) % delay;
        }
    }
    taps[0] += 0.25;
    let fade = (0.01 * sr) as usize;
    if fade > 1 && fade < samples {
        for (index, sample) in taps[samples - fade..samples].iter_mut().enumerate() {
            let position = index as f64 / fade as f64;
            *sample *= 0.5 + 0.5 * (PI * position).cos();
        }
    }
    let energy = taps[..samples]
        .iter()
        .map(|sample| sample * sample)
        .sum::<f64>()
        .sqrt();
    if energy > 0.0 {
        let scale = 1.0 / energy;
        for sample in &mut taps[..samples] {
            *sample *= scale;
        }
    }
}

const CHORUS_MAX_FEEDBACK: f64 = 0.9;
const CHORUS_FEEDBACK_KNEE: f64 = 0.3;
const CHORUS_FEEDBACK_SPAN: f64 = CHORUS_MAX_FEEDBACK - CHORUS_FEEDBACK_KNEE;
const CHORUS_FEEDBACK_CURVATURE: f64 = CHORUS_MAX_FEEDBACK
    * (1.0 - std::f64::consts::FRAC_1_SQRT_2)
    / (CHORUS_FEEDBACK_SPAN * CHORUS_FEEDBACK_SPAN);

struct ChorusState {
    left: Box<[f64]>,
    right: Box<[f64]>,
    write: usize,
    phase: f64,
    lpf_left: ZdfDamping,
    lpf_right: ZdfDamping,
    mix_smooth: LinearSmoother,
    cached_lpf: f64,
    cached_sr: f64,
    cached_lpf_coeff: f64,
}

impl ChorusState {
    fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.write = 0;
        self.phase = 0.0;
        self.lpf_left = ZdfDamping::default();
        self.lpf_right = ZdfDamping::default();
        self.mix_smooth.reset();
    }

    fn new() -> Self {
        Self {
            left: vec![0.0; MAX_CHORUS_SAMPLES].into_boxed_slice(),
            right: vec![0.0; MAX_CHORUS_SAMPLES].into_boxed_slice(),
            write: 0,
            phase: 0.0,
            lpf_left: ZdfDamping::default(),
            lpf_right: ZdfDamping::default(),
            mix_smooth: LinearSmoother::default(),
            cached_lpf: f64::NAN,
            cached_sr: 0.0,
            cached_lpf_coeff: 0.0,
        }
    }

    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        let rate = values[0].clamp(0.01, 10.0);
        let depth = values[1].clamp(0.0, 1.0);
        let feedback = values[2].clamp(0.0, CHORUS_MAX_FEEDBACK);
        // Coherent taps add up to sqrt(2) after wet staging. Ease down the
        // high feedback settings to a maximum loop gain of 0.9 without
        // changing the wet signal or the low feedback settings.
        let excess = (feedback - CHORUS_FEEDBACK_KNEE).max(0.0);
        let feedback = feedback - CHORUS_FEEDBACK_CURVATURE * excess * excess;
        let mix = self
            .mix_smooth
            .next(values[3].clamp(0.0, 1.0), SMOOTH_GAIN_S, sr);
        let base = values[5].clamp(0.5, 40.0) * 0.001;
        let base2 = values[6].clamp(0.5, 40.0) * 0.001;
        let lpf = values[CHORUS_LPF_SLOT].clamp(20.0, 20_000.0);
        self.phase = (self.phase + rate / sr).fract();
        let swing = (0.001 + depth * 0.012) * sr;
        let lfo = fast_sin_turns(self.phase);
        let lfo_right = fast_sin_turns(self.phase + 0.25);
        let max_delay = (self.left.len() - 3) as f64;
        let left_a = (base * sr + swing * (0.5 + 0.5 * lfo)).clamp(2.0, max_delay);
        let left_b = (base2 * sr + swing * (0.5 - 0.5 * lfo)).clamp(2.0, max_delay);
        let right_a = (base * sr + swing * (0.5 + 0.5 * lfo_right)).clamp(2.0, max_delay);
        let right_b = (base2 * sr + swing * (0.5 - 0.5 * lfo_right)).clamp(2.0, max_delay);
        let mut delayed_left = (hermite_read(&self.left, self.write, left_a)
            + hermite_read(&self.left, self.write, left_b))
            * std::f64::consts::FRAC_1_SQRT_2;
        let mut delayed_right = (hermite_read(&self.right, self.write, right_a)
            + hermite_read(&self.right, self.write, right_b))
            * std::f64::consts::FRAC_1_SQRT_2;
        if lpf < 19_999.0 {
            if self.cached_lpf != lpf || self.cached_sr != sr {
                self.cached_lpf = lpf;
                self.cached_sr = sr;
                self.cached_lpf_coeff = damping_coefficient(lpf, sr);
            }
            delayed_left = self.lpf_left.process(delayed_left, self.cached_lpf_coeff);
            delayed_right = self.lpf_right.process(delayed_right, self.cached_lpf_coeff);
        }
        self.left[self.write] = feedback_guard(left + delayed_left * feedback);
        self.right[self.write] = feedback_guard(right + delayed_right * feedback);
        self.write = (self.write + 1) % self.left.len();
        // Smooth quarter-sine equal-power crossfade (`cos^2 + sin^2 == 1`) avoids
        // any level jump at mix = 0 -> >0 while keeping uncorrelated wet neutral.
        if mix <= 0.0 {
            return (left, right);
        }
        let angle = std::f64::consts::FRAC_PI_2 * mix;
        let dry_gain = angle.cos();
        let wet_gain = angle.sin();
        (
            left * dry_gain + delayed_left * wet_gain,
            right * dry_gain + delayed_right * wet_gain,
        )
    }
}

/// HyperD: two decorrelated modulated allpass diffusers (1..=7 stages via
/// `unison`, default 4) plus a 4-tap Walsh pure-side dimension expander.
/// The mono sum stays the mid signal, so both side paths vanish on a mono sum.
const HYPERD_STAGES: usize = 7;
/// 10.7 ms at 96 kHz; the longest tap is 4.8 ms * 2.0 spread + modulation.
const HYPERD_BUFFER: usize = 1_024;
/// 42.6 ms at 96 kHz for the 4-tap golden-ratio dimension expander.
const HYPERD_DIM_BUFFER: usize = 4_096;
const HYPERD_BASE_MS: [[f64; HYPERD_STAGES]; 2] = [
    [0.9, 1.5, 2.2, 3.1, 3.7, 4.1, 4.6],
    [1.1, 1.8, 2.6, 3.5, 3.9, 4.4, 4.8],
];
const HYPERD_MOD_SCALE: [f64; HYPERD_STAGES] = [1.0, 0.8, 0.6, 0.45, 0.35, 0.28, 0.22];
const HYPERD_LFO_MULT: [[f64; HYPERD_STAGES]; 2] = [
    [1.0, 1.31, 1.73, 2.17, 2.51, 2.83, 3.11],
    [1.17, 1.53, 1.91, 2.39, 2.69, 2.97, 3.27],
];
const HYPERD_LFO_OFFSET: [[f64; HYPERD_STAGES]; 2] = [
    [0.0, 0.17, 0.41, 0.66, 0.29, 0.58, 0.83],
    [0.5, 0.71, 0.93, 0.19, 0.43, 0.77, 0.11],
];
/// Golden-ratio tap spacing for the 4-tap Walsh dimension expander.
const HYPERD_DIM_TAPS: [f64; 4] = [0.618_033_988_7, 0.786_151_377_8, 1.0, 1.272_019_649_5];
/// Side gain after the diffusers: measured side/mid lands near -2 dB.
const HYPERD_SIDE_GAIN: f64 = 1.8;
/// The side path is kept out of the sub band so the image stays grounded.
const HYPERD_SIDE_HPF_HZ: f64 = 150.0;
const HYPERD_DIM_LPF_HZ: f64 = 10_000.0;

struct HyperDStage {
    buffer: Box<[f64]>,
    write: usize,
}

impl HyperDStage {
    fn new() -> Self {
        Self {
            buffer: vec![0.0; HYPERD_BUFFER].into_boxed_slice(),
            write: 0,
        }
    }

    fn read(&self, delay: f64) -> f64 {
        let len = self.buffer.len();
        let mut position = self.write as f64 - delay;
        while position < 0.0 {
            position += len as f64;
        }
        let position = position % len as f64;
        let index = position.floor() as usize;
        let fraction = position - index as f64;
        let next = (index + 1) % len;
        self.buffer[index] + (self.buffer[next] - self.buffer[index]) * fraction
    }

    fn process(&mut self, input: f64, delay: f64, coefficient: f64) -> f64 {
        let delayed = self.read(delay);
        let stored = input + coefficient * delayed;
        self.buffer[self.write] = stored;
        self.write = (self.write + 1) % self.buffer.len();
        -coefficient * stored + delayed
    }
}

struct HyperDState {
    chains: [[HyperDStage; HYPERD_STAGES]; 2],
    dim_buf: Box<[f64]>,
    dim_write: usize,
    dim_hpf_state: f64,
    dim_lpf_state: f64,
    phase: f64,
    side_lowpass: f64,
    mix_smooth: LinearSmoother,
    cached_sr: f64,
    side_hpf_coeff: f64,
    dim_lpf_coeff: f64,
}

impl HyperDState {
    fn new() -> Self {
        Self {
            chains: std::array::from_fn(|_| std::array::from_fn(|_| HyperDStage::new())),
            dim_buf: vec![0.0; HYPERD_DIM_BUFFER].into_boxed_slice(),
            dim_write: 0,
            dim_hpf_state: 0.0,
            dim_lpf_state: 0.0,
            phase: 0.0,
            side_lowpass: 0.0,
            mix_smooth: LinearSmoother::default(),
            cached_sr: 0.0,
            side_hpf_coeff: 0.0,
            dim_lpf_coeff: 0.0,
        }
    }

    fn reset(&mut self) {
        for chain in &mut self.chains {
            for stage in chain {
                stage.buffer.fill(0.0);
                stage.write = 0;
            }
        }
        self.dim_buf.fill(0.0);
        self.dim_write = 0;
        self.dim_hpf_state = 0.0;
        self.dim_lpf_state = 0.0;
        self.phase = 0.0;
        self.side_lowpass = 0.0;
        self.mix_smooth.reset();
    }

    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        let rate = values[0].clamp(0.01, 5.0);
        let depth = values[1].clamp(0.0, 1.0);
        let coefficient = 0.35 + values[2].clamp(0.0, 0.95) * 0.4;
        let spread = values[3].clamp(0.25, 2.0);
        let mix = self
            .mix_smooth
            .next(values[4].clamp(0.0, 1.0), SMOOTH_GAIN_S, sr);
        let dim_size = values[HYPERD_DIM_SIZE_SLOT].clamp(0.0, 1.0);
        let dim_wet = values[HYPERD_DIM_WET_SLOT].clamp(0.0, 1.0);
        let stages = (values[HYPERD_UNISON_SLOT].round() as usize).clamp(1, HYPERD_STAGES);
        if self.cached_sr != sr {
            self.cached_sr = sr;
            let cutoff = HYPERD_SIDE_HPF_HZ.min(sr * 0.45);
            self.side_hpf_coeff = 1.0 - (-TAU * cutoff / sr).exp();
            let dim_lp = HYPERD_DIM_LPF_HZ.min(sr * 0.45);
            self.dim_lpf_coeff = 1.0 - (-TAU * dim_lp / sr).exp();
        }
        self.phase = (self.phase + rate / sr).fract();
        let modulation = 0.000_8 * depth;
        let max_delay = (HYPERD_BUFFER - 2) as f64;
        let mono = (left + right) * 0.5;
        let mut outputs = [0.0; 2];
        for (channel, output) in outputs.iter_mut().enumerate() {
            let mut signal = mono;
            for stage in 0..stages {
                let base = HYPERD_BASE_MS[channel][stage] * 0.001 * spread;
                let lfo = fast_sin_turns(
                    self.phase * HYPERD_LFO_MULT[channel][stage]
                        + HYPERD_LFO_OFFSET[channel][stage],
                );
                let delay = ((base + modulation * HYPERD_MOD_SCALE[stage] * lfo) * sr)
                    .clamp(1.0, max_delay);
                signal = self.chains[channel][stage].process(signal, delay, coefficient);
            }
            *output = signal;
        }
        let mut side = (outputs[0] - outputs[1]) * 0.5 * HYPERD_SIDE_GAIN;
        // Mono guard: remove the sub band from the generated side image only.
        self.side_lowpass =
            flush_denormal(self.side_lowpass + self.side_hpf_coeff * (side - self.side_lowpass));
        side -= self.side_lowpass;
        // Add diffused side onto `(left, right)` directly: preserves existing
        // stereo width at full wet while keeping `(L' + R') == (L + R)` exact.
        let (mut out_left, mut out_right) = mix_stereo(left, right, left + side, right - side, mix);
        if dim_wet > 0.0 {
            let dim_mono = (out_left + out_right) * 0.5;
            let base_s = (1.5 + 18.5 * dim_size) * 0.001 * sr;
            let max_dim = (HYPERD_DIM_BUFFER - 3) as f64;
            let t0 = hermite_read(
                &self.dim_buf,
                self.dim_write,
                (base_s * HYPERD_DIM_TAPS[0]).clamp(2.0, max_dim),
            );
            let t1 = hermite_read(
                &self.dim_buf,
                self.dim_write,
                (base_s * HYPERD_DIM_TAPS[1]).clamp(2.0, max_dim),
            );
            let t2 = hermite_read(
                &self.dim_buf,
                self.dim_write,
                (base_s * HYPERD_DIM_TAPS[2]).clamp(2.0, max_dim),
            );
            let t3 = hermite_read(
                &self.dim_buf,
                self.dim_write,
                (base_s * HYPERD_DIM_TAPS[3]).clamp(2.0, max_dim),
            );
            self.dim_buf[self.dim_write] = dim_mono;
            self.dim_write = (self.dim_write + 1) % HYPERD_DIM_BUFFER;
            // Walsh pure-side sum is zero-mean on DC and decorrelates L/R while
            // leaving `(L + R)` bit-identical on mono fold-down.
            let mut dim_side = 0.5 * (t0 - t1 + t2 - t3);
            self.dim_hpf_state = flush_denormal(
                self.dim_hpf_state + self.side_hpf_coeff * (dim_side - self.dim_hpf_state),
            );
            dim_side -= self.dim_hpf_state;
            self.dim_lpf_state = flush_denormal(
                self.dim_lpf_state + self.dim_lpf_coeff * (dim_side - self.dim_lpf_state),
            );
            let add = dim_wet * self.dim_lpf_state;
            out_left += add;
            out_right -= add;
        }
        (out_left, out_right)
    }
}

/// Value slots for the Utils palette.
const UTILS_HPF: usize = 0;
const UTILS_LPF: usize = 1;
const UTILS_LF_MONO: usize = 2;
const UTILS_LF_XOVER: usize = 3;
const UTILS_WIDTH: usize = 4;
const UTILS_BALANCE: usize = 5;
const UTILS_POLARITY_L: usize = 6;
const UTILS_POLARITY_R: usize = 7;
const UTILS_MIX: usize = 8;

const SPLIT_FREQ: usize = 0;
const SPLIT_COUNT1: usize = 1;
const SPLIT_COUNT2: usize = 2;
const SPLIT_BYPASS1: usize = 3;
const SPLIT_BYPASS2: usize = 4;
const SPLIT_GAIN1: usize = 6;
const SPLIT_GAIN2: usize = 7;

const SPLIT3_FREQ: usize = 0;
const SPLIT3_FREQ2: usize = 1;
const SPLIT3_COUNT1: usize = 2;
const SPLIT3_COUNT2: usize = 3;
const SPLIT3_COUNT3: usize = 4;
const SPLIT3_BYPASS1: usize = 5;
const SPLIT3_BYPASS2: usize = 6;
const SPLIT3_BYPASS3: usize = 7;
const SPLIT3_GAIN1: usize = 9;
const SPLIT3_GAIN2: usize = 10;
const SPLIT3_GAIN3: usize = 11;

const SPLIT_MS_COUNT1: usize = 0;
const SPLIT_MS_COUNT2: usize = 1;
const SPLIT_MS_BYPASS1: usize = 2;
const SPLIT_MS_BYPASS2: usize = 3;
const SPLIT_MS_GAIN1: usize = 5;
const SPLIT_MS_GAIN2: usize = 6;

const PARALLEL_COUNT1: usize = 0;
const PARALLEL_COUNT2: usize = 1;
const PARALLEL_COUNT3: usize = 2;
const PARALLEL_GAINS: [usize; 3] = [3, 4, 5];
const PARALLEL_RETURNS: [usize; 2] = [7, 8];
const PARALLEL_BRANCHES: usize = 3;
const MAX_FX_BRANCHES: usize = 3;

const BODE_SHIFT: usize = 0;
const BODE_RANGE: usize = 1;
const BODE_FEEDBACK: usize = 2;
const BODE_DELAY: usize = 3;
const BODE_OUTPUT_MIX: usize = 4;
const BODE_OUTPUT_WIDTH: usize = 5;
const BODE_MONO_INPUT: usize = 6;
const BODE_MIX: usize = 7;
const BODE_SWAP_AB: usize = 9;
const BODE_BLUR: usize = 10;
const BODE_BLUR_L_48K: [usize; 2] = [113, 197];
const BODE_BLUR_R_48K: [usize; 2] = [131, 223];
const BODE_BLUR_CAP: [usize; 2] = [288, 512];

/// One Butterworth biquad per stage; two cascaded stages are a 4th-order
/// Linkwitz-Riley section (-6 dB at the corner, allpass sum).
const LR4_STAGE_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;

fn lr4_low_pass(freq: f64, sr: f64) -> [BiquadCoefficients; 2] {
    [
        low_pass(freq, LR4_STAGE_Q, sr),
        low_pass(freq, LR4_STAGE_Q, sr),
    ]
}

fn lr4_high_pass(freq: f64, sr: f64) -> [BiquadCoefficients; 2] {
    [
        high_pass(freq, LR4_STAGE_Q, sr),
        high_pass(freq, LR4_STAGE_Q, sr),
    ]
}

fn run_biquads(
    stages: &mut [BiquadState; 2],
    coefficients: &[BiquadCoefficients; 2],
    input: f64,
) -> f64 {
    let first = stages[0].process(&coefficients[0], input);
    stages[0].flush_denormals();
    let out = stages[1].process(&coefficients[1], first);
    stages[1].flush_denormals();
    out
}

/// Exact 2nd-order Butterworth all-pass complementary to an LR4 split
/// (`LR4_LP(z) + LR4_HP(z) = allpass_lr4(z)` with strictly unity magnitude).
fn allpass_lr4(freq: f64, sr: f64) -> BiquadCoefficients {
    let (sin, cos) = eq_angle(freq, sr);
    let alpha = sin * std::f64::consts::FRAC_1_SQRT_2;
    normalized_biquad(
        1.0 - alpha,
        -2.0 * cos,
        1.0 + alpha,
        1.0 + alpha,
        -2.0 * cos,
        1.0 - alpha,
    )
}

/// Utils: HPF (LR4), LPF (2-pole), complementary LR4 LF mono, width, balance, polarity.
#[derive(Debug, Clone, Copy, Default)]
struct UtilsState {
    hpf: [[BiquadState; 2]; 2],
    lpf: [BiquadState; 2],
    lf_low: [[BiquadState; 2]; 2],
    lf_high: [[BiquadState; 2]; 2],
    cached_hpf: f64,
    cached_lpf: f64,
    cached_xover: f64,
    cached_sr: f64,
    hpf_coeffs: [BiquadCoefficients; 2],
    lpf_coeff: BiquadCoefficients,
    lf_low_coeffs: [BiquadCoefficients; 2],
    lf_high_coeffs: [BiquadCoefficients; 2],
}

impl UtilsState {
    fn process(
        &mut self,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        let hpf = values[UTILS_HPF].clamp(1.0, 400.0);
        let lpf = values[UTILS_LPF].clamp(50.0, 20_000.0).min(sr * 0.45);
        let xover = values[UTILS_LF_XOVER].clamp(20.0, 400.0).min(sr * 0.45);
        if self.cached_sr != sr
            || self.cached_hpf != hpf
            || self.cached_lpf != lpf
            || self.cached_xover != xover
        {
            self.cached_sr = sr;
            self.cached_hpf = hpf;
            self.cached_lpf = lpf;
            self.cached_xover = xover;
            self.hpf_coeffs = lr4_high_pass(hpf, sr);
            self.lpf_coeff = low_pass(lpf, LR4_STAGE_Q, sr);
            self.lf_low_coeffs = lr4_low_pass(xover, sr);
            self.lf_high_coeffs = lr4_high_pass(xover, sr);
        }
        let mut filtered = [0.0; 2];
        for (channel, input) in [left, right].into_iter().enumerate() {
            let mut signal = run_biquads(&mut self.hpf[channel], &self.hpf_coeffs, input);
            signal = self.lpf[channel].process(&self.lpf_coeff, signal);
            filtered[channel] = signal;
        }
        let mut output = filtered;
        if values[UTILS_LF_MONO] >= 0.5 {
            // Complementary LR4 LP + HP keeps mid exactly magnitude-flat (L4 + H4 = A2)
            // and gives side a monotonic 24 dB/oct rolloff without the +3.52 dB
            // subtractive (1 - L4) crossover peak.
            let mut lows = [0.0; 2];
            let mut highs = [0.0; 2];
            for channel in 0..2 {
                lows[channel] = run_biquads(
                    &mut self.lf_low[channel],
                    &self.lf_low_coeffs,
                    filtered[channel],
                );
                highs[channel] = run_biquads(
                    &mut self.lf_high[channel],
                    &self.lf_high_coeffs,
                    filtered[channel],
                );
            }
            let mono_low = (lows[0] + lows[1]) * 0.5;
            output[0] = highs[0] + mono_low;
            output[1] = highs[1] + mono_low;
        }
        let width = (values[UTILS_WIDTH] / 100.0).clamp(0.0, 8.0);
        let mid = (output[0] + output[1]) * 0.5;
        let side = (output[0] - output[1]) * 0.5 * width;
        output[0] = mid + side;
        output[1] = mid - side;
        let balance = (values[UTILS_BALANCE] / 100.0).clamp(-1.0, 1.0);
        if balance < 0.0 {
            output[1] *= 1.0 + balance;
        } else {
            output[0] *= 1.0 - balance;
        }
        if values[UTILS_POLARITY_L] >= 0.5 {
            output[0] = -output[0];
        }
        if values[UTILS_POLARITY_R] >= 0.5 {
            output[1] = -output[1];
        }
        mix_stereo(left, right, output[0], output[1], values[UTILS_MIX])
    }
}

/// Crossover filters for one splitter. Progressive LR4 bands with complementary
/// all-pass alignment on the low band sum to `A2(z) * A1(z)` (exact unity magnitude).
#[derive(Debug, Clone, Copy, Default)]
struct CrossoverState {
    low: [[BiquadState; 2]; 2],
    low_ap: [BiquadState; 2],
    high: [[BiquadState; 2]; 2],
    mid_hp: [[BiquadState; 2]; 2],
    mid_lp: [[BiquadState; 2]; 2],
    cached_freq1: f64,
    cached_freq2: f64,
    cached_sr: f64,
    low1_coeffs: [BiquadCoefficients; 2],
    high1_coeffs: [BiquadCoefficients; 2],
    low2_coeffs: [BiquadCoefficients; 2],
    high2_coeffs: [BiquadCoefficients; 2],
    low_ap_coeff: BiquadCoefficients,
}

impl CrossoverState {
    fn refresh(&mut self, freq1: f64, freq2: f64, sr: f64) {
        if self.cached_sr == sr && self.cached_freq1 == freq1 && self.cached_freq2 == freq2 {
            return;
        }
        self.cached_sr = sr;
        self.cached_freq1 = freq1;
        self.cached_freq2 = freq2;
        self.low1_coeffs = lr4_low_pass(freq1, sr);
        self.high1_coeffs = lr4_high_pass(freq1, sr);
        if freq2 > 0.0 {
            self.low2_coeffs = lr4_low_pass(freq2, sr);
            self.high2_coeffs = lr4_high_pass(freq2, sr);
            self.low_ap_coeff = allpass_lr4(freq2, sr);
        }
    }

    fn split_2(&mut self, left: f64, right: f64, freq: f64, sr: f64) -> ([f64; 2], [f64; 2]) {
        self.refresh(freq, 0.0, sr);
        let mut lows = [0.0; 2];
        let mut highs = [0.0; 2];
        for (channel, input) in [left, right].into_iter().enumerate() {
            lows[channel] = run_biquads(&mut self.low[channel], &self.low1_coeffs, input);
            highs[channel] = run_biquads(&mut self.high[channel], &self.high1_coeffs, input);
        }
        (lows, highs)
    }

    fn split_3(
        &mut self,
        left: f64,
        right: f64,
        freq1: f64,
        freq2: f64,
        sr: f64,
    ) -> ([f64; 2], [f64; 2], [f64; 2]) {
        self.refresh(freq1, freq2, sr);
        let mut lows = [0.0; 2];
        let mut mids = [0.0; 2];
        let mut highs = [0.0; 2];
        for (channel, input) in [left, right].into_iter().enumerate() {
            // Progressive LR4 split with complementary all-pass A2 on the low band:
            // A2*L1 + (L2 + H2)*H1 = A2*(L1 + H1) = A2*A1 => |H_sum| == 1 everywhere.
            let low_raw = run_biquads(&mut self.low[channel], &self.low1_coeffs, input);
            lows[channel] = self.low_ap[channel].process(&self.low_ap_coeff, low_raw);
            let upper = run_biquads(&mut self.mid_hp[channel], &self.high1_coeffs, input);
            mids[channel] = run_biquads(&mut self.mid_lp[channel], &self.low2_coeffs, upper);
            highs[channel] = run_biquads(&mut self.high[channel], &self.high2_coeffs, upper);
        }
        (lows, mids, highs)
    }
}

/// Feedback delay and Schroeder blur diffuser owned per Bode instance.
struct BodeDelay {
    left: Box<[f64]>,
    right: Box<[f64]>,
    write: usize,
    blur_l: [Box<[f64]>; 2],
    blur_r: [Box<[f64]>; 2],
    blur_pos_l: [usize; 2],
    blur_pos_r: [usize; 2],
    dc_left: DcBlocker,
    dc_right: DcBlocker,
    cached_sr: f64,
    dc_pole: f64,
}

impl BodeDelay {
    fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.write = 0;
        for buf in self.blur_l.iter_mut().chain(self.blur_r.iter_mut()) {
            buf.fill(0.0);
        }
        self.blur_pos_l = [0; 2];
        self.blur_pos_r = [0; 2];
        self.dc_left = DcBlocker::default();
        self.dc_right = DcBlocker::default();
    }

    fn new() -> Self {
        Self {
            left: vec![0.0; MAX_DELAY_SAMPLES].into_boxed_slice(),
            right: vec![0.0; MAX_DELAY_SAMPLES].into_boxed_slice(),
            write: 0,
            blur_l: std::array::from_fn(|s| vec![0.0; BODE_BLUR_CAP[s]].into_boxed_slice()),
            blur_r: std::array::from_fn(|s| vec![0.0; BODE_BLUR_CAP[s]].into_boxed_slice()),
            blur_pos_l: [0; 2],
            blur_pos_r: [0; 2],
            dc_left: DcBlocker::default(),
            dc_right: DcBlocker::default(),
            cached_sr: 0.0,
            dc_pole: 0.0,
        }
    }

    fn read(&self, delay: f64, sr: f64) -> (f64, f64) {
        let max_delay = (self.left.len() - 3) as f64;
        let samples = (delay.clamp(0.0, MAX_DELAY_SECONDS) * sr).clamp(2.0, max_delay);
        (
            hermite_read(&self.left, self.write, samples),
            hermite_read(&self.right, self.write, samples),
        )
    }

    fn delay_frames(delay: f64, sr: f64) -> usize {
        ((delay.clamp(0.0, MAX_DELAY_SECONDS) * sr).round() as usize)
            .clamp(2, MAX_DELAY_SAMPLES - 3)
    }

    fn diffuse_feedback(&mut self, left: f64, right: f64, blur: f64, sr: f64) -> (f64, f64) {
        if self.cached_sr != sr {
            self.cached_sr = sr;
            self.dc_pole = (-TAU * 10.0 / sr.max(8_000.0)).exp();
        }
        let mut l = self.dc_left.process_with_pole(left, self.dc_pole);
        let mut r = self.dc_right.process_with_pole(right, self.dc_pole);
        if blur > 0.0 {
            let g = 0.7 * blur.clamp(0.0, 1.0);
            let scale = (sr / 48_000.0).clamp(0.25, 2.0);
            for stage in 0..2 {
                let len_l = ((BODE_BLUR_L_48K[stage] as f64 * scale).round() as usize)
                    .clamp(8, BODE_BLUR_CAP[stage]);
                let pos_l = self.blur_pos_l[stage] % len_l;
                let dl = self.blur_l[stage][pos_l];
                let sl = l + g * dl;
                self.blur_l[stage][pos_l] = sl;
                l = -g * sl + dl;
                self.blur_pos_l[stage] = if pos_l + 1 == len_l { 0 } else { pos_l + 1 };

                let len_r = ((BODE_BLUR_R_48K[stage] as f64 * scale).round() as usize)
                    .clamp(8, BODE_BLUR_CAP[stage]);
                let pos_r = self.blur_pos_r[stage] % len_r;
                let dr = self.blur_r[stage][pos_r];
                let sr_in = r + g * dr;
                self.blur_r[stage][pos_r] = sr_in;
                r = -g * sr_in + dr;
                self.blur_pos_r[stage] = if pos_r + 1 == len_r { 0 } else { pos_r + 1 };
            }
        }
        (l, r)
    }

    fn write(&mut self, left: f64, right: f64) {
        self.left[self.write] = left;
        self.right[self.write] = right;
        self.write = (self.write + 1) % self.left.len();
    }
}

#[derive(Default)]
struct BodeState {
    quadrature: StereoQuadrature,
    dry: [[f64; 2]; QUADRATURE_LATENCY],
    dry_write: usize,
    phase: f64,
    delay_smooth: ParamSmoother,
    mix_smooth: LinearSmoother,
}

impl BodeState {
    fn reset(&mut self) {
        self.quadrature.reset();
        self.dry.fill([0.0; 2]);
        self.dry_write = 0;
        self.phase = 0.0;
        self.delay_smooth.reset();
        self.mix_smooth.reset();
    }

    fn process(
        &mut self,
        delay: &mut BodeDelay,
        left: f64,
        right: f64,
        values: &[f64; MAX_FX_VALUE_SLOTS],
        sr: f64,
    ) -> (f64, f64) {
        let shift =
            (values[BODE_SHIFT] / 100.0).clamp(-1.0, 1.0) * values[BODE_RANGE].clamp(0.0, 5_000.0);
        let feedback = values[BODE_FEEDBACK].clamp(0.0, 0.95);
        let delay_time = self.delay_smooth.next(
            values[BODE_DELAY].clamp(0.0, MAX_DELAY_SECONDS),
            SMOOTH_DELAY_S,
            sr,
        );
        let blur = values[BODE_BLUR].clamp(0.0, 1.0);
        let output_mix = (values[BODE_OUTPUT_MIX] / 100.0).clamp(-1.0, 1.0);
        let output_width = (values[BODE_OUTPUT_WIDTH] / 100.0).clamp(0.0, 2.0);
        let mix = self
            .mix_smooth
            .next(values[BODE_MIX].clamp(0.0, 1.0), SMOOTH_GAIN_S, sr);
        self.phase = (self.phase + TAU * shift / sr).rem_euclid(TAU);

        let (mut input_left, mut input_right) = (left, right);
        if values[BODE_MONO_INPUT] >= 0.5 {
            let mono = (left + right) * 0.5;
            input_left = mono;
            input_right = mono;
        }
        let (fed_left, fed_right) = if feedback > 0.0 {
            let (raw_l, raw_r) = delay.read(delay_time, sr);
            let (delayed_left, delayed_right) = delay.diffuse_feedback(raw_l, raw_r, blur, sr);
            (
                feedback_guard(input_left + feedback * delayed_left),
                feedback_guard(input_right + feedback * delayed_right),
            )
        } else {
            (input_left, input_right)
        };
        let (sine, cosine) = self.phase.sin_cos();
        // Combining the two sidebands at their midpoint yields ring modulation.
        let [[mut down_left, mut up_left], [mut down_right, mut up_right]] = self
            .quadrature
            .push([fed_left, fed_right])
            .map(|[direct, quadrature]| {
                [
                    direct * cosine + quadrature * sine,
                    direct * cosine - quadrature * sine,
                ]
            });
        if values[BODE_SWAP_AB] >= 0.5 {
            std::mem::swap(&mut down_left, &mut up_left);
            std::mem::swap(&mut down_right, &mut up_right);
        }
        let dry = 1.0 - output_mix.abs();
        let mid_left = down_left * (1.0 - output_mix) * 0.5 + up_left * (1.0 + output_mix) * 0.5;
        let mid_right = down_right * (1.0 - output_mix) * 0.5 + up_right * (1.0 + output_mix) * 0.5;
        let side_left = (down_left - up_left) * 0.5 * output_width * dry;
        let side_right = (down_right - up_right) * 0.5 * output_width * dry;
        let wet_left = mid_left + side_left;
        let wet_right = mid_right - side_right;
        delay.write(wet_left, wet_right);
        let [left, right] = std::mem::replace(&mut self.dry[self.dry_write], [left, right]);
        self.dry_write = (self.dry_write + 1) % QUADRATURE_LATENCY;
        mix_stereo(left, right, wet_left, wet_right, mix)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct FxBranch {
    start: usize,
    end: usize,
}

/// Prepared serial and sibling spans shared by the planner and by processing.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct FxLayout {
    end: usize,
    branch_count: usize,
    branches: [FxBranch; MAX_FX_BRANCHES],
}

#[derive(Default, PartialEq, Eq)]
struct RackLayout([FxLayout; MAX_SYNTH_FX]);

#[derive(Clone, Copy, Default)]
struct FxTiming {
    latency: usize,
    /// Last frame influenced by an input at frame zero.
    duration: usize,
}

impl FxTiming {
    fn bounded_duration(self, sample_rate: f64) -> usize {
        let cap = (TAIL_CAP_SECONDS * sample_rate).round() as usize;
        self.duration.min(self.latency.saturating_add(cap))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct BranchTiming {
    delay: usize,
    audible: bool,
    bypass: bool,
}

#[derive(Default)]
struct RackTiming {
    total: FxTiming,
    branches: [[BranchTiming; MAX_FX_BRANCHES]; MAX_SYNTH_FX],
}

#[derive(Clone, Copy)]
enum TimingMode {
    Active,
    Capacity,
}

impl RackLayout {
    fn new(modules: &[FxModule]) -> Self {
        let mut rack = Self::default();
        rack.build(modules, 0, modules.len());
        rack
    }

    fn build(&mut self, modules: &[FxModule], start: usize, end: usize) {
        let mut index = start;
        while index < end {
            let module = &modules[index];
            let branch_count = match module.fx_type {
                SynthFxType::Split | SynthFxType::SplitMs => 2,
                SynthFxType::Split3 | SynthFxType::ParallelRack => 3,
                _ => 0,
            };
            let mut child = index + 1;
            let mut layout = FxLayout {
                branch_count,
                ..FxLayout::default()
            };
            for (band, branch) in layout.branches[..branch_count].iter_mut().enumerate() {
                let child_end = end.min(child + branch_size(module, band));
                self.build(modules, child, child_end);
                *branch = FxBranch {
                    start: child,
                    end: child_end,
                };
                child = child_end;
            }
            layout.end = child;
            self.0[index] = layout;
            index = child;
        }
    }

    fn measure(&self, modules: &[FxModule], sr: f64, mode: TimingMode) -> RackTiming {
        let mut timing = RackTiming::default();
        timing.total = self.measure_range(
            modules,
            FxBranch {
                start: 0,
                end: modules.len(),
            },
            sr,
            mode,
            &mut timing.branches,
        );
        timing
    }

    fn measure_range(
        &self,
        modules: &[FxModule],
        scope: FxBranch,
        sr: f64,
        mode: TimingMode,
        alignment: &mut [[BranchTiming; MAX_FX_BRANCHES]; MAX_SYNTH_FX],
    ) -> FxTiming {
        let capacity = matches!(mode, TimingMode::Capacity);
        let mut serial = FxTiming::default();
        let mut index = scope.start;
        while index < scope.end {
            let layout = self.0[index];
            let module = &modules[index];
            let slot = index;
            index = layout.end;
            if !module.enabled && !capacity {
                continue;
            }
            let mut timing = module_timing(module, sr, mode);
            if layout.branch_count != 0 {
                let mut paths = [FxTiming::default(); MAX_FX_BRANCHES];
                let mut branches = [BranchTiming::default(); MAX_FX_BRANCHES];
                for (band, &branch) in layout.branches[..layout.branch_count].iter().enumerate() {
                    let (bypass, gain) = branch_controls(module, band);
                    if gain == 0.0 && !capacity {
                        continue;
                    }
                    branches[band].audible = true;
                    branches[band].bypass = bypass && !capacity;
                    if !branches[band].bypass {
                        paths[band] = self.measure_range(modules, branch, sr, mode, alignment);
                    }
                    timing.latency = timing.latency.max(paths[band].latency);
                }
                for (band, branch) in branches[..layout.branch_count].iter_mut().enumerate() {
                    if !branch.audible {
                        continue;
                    }
                    if capacity {
                        branch.delay = paths
                            .iter()
                            .enumerate()
                            .filter(|(other, _)| *other != band)
                            .map(|(_, path)| path.latency)
                            .max()
                            .unwrap_or(0);
                    } else {
                        branch.delay = timing.latency - paths[band].latency;
                        timing.duration = timing.duration.max(paths[band].duration + branch.delay);
                    }
                }
                alignment[slot] = branches;
            }
            serial.latency += timing.latency;
            serial.duration += timing.duration;
        }
        serial
    }
}

fn branch_controls(module: &FxModule, band: usize) -> (bool, f64) {
    let values = &module.values;
    match module.fx_type {
        SynthFxType::Split => (
            values[[SPLIT_BYPASS1, SPLIT_BYPASS2][band]] >= 0.5,
            values[[SPLIT_GAIN1, SPLIT_GAIN2][band]],
        ),
        SynthFxType::Split3 => (
            values[[SPLIT3_BYPASS1, SPLIT3_BYPASS2, SPLIT3_BYPASS3][band]] >= 0.5,
            values[[SPLIT3_GAIN1, SPLIT3_GAIN2, SPLIT3_GAIN3][band]],
        ),
        SynthFxType::SplitMs => (
            values[[SPLIT_MS_BYPASS1, SPLIT_MS_BYPASS2][band]] >= 0.5,
            values[[SPLIT_MS_GAIN1, SPLIT_MS_GAIN2][band]],
        ),
        SynthFxType::ParallelRack => (false, values[PARALLEL_GAINS[band]]),
        _ => (false, 0.0),
    }
}

fn module_timing(module: &FxModule, sr: f64, mode: TimingMode) -> FxTiming {
    let capacity = matches!(mode, TimingMode::Capacity);
    let values = &module.values;
    let latency = match module.fx_type {
        SynthFxType::Drive => DRIVE_LATENCY,
        SynthFxType::Delay => delay_latency_samples(sr),
        SynthFxType::Distortion => DISTORTION_LATENCY,
        SynthFxType::Compressor if capacity || prepared_value(module, "limiter") >= 0.5 => {
            lookahead_samples(sr.round())
        }
        SynthFxType::Conv => CONV_LATENCY,
        SynthFxType::Bode => QUADRATURE_LATENCY,
        SynthFxType::Multiband
            if capacity || prepared_value(module, "phase_mode").round() == 2.0 =>
        {
            oc_dsp::crossover::LINEAR_DELAY
        }
        _ => 0,
    };
    let tail = if capacity {
        0
    } else {
        match module.fx_type {
            SynthFxType::Drive if values[3] > 0.0 => oc_dsp::oversampler::TAIL_SAMPLES,
            SynthFxType::Distortion if values[3] > 0.0 => DISTORTION_LATENCY,
            SynthFxType::Multiband
                if prepared_value(module, "phase_mode").round() == 2.0
                    && prepared_value(module, "mix") > 0.0 =>
            {
                oc_dsp::crossover::LINEAR_DELAY
            }
            SynthFxType::Phaser if values[3] > 0.0 => {
                let fb = values[2].abs().clamp(0.0, 0.95);
                let step = (0.005 * sr).ceil() as usize;
                step * (1 + decay_repeats(fb))
            }
            SynthFxType::Filter if values[3] > 0.0 => {
                let mode = values[2].round() as i32;
                if (16..=19).contains(&mode) {
                    let cutoff = values[0].clamp(20.0, sr * 0.45);
                    let resonance = values[1].clamp(0.0, 1.0);
                    let fb = (resonance * (1.0 + resonance * (0.6 - 0.6 * resonance)))
                        .min(RACK_COMB_MAX_FEEDBACK);
                    let tap = (sr / cutoff)
                        .clamp(2.0, (RACK_COMB_HISTORY_LEN - 2) as f64)
                        .ceil() as usize;
                    tap * (1 + decay_repeats(fb))
                } else {
                    0
                }
            }
            SynthFxType::Delay if values[3] > 0.0 => {
                let [left, right] = module.delay_samples(sr);
                let period = if module.delay_ping_pong() {
                    left.ceil() + right.ceil()
                } else {
                    left.max(right).ceil()
                } as usize;
                let feedback = values[1].clamp(0.0, 1.0);
                if feedback == 1.0 {
                    (TAIL_CAP_SECONDS * sr).ceil() as usize
                } else {
                    period * (1 + decay_repeats(feedback))
                }
            }
            SynthFxType::Reverb if values[4] > 0.0 => (reverb_tail_seconds(
                values[0],
                module.reverb_predelay_seconds(),
                values[REVERB_FEEDBACK_SLOT],
            ) * sr)
                .ceil() as usize,
            SynthFxType::Chorus if values[3] > 0.0 => (0.08 * sr).ceil() as usize,
            SynthFxType::Flanger if values[3] > 0.0 => {
                let depth = values[1].clamp(0.0, 1.0);
                let tap = ((0.0005 + depth * 0.0045) * sr).ceil() as usize;
                tap * (1 + decay_repeats(values[2].abs().clamp(0.0, 0.95)))
            }
            SynthFxType::HyperD if values[4] > 0.0 || values[HYPERD_DIM_WET_SLOT] > 0.0 => {
                (0.15 * sr).ceil() as usize
            }
            SynthFxType::Conv if values[4] > 0.0 => {
                let damping = values[1].clamp(0.0, 1.0);
                let damping_pole = if damping > 0.0 {
                    1.0 - conv_damping_coefficient(damping, sr)
                } else {
                    0.0
                };
                let tone_pole = conv_tone_coefficients(values[7], sr).1;
                let filter = [damping_pole, tone_pole]
                    .into_iter()
                    .map(|pole| (1e-6_f64.ln() / pole.ln()).ceil() as usize)
                    .sum::<usize>();
                conv_predelay_frames(values[2], sr)
                    + module.impulse_timing.map_or_else(
                        || conv_ir_frames(conv_preset_for_size(values[0]), sr),
                        |impulse| impulse.frames_at(sr),
                    )
                    - 1
                    + filter
            }
            SynthFxType::Bode if values[BODE_MIX] > 0.0 => {
                let repeat = BodeDelay::delay_frames(values[BODE_DELAY], sr) + 2 * latency;
                latency + repeat * decay_repeats(values[BODE_FEEDBACK].clamp(0.0, 0.95))
            }
            _ => 0,
        }
    };
    FxTiming {
        latency,
        duration: latency + tail,
    }
}

fn prepared_value(module: &FxModule, parameter: &str) -> f64 {
    let slot = fx_param_slot(module.fx_type, parameter).expect("registered FX timing parameter");
    module.values[slot]
}

fn affects_rack_timing(name: &str) -> bool {
    matches!(
        name,
        "bypass1"
            | "bypass2"
            | "bypass3"
            | "gain1"
            | "gain2"
            | "gain3"
            | "limiter"
            | "phase_mode"
            | "mix"
            | "time"
            | "quarters"
            | "time_right"
            | "quarters_right"
            | "time_scale"
            | "time_scale_right"
            | "ping_pong"
            | "link"
            | "feedback"
            | "size"
            | "predelay"
            | "predelay_quarters"
            | "dim_wet"
            | "depth"
            | "damp"
            | "tone"
            | "delay"
    )
}

fn decay_repeats(feedback: f64) -> usize {
    if feedback == 0.0 {
        0
    } else {
        (1e-4_f64.ln() / feedback.ln()).ceil().min(200.0) as usize
    }
}

#[derive(Default)]
struct BranchDelay {
    samples: Vec<(f64, f64)>,
    write: usize,
    valid: usize,
}

impl BranchDelay {
    fn prepare(&mut self, frames: usize) {
        if frames > self.samples.len() {
            self.samples.resize(frames, (0.0, 0.0));
            self.reset();
        }
    }

    fn reset(&mut self) {
        self.write = 0;
        self.valid = 0;
    }

    fn process(&mut self, input: (f64, f64), delay: usize) -> (f64, f64) {
        if delay == 0 {
            return input;
        }
        let length = self.samples.len();
        debug_assert!(delay <= length);
        let output = if self.valid >= delay {
            self.samples[(self.write + length - delay) % length]
        } else {
            (0.0, 0.0)
        };
        self.samples[self.write] = input;
        self.write = (self.write + 1) % length;
        self.valid = (self.valid + 1).min(length);
        output
    }
}

pub struct SynthFxChain {
    modules: [FxModule; MAX_SYNTH_FX],
    count: usize,
    layout: RackLayout,
    timing: RackTiming,
    branch_delays: [[BranchDelay; MAX_FX_BRANCHES]; MAX_SYNTH_FX],
    timing_dirty: bool,
    direct_delay: BranchDelay,
    direct_enabled: bool,
    level_out_smoothers: [LinearSmoother; MAX_SYNTH_FX],
    drives: [Option<Box<DriveState>>; MAX_SYNTH_FX],
    distortions: [Option<Box<DistortionState>>; MAX_SYNTH_FX],
    compressors: [CompressorState; MAX_SYNTH_FX],
    equalizers: [EqState; MAX_SYNTH_FX],
    phasers: [PhaserState; MAX_SYNTH_FX],
    filters: [FilterState; MAX_SYNTH_FX],
    utils: [UtilsState; MAX_SYNTH_FX],
    crossovers: [CrossoverState; MAX_SYNTH_FX],
    bodes: [BodeState; MAX_SYNTH_FX],
    hyperds: [Option<Box<HyperDState>>; MAX_SYNTH_FX],
    multibands: [MultibandState; MAX_SYNTH_FX],
    delays: Vec<DelayState>,
    reverbs: Vec<ReverbState>,
    choruses: Vec<ChorusState>,
    flangers: Vec<FlangerState>,
    bode_delays: Vec<BodeDelay>,
    convolutions: Vec<ConvState>,
    input_silence: u64,
    tail_samples: u64,
    sample_rate: f64,
    tempo: f64,
}

impl Default for SynthFxChain {
    fn default() -> Self {
        Self::new()
    }
}

impl SynthFxChain {
    pub fn new() -> Self {
        Self {
            modules: [FxModule::default(); MAX_SYNTH_FX],
            count: 0,
            layout: RackLayout::default(),
            timing: RackTiming::default(),
            branch_delays: std::array::from_fn(|_| std::array::from_fn(|_| BranchDelay::default())),
            timing_dirty: false,
            direct_delay: BranchDelay::default(),
            direct_enabled: false,
            level_out_smoothers: [LinearSmoother::default(); MAX_SYNTH_FX],
            drives: [const { None }; MAX_SYNTH_FX],
            distortions: [const { None }; MAX_SYNTH_FX],
            compressors: std::array::from_fn(|_| CompressorState::default()),
            equalizers: [EqState::default(); MAX_SYNTH_FX],
            phasers: [PhaserState::default(); MAX_SYNTH_FX],
            filters: std::array::from_fn(|_| FilterState::default()),
            utils: [UtilsState::default(); MAX_SYNTH_FX],
            crossovers: [CrossoverState::default(); MAX_SYNTH_FX],
            bodes: std::array::from_fn(|_| BodeState::default()),
            hyperds: [const { None }; MAX_SYNTH_FX],
            multibands: std::array::from_fn(|_| MultibandState::default()),
            delays: Vec::new(),
            reverbs: Vec::new(),
            choruses: Vec::new(),
            flangers: Vec::new(),
            bode_delays: Vec::new(),
            convolutions: Vec::new(),
            input_silence: u64::MAX,
            tail_samples: 0,
            sample_rate: 48_000.0,
            tempo: DEFAULT_DELAY_TEMPO,
        }
    }

    pub fn is_active(&self) -> bool {
        self.count > 0
    }

    /// Update tempo-synced delay taps and their tail bounds without rebuilding
    /// or clearing the rack. Free-time effects retain their stored durations.
    pub fn set_tempo(&mut self, tempo: f64) {
        if self.tempo == tempo || !oc_dsp::schema::PROJECT_TEMPO_BPM.contains(&tempo) {
            return;
        }
        self.tempo = tempo;
        let mut timed = false;
        for module in &mut self.modules[..self.count] {
            module.seconds_per_quarter = 60.0 / tempo;
            timed |= (module.fx_type == SynthFxType::Delay
                && (module.values[DELAY_QUARTERS_SLOT] > 0.0
                    || module.values[DELAY_RIGHT_QUARTERS_SLOT] > 0.0))
                || (module.fx_type == SynthFxType::Reverb
                    && module.values[REVERB_PREDELAY_QUARTERS_SLOT] > 0.0);
        }
        if timed {
            self.refresh_timing();
        }
    }

    pub fn tail_active(&self) -> bool {
        self.input_silence < self.tail_samples
    }

    /// Restore every live parameter slot from its imported base value. Called
    /// once per FX-modulation control tick before the compiled routes are
    /// applied, so multiple routes sum and removed routes leave no residue.
    /// This is a bounded copy over the fixed rack: no allocation or locks.
    pub fn reset_modulation(&mut self) {
        for module in &mut self.modules[..self.count] {
            self.timing_dirty |= std::mem::take(&mut module.timing_modulated);
            module.values = module.base_values;
        }
    }

    /// Clear runtime histories and pending tails for a new playback origin.
    /// Restores the patch's base parameters while retaining the prepared rack,
    /// sample rate, delay capacities, convolution IRs and FFT plans. All memory
    /// is cleared in place; this operation performs no allocation or I/O.
    pub fn reset(&mut self) {
        self.reset_modulation();
        self.level_out_smoothers.fill(LinearSmoother::default());
        for state in self.drives.iter_mut().flatten() {
            state.reset();
        }
        self.phasers.fill(PhaserState::default());
        for state in &mut self.filters {
            state.reset();
        }
        self.utils.fill(UtilsState::default());
        self.crossovers.fill(CrossoverState::default());
        for state in self.distortions.iter_mut().flatten() {
            state.reset();
        }
        for state in &mut self.equalizers {
            state.left = EqChannelState::default();
            state.right = EqChannelState::default();
        }
        for (index, state) in self.compressors.iter_mut().enumerate() {
            if self.modules[index].fx_type == SynthFxType::Compressor {
                state.configure(&self.modules[index].values);
            }
            if let Some(compander) = state.compander.as_mut() {
                compander.reset();
            }
        }
        for (index, state) in self.multibands.iter_mut().enumerate() {
            if self.modules[index].fx_type == SynthFxType::Multiband {
                state.configure(&self.modules[index].values);
            }
            if let Some(compressor) = state.compressor.as_mut() {
                compressor.reset();
            }
        }
        for state in &mut self.bodes {
            state.reset();
        }
        for state in self.hyperds.iter_mut().flatten() {
            state.reset();
        }
        for state in &mut self.delays {
            state.reset();
        }
        for state in &mut self.reverbs {
            state.reset();
        }
        for state in &mut self.choruses {
            state.reset();
        }
        for state in &mut self.flangers {
            state.reset();
        }
        for state in &mut self.bode_delays {
            state.reset();
        }
        for state in &mut self.convolutions {
            state.reset();
        }
        for delay in self.branch_delays.iter_mut().flatten() {
            delay.reset();
        }
        self.direct_delay.reset();
        self.input_silence = u64::MAX;
        self.refresh_timing();
    }

    /// Current live value of one native parameter. `None` when the module or
    /// parameter does not exist, which makes stale routes harmless.
    pub fn module_value(&self, index: usize, name: &str) -> Option<f64> {
        if index >= self.count {
            return None;
        }
        let module = &self.modules[index];
        let slot = fx_param_slot(module.fx_type, name)?;
        Some(module.values[slot])
    }

    /// Update one live parameter without touching its base value. Structural
    /// parameters (convolution IR size, crossover geometry, router counts,
    /// import range flags) are rejected so audio-thread modulation never
    /// triggers allocations or IR rebuilds.
    pub fn set_module_param(&mut self, index: usize, name: &str, value: f64) {
        if !value.is_finite() || index >= self.count {
            return;
        }
        let module = &mut self.modules[index];
        let Some(LiveFxParameter::Scalar(slot)) = live_fx_parameter(module.fx_type, name) else {
            return;
        };
        if module.values[slot] != value && affects_rack_timing(name) {
            module.timing_modulated = true;
            self.timing_dirty = true;
        }
        module.values[slot] = value;
    }

    /// Whether a native parameter can change while the rack stays prepared.
    pub fn supports_live_parameter(fx_type: SynthFxType, name: &str) -> bool {
        live_fx_parameter(fx_type, name).is_some()
    }

    /// Copy one scalar from the patch, keeping the prepared state and layout.
    pub fn sync_live_parameter(&mut self, index: usize, name: &str, module: &SynthFx) {
        let Some(current) = self.modules[..self.count].get_mut(index) else {
            return;
        };
        if current.fx_type != module.fx_type {
            return;
        }
        match live_fx_parameter(current.fx_type, name) {
            Some(LiveFxParameter::Enabled) => current.enabled = module.enabled,
            Some(LiveFxParameter::Scalar(slot)) => {
                // The load path takes the last finite entry for repeated keys.
                if let Some((_, value)) = module
                    .params
                    .iter()
                    .rev()
                    .find(|(key, value)| key == name && value.is_finite())
                {
                    current.base_values[slot] = *value;
                }
            }
            None => return,
        }
        self.reset_modulation();
        let module = &self.modules[index];
        match module.fx_type {
            SynthFxType::Multiband => self.multibands[index].configure(&module.values),
            SynthFxType::Compressor => self.compressors[index].configure(&module.values),
            _ => {}
        }
        self.refresh_timing();
    }

    /// Prepare a patch's topology and copy its parameter palette. Call this on
    /// the load/edit path before publishing a rack to the audio callback. Adding
    /// modules can allocate their independent state; removed slots retain their
    /// storage for reuse. A topology change resets runtime histories, while a
    /// parameter-only update preserves them and reuses prepared storage.
    /// Live modulation uses `set_module_param` and never grows these pools.
    pub fn sync_from_patch(&mut self, fx: &[SynthFx]) {
        let count = fx.len().min(MAX_SYNTH_FX);
        let topology_changed = self.count != count
            || self.modules[..count]
                .iter()
                .zip(fx)
                .any(|(old, new)| old.fx_type != new.fx_type);
        let mut time_counts = [0usize; 6];
        // Fixed-capacity slots with a dynamic count; a five-way zip would obscure it.
        #[allow(clippy::needless_range_loop)]
        for index in 0..MAX_SYNTH_FX {
            if index < count {
                let module = &fx[index];
                let bucket = match module.fx_type {
                    SynthFxType::Delay => Some(0),
                    SynthFxType::Reverb => Some(1),
                    SynthFxType::Chorus => Some(2),
                    SynthFxType::Flanger => Some(3),
                    SynthFxType::Bode => Some(4),
                    SynthFxType::Conv => Some(5),
                    _ => None,
                };
                let time_slot = match bucket {
                    Some(bucket) => {
                        let slot = time_counts[bucket];
                        time_counts[bucket] += 1;
                        slot
                    }
                    None => 0,
                };
                if self.modules[index].fx_type != module.fx_type {
                    if let Some(drive) = self.drives[index].as_mut() {
                        drive.reset();
                    }
                    if let Some(hyperd) = self.hyperds[index].as_mut() {
                        hyperd.reset();
                    }
                    if let Some(distortion) = self.distortions[index].as_mut() {
                        distortion.reset();
                    }
                    self.multibands[index].compressor = None;
                    self.compressors[index].compander = None;
                }
                match module.fx_type {
                    SynthFxType::Drive => {
                        self.drives[index].get_or_insert_with(|| Box::new(DriveState::new()));
                    }
                    SynthFxType::Distortion => {
                        self.distortions[index]
                            .get_or_insert_with(|| Box::new(DistortionState::new()));
                    }
                    SynthFxType::HyperD => {
                        self.hyperds[index].get_or_insert_with(|| Box::new(HyperDState::new()));
                    }
                    _ => {}
                }
                self.modules[index] = FxModule::from_patch(module, time_slot);
                self.modules[index].seconds_per_quarter = 60.0 / self.tempo;
            } else {
                self.modules[index] = FxModule::default();
            }
        }
        // Exact per-type occurrence slots are bounded by MAX_SYNTH_FX. Grow
        // only the type that needs a new instance and retain every prior slot.
        self.delays
            .resize_with(time_counts[0].max(self.delays.len()), DelayState::new);
        self.reverbs
            .resize_with(time_counts[1].max(self.reverbs.len()), ReverbState::new);
        self.choruses
            .resize_with(time_counts[2].max(self.choruses.len()), ChorusState::new);
        self.flangers
            .resize_with(time_counts[3].max(self.flangers.len()), FlangerState::new);
        self.bode_delays
            .resize_with(time_counts[4].max(self.bode_delays.len()), BodeDelay::new);
        self.convolutions
            .resize_with(time_counts[5].max(self.convolutions.len()), ConvState::new);
        for (index, module) in fx.iter().take(count).enumerate() {
            if module.fx_type == SynthFxType::Conv {
                self.convolutions[self.modules[index].time_slot]
                    .set_impulse(module.impulse.as_ref());
            }
        }
        for convolution in &mut self.convolutions[time_counts[5]..] {
            convolution.set_impulse(None);
        }
        self.count = count;
        let layout = RackLayout::new(&self.modules[..count]);
        let topology_changed = topology_changed || self.layout != layout;
        self.layout = layout;
        self.prepare_branch_delays();
        self.prepare_filters();
        self.prepare_convolutions();
        self.prepare_multibands();
        self.prepare_compressors();
        self.prepare_time_effects(true);
        if topology_changed {
            self.reset();
        } else {
            self.refresh_timing();
        }
    }

    /// Allocate comb delay lines on the control plane only for rack filter
    /// slots configured in a comb mode (modes 16..=19).
    fn prepare_filters(&mut self) {
        for index in 0..self.count {
            let module = self.modules[index];
            if module.fx_type == SynthFxType::Filter
                && matches!(module.values[2].round() as i32, 16..=19)
            {
                self.filters[index].prepare_comb();
            }
        }
    }

    /// Live auditions can turn on a bypassed device during a held note.
    /// Offline racks only need storage for the active time effects.
    fn prepare_time_effects(&mut self, enabled: bool) {
        let sr = self.sample_rate.max(8_000.0);
        for module in &self.modules[..self.count] {
            if module.enabled != enabled {
                continue;
            }
            match module.fx_type {
                SynthFxType::Reverb => self.reverbs[module.time_slot].prepare(sr),
                SynthFxType::Delay => self.delays[module.time_slot].prepare(sr),
                _ => {}
            }
        }
    }

    /// Keep each convolution state's generated IR in step with its module. It
    /// only runs when the sample rate or selected size changed.
    fn prepare_convolutions(&mut self) {
        let sr = self.sample_rate.max(8_000.0);
        for index in 0..self.count {
            let module = self.modules[index];
            if module.fx_type == SynthFxType::Conv {
                let preset = conv_preset_for_size(module.values[0]);
                let decay = module.values[CONV_DECAY_SLOT];
                self.convolutions[module.time_slot].prepare(sr, preset, decay);
            }
        }
    }

    /// Allocate and configure each multiband device from its current palette.
    fn prepare_multibands(&mut self) {
        let sr = self.sample_rate.max(8_000.0).round() as u32;
        for index in 0..self.count {
            let module = self.modules[index];
            if module.fx_type == SynthFxType::Multiband {
                self.multibands[index].ensure(sr);
                self.multibands[index].configure(&module.values);
            }
        }
    }

    /// Allocate and configure each three-band compander on the load path.
    fn prepare_compressors(&mut self) {
        let sr = self.sample_rate.max(8_000.0).round() as u32;
        for index in 0..self.count {
            let module = self.modules[index];
            if module.fx_type == SynthFxType::Compressor {
                self.compressors[index].prepare(sr);
                self.compressors[index].configure(&module.values);
            }
        }
    }

    /// Algorithmic latency of the enabled rack modules, in samples. The
    /// engine reports it as the track's source latency.
    pub fn latency_samples(&self) -> usize {
        if self.timing_dirty {
            self.layout
                .measure(
                    &self.modules[..self.count],
                    self.sample_rate,
                    TimingMode::Active,
                )
                .total
                .latency
        } else {
            self.timing.total.latency
        }
    }

    /// Reserve latency alignment for a direct path at configuration time.
    pub fn prepare_direct_output(&mut self, enabled: bool) {
        self.direct_enabled = enabled;
        self.direct_delay.reset();
        if enabled {
            self.prepare_branch_delays();
        }
    }

    fn prepare_branch_delays(&mut self) {
        // Export supports up to 192 kHz. Larger negotiated rates are prepared
        // at their actual rate on the same control-plane path.
        let sr = self.sample_rate.max(192_000.0);
        let capacity = self
            .layout
            .measure(&self.modules[..self.count], sr, TimingMode::Capacity);
        if self.direct_enabled {
            self.direct_delay.prepare(capacity.total.latency);
        }
        for (delay, branch) in self
            .branch_delays
            .iter_mut()
            .flatten()
            .zip(capacity.branches.iter().flatten())
        {
            delay.prepare(branch.delay);
        }
    }

    fn refresh_timing(&mut self) {
        let timing = self.layout.measure(
            &self.modules[..self.count],
            self.sample_rate,
            TimingMode::Active,
        );
        for ((delay, previous), next) in self
            .branch_delays
            .iter_mut()
            .flatten()
            .zip(self.timing.branches.iter().flatten())
            .zip(timing.branches.iter().flatten())
        {
            if previous != next {
                delay.reset();
            }
        }
        if timing.total.latency != self.timing.total.latency {
            self.direct_delay.reset();
        }
        self.tail_samples = timing.total.bounded_duration(self.sample_rate) as u64;
        self.timing = timing;
        self.timing_dirty = false;
    }

    /// Prepare the rack for the output rate before publishing a live instrument.
    pub fn prepare_live(&mut self, sample_rate: f64) {
        self.prepare_sample_rate(sample_rate);
        self.prepare_filters();
        self.prepare_branch_delays();
        self.prepare_time_effects(false);
    }

    fn prepare_sample_rate(&mut self, sample_rate: f64) {
        let sr = sample_rate.max(8_000.0);
        if (self.sample_rate - sr).abs() > 0.5 {
            self.sample_rate = sr;
            self.prepare_convolutions();
            self.prepare_multibands();
            self.prepare_compressors();
            self.prepare_time_effects(true);
            self.refresh_timing();
        }
    }

    /// Real-time sample-rate update: updates prepared processors in place with
    /// zero heap allocations, never constructing missing boxes or regenerating IRs.
    fn update_sample_rate_rt(&mut self, sample_rate: f64) {
        let sr = sample_rate.max(8_000.0);
        if (self.sample_rate - sr).abs() <= 0.5 {
            return;
        }
        self.sample_rate = sr;
        let rate = sr.round() as u32;
        for index in 0..self.count {
            let module = self.modules[index];
            match module.fx_type {
                SynthFxType::Reverb => self.reverbs[module.time_slot].prepare(sr),
                SynthFxType::Delay => self.delays[module.time_slot].set_sample_rate_rt(sr),
                SynthFxType::Compressor => self.compressors[index].set_sample_rate_rt(rate),
                SynthFxType::Multiband => self.multibands[index].set_sample_rate_rt(rate),
                _ => {}
            }
        }
        self.refresh_timing();
    }

    /// Process one stereo sample. Returns the input untouched when the chain is
    /// empty so a patch without FX is bit-identical to the pre-rack engine.
    pub fn process(&mut self, left: f64, right: f64, sample_rate: f64) -> [f64; 2] {
        self.process_frame([left, right], None, [0.0; 2], sample_rate)
    }

    /// Feed independent stereo signals into the first parallel rack's send branches.
    pub fn process_with_sends(
        &mut self,
        main: [f64; 2],
        sends: [[f64; 2]; 2],
        direct: [f64; 2],
        sample_rate: f64,
    ) -> [f64; 2] {
        self.process_frame(main, Some(sends), direct, sample_rate)
    }

    /// Process a stereo block in place without heap allocation. Sub-blocks up
    /// to [`FX_BLOCK_SIZE`] keep each effect's state hot in cache and batch
    /// linear-phase multiband crossovers.
    pub fn process_block(&mut self, frames: &mut [[f64; 2]], sample_rate: f64) {
        if frames.is_empty() || self.count == 0 {
            return;
        }
        let sr = sample_rate.max(8_000.0);
        self.update_sample_rate_rt(sr);
        if self.timing_dirty {
            self.refresh_timing();
        }
        for chunk in frames.chunks_mut(FX_BLOCK_SIZE) {
            for frame in chunk.iter_mut() {
                *frame = sanitize_frame(*frame);
                if *frame != [0.0; 2] {
                    self.input_silence = 0;
                } else {
                    self.input_silence = self.input_silence.saturating_add(1);
                }
            }
            self.process_range_block(0, self.count, chunk, sr, 0);
        }
    }

    /// Process a stereo block with parallel send buses and direct-out bypass.
    pub fn process_block_with_sends(
        &mut self,
        main: &mut [[f64; 2]],
        sends: &[[[f64; 2]; 2]],
        direct: &[[f64; 2]],
        sample_rate: f64,
    ) {
        debug_assert_eq!(main.len(), sends.len());
        debug_assert_eq!(main.len(), direct.len());
        if main.is_empty() {
            return;
        }
        if self.count == 0 {
            if self.direct_enabled {
                for (m, d) in main.iter_mut().zip(direct) {
                    m[0] += d[0];
                    m[1] += d[1];
                }
            }
            return;
        }
        let sr = sample_rate.max(8_000.0);
        self.update_sample_rate_rt(sr);
        if self.timing_dirty {
            self.refresh_timing();
        }
        let mut offset = 0;
        while offset < main.len() {
            let len = (main.len() - offset).min(FX_BLOCK_SIZE);
            let main_chunk = &mut main[offset..offset + len];
            let sends_chunk = &sends[offset..offset + len];
            let direct_chunk = &direct[offset..offset + len];
            for i in 0..len {
                main_chunk[i] = sanitize_frame(main_chunk[i]);
                let s0 = sanitize_frame(sends_chunk[i][0]);
                let s1 = sanitize_frame(sends_chunk[i][1]);
                let d = sanitize_frame(direct_chunk[i]);
                if main_chunk[i] != [0.0; 2] || d != [0.0; 2] || s0 != [0.0; 2] || s1 != [0.0; 2] {
                    self.input_silence = 0;
                } else {
                    self.input_silence = self.input_silence.saturating_add(1);
                }
            }
            let start = if self.modules[0].fx_type == SynthFxType::ParallelRack {
                if self.modules[0].enabled {
                    let mut branch_inputs = [[[0.0; 2]; FX_BLOCK_SIZE]; PARALLEL_BRANCHES];
                    for i in 0..len {
                        branch_inputs[0][i] = main_chunk[i];
                        branch_inputs[1][i] = sanitize_frame(sends_chunk[i][0]);
                        branch_inputs[2][i] = sanitize_frame(sends_chunk[i][1]);
                    }
                    self.process_parallel_block(0, &mut branch_inputs, main_chunk, sr, 0);
                }
                self.layout.0[0].end
            } else {
                0
            };
            self.process_range_block(start, self.count, main_chunk, sr, 0);
            if self.direct_enabled {
                let delay = self.timing.total.latency;
                for (m, &d) in main_chunk.iter_mut().zip(direct_chunk) {
                    let d = sanitize_frame(d);
                    let delayed = self.direct_delay.process((d[0], d[1]), delay);
                    m[0] += delayed.0;
                    m[1] += delayed.1;
                }
            }
            offset += len;
        }
    }

    fn process_frame(
        &mut self,
        main: [f64; 2],
        sends: Option<[[f64; 2]; 2]>,
        direct: [f64; 2],
        sample_rate: f64,
    ) -> [f64; 2] {
        if self.count == 0 {
            return if self.direct_enabled {
                [main[0] + direct[0], main[1] + direct[1]]
            } else {
                main
            };
        }
        let sr = sample_rate.max(8_000.0);
        self.update_sample_rate_rt(sr);
        if self.timing_dirty {
            self.refresh_timing();
        }
        let main = sanitize_frame(main);
        let direct = sanitize_frame(direct);
        let sends = sends.map(|[s0, s1]| [sanitize_frame(s0), sanitize_frame(s1)]);
        if main != [0.0; 2]
            || direct != [0.0; 2]
            || sends.is_some_and(|sends| sends != [[0.0; 2]; 2])
        {
            self.input_silence = 0;
        } else {
            self.input_silence = self.input_silence.saturating_add(1);
        }
        let (start, left, right) = if let Some([send1, send2]) = sends
            && self.modules[0].fx_type == SynthFxType::ParallelRack
        {
            let (left, right) = if self.modules[0].enabled {
                self.process_parallel(0, [main, send1, send2], sr)
            } else {
                (main[0], main[1])
            };
            (self.layout.0[0].end, left, right)
        } else {
            (0, main[0], main[1])
        };
        let (left, right) = self.process_range(start, self.count, left, right, sr);
        if self.direct_enabled {
            let direct = self
                .direct_delay
                .process((direct[0], direct[1]), self.timing.total.latency);
            [left + direct.0, right + direct.1]
        } else {
            [left, right]
        }
    }

    #[inline]
    fn raw_level_out(module: &FxModule) -> f64 {
        if module.level_out_slot < MAX_FX_VALUE_SLOTS {
            module.values[module.level_out_slot]
        } else {
            1.0
        }
    }

    #[inline]
    fn smoothed_level_out(&mut self, index: usize, sr: f64) -> f64 {
        let target = Self::raw_level_out(&self.modules[index]);
        self.level_out_smoothers[index].next(target, SMOOTH_GAIN_S, sr)
    }

    fn apply_level_out_block(&mut self, index: usize, block: &mut [[f64; 2]], sr: f64) {
        let target = Self::raw_level_out(&self.modules[index]);
        let smoother = &mut self.level_out_smoothers[index];
        if !smoother.initialized {
            let g = smoother.next(target, SMOOTH_GAIN_S, sr);
            if g != 1.0 {
                for frame in block.iter_mut() {
                    frame[0] *= g;
                    frame[1] *= g;
                }
            }
            return;
        }
        if smoother.is_settled(target) {
            if target != 1.0 {
                for frame in block.iter_mut() {
                    frame[0] *= target;
                    frame[1] *= target;
                }
            }
            return;
        }
        for frame in block.iter_mut() {
            let g = smoother.next(target, SMOOTH_GAIN_S, sr);
            frame[0] *= g;
            frame[1] *= g;
        }
    }

    /// Run one non-splitter module by disjoint field borrows (avoiding per-sample
    /// copies of `FxModule`), including its post-mix output trim.
    fn process_module(&mut self, index: usize, left: f64, right: f64, sr: f64) -> (f64, f64) {
        let module = &self.modules[index];
        let values = &module.values;
        let time_slot = module.time_slot;
        let (next_left, next_right) = match module.fx_type {
            SynthFxType::Drive => match self.drives[index].as_mut() {
                Some(state) => state.process(left, right, values, sr),
                None => (left, right),
            },
            SynthFxType::Distortion => match self.distortions[index].as_mut() {
                Some(state) => state.process(left, right, values, sr),
                None => (left, right),
            },
            SynthFxType::Compressor => self.compressors[index].process(left, right, values),
            SynthFxType::Eq3 => self.equalizers[index].process(left, right, values, sr),
            SynthFxType::Phaser => self.phasers[index].process(left, right, values, sr),
            SynthFxType::Filter => self.filters[index].process(left, right, values, sr, module),
            SynthFxType::Utils => self.utils[index].process(left, right, values, sr),
            SynthFxType::Delay => self.delays[time_slot].process(left, right, module, sr),
            SynthFxType::Reverb => self.reverbs[time_slot].process(left, right, module, sr),
            SynthFxType::Chorus => self.choruses[time_slot].process(left, right, values, sr),
            SynthFxType::Flanger => self.flangers[time_slot].process(left, right, values, sr),
            SynthFxType::HyperD => match self.hyperds[index].as_mut() {
                Some(state) => state.process(left, right, values, sr),
                None => (left, right),
            },
            SynthFxType::Conv => self.convolutions[time_slot].process(left, right, values, sr),
            SynthFxType::Multiband => self.multibands[index].process(left, right, values, sr),
            SynthFxType::Bode => {
                self.bodes[index].process(&mut self.bode_delays[time_slot], left, right, values, sr)
            }
            // Routers are consumed by `process_range`, never here.
            SynthFxType::Split
            | SynthFxType::Split3
            | SynthFxType::SplitMs
            | SynthFxType::ParallelRack => (left, right),
        };
        let level_out = self.smoothed_level_out(index, sr);
        (next_left * level_out, next_right * level_out)
    }

    fn process_module_block(&mut self, index: usize, block: &mut [[f64; 2]], sr: f64) {
        let module = &self.modules[index];
        let values = &module.values;
        let time_slot = module.time_slot;
        match module.fx_type {
            SynthFxType::Drive => {
                if let Some(state) = self.drives[index].as_mut() {
                    for frame in block.iter_mut() {
                        let (l, r) = state.process(frame[0], frame[1], values, sr);
                        frame[0] = l;
                        frame[1] = r;
                    }
                }
            }
            SynthFxType::Distortion => {
                if let Some(state) = self.distortions[index].as_mut() {
                    for frame in block.iter_mut() {
                        let (l, r) = state.process(frame[0], frame[1], values, sr);
                        frame[0] = l;
                        frame[1] = r;
                    }
                }
            }
            SynthFxType::Compressor => self.compressors[index].process_block(block, values),
            SynthFxType::Eq3 => {
                let eq = &mut self.equalizers[index];
                for frame in block.iter_mut() {
                    let (l, r) = eq.process(frame[0], frame[1], values, sr);
                    frame[0] = l;
                    frame[1] = r;
                }
            }
            SynthFxType::Phaser => {
                let phaser = &mut self.phasers[index];
                for frame in block.iter_mut() {
                    let (l, r) = phaser.process(frame[0], frame[1], values, sr);
                    frame[0] = l;
                    frame[1] = r;
                }
            }
            SynthFxType::Filter => {
                let filter = &mut self.filters[index];
                for frame in block.iter_mut() {
                    let (l, r) = filter.process(frame[0], frame[1], values, sr, module);
                    frame[0] = l;
                    frame[1] = r;
                }
            }
            SynthFxType::Utils => {
                let utils = &mut self.utils[index];
                for frame in block.iter_mut() {
                    let (l, r) = utils.process(frame[0], frame[1], values, sr);
                    frame[0] = l;
                    frame[1] = r;
                }
            }
            SynthFxType::Delay => {
                let delay = &mut self.delays[time_slot];
                for frame in block.iter_mut() {
                    let (l, r) = delay.process(frame[0], frame[1], module, sr);
                    frame[0] = l;
                    frame[1] = r;
                }
            }
            SynthFxType::Reverb => {
                let reverb = &mut self.reverbs[time_slot];
                for frame in block.iter_mut() {
                    let (l, r) = reverb.process(frame[0], frame[1], module, sr);
                    frame[0] = l;
                    frame[1] = r;
                }
            }
            SynthFxType::Chorus => {
                let chorus = &mut self.choruses[time_slot];
                for frame in block.iter_mut() {
                    let (l, r) = chorus.process(frame[0], frame[1], values, sr);
                    frame[0] = l;
                    frame[1] = r;
                }
            }
            SynthFxType::Flanger => {
                let flanger = &mut self.flangers[time_slot];
                for frame in block.iter_mut() {
                    let (l, r) = flanger.process(frame[0], frame[1], values, sr);
                    frame[0] = l;
                    frame[1] = r;
                }
            }
            SynthFxType::HyperD => {
                if let Some(state) = self.hyperds[index].as_mut() {
                    for frame in block.iter_mut() {
                        let (l, r) = state.process(frame[0], frame[1], values, sr);
                        frame[0] = l;
                        frame[1] = r;
                    }
                }
            }
            SynthFxType::Conv => {
                let conv = &mut self.convolutions[time_slot];
                for frame in block.iter_mut() {
                    let (l, r) = conv.process(frame[0], frame[1], values, sr);
                    frame[0] = l;
                    frame[1] = r;
                }
            }
            SynthFxType::Multiband => self.multibands[index].process_block(block, values, sr),
            SynthFxType::Bode => {
                let bode = &mut self.bodes[index];
                let delay = &mut self.bode_delays[time_slot];
                for frame in block.iter_mut() {
                    let (l, r) = bode.process(delay, frame[0], frame[1], values, sr);
                    frame[0] = l;
                    frame[1] = r;
                }
            }
            SynthFxType::Split
            | SynthFxType::Split3
            | SynthFxType::SplitMs
            | SynthFxType::ParallelRack => {}
        }
        self.apply_level_out_block(index, block, sr);
    }

    fn process_range_block(
        &mut self,
        start: usize,
        end: usize,
        block: &mut [[f64; 2]],
        sr: f64,
        depth: usize,
    ) {
        if depth >= 8 {
            for frame in block.iter_mut() {
                let (l, r) = self.process_range(start, end, frame[0], frame[1], sr);
                frame[0] = l;
                frame[1] = r;
            }
            return;
        }
        let mut index = start;
        while index < end {
            let next = self.layout.0[index].end;
            let module = &self.modules[index];
            if module.enabled {
                match module.fx_type {
                    SynthFxType::Split => self.process_split_block(index, block, sr, depth),
                    SynthFxType::Split3 => self.process_split3_block(index, block, sr, depth),
                    SynthFxType::SplitMs => self.process_split_ms_block(index, block, sr, depth),
                    SynthFxType::ParallelRack => {
                        let len = block.len();
                        let mut inputs = [[[0.0; 2]; FX_BLOCK_SIZE]; PARALLEL_BRANCHES];
                        for branch in &mut inputs {
                            branch[..len].copy_from_slice(block);
                        }
                        self.process_parallel_block(index, &mut inputs, block, sr, depth);
                    }
                    _ => self.process_module_block(index, block, sr),
                }
            }
            index = next;
        }
    }

    fn process_branch_block(
        &mut self,
        index: usize,
        band: usize,
        block: &mut [[f64; 2]],
        sr: f64,
        depth: usize,
    ) {
        let timing = self.timing.branches[index][band];
        if !timing.audible {
            block.fill([0.0; 2]);
            return;
        }
        let module = &self.modules[index];
        let (_, gain) = branch_controls(module, band);
        let is_send = module.fx_type == SynthFxType::ParallelRack;
        if is_send && gain != 1.0 {
            for frame in block.iter_mut() {
                frame[0] *= gain;
                frame[1] *= gain;
            }
        }
        let branch = self.layout.0[index].branches[band];
        if !timing.bypass {
            self.process_range_block(branch.start, branch.end, block, sr, depth + 1);
        }
        let delay = &mut self.branch_delays[index][band];
        if timing.delay > 0 {
            for frame in block.iter_mut() {
                let (l, r) = delay.process((frame[0], frame[1]), timing.delay);
                frame[0] = l;
                frame[1] = r;
            }
        }
        if !is_send && gain != 1.0 {
            for frame in block.iter_mut() {
                frame[0] *= gain;
                frame[1] *= gain;
            }
        }
    }

    fn process_split_block(&mut self, index: usize, block: &mut [[f64; 2]], sr: f64, depth: usize) {
        let len = block.len();
        let freq = self.modules[index].values[SPLIT_FREQ]
            .clamp(20.0, 20_000.0)
            .min(sr * 0.45);
        let mut low = [[0.0; 2]; FX_BLOCK_SIZE];
        let mut high = [[0.0; 2]; FX_BLOCK_SIZE];
        let xover = &mut self.crossovers[index];
        for i in 0..len {
            let (l, h) = xover.split_2(block[i][0], block[i][1], freq, sr);
            low[i] = l;
            high[i] = h;
        }
        self.process_branch_block(index, 0, &mut low[..len], sr, depth);
        self.process_branch_block(index, 1, &mut high[..len], sr, depth);
        for i in 0..len {
            block[i] = [low[i][0] + high[i][0], low[i][1] + high[i][1]];
        }
        self.apply_level_out_block(index, block, sr);
    }

    fn process_split3_block(
        &mut self,
        index: usize,
        block: &mut [[f64; 2]],
        sr: f64,
        depth: usize,
    ) {
        let len = block.len();
        let values = &self.modules[index].values;
        let freq1 = values[SPLIT3_FREQ].clamp(20.0, 20_000.0).min(sr * 0.45);
        let freq2 = values[SPLIT3_FREQ2].clamp(20.0, 20_000.0).min(sr * 0.45);
        let freq2 = if freq2 <= freq1 {
            (freq1 * 1.01).min(sr * 0.45)
        } else {
            freq2
        };
        let mut low = [[0.0; 2]; FX_BLOCK_SIZE];
        let mut mid = [[0.0; 2]; FX_BLOCK_SIZE];
        let mut high = [[0.0; 2]; FX_BLOCK_SIZE];
        let xover = &mut self.crossovers[index];
        for i in 0..len {
            let (l, m, h) = xover.split_3(block[i][0], block[i][1], freq1, freq2, sr);
            low[i] = l;
            mid[i] = m;
            high[i] = h;
        }
        self.process_branch_block(index, 0, &mut low[..len], sr, depth);
        self.process_branch_block(index, 1, &mut mid[..len], sr, depth);
        self.process_branch_block(index, 2, &mut high[..len], sr, depth);
        for i in 0..len {
            block[i] = [
                low[i][0] + mid[i][0] + high[i][0],
                low[i][1] + mid[i][1] + high[i][1],
            ];
        }
        self.apply_level_out_block(index, block, sr);
    }

    fn process_split_ms_block(
        &mut self,
        index: usize,
        block: &mut [[f64; 2]],
        sr: f64,
        depth: usize,
    ) {
        let len = block.len();
        let mut mid = [[0.0; 2]; FX_BLOCK_SIZE];
        let mut side = [[0.0; 2]; FX_BLOCK_SIZE];
        for i in 0..len {
            let m = (block[i][0] + block[i][1]) * 0.5;
            let s = (block[i][0] - block[i][1]) * 0.5;
            mid[i] = [m, m];
            side[i] = [s, s];
        }
        self.process_branch_block(index, 0, &mut mid[..len], sr, depth);
        self.process_branch_block(index, 1, &mut side[..len], sr, depth);
        for i in 0..len {
            block[i] = [mid[i][0] + side[i][0], mid[i][1] - side[i][1]];
        }
        self.apply_level_out_block(index, block, sr);
    }

    fn process_parallel_block(
        &mut self,
        index: usize,
        inputs: &mut [[[f64; 2]; FX_BLOCK_SIZE]; PARALLEL_BRANCHES],
        output: &mut [[f64; 2]],
        sr: f64,
        depth: usize,
    ) {
        let len = output.len();
        output.fill([0.0; 2]);
        for (band, branch_buf) in inputs.iter_mut().enumerate() {
            self.process_branch_block(index, band, &mut branch_buf[..len], sr, depth);
            let trim = if band == 0 {
                1.0
            } else {
                self.modules[index].values[PARALLEL_RETURNS[band - 1]]
            };
            for i in 0..len {
                output[i][0] += branch_buf[i][0] * trim;
                output[i][1] += branch_buf[i][1] * trim;
            }
        }
        self.apply_level_out_block(index, output, sr);
    }

    /// Walk a prepared serial span. Skipping a disabled router also skips its
    /// children, and the next sibling starts at the same layout boundary.
    fn process_range(
        &mut self,
        start: usize,
        end: usize,
        left: f64,
        right: f64,
        sr: f64,
    ) -> (f64, f64) {
        let mut left = left;
        let mut right = right;
        let mut index = start;
        while index < end {
            let next = self.layout.0[index].end;
            let module = &self.modules[index];
            if module.enabled {
                (left, right) = match module.fx_type {
                    SynthFxType::Split => self.process_split(index, left, right, sr),
                    SynthFxType::Split3 => self.process_split3(index, left, right, sr),
                    SynthFxType::SplitMs => self.process_split_ms(index, left, right, sr),
                    SynthFxType::ParallelRack => {
                        self.process_parallel(index, [[left, right]; 3], sr)
                    }
                    _ => self.process_module(index, left, right, sr),
                };
            }
            index = next;
        }
        (left, right)
    }

    fn process_branch(
        &mut self,
        index: usize,
        band: usize,
        input: (f64, f64),
        sr: f64,
    ) -> (f64, f64) {
        let timing = self.timing.branches[index][band];
        if !timing.audible {
            return (0.0, 0.0);
        }
        let module = &self.modules[index];
        let (_, gain) = branch_controls(module, band);
        let is_send = module.fx_type == SynthFxType::ParallelRack;
        let (left, right) = if is_send {
            (input.0 * gain, input.1 * gain)
        } else {
            input
        };
        let branch = self.layout.0[index].branches[band];
        let output = if timing.bypass {
            (left, right)
        } else {
            self.process_range(branch.start, branch.end, left, right, sr)
        };
        let (left, right) = self.branch_delays[index][band].process(output, timing.delay);
        // Split gains trim the return. Parallel gains scale the send.
        if is_send {
            (left, right)
        } else {
            (left * gain, right * gain)
        }
    }

    fn process_split(&mut self, index: usize, left: f64, right: f64, sr: f64) -> (f64, f64) {
        let values = &self.modules[index].values;
        let freq = values[SPLIT_FREQ].clamp(20.0, 20_000.0).min(sr * 0.45);
        let (lows, highs) = self.crossovers[index].split_2(left, right, freq, sr);
        let low = self.process_branch(index, 0, (lows[0], lows[1]), sr);
        let high = self.process_branch(index, 1, (highs[0], highs[1]), sr);
        let level_out = self.smoothed_level_out(index, sr);
        ((low.0 + high.0) * level_out, (low.1 + high.1) * level_out)
    }

    fn process_split3(&mut self, index: usize, left: f64, right: f64, sr: f64) -> (f64, f64) {
        let values = &self.modules[index].values;
        let freq1 = values[SPLIT3_FREQ].clamp(20.0, 20_000.0).min(sr * 0.45);
        let freq2 = values[SPLIT3_FREQ2].clamp(20.0, 20_000.0).min(sr * 0.45);
        let freq2 = if freq2 <= freq1 {
            (freq1 * 1.01).min(sr * 0.45)
        } else {
            freq2
        };
        let (lows, mids, highs) = self.crossovers[index].split_3(left, right, freq1, freq2, sr);
        let low = self.process_branch(index, 0, (lows[0], lows[1]), sr);
        let mid = self.process_branch(index, 1, (mids[0], mids[1]), sr);
        let high = self.process_branch(index, 2, (highs[0], highs[1]), sr);
        let level_out = self.smoothed_level_out(index, sr);
        (
            (low.0 + mid.0 + high.0) * level_out,
            (low.1 + mid.1 + high.1) * level_out,
        )
    }

    fn process_split_ms(&mut self, index: usize, left: f64, right: f64, sr: f64) -> (f64, f64) {
        let mid = (left + right) * 0.5;
        let side = (left - right) * 0.5;
        let mid = self.process_branch(index, 0, (mid, mid), sr);
        let side = self.process_branch(index, 1, (side, side), sr);
        let level_out = self.smoothed_level_out(index, sr);
        ((mid.0 + side.0) * level_out, (mid.1 - side.1) * level_out)
    }

    fn process_parallel(
        &mut self,
        index: usize,
        inputs: [[f64; 2]; PARALLEL_BRANCHES],
        sr: f64,
    ) -> (f64, f64) {
        let mut out = (0.0, 0.0);
        for (band, [left, right]) in inputs.into_iter().enumerate() {
            let branch = self.process_branch(index, band, (left, right), sr);
            // Trim the return after the effects. Moving this gain to the
            // send would change the drive into nonlinear processors.
            let trim = if band == 0 {
                1.0
            } else {
                self.modules[index].values[PARALLEL_RETURNS[band - 1]]
            };
            out.0 += branch.0 * trim;
            out.1 += branch.1 * trim;
        }
        let level_out = self.smoothed_level_out(index, sr);
        (out.0 * level_out, out.1 * level_out)
    }
}

#[cfg(test)]
mod test_alloc;
#[cfg(test)]
mod tests;
