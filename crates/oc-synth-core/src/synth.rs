//! Native polyphonic synthesizer used by the built-in instrument backend.
//!
//! The parameter names in [`SynthPatch`] are a versioned project-file ABI. Keep
//! existing names and meanings stable when adding future modulation features.
//!
//! Threading: [`OpenSynth`] is single-threaded; track parallelism lives in the
//! renderer, not in the audio callback.

use self::lfo_rate_modulation::{LfoClockRate, LfoControlModulation, LfoRateModulation};
pub use self::lfo_rate_modulation::{LfoRateState, LfoSyncGrid};
use self::macro_modulation::MacroModulation;
use self::matrix_targets::{
    EnvelopeModulation, EnvelopeRouteGroup, OscillatorModulation, UnisonDetune,
};
use crate::midi_event::{MidiEvent, MidiMessage};
use crate::sampler::{PreparedSampler, SamplePool};
use oc_device_schema::midi::DEFAULT_BEND_RANGE_SEMITONES;
use oc_device_schema::synth::{
    AMPLITUDE_FRACTION, BIPOLAR_MODULATION, FILTER_CUTOFF_HZ, FILTER_OUTPUT_LEVEL,
    FILTER_RUNTIME_BOUNDS, FX_OUTPUT_GAIN_MAX, LFO_RATE_HZ, MOD_ROUTE_PITCH_RANGE,
    NATIVE_PITCH_OFFSET, OSC_KEY_RANGE, OSC_VELOCITY_RANGE, OUTPUT_FADER, STEP_RATE_HZ,
    TUNING_FINE, TUNING_REFERENCE_HZ, TUNING_TRANSPOSE, UNISON_DETUNE_HALF_SPAN, UNIT_FRACTION,
};
use oc_dsl::ast::ParamValue;
use oc_dsl::timing::{PROJECT_TEMPO_BPM, valid_tempo};
use oc_dsp::kernel::{HALF_BAND_CENTER, half_band_kernel, kaiser, sinc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::f64::consts::TAU;
use std::sync::Arc;
use std::sync::OnceLock;

/// Built-in OpenSynth plugin id.
pub const PLUGIN_ID: &str = "builtin.open_synth";
/// Parameter that carries the engine's per-patch loudness trim, in dB.
pub const LOUDNESS_TRIM_PARAM: &str = "output.loudness_trim_db";
/// Allocation-free arpeggiator lanes.
pub mod arpeggiator;
mod channel_symmetry;
mod comb;
/// Portable patch documents.
pub mod document;
/// Filter identifier mapping.
pub mod filter_id;
/// Granular source oscillator.
pub mod granular;
mod mpe;
use mpe::MpeParameter;
pub use mpe::{MpeConfig, MpeConfigError, MpeMemberRange};
/// Deterministic noise helpers.
pub mod random;
/// Spectral source oscillator.
pub mod spectral;
pub use oc_synth_fx as fx;
pub use oc_synth_fx::{SynthFx, SynthFxType};
#[cfg(test)]
mod filter_response;
#[cfg(test)]
mod levels;
mod lfo_point_modulation;
mod noise_sample;
pub use self::noise_sample::NoiseSample;
use self::noise_sample::NoiseSampleCursor;
mod lfo_rate_modulation;
pub use self::lfo_point_modulation::{LFO_POINT_BUSES, LfoPointAssignment, LfoPointAxis};
use self::lfo_point_modulation::{LfoPointModulation, PointOffsets};
mod macro_modulation;
pub use macro_modulation::{MacroRouteError, MacroRouteGraph};
mod matrix_targets;
mod note_ratio;
pub use self::note_ratio::NoteRatioPitch;
mod note_window;
mod preview;
mod sub_osc;
mod sub_shapes;
mod voice_fx_routing;
#[cfg(test)]
mod warp_attribution;
#[cfg(test)]
mod warp_laws;
mod warp_mod;
pub use note_window::{NoteProgramBounds, try_render_note_window};
pub use preview::{
    DEFAULT_PREVIEW_SAMPLES, MAX_PREVIEW_SAMPLES, PREVIEW_NOTE, PREVIEW_PREROLL,
    PREVIEW_SAMPLE_RATE, WaveformPreview, WaveformPreviewer, waveform_preview,
};
pub use sub_osc::SubShape;
use voice_fx_routing::{SendLevels, VoiceFxFrame};
pub use voice_fx_routing::{
    VoiceFxRoute, VoiceFxRouting, VoiceOutput, VoiceSendBus, VoiceSendTap, VoiceSendTarget,
};
/// Maximum simultaneous OpenSynth voices.
pub const MAX_VOICES: usize = 32;
/// Most per-voice traces one preview returns; the rest are summed only.
const MAX_PREVIEW_TRACES: usize = 8;
const MPE_UNASSIGNED: u8 = u8::MAX;
const MPE_LOWER_ZONE: usize = 0;
const MPE_UPPER_ZONE: usize = 1;
const MAX_UNISON_VOICES: usize = 16;
const PHASE_B: usize = MAX_UNISON_VOICES;
const PHASE_C: usize = PHASE_B + 1;
const PHASE_SUB: usize = PHASE_C + 1;
const PHASE_COUNT: usize = PHASE_SUB + 1;
/// Unison pan centre compensation: keeps the summed level flat across width.
const UNISON_PAN_BASIS: f64 = 0.415_891_568_768_275_8;
pub const MAX_MOD_ROUTES: usize = 64;
/// Maximum number of FX-parameter modulation routes in a patch. FX routes are
/// evaluated at control rate, so this only bounds patch size, not audio cost.
const MAX_FX_MOD_ROUTES: usize = 64;
/// FX modulation is control-rate: parameters refresh every 32 samples. This
/// keeps a 48 kHz signal's FX sweep at ~1.5 kHz while avoiding per-sample
/// parameter lookups and leaving the voice loop untouched.
const FX_MOD_CONTROL_INTERVAL: u32 = 32;
/// Fraction of a ladder's oscillation feedback used at full resonance. A
/// four-pole cascade oscillates at a loop gain of 4, so 0.875 of it leaves the
/// loop strictly decaying and caps the peak near +18 dB.
const LADDER_FEEDBACK_MARGIN: f64 = 0.875;
/// Resolution of the warp transfer tables. 4096 points keeps interpolation
/// error far below the noise floor while staying cache-resident.
/// Shared sine table used by oscillators, the sub oscillator, ring warp and LFOs.
const SINE_TABLE_SIZE: usize = 8192;
/// Resolution of the exponential envelope-shape tables.
const ENV_TABLE_SIZE: usize = 1024;
/// Points in the shared user LFO curve; fixed so the audio path never allocates.
pub const LFO_CURVE_POINTS: usize = 256;
/// Capacity of an LFO shape; a shape stores up to this many breakpoints.
pub const LFO_SHAPE_POINTS: usize = 480;
/// Map steps per LFO cycle: 32 keeps the interpolated contour smooth at 100 Hz.
pub const LFO_CHAOS_STEPS: f64 = 32.0;
const ALL_LFO_LANES: u16 = (1 << 10) - 1;
/// Poll offline cancellation even when skipping a long rest.
const IDLE_POLL_FRAMES: usize = 16_384;
/// Sync divisions in beats per cycle: 14 octaves of straight/dotted/triplet,
/// plus one step; entry 22 is one quarter note.
pub const LFO_SYNC_DIVISIONS: [f64; 43] = sync_division_table();
/// A zero-length attack still ramps for this long, so notes start from silence.
const MIN_ENVELOPE_ATTACK_SECONDS: f64 = 0.001;
/// Longest one-pole time constant for a per-LFO `Smooth` setting, in seconds.
pub const MAX_LFO_SMOOTH_SECONDS: f64 = 0.5;
/// Longest one-pole rise/fall time for a modulation route's slew, in seconds.
const MAX_ROUTE_SLEW_SECONDS: f64 = oc_device_schema::synth::MOD_ROUTE_SLEW.max;
/// Key whose decay is the preset's `amp.decay`; damping is measured from here.
const MIDDLE_C: f64 = 60.0;
/// Holds shorter than this get the full short-note release shortening.
const SHORT_NOTE_SECONDS: f64 = 0.4;
/// `amp.damping` at 1 shortens the release by half this much per octave up.
const RELEASE_KEYTRACK: f64 = 0.6;
/// `amp.damping` at 1 halves the release of a very short note.
const RELEASE_SHORT_DEPTH: f64 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Waveform {
    Sine,
    Saw,
    Square,
    Triangle,
    Wavetable,
    // Appended after the original 0..=4 mapping; do not renumber.
    Granular,
    Spectral,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilterMode {
    LowPass,
    BandPass,
    HighPass,
    Notch,
    Peak,
    // Appended after the original 0..=4 mapping; do not renumber.
    Formant,
    MorphLpHp,
    MorphLpBpHp,
    MorphLpNotchHp,
    MorphLpPeakHp,
    MorphBpPeakNotch,
    HighPassPeak,
    DjMixer,
    BandReject,
}

/// Voice filter topology. `Svf` is the legacy 2-pole state-variable filter;
/// `Ladder1`/`Ladder3`/`Ladder` are 1/3/4-pole TPT ladders; `DirtyLadder`
/// adds per-stage saturation. Discriminants are the serialized ABI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilterModel {
    #[default]
    Svf = 0,
    /// 4-pole TPT ladder. The imported `LadderMg/Acid/EMS` modes; also the placeholder for
    /// `MgL*` until the Moog model exists.
    Ladder = 1,
    DirtyLadder = 2,
    /// Legacy 3-pole ladder; the importer does not produce it.
    Ladder3 = 3,
    /// Legacy 1-pole ladder; the importer does not produce it.
    Ladder1 = 4,
    /// First-order tap of the SVF class (imported `L6`/`H6`, 6 dB/oct).
    Svf1 = 5,
    /// Two-pole resonant core plus a first-order section (18 dB/oct).
    Svf3 = 6,
    /// Two-pole resonant core plus a two-pole Butterworth section (24 dB/oct).
    Svf4 = 7,
    /// Four-pole ladder tapped after 1, 2, 3 or 4 stages (6/12/18/24 dB/oct).
    Moog6 = 8,
    Moog12 = 9,
    Moog18 = 10,
    Moog24 = 11,
    Phase24P = 12,
    Phase24N = 13,
    Phase36P = 14,
    Phase36N = 15,
    Phase48P = 16,
    Phase48N = 17,
    CombPositive = 18,
    CombNegative = 19,
    DampedCombPositive = 20,
    DampedCombNegative = 21,
    AllPass = 22,
    HighpassCombPositive = 23,
    HighpassCombNegative = 24,
    LowpassCombPositive = 25,
    LowpassCombNegative = 26,
    Scream = 27,
    Wasp = 28,
}

/// How the two voice filters are connected.
///
/// - `Serial`: Filter 1 feeds Filter 2 (`F1 -> F2`).
/// - `Parallel`: Both filters run independently and sum.
/// - `SerialReverse`: Filter 2 feeds Filter 1 (`F2 -> F1`), allowing auxiliary
///   sources routed to Filter 2 (such as high-passed noise) to be pre-shaped
///   before joining primary sources in a shared enveloped Filter 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilterRouting {
    Serial,
    Parallel,
    SerialReverse,
}

/// Where one source enters the dual-filter section when per-source routing is
/// active. `Bypass` skips both filters and sums into the voice output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceFilterTarget {
    #[default]
    Filter1,
    Filter2,
    Both,
    Bypass,
}

/// Per-source filter routing. `balance` is the filter 2 share for `Both`
/// (0.0 = filter 1, 1.0 = filter 2); it is ignored by the other targets.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceFilterRoute {
    #[serde(default)]
    pub target: SourceFilterTarget,
    #[serde(default)]
    pub balance: f64,
}

impl Default for SourceFilterRoute {
    fn default() -> Self {
        Self {
            target: SourceFilterTarget::Filter1,
            balance: 0.0,
        }
    }
}

/// Inclusive velocity interval for one primary oscillator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OscillatorVelocityZone {
    pub min: u8,
    pub max: u8,
}

impl Default for OscillatorVelocityZone {
    fn default() -> Self {
        Self {
            min: OSC_VELOCITY_RANGE.min as u8,
            max: OSC_VELOCITY_RANGE.max as u8,
        }
    }
}

/// Inclusive MIDI note interval for one sound source (`[OscA, OscB, OscC, Noise, Sub]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OscillatorKeyZone {
    pub min: u8,
    pub max: u8,
}

impl Default for OscillatorKeyZone {
    fn default() -> Self {
        Self {
            min: OSC_KEY_RANGE.min as u8,
            max: OSC_KEY_RANGE.max as u8,
        }
    }
}

/// What produces an LFO's cycle value. `Curve` and `Path` read the shape
/// breakpoints; the rest are generators.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum LfoShapeType {
    /// Drawn breakpoints with a per-segment bend, the default.
    #[default]
    Curve = 0,
    /// A smooth path through the breakpoints, cyclic Catmull-Rom.
    Path = 1,
    /// Our first bounded chaotic map.
    ChaosA = 2,
    /// Our second bounded chaotic map.
    ChaosB = 3,
    /// One random value held per cycle.
    RandomHold = 4,
}

impl LfoShapeType {
    pub fn from_value(value: f64) -> Self {
        match value.round() as i32 {
            1 => Self::Path,
            2 => Self::ChaosA,
            3 => Self::ChaosB,
            4 => Self::RandomHold,
            _ => Self::Curve,
        }
    }
}

/// Numeric waveform controls resolve to shapes for the shared LFO evaluator.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LfoWaveform {
    Sine,
    Triangle,
    Saw,
    Square,
    SampleAndHold,
    Curve,
    Smooth,
    Stepped,
}

impl LfoWaveform {
    fn from_value(value: f64) -> Self {
        match value.round() as i32 {
            1 => Self::Triangle,
            2 => Self::Saw,
            3 => Self::Square,
            4 => Self::SampleAndHold,
            5 => Self::Curve,
            6 => Self::Smooth,
            7 => Self::Stepped,
            _ => Self::Sine,
        }
    }
}

/// Up to [`LFO_SHAPE_POINTS`] breakpoints, sorted by `x`, plus the bend of the
/// segment that starts at each breakpoint (0.5 = straight).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LfoShape {
    pub x: [f32; LFO_SHAPE_POINTS],
    pub y: [f32; LFO_SHAPE_POINTS],
    pub curve: [f32; LFO_SHAPE_POINTS],
    /// Active breakpoints, at least 2.
    pub points: usize,
}

impl Default for LfoShape {
    fn default() -> Self {
        Self::triangle()
    }
}

impl LfoShape {
    /// The canonical default: a unipolar triangle that is bit-compatible with
    /// the retired triangle waveform after the source conversion.
    pub const fn triangle() -> Self {
        let mut x = [0.0f32; LFO_SHAPE_POINTS];
        let mut y = [0.0f32; LFO_SHAPE_POINTS];
        let curve = [0.5f32; LFO_SHAPE_POINTS];
        x[1] = 0.5;
        x[2] = 1.0;
        y[1] = 1.0;
        Self {
            x,
            y,
            curve,
            points: 3,
        }
    }

    pub fn is_triangle(&self) -> bool {
        self.points == 3
            && self.x[..3] == [0.0, 0.5, 1.0]
            && self.y[..3] == [0.0, 1.0, 0.0]
            && self.curve[..3] == [0.5, 0.5, 0.5]
    }

    /// Sort the active breakpoints by `x`; evaluation assumes ascending order.
    fn sort_points(&mut self) {
        let points = self.points.clamp(2, LFO_SHAPE_POINTS);
        for index in 1..points {
            let mut position = index;
            while position > 0 && self.x[position - 1] > self.x[position] {
                self.x.swap(position - 1, position);
                self.y.swap(position - 1, position);
                self.curve.swap(position - 1, position);
                position -= 1;
            }
        }
        self.points = points;
    }

    /// Build a shape from breakpoint lists; a short bend list uses 0.5.
    pub fn from_points(x: &[f64], y: &[f64], curve: &[f64]) -> Self {
        let mut shape = Self::triangle();
        let mut order: Vec<usize> = (0..x.len().min(y.len()).min(LFO_SHAPE_POINTS)).collect();
        order.sort_by(|a, b| x[*a].total_cmp(&x[*b]));
        shape.points = order.len().clamp(2, LFO_SHAPE_POINTS);
        for (target, source) in order.iter().take(shape.points).enumerate() {
            shape.x[target] = x[*source].clamp(0.0, 1.0) as f32;
            shape.y[target] = y[*source].clamp(0.0, 1.0) as f32;
            shape.curve[target] = curve.get(*source).copied().unwrap_or(0.5).clamp(0.0, 1.0) as f32;
        }
        if shape.points == 2 {
            // A two-breakpoint shape must span the cycle or its wrap is empty.
            shape.x[1] = 1.0;
        }
        shape
    }

    /// Built-in sine shape for the LFO waveform control.
    pub fn sine() -> Self {
        let x: Vec<f64> = (0..LFO_SHAPE_POINTS)
            .map(|index| index as f64 / LFO_SHAPE_POINTS as f64)
            .collect();
        let y: Vec<f64> = x
            .iter()
            .map(|phase| 0.5 + 0.5 * (std::f64::consts::TAU * phase).sin())
            .collect();
        Self::from_points(&x, &y, &[0.5; LFO_SHAPE_POINTS])
    }

    pub fn saw() -> Self {
        Self::from_points(&[0.0, 1.0], &[0.0, 1.0], &[0.5, 0.5])
    }

    pub fn square() -> Self {
        Self::from_points(&[0.0, 0.5, 0.5, 1.0], &[1.0, 1.0, 0.0, 0.0], &[0.5; 4])
    }
}

fn no_lfo_point_assignments(assignments: &[Option<LfoPointAssignment>; LFO_POINT_BUSES]) -> bool {
    assignments.iter().all(Option::is_none)
}

fn no_lfo_rate_states(grids: &[Option<LfoRateState>; 10]) -> bool {
    grids.iter().all(Option::is_none)
}

fn no_path_coordinates(paths: &[Option<Arc<LfoShape>>; 10]) -> bool {
    paths.iter().all(Option::is_none)
}

fn is_default_shape(shape: &Arc<LfoShape>) -> bool {
    // Playback only looks at active points. A later partial array edit can
    // expose stored values beyond them, so omission needs full equality.
    shape.as_ref() == &LfoShape::triangle()
}

mod lfo_shape_array {
    use super::LFO_SHAPE_POINTS;
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(
        values: &[f32; LFO_SHAPE_POINTS],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        values.as_slice().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<[f32; LFO_SHAPE_POINTS], D::Error> {
        let values = Vec::<f32>::deserialize(deserializer)?;
        if values.len() != LFO_SHAPE_POINTS {
            return Err(D::Error::custom(format!(
                "lfo shape needs exactly {LFO_SHAPE_POINTS} values"
            )));
        }
        Ok(std::array::from_fn(|index| values[index].clamp(0.0, 1.0)))
    }
}

impl Serialize for LfoShape {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("LfoShape", 4)?;
        state.serialize_field("x", &ShapePoints(&self.x))?;
        state.serialize_field("y", &ShapePoints(&self.y))?;
        state.serialize_field("curve", &ShapePoints(&self.curve))?;
        state.serialize_field("points", &self.points)?;
        state.end()
    }
}

struct ShapePoints<'a>(&'a [f32; LFO_SHAPE_POINTS]);

impl Serialize for ShapePoints<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        lfo_shape_array::serialize(self.0, serializer)
    }
}

impl<'de> Deserialize<'de> for LfoShape {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(with = "lfo_shape_array")]
            x: [f32; LFO_SHAPE_POINTS],
            #[serde(with = "lfo_shape_array")]
            y: [f32; LFO_SHAPE_POINTS],
            #[serde(with = "lfo_shape_array")]
            curve: [f32; LFO_SHAPE_POINTS],
            points: usize,
        }
        let raw = Raw::deserialize(deserializer)?;
        let points = raw.points.clamp(2, LFO_SHAPE_POINTS);
        Ok(Self {
            x: raw.x,
            y: raw.y,
            curve: raw.curve,
            points,
        })
    }
}

/// Per-oscillator wavetable warp. Discriminants are the imported warp enum's
/// numeric ids (0..=69), so the numeric parameter ABI is the format's own id
/// space.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum WarpMode {
    #[default]
    Off = 0,
    Sync = 1,
    #[serde(alias = "Bend")]
    BendPos = 2,
    BendNeg = 3,
    BendPosNeg = 4,
    Pwm = 5,
    #[serde(alias = "Asym")]
    AsymPos = 6,
    AsymNeg = 7,
    AsymPosNeg = 8,
    Flip = 9,
    Dlm = 10,
    Remap1 = 11,
    Remap2 = 12,
    Remap3 = 13,
    Remap4 = 14,
    Quantize = 15,
    EvenOdd = 16,
    FilterLpf = 17,
    FilterHpf = 18,
    DistTube = 19,
    DistSoftClip = 20,
    DistHardClip = 21,
    DistDiode1 = 22,
    DistDiode2 = 23,
    DistLinFold = 24,
    DistSinFold = 25,
    DistZeroSquare = 26,
    DistAsym = 27,
    DistRectify = 28,
    DistSineShaper = 29,
    DistStompBox = 30,
    DistTapeSat = 31,
    DistSoftSat = 32,
    #[serde(alias = "Fm")]
    FmOsc = 33,
    FmOsc2 = 34,
    FmNoise = 35,
    FmSub = 36,
    FmFilt1 = 37,
    FmFilt2 = 38,
    FmxOsc = 39,
    FmxOsc2 = 40,
    FmxNoise = 41,
    FmxSub = 42,
    FmxFilt1 = 43,
    FmxFilt2 = 44,
    FmpOsc = 45,
    FmpOsc2 = 46,
    FmpNoise = 47,
    FmpSub = 48,
    FmpFilt1 = 49,
    FmpFilt2 = 50,
    #[serde(alias = "Pd")]
    PdOsc = 51,
    PdOsc2 = 52,
    PdNoise = 53,
    PdSub = 54,
    PdFilt1 = 55,
    PdFilt2 = 56,
    SelfPd = 57,
    #[serde(alias = "Am")]
    AmOsc = 58,
    AmOsc2 = 59,
    AmNoise = 60,
    AmSub = 61,
    AmFilt1 = 62,
    AmFilt2 = 63,
    #[serde(alias = "Ring")]
    RmOsc = 64,
    RmOsc2 = 65,
    RmNoise = 66,
    RmSub = 67,
    RmFilt1 = 68,
    RmFilt2 = 69,
}

impl WarpMode {
    const ALL: [WarpMode; 70] = [
        WarpMode::Off,
        WarpMode::Sync,
        WarpMode::BendPos,
        WarpMode::BendNeg,
        WarpMode::BendPosNeg,
        WarpMode::Pwm,
        WarpMode::AsymPos,
        WarpMode::AsymNeg,
        WarpMode::AsymPosNeg,
        WarpMode::Flip,
        WarpMode::Dlm,
        WarpMode::Remap1,
        WarpMode::Remap2,
        WarpMode::Remap3,
        WarpMode::Remap4,
        WarpMode::Quantize,
        WarpMode::EvenOdd,
        WarpMode::FilterLpf,
        WarpMode::FilterHpf,
        WarpMode::DistTube,
        WarpMode::DistSoftClip,
        WarpMode::DistHardClip,
        WarpMode::DistDiode1,
        WarpMode::DistDiode2,
        WarpMode::DistLinFold,
        WarpMode::DistSinFold,
        WarpMode::DistZeroSquare,
        WarpMode::DistAsym,
        WarpMode::DistRectify,
        WarpMode::DistSineShaper,
        WarpMode::DistStompBox,
        WarpMode::DistTapeSat,
        WarpMode::DistSoftSat,
        WarpMode::FmOsc,
        WarpMode::FmOsc2,
        WarpMode::FmNoise,
        WarpMode::FmSub,
        WarpMode::FmFilt1,
        WarpMode::FmFilt2,
        WarpMode::FmxOsc,
        WarpMode::FmxOsc2,
        WarpMode::FmxNoise,
        WarpMode::FmxSub,
        WarpMode::FmxFilt1,
        WarpMode::FmxFilt2,
        WarpMode::FmpOsc,
        WarpMode::FmpOsc2,
        WarpMode::FmpNoise,
        WarpMode::FmpSub,
        WarpMode::FmpFilt1,
        WarpMode::FmpFilt2,
        WarpMode::PdOsc,
        WarpMode::PdOsc2,
        WarpMode::PdNoise,
        WarpMode::PdSub,
        WarpMode::PdFilt1,
        WarpMode::PdFilt2,
        WarpMode::SelfPd,
        WarpMode::AmOsc,
        WarpMode::AmOsc2,
        WarpMode::AmNoise,
        WarpMode::AmSub,
        WarpMode::AmFilt1,
        WarpMode::AmFilt2,
        WarpMode::RmOsc,
        WarpMode::RmOsc2,
        WarpMode::RmNoise,
        WarpMode::RmSub,
        WarpMode::RmFilt1,
        WarpMode::RmFilt2,
    ];

    fn from_value(value: f64) -> Self {
        let index = value.round();
        if (0.0..70.0).contains(&index) {
            Self::ALL[index as usize]
        } else {
            Self::Off
        }
    }

    fn index(self) -> u8 {
        self as u8
    }

    /// This warp uses the output of another oscillator within the voice.
    pub fn is_cross_oscillator(self) -> bool {
        warp_mod::cross_oscillator_source(self, 0).is_some()
    }

    /// Phase-map class: the map overwrites the phase.
    fn is_phase_warp(self) -> bool {
        matches!(self.index(), 2..=15)
    }

    fn is_dist(self) -> bool {
        matches!(self.index(), 19..=32)
    }

    /// The shaper id per distortion mode.
    fn dist_id(self) -> usize {
        const IDS: [usize; 14] = [0, 1, 2, 3, 4, 5, 6, 7, 9, 10, 13, 14, 15, 17];
        IDS[self.index().saturating_sub(19) as usize]
    }

    /// Per-oscillator post-unison 2-pole filter warp (`FilterLpf` / `FilterHpf`).
    fn is_filter_warp(self) -> bool {
        matches!(self, Self::FilterLpf | Self::FilterHpf)
    }

    /// Modes that leave the per-substep wavetable readout untouched (Off,
    /// post-unison filter warps, unimplemented FMX/FMP, and cross-oscillator
    /// warps whose flag is set dynamically in `with_cross_oscillator`).
    #[cfg(test)]
    fn is_bypass(self) -> bool {
        matches!(self.index(), 0 | 17 | 18 | 33..=56 | 58..=69)
    }

    /// Retired flat-gain placeholder for RM modes; all RM modes now route through
    /// `CrossOscillatorWarp` (which still collapses to `1 - amount` on silence).
    fn is_rm_gain(self) -> bool {
        false
    }
}

impl FilterModel {
    fn is_comb(self) -> bool {
        matches!(
            self,
            Self::CombPositive
                | Self::CombNegative
                | Self::DampedCombPositive
                | Self::DampedCombNegative
                | Self::HighpassCombPositive
                | Self::HighpassCombNegative
                | Self::LowpassCombPositive
                | Self::LowpassCombNegative
        )
    }

    fn is_ladder(self) -> bool {
        matches!(
            self,
            Self::Ladder | Self::DirtyLadder | Self::Ladder3 | Self::Ladder1
        )
    }

    /// Whether the model uses the voice filter Variation control (damped comb
    /// damping, nonlinear SVF saturation, resonant all-pass stage spread,
    /// morph/formant/reject modes, or resonant passband compensation on SVF,
    /// Moog and ladder models). Delegated to `oc-device-schema` so the DSP
    /// engine and GUI share one rule.
    pub fn has_variation(self) -> bool {
        oc_device_schema::synth::filter_model_has_variation(self as usize)
    }

    /// Numeric ABI: 0 = SVF (legacy), 1 = 4-pole ladder, 2 = dirty ladder,
    /// 3/4 = legacy ladders, 5 = 1-pole SVF tap, 6/7 = 3/4-pole SVF
    /// cascades, 8-11 = ladder taps at 6/12/18/24 dB/oct, 12-17 = phasers
    /// with 4/6/8 all-pass stages and positive or negative polarity,
    /// 18-21 = comb/damped comb, 22 = all-pass, 23-26 = single-sided HP/LP
    /// damped comb, 27 = Scream nonlinear SVF, 28 = Wasp CMOS SVF.
    fn from_value(value: f64) -> Self {
        match value.round() as i32 {
            1 => Self::Ladder,
            2 => Self::DirtyLadder,
            3 => Self::Ladder3,
            4 => Self::Ladder1,
            5 => Self::Svf1,
            6 => Self::Svf3,
            7 => Self::Svf4,
            8 => Self::Moog6,
            9 => Self::Moog12,
            10 => Self::Moog18,
            11 => Self::Moog24,
            12 => Self::Phase24P,
            13 => Self::Phase24N,
            14 => Self::Phase36P,
            15 => Self::Phase36N,
            16 => Self::Phase48P,
            17 => Self::Phase48N,
            18 => Self::CombPositive,
            19 => Self::CombNegative,
            20 => Self::DampedCombPositive,
            21 => Self::DampedCombNegative,
            22 => Self::AllPass,
            23 => Self::HighpassCombPositive,
            24 => Self::HighpassCombNegative,
            25 => Self::LowpassCombPositive,
            26 => Self::LowpassCombNegative,
            27 => Self::Scream,
            28 => Self::Wasp,
            _ => Self::Svf,
        }
    }

    /// Number of poles or first-order all-pass stages.
    fn poles(self) -> usize {
        match self {
            Self::Ladder1 | Self::Svf1 | Self::Moog6 => 1,
            Self::Ladder3 | Self::Svf3 | Self::Moog18 => 3,
            Self::Ladder
            | Self::DirtyLadder
            | Self::Svf4
            | Self::Moog24
            | Self::Phase24P
            | Self::Phase24N => 4,
            Self::Svf | Self::Moog12 | Self::AllPass | Self::Scream | Self::Wasp => 2,
            Self::Phase36P | Self::Phase36N => 6,
            Self::Phase48P | Self::Phase48N => 8,
            Self::CombPositive
            | Self::CombNegative
            | Self::DampedCombPositive
            | Self::DampedCombNegative
            | Self::HighpassCombPositive
            | Self::HighpassCombNegative
            | Self::LowpassCombPositive
            | Self::LowpassCombNegative => 0,
        }
    }

    /// The all-pass stage count and the polarity of the phased signal.
    fn phase_parameters(self) -> Option<(usize, f64)> {
        let sign = match self {
            Self::Phase24P | Self::Phase36P | Self::Phase48P => 1.0,
            Self::Phase24N | Self::Phase36N | Self::Phase48N => -1.0,
            _ => return None,
        };
        Some((self.poles(), sign))
    }

    /// Feedback at resonance 1.0, scaled from the four-pole oscillation
    /// threshold `2^(poles/2)` with the stability margin. Lower pole counts
    /// sit further below their own threshold, so they resonate less.
    fn ladder_max_feedback(self) -> f64 {
        2f64.powf(self.poles() as f64 / 2.0) * LADDER_FEEDBACK_MARGIN
    }

    /// Models with a resonant two-pole core, which is what the passband trim
    /// normalises. The first-order tap has no resonance and is left alone.
    fn has_resonance(self) -> bool {
        matches!(
            self,
            Self::Svf | Self::Svf3 | Self::Svf4 | Self::Scream | Self::Wasp
        )
    }

    /// Ladder taps with their own feedback law.
    fn is_moog(self) -> bool {
        matches!(
            self,
            Self::Moog6 | Self::Moog12 | Self::Moog18 | Self::Moog24
        )
    }
}

use fx::{FILTER_HEADROOM, moog_feedback, resonant_passband_gain};

/// Passband trim for the state-variable family: removes the shelf that grows
/// below the corner with resonance, normalised to the resonance-free setting.
#[inline]
fn svf_input_gain(resonance: f64) -> f64 {
    1.0 / (1.0 + 0.20 * resonance.clamp(0.0, 1.0).powf(0.25))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModSource {
    Lfo,
    FilterEnvelope,
    Velocity,
    Macro1,
    Macro2,
    Macro3,
    Macro4,
    Keytrack,
    Aftertouch,
    ModWheel,
    Step,
    // Appended after the original 0..=10 mapping; do not renumber.
    Lfo2,
    Lfo3,
    Lfo4,
    Lfo5,
    Lfo6,
    Lfo7,
    Lfo8,
    Lfo9,
    Lfo10,
    Env3,
    Env4,
    Macro5,
    Macro6,
    Macro7,
    Macro8,
    /// Source ID 2, Env 1: the amplitude envelope. Appended after the
    /// original table so existing `mod.*.source` numbers keep their meaning.
    AmpEnvelope,
    /// Normalized per-voice channel pitch bend, bipolar.
    PitchBend,
    /// Per-voice CC74 timbre/slide, centred on 0.5.
    Timbre,
    LfoY,
    Lfo2Y,
    Lfo3Y,
    Lfo4Y,
    Lfo5Y,
    Lfo6Y,
    Lfo7Y,
    Lfo8Y,
    Lfo9Y,
    Lfo10Y,
    NoteRandom1,
    NoteRandom2,
    Alternate1,
    Alternate2,
    Constant,
    NoteNumber,
}

/// Physical order of [`ModSource`]; also the `mod.*.source` ABI.
const MOD_SOURCE_TABLE: [ModSource; 45] = [
    ModSource::Lfo,
    ModSource::FilterEnvelope,
    ModSource::Velocity,
    ModSource::Macro1,
    ModSource::Macro2,
    ModSource::Macro3,
    ModSource::Macro4,
    ModSource::Keytrack,
    ModSource::Aftertouch,
    ModSource::ModWheel,
    ModSource::Step,
    ModSource::Lfo2,
    ModSource::Lfo3,
    ModSource::Lfo4,
    ModSource::Lfo5,
    ModSource::Lfo6,
    ModSource::Lfo7,
    ModSource::Lfo8,
    ModSource::Lfo9,
    ModSource::Lfo10,
    ModSource::Env3,
    ModSource::Env4,
    ModSource::Macro5,
    ModSource::Macro6,
    ModSource::Macro7,
    ModSource::Macro8,
    ModSource::AmpEnvelope,
    ModSource::PitchBend,
    ModSource::Timbre,
    ModSource::LfoY,
    ModSource::Lfo2Y,
    ModSource::Lfo3Y,
    ModSource::Lfo4Y,
    ModSource::Lfo5Y,
    ModSource::Lfo6Y,
    ModSource::Lfo7Y,
    ModSource::Lfo8Y,
    ModSource::Lfo9Y,
    ModSource::Lfo10Y,
    ModSource::NoteRandom1,
    ModSource::NoteRandom2,
    ModSource::Alternate1,
    ModSource::Alternate2,
    ModSource::Constant,
    ModSource::NoteNumber,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModDestination {
    FilterCutoff,
    Pitch,
    OscillatorMix,
    Resonance,
    StereoWidth,
    PulseWidthA,
    RingModLevel,
    WavetablePositionA,
    OscillatorBTuning,
    FilterDrive,
    // Appended after the original 0..=9 mapping; do not renumber.
    OscillatorCLevel,
    WavetablePositionC,
    Filter2Cutoff,
    Filter2Resonance,
    Filter2Drive,
    OscillatorALevel,
    NoiseLevel,
    SubLevel,
    FilterWet,
    Filter2Wet,
    /// Scales the voice output.
    VoiceAmp,
    // Appended after the original 0..=15 mapping; do not renumber.
    /// Primary warp amount for oscillator A/B/C.
    WarpAmountA,
    WarpAmountB,
    WarpAmountC,
    /// Secondary warp amount for oscillator A/B/C.
    Warp2AmountA,
    Warp2AmountB,
    Warp2AmountC,
    /// Wavetable position for oscillator B.
    WavetablePositionB,
    // Source-oscillator controls, appended after the wavetable destinations.
    SourceDensityA,
    SourceDensityB,
    SourceDensityC,
    SourcePositionA,
    SourcePositionB,
    SourcePositionC,
    SourceMorphA,
    SourceMorphB,
    SourceMorphC,
    SourceBendA,
    SourceBendB,
    SourceBendC,
    OscillatorAPitch,
    OscillatorBPitch,
    OscillatorCPitch,
    OscillatorAFineTune,
    OscillatorBFineTune,
    OscillatorCFineTune,
    OscillatorAPan,
    OscillatorBPan,
    OscillatorCPan,
    Env1Attack,
    Env1Decay,
    Env1Sustain,
    Env1Release,
    Env2Attack,
    Env2Decay,
    Env2Sustain,
    Env2Release,
    Env3Attack,
    Env3Decay,
    Env3Sustain,
    Env3Release,
    Env4Attack,
    Env4Decay,
    Env4Sustain,
    Env4Release,
    OscillatorADetune,
    OscillatorBDetune,
    OscillatorCDetune,
    SubPitch,
    SubFineTune,
    Lfo1Rate,
    Lfo2Rate,
    Lfo3Rate,
    Lfo4Rate,
    Lfo5Rate,
    Lfo6Rate,
    Lfo7Rate,
    Lfo8Rate,
    Lfo9Rate,
    Lfo10Rate,
    LfoPointBus(u8),
    VoiceSend(VoiceSendTarget),
    OscillatorHzOffset(u8),
    FilterOutputLevel,
    Filter2OutputLevel,
    Macro1Value,
    Macro2Value,
    Macro3Value,
    Macro4Value,
    Macro5Value,
    Macro6Value,
    Macro7Value,
    Macro8Value,
    FilterVariation,
    Filter2Variation,
    SubPan,
    NoisePan,
    NoiseColor,
    Lfo1Phase,
    Lfo2Phase,
    Lfo3Phase,
    Lfo4Phase,
    Lfo5Phase,
    Lfo6Phase,
    Lfo7Phase,
    Lfo8Phase,
    Lfo9Phase,
    Lfo10Phase,
    Lfo1Smooth,
    Lfo2Smooth,
    Lfo3Smooth,
    Lfo4Smooth,
    Lfo5Smooth,
    Lfo6Smooth,
    Lfo7Smooth,
    Lfo8Smooth,
    Lfo9Smooth,
    Lfo10Smooth,
    Lfo1Delay,
    Lfo2Delay,
    Lfo3Delay,
    Lfo4Delay,
    Lfo5Delay,
    Lfo6Delay,
    Lfo7Delay,
    Lfo8Delay,
    Lfo9Delay,
    Lfo10Delay,
}

impl ModDestination {
    fn is_source_backed(self) -> bool {
        matches!(
            self,
            Self::LfoPointBus(_) | Self::VoiceSend(_) | Self::OscillatorHzOffset(_)
        )
    }

    fn writes_clamped_voice_control(self) -> bool {
        !matches!(
            self,
            Self::FilterCutoff
                | Self::Pitch
                | Self::Filter2Cutoff
                | Self::VoiceAmp
                | Self::SourceDensityA
                | Self::SourceDensityB
                | Self::SourceDensityC
                | Self::SourcePositionA
                | Self::SourcePositionB
                | Self::SourcePositionC
                | Self::SourceMorphA
                | Self::SourceMorphB
                | Self::SourceMorphC
                | Self::SourceBendA
                | Self::SourceBendB
                | Self::SourceBendC
                | Self::OscillatorAPitch
                | Self::OscillatorBPitch
                | Self::OscillatorCPitch
                | Self::OscillatorAFineTune
                | Self::OscillatorBFineTune
                | Self::OscillatorCFineTune
                | Self::OscillatorAPan
                | Self::OscillatorBPan
                | Self::OscillatorCPan
                | Self::OscillatorADetune
                | Self::OscillatorBDetune
                | Self::OscillatorCDetune
                | Self::SubPitch
                | Self::SubFineTune
                | Self::SubPan
                | Self::NoisePan
                | Self::VoiceSend(_)
                | Self::OscillatorHzOffset(_)
        )
    }
}

/// Maximum number of breakpoints on a modulation input transfer curve.
pub const MOD_INPUT_CURVE_POINTS: usize = 32;

/// Bounded, segmented transfer of a normalized modulation input.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "ModInputCurveState")]
pub struct ModInputCurve {
    points: [[f32; 2]; MOD_INPUT_CURVE_POINTS],
    #[serde(default)]
    log_ratios: [f32; MOD_INPUT_CURVE_POINTS - 1],
    len: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModInputCurveState {
    points: Vec<[f32; 2]>,
    #[serde(default)]
    log_ratios: Vec<f32>,
    len: u8,
}

impl TryFrom<ModInputCurveState> for ModInputCurve {
    type Error = &'static str;

    fn try_from(state: ModInputCurveState) -> Result<Self, Self::Error> {
        let len = usize::from(state.len);
        if len > MOD_INPUT_CURVE_POINTS
            || state.points.len() > MOD_INPUT_CURVE_POINTS
            || state.log_ratios.len() > MOD_INPUT_CURVE_POINTS - 1
        {
            return Err("modulation input curve exceeds maximum breakpoint count");
        }
        let mut curve = state
            .points
            .get(..len)
            .and_then(Self::from_points)
            .ok_or("modulation input curve needs ordered, finite breakpoints")?;
        if state
            .log_ratios
            .iter()
            .any(|v| !v.is_finite() || v.abs() > 56.0)
        {
            return Err("invalid modulation segment curvature");
        }
        for (dst, &src) in curve.log_ratios.iter_mut().zip(&state.log_ratios) {
            *dst = src;
        }
        Ok(curve)
    }
}

impl ModInputCurve {
    pub fn from_points(points: &[[f32; 2]]) -> Option<Self> {
        if !(2..=MOD_INPUT_CURVE_POINTS).contains(&points.len())
            || points.iter().flatten().any(|value| !value.is_finite())
            || points.windows(2).any(|pair| pair[0][0] > pair[1][0])
        {
            return None;
        }
        let mut curve = Self {
            points: [[0.0; 2]; MOD_INPUT_CURVE_POINTS],
            len: points.len() as u8,
            log_ratios: [0.0; MOD_INPUT_CURVE_POINTS - 1],
        };
        for (target, point) in curve.points.iter_mut().zip(points) {
            *target = point.map(|value| value.clamp(0.0, 1.0));
        }
        Some(curve)
    }

    /// Each segment takes a normalized bend. The midpoint means straight.
    pub fn with_bends(mut self, bends: &[f64]) -> Option<Self> {
        if bends.len() + 1 != usize::from(self.len) {
            return None;
        }
        for (target, &bend) in self.log_ratios.iter_mut().zip(bends) {
            if !(0.0..=1.0).contains(&bend) {
                return None;
            }
            *target = curve_ratio(bend).ln() as f32;
        }
        Some(self)
    }

    #[inline]
    pub(super) fn value(&self, input: f64) -> f64 {
        let points = &self.points[..usize::from(self.len).clamp(2, MOD_INPUT_CURVE_POINTS)];
        let input = input.clamp(0.0, 1.0);
        let high = points.partition_point(|point| f64::from(point[0]) <= input);
        if high == 0 {
            return f64::from(points[0][1]).clamp(0.0, 1.0);
        }
        let [x, y] = points[high - 1].map(f64::from);
        let Some(end) = points.get(high) else {
            return y.clamp(0.0, 1.0);
        };
        let [end_x, end_y] = end.map(f64::from);
        let u = (input - x) / (end_x - x);
        let log_ratio = f64::from(self.log_ratios[high - 1]);
        let fraction = if log_ratio == 0.0 {
            u
        } else {
            (u * log_ratio).exp_m1() / log_ratio.exp_m1()
        };
        (y + (end_y - y) * fraction).clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModRoute {
    pub source: ModSource,
    pub destination: ModDestination,
    pub amount: f64,
    /// Re-centres a unipolar source on zero
    /// (`2v - 1`) so the route swings around the destination's current value.
    /// Sources that are already bipolar are left unchanged.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bipolar: bool,
    /// The route's primary value is
    /// multiplied by this source, so a static macro acts as a depth gate and a
    /// dynamic source as per-voice depth. `None` means unity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auxiliary: Option<ModSource>,
    /// Complements unipolar auxiliary values and negates bipolar values.
    #[serde(default, skip_serializing_if = "is_false")]
    pub auxiliary_inverted: bool,
    /// Transfer curves for the primary and auxiliary inputs, before polarity.
    #[serde(default, skip_serializing_if = "curves_are_absent")]
    pub input_curves: [Option<ModInputCurve>; 2],
    /// Shape exponent -1..1 applied to the route signal (0 is identity).
    #[serde(
        default = "default_mod_route_curve",
        skip_serializing_if = "is_zero_f64"
    )]
    pub curve: f64,
    /// Power-law bend -1..1 applied to the normalized primary source before bipolar recentering.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub curve_in: f64,
    /// Power-law bend -1..1 applied to the normalized auxiliary depth before scaling.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub aux_curve: f64,
    /// Power-law bend -1..1 applied to the normalized product before destination scaling.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub curve_out: f64,
    /// One-pole rise time in seconds (0 bypasses the slew).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub slew_up: f64,
    /// One-pole fall time in seconds (0 bypasses the slew).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub slew_down: f64,
    /// Full-scale interval in semitones for global and oscillator pitch routes.
    #[serde(
        default = "default_mod_route_pitch_range",
        skip_serializing_if = "is_default_pitch_range"
    )]
    pub pitch_range: f64,
    /// Optional quantization step in semitones for discrete pitch selectors (e.g. 12.0 for octaves).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub pitch_step_semitones: f64,
}

fn default_mod_route_pitch_range() -> f64 {
    MOD_ROUTE_PITCH_RANGE.default
}

fn is_default_pitch_range(value: &f64) -> bool {
    (*value - default_mod_route_pitch_range()).abs() <= f64::EPSILON
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

impl Default for ModRoute {
    fn default() -> Self {
        Self {
            source: mod_source_from_value(schema_discrete_default("mod.1.source")),
            destination: mod_destination_from_value(schema_discrete_default("mod.1.destination")),
            amount: schema_dsp_default("mod.1.amount"),
            bipolar: schema_discrete_default("mod.1.bipolar") >= 0.5,
            auxiliary: None,
            auxiliary_inverted: schema_discrete_default("mod.1.aux_invert") >= 0.5,
            input_curves: Default::default(),
            curve: schema_dsp_default("mod.1.curve"),
            curve_in: 0.0,
            aux_curve: 0.0,
            curve_out: 0.0,
            slew_up: schema_dsp_default("mod.1.slew_up"),
            slew_down: schema_dsp_default("mod.1.slew_down"),
            pitch_range: schema_dsp_default("mod.1.pitch_range"),
            pitch_step_semitones: 0.0,
        }
    }
}

/// Native FX parameter that a [`FxModRoute`] can modulate.
///
/// This is deliberately a small fixed palette rather than a mirror of every
/// `SynthFx` parameter: the rack's destination semantics are global (one chain
/// after the voice sum), so voice-domain `ModDestination` variants cannot
/// describe them. The numeric order is part of the `fxmod.N.parameter` patch
/// ABI; append new variants at the end and do not renumber.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum FxParam {
    /// Wet/dry mix (`mix`), 0..1.
    #[default]
    Wet,
    /// Feedback, 0..1 (the DSP clamps per effect).
    Feedback,
    /// Modulation depth, 0..1.
    Depth,
    /// EQ low-band gain in dB (`low`).
    Gain1,
    /// EQ high-band gain in dB (`high`).
    Gain2,
    /// Waveshaper drive, 0..1.
    Drive,
    /// EQ low-band frequency in Hz (`low_freq`), modulated in octaves.
    Freq1,
    /// EQ high-band frequency in Hz (`high_freq`), modulated in octaves.
    Freq2,
    /// Post-mix module output trim (`level_out`), modulated in the fader coordinate.
    LevelOut,
    /// Distortion tone-filter bandwidth in octaves (`bw`); 0 is the one-pole tone.
    Bandwidth,
    // The remaining knob families, appended after the original 0..=9
    // mapping so stored `fxmod` indices do not move.
    /// Module cutoff (`cutoff`), swept in octaves.
    Cutoff,
    /// Shaper/filter tone position (`tone`), 0..1.
    Tone,
    /// LFO rate (`rate`) in Hz.
    Rate,
    /// Bode shift, a percentage of its range (`shift`).
    Shift,
    /// Bode shift range in Hz (`range`).
    Range,
    /// Utils stereo width (`width`), 0..800.
    Width,
    /// Utils high-pass corner (`hpf`), swept in octaves.
    Hpf,
    /// Utils low-pass corner (`lpf`), swept in octaves.
    Lpf,
    /// Utils balance (`balance`), -100..100.
    Balance,
    /// EQ band 1 resonance/Q (`reso1`), 0..100.
    Reso1,
    /// EQ band 2 resonance/Q (`reso2`), 0..100.
    Reso2,
    /// Delay time in seconds (`time`).
    Time,
    /// Compressor/multiband global make-up in dB (`makeup`).
    Makeup,
    /// Voice/FX filter resonance (`resonance`), 0..1.
    Resonance,
    /// Bode output mix between the down and up sidebands (`output_mix`).
    OutputMix,
    /// Bode stereo spread of the two sidebands (`output_width`).
    OutputWidth,
    /// Bode feedback delay time in seconds (`delay`).
    DelayTime,
    /// Reverb decay size (`size`), 0..1.
    ReverbSize,
    /// Low-band multiband compressor makeup in dB.
    Band1Makeup,
    /// Mid-band multiband compressor makeup in dB.
    Band2Makeup,
    /// High-band multiband compressor makeup in dB.
    Band3Makeup,
    /// Downward compression threshold fader shared by the multiband detector knees.
    MultibandThreshold,
    /// Filter variation / formant vocal-tract axis (`variation`), 0..1.
    Variation,
    /// Distortion TPT SVF filter morph shape (`filter_shape`, 0=LP, 0.5=BP, 1=HP).
    FilterShape,
    /// HyperD dimension expander size (`dim_size`, 0..1).
    DimSize,
    /// HyperD dimension expander wet depth (`dim_wet`, 0..1).
    DimWet,
    /// Delay tempo-synced note division (`quarters`).
    Quarters,
    /// Phaser secondary notch bank depth (`depth2`, 0..1).
    Depth2,
    /// Bode feedback diffusion blur (`blur`, 0..1).
    Blur,
    /// Router branch 1 gain (`gain1`).
    BranchGain1,
    /// Router branch 2 gain (`gain2`).
    BranchGain2,
    /// Router branch 3 gain (`gain3`).
    BranchGain3,
    /// Reverb or convolution predelay in seconds (`predelay`).
    Predelay,
    /// Reverb or convolution high-frequency damping (`damp`, 0..1).
    Damp,
    /// Reverb low-band RT60 trim (`low`, 0..1; distinct from EQ3 `Gain1` dB).
    ReverbLow,
    /// Reverb high-band RT60 trim (`high`, 0..1; distinct from EQ3 `Gain2` dB).
    ReverbHigh,
    /// Single-band compressor threshold in dB (`threshold`).
    CompressorThreshold,
    /// HyperD allpass network time spread (`spread`).
    Spread,
    /// Drive or Distortion post-shaper wet level (`level`).
    Level,
    /// Split or Split3 primary crossover frequency in Hz (`freq`).
    SplitFreq,
}

impl FxParam {
    /// Physical order; also the numeric `fxmod.N.parameter` ABI.
    pub const ALL: [FxParam; 50] = [
        FxParam::Wet,
        FxParam::Feedback,
        FxParam::Depth,
        FxParam::Gain1,
        FxParam::Gain2,
        FxParam::Drive,
        FxParam::Freq1,
        FxParam::Freq2,
        FxParam::LevelOut,
        FxParam::Bandwidth,
        FxParam::Cutoff,
        FxParam::Tone,
        FxParam::Rate,
        FxParam::Shift,
        FxParam::Range,
        FxParam::Width,
        FxParam::Hpf,
        FxParam::Lpf,
        FxParam::Balance,
        FxParam::Reso1,
        FxParam::Reso2,
        FxParam::Time,
        FxParam::Makeup,
        FxParam::Resonance,
        FxParam::OutputMix,
        FxParam::OutputWidth,
        FxParam::DelayTime,
        FxParam::ReverbSize,
        FxParam::Band1Makeup,
        FxParam::Band2Makeup,
        FxParam::Band3Makeup,
        FxParam::MultibandThreshold,
        FxParam::Variation,
        FxParam::FilterShape,
        FxParam::DimSize,
        FxParam::DimWet,
        FxParam::Quarters,
        FxParam::Depth2,
        FxParam::Blur,
        FxParam::BranchGain1,
        FxParam::BranchGain2,
        FxParam::BranchGain3,
        FxParam::Predelay,
        FxParam::Damp,
        FxParam::ReverbLow,
        FxParam::ReverbHigh,
        FxParam::CompressorThreshold,
        FxParam::Spread,
        FxParam::Level,
        FxParam::SplitFreq,
    ];

    /// Native `SynthFx` parameter name. Delegates to `oc-device-schema` as the
    /// single owner. This is a lookup key, not the patch ABI (which is the
    /// numeric variant).
    pub fn native_name(self) -> &'static str {
        oc_dsp::schema::synth::fx_param_native_name(self as usize)
            .expect("FxParam variant must be registered in oc-device-schema")
    }

    /// True when `self` matches the unit and semantics of `fx_type`'s native
    /// parameter. Delegates to `oc-device-schema` as the single owner.
    pub fn supports_fx_type(self, fx_type: SynthFxType) -> bool {
        oc_device_schema::synth::fx_param_supports_type(self as usize, fx_type.index())
    }

    /// Frequency controls are swept exponentially; the others linearly.
    fn is_logarithmic(self) -> bool {
        matches!(
            self,
            FxParam::Freq1
                | FxParam::Freq2
                | FxParam::Cutoff
                | FxParam::Hpf
                | FxParam::Lpf
                | FxParam::SplitFreq
        )
    }

    /// Full-scale change for a unit amount.
    fn modulation_scale(self) -> f64 {
        match self {
            FxParam::Gain1 | FxParam::Gain2 => 24.0,
            FxParam::Bandwidth => 8.0,
            FxParam::LevelOut => OUTPUT_FADER.max - OUTPUT_FADER.min,
            FxParam::Shift | FxParam::Balance | FxParam::Reso1 | FxParam::Reso2 => 100.0,
            FxParam::Range => 5_000.0,
            FxParam::Width => 800.0,
            FxParam::Time => fx::MAX_DELAY_SECONDS,
            FxParam::Quarters => oc_dsp::schema::delay::MAX_QUARTERS,
            FxParam::Makeup => 24.0,
            FxParam::Band1Makeup | FxParam::Band2Makeup | FxParam::Band3Makeup => {
                let (min, max) = self.range();
                max - min
            }
            FxParam::Resonance => 1.0,
            FxParam::OutputMix => 100.0,
            FxParam::OutputWidth => 100.0,
            FxParam::DelayTime => 1.2,
            FxParam::Predelay => 0.2,
            FxParam::CompressorThreshold => 60.0,
            FxParam::Spread => 1.75,
            FxParam::Level => 2.0,
            FxParam::BranchGain1 | FxParam::BranchGain2 | FxParam::BranchGain3 => 1.0,
            _ => 1.0,
        }
    }

    fn range(self) -> (f64, f64) {
        match self {
            FxParam::Wet
            | FxParam::Depth
            | FxParam::Drive
            | FxParam::ReverbSize
            | FxParam::MultibandThreshold
            | FxParam::Variation
            | FxParam::FilterShape
            | FxParam::DimSize
            | FxParam::DimWet
            | FxParam::Depth2
            | FxParam::Blur
            | FxParam::Damp
            | FxParam::ReverbLow
            | FxParam::ReverbHigh => (UNIT_FRACTION.min, UNIT_FRACTION.max),
            FxParam::LevelOut
            | FxParam::BranchGain1
            | FxParam::BranchGain2
            | FxParam::BranchGain3 => (0.0, FX_OUTPUT_GAIN_MAX),
            FxParam::Feedback => (-0.95, 0.95),
            FxParam::Gain1 | FxParam::Gain2 => (-24.0, 24.0),
            FxParam::Freq1
            | FxParam::Freq2
            | FxParam::Cutoff
            | FxParam::Hpf
            | FxParam::Lpf
            | FxParam::SplitFreq => (20.0, 20_000.0),
            FxParam::Bandwidth => (0.0, 8.0),
            FxParam::Tone => (0.0, 1.0),
            FxParam::Rate => (0.01, 20.0),
            FxParam::Shift | FxParam::Balance => (-100.0, 100.0),
            FxParam::Range => (0.1, 5_000.0),
            FxParam::Width => (0.0, 800.0),
            FxParam::Reso1 | FxParam::Reso2 => (0.0, 100.0),
            FxParam::Time => (fx::MIN_DELAY_SECONDS, fx::MAX_DELAY_SECONDS),
            FxParam::Quarters => (
                oc_dsp::schema::delay::MIN_QUARTERS,
                oc_dsp::schema::delay::MAX_QUARTERS,
            ),
            FxParam::Makeup
            | FxParam::Band1Makeup
            | FxParam::Band2Makeup
            | FxParam::Band3Makeup => (-24.0, 24.0),
            FxParam::CompressorThreshold => (-60.0, 0.0),
            FxParam::Resonance => (0.0, 0.99),
            FxParam::OutputMix => (-100.0, 100.0),
            FxParam::OutputWidth => (0.0, 200.0),
            FxParam::DelayTime => (0.0, 1.2),
            FxParam::Predelay => (0.0, 0.2),
            FxParam::Spread => (0.25, 2.0),
            FxParam::Level => (0.0, 2.0),
        }
    }

    /// Apply a unit modulation amount in the parameter's control coordinate.
    fn apply(self, base: f64, modulation: f64) -> f64 {
        let value = if self == FxParam::LevelOut {
            if modulation == 0.0 {
                return base;
            }
            let level = base.max(0.0).sqrt() + modulation * self.modulation_scale();
            level.clamp(OUTPUT_FADER.min, OUTPUT_FADER.max).powi(2)
        } else if self.is_logarithmic() {
            base * 2f64.powf(modulation * 4.0)
        } else {
            base + modulation * self.modulation_scale()
        };
        let (lo, hi) = self.range();
        if value.is_finite() {
            value.clamp(lo, hi)
        } else {
            base.clamp(lo, hi)
        }
    }
}

fn fx_param_from_value(value: f64) -> FxParam {
    let index = value.round().max(0.0) as usize;
    FxParam::ALL.get(index).copied().unwrap_or_default()
}

const FULL_SWEEP_FX_PARAMS: [FxParam; 9] = [
    FxParam::Cutoff,
    FxParam::Freq1,
    FxParam::Freq2,
    FxParam::Gain1,
    FxParam::Gain2,
    FxParam::Band1Makeup,
    FxParam::Band2Makeup,
    FxParam::Band3Makeup,
    FxParam::MultibandThreshold,
];

/// A live depth multiplier for an effect-rack modulation route.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FxAuxiliary {
    pub source: ModSource,
    #[serde(default, skip_serializing_if = "is_false")]
    pub inverted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<ModInputCurve>,
}

/// One FX-parameter modulation route. `fx_index` is zero-based into
/// `SynthPatch::fx`. The rack is post-voice-sum, so voice-domain sources
/// (velocity, envelopes, keytrack) use a representative voice; see
/// `OpenSynth::fx_modulation_sources`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FxModRoute {
    pub source: ModSource,
    pub fx_index: usize,
    pub parameter: FxParam,
    /// -1.0..=1.0 fraction of the destination's modulation range.
    pub amount: f64,
    /// Re-centres a unipolar source on zero (2s-1).
    /// Sources that are already bipolar are left unchanged.
    #[serde(default)]
    pub bipolar: bool,
    /// Shapes the primary source before bipolar centering and auxiliary scaling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_curve: Option<ModInputCurve>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auxiliary: Option<FxAuxiliary>,
    /// Power-law bend -1..1 applied to the normalized primary source before bipolar recentering.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub curve_in: f64,
    /// Power-law bend -1..1 applied to the normalized auxiliary depth before scaling.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub aux_curve: f64,
    /// Power-law bend -1..1 applied to the normalized product before destination scaling.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub curve_out: f64,
    /// Control-rate one-pole rise time in seconds (0 bypasses the slew).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub slew_up: f64,
    /// Control-rate one-pole fall time in seconds (0 bypasses the slew).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub slew_down: f64,
}

impl Default for FxModRoute {
    fn default() -> Self {
        Self {
            source: mod_source_from_value(schema_discrete_default("fxmod.1.source")),
            fx_index: schema_discrete_default("fxmod.1.fx_index") as usize,
            parameter: fx_param_from_value(schema_discrete_default("fxmod.1.parameter")),
            amount: schema_dsp_default("fxmod.1.amount"),
            bipolar: schema_discrete_default("fxmod.1.bipolar") >= 0.5,
            input_curve: None,
            auxiliary: None,
            curve_in: 0.0,
            aux_curve: 0.0,
            curve_out: 0.0,
            slew_up: 0.0,
            slew_down: 0.0,
        }
    }
}

mod option_lfo_curve_points {
    use super::LFO_CURVE_POINTS;
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub(super) fn serialize<S>(
        value: &Option<Box<[f32; LFO_CURVE_POINTS]>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(points) => points.as_slice().serialize(serializer),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<Option<Box<[f32; LFO_CURVE_POINTS]>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let values = Option::<Vec<f32>>::deserialize(deserializer)?;
        let Some(values) = values else {
            return Ok(None);
        };
        if values.len() != LFO_CURVE_POINTS {
            return Err(D::Error::custom(format!(
                "expected {LFO_CURVE_POINTS} LFO curve points, got {}",
                values.len()
            )));
        }
        let mut points = Box::new([0.0; LFO_CURVE_POINTS]);
        for (dst, src) in points.iter_mut().zip(values) {
            *dst = if src.is_finite() {
                src.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        Ok(Some(points))
    }
}

/// Per-LFO settings for LFO 2..LFO 10. LFO 1 uses the flat fields in [`SynthPatch`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LfoSettings {
    pub rate: f64,
    #[serde(default)]
    pub shape_type: LfoShapeType,
    #[serde(default, skip_serializing_if = "is_default_shape")]
    pub shape: Arc<LfoShape>,
    pub sync: bool,
    pub retrigger: bool,
    /// Retired six-step sync selector, kept for old documents.
    pub division: usize,
    /// Index into [`LFO_SYNC_DIVISIONS`]; `None` uses the legacy division.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_div: Option<usize>,
    /// One-pole lag on the shaped output, 0 (bypass) .. 1 (0.5 s time constant).
    #[serde(default = "default_extra_lfo_smooth")]
    pub smooth: f64,
    /// Fade-in time after `delay`, in seconds.
    #[serde(default)]
    pub rise: f64,
    /// Silent lead-in before `rise` starts, in seconds.
    #[serde(default)]
    pub delay: f64,
    /// Phase skew -1..1; the cycle rate is unchanged.
    #[serde(default = "default_extra_lfo_bend")]
    pub bend: f64,
    /// Start phase in degrees; only a retriggered LFO applies it.
    #[serde(default = "default_extra_lfo_phase")]
    pub phase: f64,
    /// Free-running rate multiplied by ten.
    #[serde(default)]
    pub rate_x10: bool,
    /// Optional 256-point user contour backing `LfoWaveform::Curve` / `Smooth` on LFO 2..=10.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "option_lfo_curve_points"
    )]
    pub curve: Option<Box<[f32; LFO_CURVE_POINTS]>>,
}

impl Default for LfoSettings {
    fn default() -> Self {
        Self {
            rate: LFO_RATE_HZ.default,
            shape_type: LfoShapeType::from_value(schema_discrete_default("lfo2.shape")),
            shape: Arc::new(LfoShape::triangle()),
            sync: schema_discrete_default("lfo2.sync") >= 0.5,
            retrigger: schema_discrete_default("lfo2.retrigger") >= 0.5,
            division: schema_discrete_default("lfo2.division") as usize,
            sync_div: None,
            smooth: schema_dsp_default("lfo2.smooth"),
            rise: schema_dsp_default("lfo2.rise"),
            delay: schema_dsp_default("lfo2.delay"),
            bend: schema_dsp_default("lfo2.bend"),
            phase: schema_dsp_default("lfo2.phase"),
            rate_x10: schema_discrete_default("lfo2.rate_x10") >= 0.5,
            curve: None,
        }
    }
}

/// The matrix starts with 16 slots. Writing `mod.17..64` extends the vector.
fn default_mod_routes() -> Vec<ModRoute> {
    vec![ModRoute::default(); 16]
}

fn default_voice_amp() -> f64 {
    schema_dsp_default("voice.amp")
}

fn default_velocity_to_amp() -> f64 {
    schema_dsp_default("velocity.to_amp")
}

fn default_amp_damping() -> f64 {
    schema_dsp_default("amp.damping")
}

fn default_oscillator_c_level() -> f64 {
    schema_dsp_default("osc.c.level")
}

fn unity_gain() -> f64 {
    1.0
}

fn default_oscillator_c_waveform() -> Waveform {
    Waveform::Sine
}

fn default_unison_one() -> usize {
    1
}

fn default_lfo_curve() -> [f32; LFO_CURVE_POINTS] {
    std::array::from_fn(|index| {
        let phase = index as f64 / LFO_CURVE_POINTS as f64;
        (1.0 - 4.0 * (phase - 0.5).abs()) as f32
    })
}

/// Serialize the fixed curve as a plain array; a patch must carry every point.
mod lfo_curve_points {
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{LFO_CURVE_POINTS, default_lfo_curve};

    pub fn serialize<S: Serializer>(
        points: &[f32; LFO_CURVE_POINTS],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        points.as_slice().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<[f32; LFO_CURVE_POINTS], D::Error> {
        let values = Vec::<f32>::deserialize(deserializer)?;
        if values.len() != LFO_CURVE_POINTS {
            return Err(D::Error::custom(format!(
                "lfo_curve needs exactly {LFO_CURVE_POINTS} points"
            )));
        }
        let mut points = default_lfo_curve();
        for (target, value) in points.iter_mut().zip(values) {
            *target = if value.is_finite() {
                value.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        Ok(points)
    }
}

fn default_sub_semitones() -> f64 {
    -12.0
}

fn default_sub_waveform() -> SubShape {
    SubShape::Sine
}

fn default_keytrack_origin() -> f64 {
    60.0
}

fn default_pulse_width() -> f64 {
    schema_dsp_default("osc.c.pulse_width")
}

fn default_filter2_mode() -> FilterMode {
    filter_mode_from_value(schema_discrete_default("filter2.mode"))
}

fn default_filter_routing() -> FilterRouting {
    if schema_discrete_default("filter.routing") >= 0.5 {
        FilterRouting::Parallel
    } else {
        FilterRouting::Serial
    }
}

fn default_oscillator_pitch_track() -> [bool; 3] {
    [true; 3]
}

fn default_noise_color() -> f64 {
    0.5
}

fn is_default_noise_color(value: &f64) -> bool {
    *value == 0.5
}

fn default_filter_output_level() -> f64 {
    FILTER_OUTPUT_LEVEL.default
}

fn default_filter2_cutoff() -> f64 {
    FILTER_CUTOFF_HZ.default
}

fn default_filter_variation() -> f64 {
    schema_discrete_default("filter.variation")
}

fn default_filter2_resonance() -> f64 {
    0.15
}

fn default_env_attack() -> f64 {
    schema_dsp_default("env3.attack")
}

fn default_env_decay() -> f64 {
    schema_dsp_default("env3.decay")
}

fn default_filter_wet() -> f64 {
    1.0
}

fn default_env_sustain() -> f64 {
    schema_dsp_default("env3.sustain")
}

fn default_env_release() -> f64 {
    schema_dsp_default("env3.release")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SynthPatch {
    pub oscillator_a_waveform: Waveform,
    pub oscillator_a_level: f64,
    pub oscillator_a_pulse_width: f64,
    pub oscillator_a_wavetable_position: f64,
    // Warp defaults keep patches saved before wavetable warp loadable.
    #[serde(default)]
    pub oscillator_a_warp_mode: WarpMode,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_a_warp_amount: f64,
    /// Controls the sync edge window or the warp filter shape, depending on the mode.
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_a_warp_var: f64,
    #[serde(default)]
    pub oscillator_a_warp2_mode: WarpMode,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_a_warp2_amount: f64,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_a_warp2_var: f64,
    /// -1.0 (left) ..= 1.0 (right). Zero keeps the unpanned legacy signal.
    #[serde(default)]
    pub oscillator_a_pan: f64,
    /// Oscillator A transpose in semitones (octave + pitch + fine).
    #[serde(default)]
    pub oscillator_a_semitones: f64,
    /// Per-oscillator unison stacks. A keeps the legacy global fields above.
    #[serde(default = "default_unison_one")]
    pub oscillator_b_unison: usize,
    #[serde(default)]
    pub oscillator_b_detune_cents: f64,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_b_stereo_width: f64,
    pub oscillator_b_waveform: Waveform,
    pub oscillator_b_level: f64,
    pub oscillator_b_semitones: f64,
    pub oscillator_b_pulse_width: f64,
    pub oscillator_b_wavetable_position: f64,
    #[serde(default)]
    pub oscillator_b_warp_mode: WarpMode,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_b_warp_amount: f64,
    /// Controls the sync edge window or the warp filter shape, depending on the mode.
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_b_warp_var: f64,
    #[serde(default)]
    pub oscillator_b_warp2_mode: WarpMode,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_b_warp2_amount: f64,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_b_warp2_var: f64,
    #[serde(default)]
    pub oscillator_b_pan: f64,
    // Oscillator C defaults keep patches saved before it existed loadable.
    #[serde(default = "default_oscillator_c_waveform")]
    pub oscillator_c_waveform: Waveform,
    #[serde(default = "default_oscillator_c_level")]
    pub oscillator_c_level: f64,
    #[serde(default)]
    pub oscillator_c_semitones: f64,
    #[serde(default = "default_pulse_width")]
    pub oscillator_c_pulse_width: f64,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_c_wavetable_position: f64,
    #[serde(default)]
    pub oscillator_c_warp_mode: WarpMode,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_c_warp_amount: f64,
    /// Controls the sync edge window or the warp filter shape, depending on the mode.
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_c_warp_var: f64,
    #[serde(default)]
    pub oscillator_c_warp2_mode: WarpMode,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_c_warp2_amount: f64,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_c_warp2_var: f64,
    #[serde(default)]
    pub oscillator_c_pan: f64,
    #[serde(default = "default_unison_one")]
    pub oscillator_c_unison: usize,
    #[serde(default)]
    pub oscillator_c_detune_cents: f64,
    #[serde(default = "default_oscillator_fraction")]
    pub oscillator_c_stereo_width: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oscillator_velocity_zones: Option<[OscillatorVelocityZone; 3]>,
    /// Per-source MIDI note windows (`[OscA, OscB, OscC, Noise, Sub]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oscillator_key_zones: Option<[OscillatorKeyZone; 5]>,
    /// Per-source bypass of the main amplitude envelope (`[OscA, OscB, OscC, Noise, Sub]`).
    #[serde(default, skip_serializing_if = "no_amp_env_bypass")]
    pub amp_env_bypass: [bool; 5],
    /// A wavetable oscillator can use MIDI note zero as its fixed pitch reference.
    #[serde(default = "default_oscillator_pitch_track")]
    pub oscillator_pitch_track: [bool; 3],
    /// Retained ratio and frequency offset for each wavetable oscillator.
    #[serde(default, skip_serializing_if = "note_ratio::no_note_ratio_pitch")]
    pub note_ratio_pitch: [Option<NoteRatioPitch>; 3],
    pub ring_mod_level: f64,
    pub sub_level: f64,
    /// Sub oscillator transpose in semitones, with a default of -12.
    #[serde(default = "default_sub_semitones")]
    pub sub_semitones: f64,
    /// Sub oscillator fine tuning in cents, clamped to +/-100.
    #[serde(default)]
    pub sub_fine_cents: f64,
    /// Sub oscillator pan in -1..1 (0 is centre).
    #[serde(default)]
    pub sub_pan: f64,
    /// Sub oscillator shape, with a sine as the default.
    #[serde(default = "default_sub_waveform")]
    pub sub_waveform: SubShape,
    /// Sub oscillator start phase as a fraction of a cycle.
    #[serde(default)]
    pub sub_initial_phase: f64,
    /// Free-run the sub oscillator from the patch phase accumulator.
    #[serde(default)]
    pub sub_contiguous_phase: bool,
    pub noise_level: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise_sample: Option<NoiseSample>,
    #[serde(default)]
    pub noise_pan: f64,
    /// Procedural noise tilt / noise-sample pitch color (`0.0 = dark`, `0.5 = neutral`, `1.0 = bright`).
    #[serde(
        default = "default_noise_color",
        skip_serializing_if = "is_default_noise_color"
    )]
    pub noise_color: f64,
    /// Initial voice fader position, before matrix offsets and the FX rack.
    #[serde(default = "default_voice_amp")]
    pub voice_amp: f64,
    pub gain: f64,
    /// Linear output at full travel of the source patch's master fader.
    /// Independent of runtime loudness trim and applied only after rack processing.
    #[serde(default = "unity_gain")]
    pub master_full_scale: f64,
    /// Use a high-headroom drive stage and preserve feedback loss on
    /// resonant state-variable and four-pole loop filters.
    #[serde(default)]
    pub wide_filter_headroom: [bool; 2],
    /// Linear gain the engine's per-patch loudness law applies after `gain`.
    ///
    /// Runtime only: a document carries the level the operator wrote, and a
    /// serialized patch never carries this field. One is unity.
    #[serde(default = "unity_gain", skip)]
    pub loudness_gain: f64,
    /// Linear velocity-to-amplitude depth: 0 keeps the level constant, 1
    /// follows `velocity / 127`. Imported presets store 0; velocity is a matrix
    /// source there, not an implicit gain stage.
    #[serde(default = "default_velocity_to_amp")]
    pub velocity_to_amp: f64,
    #[serde(default)]
    pub arpeggiator: Option<arpeggiator::ArpSettings>,
    pub attack: f64,
    /// Constant unity plateau between attack completion and decay onset, in seconds.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub amp_hold: f64,
    pub decay: f64,
    /// Apply amplitude and filter sustain offsets in the fader domain.
    /// Stored sustain values remain linear gains.
    #[serde(default)]
    pub squared_sustain_controls: bool,
    pub sustain: f64,
    pub release: f64,
    pub amp_curve: f64,
    /// Per-stage shapes for amplitude, filter, Env 3 and Env 4, in that order.
    /// Without an override, an envelope uses its shared curve at every stage.
    #[serde(default, skip_serializing_if = "shared_envelope_curves")]
    pub envelope_stage_curves: [Option<EnvelopeStageCurves>; 4],
    /// How far note damping follows the played key: 0 gives every note the same
    /// decay and release; 1 halves the decay per octave above C4 and damps notes
    /// held under 0.4 s faster. Applied per note at note-on and note-off, so a
    /// live change reaches the next note, not the sounding one.
    #[serde(default = "default_amp_damping")]
    pub amp_damping: f64,
    pub detune_cents: f64,
    pub unison_voices: usize,
    pub stereo_width: f64,
    pub filter_cutoff: f64,
    pub filter_resonance: f64,
    pub filter_drive: f64,
    #[serde(default = "default_filter_variation")]
    pub filter_variation: f64,
    pub filter_mode: FilterMode,
    #[serde(default)]
    pub filter_model: FilterModel,
    /// Wet/dry mix of the filter section. The preset stores 0..100; 1.0 is fully wet.
    #[serde(default = "default_filter_wet")]
    pub filter_wet: f64,
    /// Fader for the wet branch with unity at 1.
    #[serde(default = "default_filter_output_level")]
    pub filter_output_level: f64,
    pub filter_keytrack: f64,
    /// MIDI note whose pitch is the un-keytracked cutoff. The preset's keytrack
    /// origin is C1 (32); 60 preserves the legacy engine behavior.
    #[serde(default = "default_keytrack_origin")]
    pub filter_keytrack_origin: f64,
    pub filter_envelope_amount: f64,
    pub filter_attack: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub filter_hold: f64,
    pub filter_decay: f64,
    pub filter_sustain: f64,
    pub filter_release: f64,
    pub filter_curve: f64,
    // Envelopes 3 and 4 are free-running ADSR sources for the modulation
    // matrix. Their defaults follow Env 1 so routing one is immediately useful.
    #[serde(default = "default_env_attack")]
    pub env3_attack: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub env3_hold: f64,
    #[serde(default = "default_env_decay")]
    pub env3_decay: f64,
    #[serde(default = "default_env_sustain")]
    pub env3_sustain: f64,
    #[serde(default = "default_env_release")]
    pub env3_release: f64,
    #[serde(default = "default_env_curve")]
    pub env3_curve: f64,
    #[serde(default = "default_env_attack")]
    pub env4_attack: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub env4_hold: f64,
    #[serde(default = "default_env_decay")]
    pub env4_decay: f64,
    #[serde(default = "default_env_sustain")]
    pub env4_sustain: f64,
    #[serde(default = "default_env_release")]
    pub env4_release: f64,
    #[serde(default = "default_env_curve")]
    pub env4_curve: f64,
    // Second filter; defaults are neutral and inert so old patches are unchanged.
    #[serde(default)]
    pub filter2_enabled: bool,
    #[serde(default = "default_filter2_cutoff")]
    pub filter2_cutoff: f64,
    #[serde(default = "default_filter2_resonance")]
    pub filter2_resonance: f64,
    #[serde(default)]
    pub filter2_drive: f64,
    #[serde(default = "default_filter_variation")]
    pub filter2_variation: f64,
    #[serde(default = "default_filter2_mode")]
    pub filter2_mode: FilterMode,
    #[serde(default)]
    pub filter2_model: FilterModel,
    /// Independent pitch tracking for Filter 2; `None` inherits `filter_keytrack`
    /// so older native documents keep their coupled keytrack behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter2_keytrack: Option<f64>,
    #[serde(default = "default_filter_wet")]
    pub filter2_wet: f64,
    #[serde(default = "default_filter_output_level")]
    pub filter2_output_level: f64,
    #[serde(default = "default_filter_routing")]
    pub filter_routing: FilterRouting,
    /// Per-source filter targets (A, B, C, noise, sub). `None` keeps the
    /// legacy `filter_routing` path; imported presets fill it only when they
    /// carry source routing slots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_filter_routes: Option<[SourceFilterRoute; 5]>,
    /// Independent routes to the effects buses and output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_fx_routing: Option<VoiceFxRouting>,
    pub lfo_rate: f64,
    pub lfo_pitch_cents: f64,
    /// Curve points edited by `lfo.curve.N` and used by LFO 1's curve selector.
    #[serde(default = "default_lfo_curve", with = "lfo_curve_points")]
    pub lfo_curve: [f32; LFO_CURVE_POINTS],
    #[serde(default)]
    pub lfo_shape_type: LfoShapeType,
    #[serde(default, skip_serializing_if = "is_default_shape")]
    pub lfo_shape: Arc<LfoShape>,
    pub lfo_retrigger: bool,
    pub lfo_sync: bool,
    pub lfo_division: usize,
    /// Index into [`LFO_SYNC_DIVISIONS`]; `None` uses the legacy division.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lfo_sync_div: Option<usize>,
    /// LFO 1 shaping, mirroring the per-LFO [`LfoSettings`] fields.
    #[serde(default = "default_lfo_smooth")]
    pub lfo_smooth: f64,
    #[serde(default)]
    pub lfo_rise: f64,
    #[serde(default)]
    pub lfo_delay: f64,
    #[serde(default = "default_lfo_bend")]
    pub lfo_bend: f64,
    #[serde(default = "default_lfo_phase")]
    pub lfo_phase: f64,
    #[serde(default)]
    pub lfo_rate_x10: bool,
    // LFO 2..LFO 10; LFO 1 keeps the flat fields above for ABI stability.
    #[serde(default)]
    pub extra_lfos: [LfoSettings; 9],
    /// Optional second coordinates for geometric paths. A lane shares phase,
    /// rate, retriggering, and fade between its two outputs.
    #[serde(default, skip_serializing_if = "no_path_coordinates")]
    pub lfo_path_y: [Option<Arc<LfoShape>>; 10],
    /// Source-backed control law for each LFO rate target.
    #[serde(default, skip_serializing_if = "no_lfo_rate_states")]
    pub lfo_rate_states: [Option<LfoRateState>; 10],
    #[serde(default, skip_serializing_if = "no_lfo_point_assignments")]
    pub lfo_point_assignments: [Option<LfoPointAssignment>; LFO_POINT_BUSES],
    pub step_rate: f64,
    pub step_sync: bool,
    pub step_division: usize,
    pub step_smoothing: f64,
    pub step_values: [f64; 16],
    pub monophonic: bool,
    pub polyphony: usize,
    pub legato: bool,
    pub glide_time: f64,
    pub oscillator_quality: usize,
    pub oscillator_start_phase: f64,
    pub oscillator_random_phase: f64,
    pub tuning_reference_hz: f64,
    pub tuning_transpose: f64,
    pub tuning_fine_cents: f64,
    pub custom_wavetable: Option<CustomWavetable>,
    // Optional per-oscillator tables; `None` falls back to `custom_wavetable`.
    #[serde(default)]
    pub oscillator_b_wavetable: Option<CustomWavetable>,
    #[serde(default)]
    pub oscillator_c_wavetable: Option<CustomWavetable>,
    pub macros: [f64; 4],
    #[serde(default)]
    pub extra_macros: [f64; 4],
    #[serde(default = "default_mod_routes")]
    pub mod_routes: Vec<ModRoute>,
    /// Synth-level FX rack. Missing in older documents, so it defaults empty.
    #[serde(default)]
    pub fx: Vec<SynthFx>,
    /// Decoded custom convolution impulses keyed by 0-based `fx.<slot>.ir_file`
    /// slot; attached onto `Conv` modules when `apply_fx_params` builds the rack.
    #[serde(skip)]
    pub fx_slot_impulses: [Option<Arc<fx::ConvolutionImpulse>>; fx::MAX_SYNTH_FX],
    /// Sample/multisample layers imported from a preset (or built directly).
    /// Decoded by `OpenSynth` at construction, never in the audio path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampler: Option<crate::sampler::SamplerPatch>,
    /// Post-voice FX parameter modulation. Missing in older documents.
    #[serde(default)]
    pub fx_mod_routes: Vec<FxModRoute>,
    /// MPE zones. Missing keeps the legacy single-channel controller path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mpe: Option<MpeConfig>,
    /// Per-oscillator granular sources; `None` means the slot is not granular.
    #[serde(default, skip_serializing_if = "source_slots_empty")]
    pub granular: [Option<granular::GranularPatch>; 3],
    /// Per-oscillator spectral sources; `None` means the slot is not spectral.
    #[serde(default, skip_serializing_if = "source_slots_empty")]
    pub spectral: [Option<spectral::SpectralPatch>; 3],
    /// Initial normalized mod-wheel (MIDI CC1) position in `[0.0, 1.0]` seeded
    /// on construction and reset until MIDI CC1 overrides a channel.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub initial_mod_wheel: f64,
}

impl Default for SynthPatch {
    fn default() -> Self {
        Self {
            oscillator_a_waveform: waveform_from_value(schema_discrete_default("osc.a.waveform")),
            oscillator_a_level: schema_dsp_default("osc.a.level"),
            oscillator_a_pulse_width: schema_dsp_default("osc.a.pulse_width"),
            oscillator_a_wavetable_position: schema_dsp_default("osc.a.wavetable_position"),
            oscillator_a_warp_mode: WarpMode::from_value(schema_discrete_default(
                "osc.a.warp_mode",
            )),
            oscillator_a_warp_amount: schema_dsp_default("osc.a.warp_amount"),
            oscillator_a_warp_var: schema_dsp_default("osc.a.warp_var"),
            oscillator_a_warp2_mode: WarpMode::from_value(schema_discrete_default(
                "osc.a.warp2_mode",
            )),
            oscillator_a_warp2_amount: schema_dsp_default("osc.a.warp2_amount"),
            oscillator_a_warp2_var: schema_dsp_default("osc.a.warp2_var"),
            oscillator_a_pan: schema_dsp_default("osc.a.pan"),
            oscillator_a_semitones: 0.0,
            oscillator_b_unison: schema_discrete_default("osc.b.unison") as usize,
            oscillator_b_detune_cents: schema_dsp_default("osc.b.detune"),
            oscillator_b_stereo_width: schema_dsp_default("osc.b.width"),
            oscillator_b_waveform: waveform_from_value(schema_discrete_default("osc.b.waveform")),
            oscillator_b_level: schema_dsp_default("osc.b.level"),
            oscillator_b_semitones: schema_dsp_default("osc.b.semitones"),
            oscillator_b_pulse_width: schema_dsp_default("osc.b.pulse_width"),
            oscillator_b_wavetable_position: schema_dsp_default("osc.b.wavetable_position"),
            oscillator_b_warp_mode: WarpMode::from_value(schema_discrete_default(
                "osc.b.warp_mode",
            )),
            oscillator_b_warp_amount: schema_dsp_default("osc.b.warp_amount"),
            oscillator_b_warp_var: schema_dsp_default("osc.b.warp_var"),
            oscillator_b_warp2_mode: WarpMode::from_value(schema_discrete_default(
                "osc.b.warp2_mode",
            )),
            oscillator_b_warp2_amount: schema_dsp_default("osc.b.warp2_amount"),
            oscillator_b_warp2_var: schema_dsp_default("osc.b.warp2_var"),
            oscillator_b_pan: schema_dsp_default("osc.b.pan"),
            oscillator_c_waveform: waveform_from_value(schema_discrete_default("osc.c.waveform")),
            oscillator_c_level: schema_dsp_default("osc.c.level"),
            oscillator_c_semitones: schema_dsp_default("osc.c.semitones"),
            oscillator_c_pulse_width: schema_dsp_default("osc.c.pulse_width"),
            oscillator_c_wavetable_position: schema_dsp_default("osc.c.wavetable_position"),
            oscillator_c_warp_mode: WarpMode::from_value(schema_discrete_default(
                "osc.c.warp_mode",
            )),
            oscillator_c_warp_amount: schema_dsp_default("osc.c.warp_amount"),
            oscillator_c_warp_var: schema_dsp_default("osc.c.warp_var"),
            oscillator_c_warp2_mode: WarpMode::from_value(schema_discrete_default(
                "osc.c.warp2_mode",
            )),
            oscillator_c_warp2_amount: schema_dsp_default("osc.c.warp2_amount"),
            oscillator_c_warp2_var: schema_dsp_default("osc.c.warp2_var"),
            oscillator_c_pan: schema_dsp_default("osc.c.pan"),
            oscillator_c_unison: schema_discrete_default("osc.c.unison") as usize,
            oscillator_c_detune_cents: schema_dsp_default("osc.c.detune"),
            oscillator_c_stereo_width: schema_dsp_default("osc.c.width"),
            oscillator_velocity_zones: None,
            oscillator_key_zones: None,
            amp_env_bypass: [false; 5],
            oscillator_pitch_track: default_oscillator_pitch_track(),
            note_ratio_pitch: [None; 3],
            ring_mod_level: schema_dsp_default("ring.level"),
            sub_level: schema_dsp_default("sub.level"),
            sub_semitones: -12.0,
            sub_fine_cents: 0.0,
            sub_pan: 0.0,
            sub_waveform: SubShape::from_value(schema_discrete_default("sub.waveform")),
            sub_initial_phase: 0.0,
            sub_contiguous_phase: schema_discrete_default("sub.contiguous_phase") >= 0.5,
            noise_level: schema_dsp_default("noise.level"),
            noise_sample: None,
            noise_pan: schema_discrete_default("noise.pan"),
            noise_color: default_noise_color(),
            voice_amp: default_voice_amp(),
            squared_sustain_controls: false,
            gain: schema_dsp_default("output.gain"),
            loudness_gain: 1.0,
            master_full_scale: 1.0,
            wide_filter_headroom: [false; 2],
            velocity_to_amp: schema_dsp_default("velocity.to_amp"),
            arpeggiator: None,
            attack: schema_dsp_default("amp.attack"),
            amp_hold: schema_dsp_default("amp.hold"),
            decay: schema_dsp_default("amp.decay"),
            sustain: schema_dsp_default("amp.sustain"),
            release: schema_dsp_default("amp.release"),
            amp_curve: schema_dsp_default("amp.curve"),
            envelope_stage_curves: [None; 4],
            amp_damping: schema_dsp_default("amp.damping"),
            detune_cents: schema_dsp_default("unison.detune"),
            unison_voices: schema_discrete_default("unison.voices") as usize,
            stereo_width: schema_dsp_default("osc.a.width"),
            filter_cutoff: FILTER_CUTOFF_HZ.default,
            filter_resonance: 0.15,
            filter_drive: 0.0,
            filter_variation: default_filter_variation(),
            filter_mode: filter_mode_from_value(schema_discrete_default("filter.mode")),
            filter_model: FilterModel::from_value(schema_discrete_default("filter.model")),
            filter_wet: 1.0,
            filter_keytrack: 0.25,
            filter_keytrack_origin: 60.0,
            filter_envelope_amount: schema_dsp_default("filter.env.amount"),
            filter_attack: schema_dsp_default("filter_env.attack"),
            filter_hold: schema_dsp_default("filter_env.hold"),
            filter_decay: schema_dsp_default("filter_env.decay"),
            filter_sustain: schema_dsp_default("filter_env.sustain"),
            filter_release: schema_dsp_default("filter_env.release"),
            filter_curve: schema_dsp_default("filter_env.curve"),
            env3_attack: schema_dsp_default("env3.attack"),
            env3_hold: schema_dsp_default("env3.hold"),
            env3_decay: schema_dsp_default("env3.decay"),
            env3_sustain: schema_dsp_default("env3.sustain"),
            env3_release: schema_dsp_default("env3.release"),
            env3_curve: schema_dsp_default("env3.curve"),
            env4_attack: schema_dsp_default("env4.attack"),
            env4_hold: schema_dsp_default("env4.hold"),
            env4_decay: schema_dsp_default("env4.decay"),
            env4_sustain: schema_dsp_default("env4.sustain"),
            env4_release: schema_dsp_default("env4.release"),
            env4_curve: schema_dsp_default("env4.curve"),
            filter2_enabled: schema_discrete_default("filter2.enabled") >= 0.5,
            filter2_cutoff: FILTER_CUTOFF_HZ.default,
            filter_output_level: FILTER_OUTPUT_LEVEL.default,
            filter2_output_level: FILTER_OUTPUT_LEVEL.default,
            filter2_resonance: 0.15,
            filter2_drive: 0.0,
            filter2_variation: default_filter_variation(),
            filter2_mode: filter_mode_from_value(schema_discrete_default("filter2.mode")),
            filter2_model: FilterModel::from_value(schema_discrete_default("filter2.model")),
            filter2_keytrack: None,
            filter2_wet: 1.0,
            filter_routing: default_filter_routing(),
            source_filter_routes: None,
            voice_fx_routing: None,
            lfo_rate: LFO_RATE_HZ.default,
            lfo_pitch_cents: 0.0,
            lfo_retrigger: schema_discrete_default("lfo.retrigger") >= 0.5,
            lfo_sync: schema_discrete_default("lfo.sync") >= 0.5,
            lfo_division: schema_discrete_default("lfo.division") as usize,
            lfo_sync_div: None,
            lfo_curve: default_lfo_curve(),
            lfo_shape_type: LfoShapeType::from_value(schema_discrete_default("lfo.shape")),
            lfo_shape: Arc::new(LfoShape::triangle()),
            lfo_smooth: schema_dsp_default("lfo.smooth"),
            lfo_rise: schema_dsp_default("lfo.rise"),
            lfo_delay: schema_dsp_default("lfo.delay"),
            lfo_bend: schema_dsp_default("lfo.bend"),
            lfo_phase: schema_dsp_default("lfo.phase"),
            lfo_rate_x10: schema_discrete_default("lfo.rate_x10") >= 0.5,
            extra_lfos: std::array::from_fn(|_| LfoSettings::default()),
            lfo_path_y: Default::default(),
            lfo_rate_states: Default::default(),
            lfo_point_assignments: Default::default(),
            step_rate: STEP_RATE_HZ.default,
            step_sync: schema_discrete_default("step.sync") >= 0.5,
            step_division: schema_discrete_default("step.division") as usize,
            step_smoothing: schema_dsp_default("step.smoothing"),
            step_values: [schema_dsp_default("step.1"); 16],
            monophonic: schema_discrete_default("voice.mono") >= 0.5,
            polyphony: schema_discrete_default("voice.polyphony") as usize,
            legato: schema_discrete_default("voice.legato") >= 0.5,
            glide_time: schema_dsp_default("voice.glide"),
            oscillator_quality: schema_discrete_default("quality.oversampling") as usize,
            oscillator_start_phase: 0.0,
            oscillator_random_phase: 0.0,
            tuning_reference_hz: TUNING_REFERENCE_HZ.default,
            tuning_transpose: TUNING_TRANSPOSE.default,
            tuning_fine_cents: TUNING_FINE.default,
            custom_wavetable: None,
            oscillator_b_wavetable: None,
            oscillator_c_wavetable: None,
            macros: [0.0; 4],
            extra_macros: [0.0; 4],
            mod_routes: default_mod_routes(),
            fx: Vec::new(),
            fx_slot_impulses: [const { None }; fx::MAX_SYNTH_FX],
            sampler: None,
            fx_mod_routes: Vec::new(),
            mpe: None,
            granular: [None, None, None],
            spectral: [None, None, None],
            initial_mod_wheel: 0.0,
        }
    }
}

fn source_slots_empty<T>(slots: &[Option<T>; 3]) -> bool {
    slots.iter().all(Option::is_none)
}

impl SynthPatch {
    /// Whether a fresh instrument can elide silence before its first note event.
    ///
    /// The caller must use a fixed sample rate and tempo, send only note-on and
    /// note-off messages, and preserve their order and relative sample offsets.
    pub fn can_shift_fresh_notes(&self) -> bool {
        // Idle advancement moves the LFOs and step sequencer. Exclude both
        // ways those phases can feed the voice, plus the rack and source
        // engines with their own render state. Oscillator phase and noise
        // seeds in the remaining voices are derived at note-on.
        self.has_dry_note_sources()
            && self.lfo_pitch_cents == 0.0
            && self.mod_routes.iter().all(|route| route.amount == 0.0)
            && !self.sub_contiguous_phase
    }

    #[inline]
    fn effective_master(&self) -> f64 {
        self.gain * self.master_full_scale * self.loudness_gain
    }

    fn has_dry_note_sources(&self) -> bool {
        let master = self.effective_master();
        master.is_finite()
            && !master.is_sign_negative()
            && self.fx.is_empty()
            && self.fx_mod_routes.is_empty()
            && self.arpeggiator.is_none()
            && self.mpe.is_none()
            && self.sampler.is_none()
            && self.custom_wavetable.is_none()
            && self.oscillator_b_wavetable.is_none()
            && self.oscillator_c_wavetable.is_none()
            && source_slots_empty(&self.granular)
            && source_slots_empty(&self.spectral)
            && self
                .waveforms()
                .iter()
                .all(|waveform| !matches!(waveform, Waveform::Granular | Waveform::Spectral))
    }

    /// Algorithmic latency of this patch's enabled FX rack, in samples. The
    /// offline renderer reports it as the track's source latency so the mixer's
    /// PDC aligns other tracks to the delay insert.
    pub fn fx_latency_samples(&self, sample_rate: u32) -> usize {
        fx::fx_rack_latency(&self.fx, f64::from(sample_rate))
    }

    /// Bound on the rack's output after the voice sum has gone silent.
    pub fn fx_drain_samples(&self, sample_rate: u32) -> usize {
        let mut bounded = std::borrow::Cow::Borrowed(self.fx.as_slice());
        for route in self.fx_mod_routes.iter().take(MAX_FX_MOD_ROUTES) {
            if !route.amount.is_finite() || route.amount == 0.0 {
                continue;
            }
            let Some(effect) = self.fx.get(route.fx_index).filter(|effect| effect.enabled) else {
                continue;
            };
            match (effect.fx_type, route.parameter) {
                (SynthFxType::Reverb, FxParam::ReverbSize) => {
                    let reverb = &mut bounded.to_mut()[route.fx_index];
                    reverb.set_param("size", UNIT_FRACTION.max);
                    if self
                        .fx_mod_routes
                        .iter()
                        .take(MAX_FX_MOD_ROUTES)
                        .any(|other| {
                            other.fx_index == route.fx_index
                                && other.parameter == FxParam::Wet
                                && other.amount.is_finite()
                                && other.amount != 0.0
                        })
                    {
                        reverb.set_param("mix", UNIT_FRACTION.max);
                    }
                }
                (SynthFxType::Reverb, FxParam::Feedback) => {
                    bounded.to_mut()[route.fx_index].set_param("feedback", 1.0);
                }
                (SynthFxType::Reverb | SynthFxType::Conv, FxParam::Predelay) => {
                    bounded.to_mut()[route.fx_index].set_param("predelay", 0.2);
                }
                (SynthFxType::Delay, FxParam::Quarters) => {
                    bounded.to_mut()[route.fx_index]
                        .set_param("quarters", oc_dsp::schema::delay::MAX_QUARTERS);
                }
                (
                    SynthFxType::Split
                    | SynthFxType::Split3
                    | SynthFxType::SplitMs
                    | SynthFxType::ParallelRack,
                    FxParam::BranchGain1 | FxParam::BranchGain2 | FxParam::BranchGain3,
                ) => {
                    let name = route.parameter.native_name();
                    let target = &mut bounded.to_mut()[route.fx_index];
                    if target.param(name).is_some_and(|v| v == 0.0) {
                        target.set_param(name, 1.0);
                    }
                }
                _ => {}
            }
        }
        fx::fx_rack_drain_samples(&bounded, f64::from(sample_rate))
    }

    /// Embedded table samples retained by a shared, resolved patch.
    pub fn embedded_wavetable_samples(&self) -> usize {
        [
            self.custom_wavetable.as_ref(),
            self.oscillator_b_wavetable.as_ref(),
            self.oscillator_c_wavetable.as_ref(),
        ]
        .into_iter()
        .flatten()
        .map(|table| table.samples.len())
        .sum()
    }

    /// Total embedded audio samples retained by this patch across wavetables
    /// and decoded convolution impulse responses.
    pub fn embedded_asset_samples(&self) -> usize {
        let mut total = self.embedded_wavetable_samples();
        for module in &self.fx {
            if let Some(impulse) = &module.impulse {
                total = total.saturating_add(impulse.sample_count());
            }
        }
        for (slot, impulse) in self.fx_slot_impulses.iter().enumerate() {
            let Some(impulse) = impulse else {
                continue;
            };
            let already_counted = self
                .fx
                .get(slot)
                .and_then(|module| module.impulse.as_ref())
                .is_some_and(|existing| Arc::ptr_eq(existing, impulse));
            if !already_counted {
                total = total.saturating_add(impulse.sample_count());
            }
        }
        total
    }

    fn waveforms(&self) -> [Waveform; 3] {
        [
            self.oscillator_a_waveform,
            self.oscillator_b_waveform,
            self.oscillator_c_waveform,
        ]
    }

    pub fn apply_params(&mut self, params: Option<&Vec<(String, ParamValue)>>) {
        if let Some(params) = params
            && let Err(error) = self.try_apply_params(params)
        {
            log::warn!("OpenSynth patch parameters rejected: {error}");
        }
    }

    /// Apply project parameters on top of a loaded patch, refusing MPE layout
    /// conflicts or FX overrides incompatible with the concrete rack slot schema
    /// atomically without mutating `self`.
    pub fn try_apply_project_params(
        &mut self,
        params: &[(String, ParamValue)],
    ) -> Result<(), String> {
        self.try_apply_project_params_with_fx_rack(params)?;
        Ok(())
    }

    /// Apply project parameters in one pass and return the resolved FX rack
    /// (including pre-compaction 1-based source slots) so playback, inspection
    /// and library capture never evaluate `resolve_fx_params` twice.
    pub fn try_apply_project_params_with_fx_rack(
        &mut self,
        params: &[(String, ParamValue)],
    ) -> Result<Option<ResolvedFxRack>, String> {
        let next_mpe = MpeConfig::with_params(self.mpe, params).map_err(|e| e.to_string())?;
        let next_fx = self.resolve_fx_params(params)?;
        self.mpe = next_mpe;
        if let Some((_, ParamValue::String(path))) =
            params.iter().find(|(name, _)| name == "wavetable.file")
        {
            match CustomWavetable::load(path) {
                Ok(table) => self.custom_wavetable = Some(table),
                Err(error) => {
                    log::warn!("OpenSynth could not load wavetable '{}': {}", path, error)
                }
            }
        }
        if let Some(rack) = &next_fx {
            self.fx = rack.slots.iter().map(|slot| slot.module.clone()).collect();
            self.fx_slot_impulses = [const { None }; fx::MAX_SYNTH_FX];
        }
        self.apply_non_fx_params(params);
        Ok(next_fx)
    }

    pub fn try_apply_params(
        &mut self,
        params: &[(String, ParamValue)],
    ) -> Result<(), MpeConfigError> {
        self.mpe = MpeConfig::with_params(self.mpe, params)?;
        if let Some((_, ParamValue::String(path))) =
            params.iter().find(|(name, _)| name == "wavetable.file")
        {
            match CustomWavetable::load(path) {
                Ok(table) => self.custom_wavetable = Some(table),
                Err(error) => {
                    log::warn!("OpenSynth could not load wavetable '{}': {}", path, error)
                }
            }
        }
        self.apply_fx_params(params);
        self.apply_non_fx_params(params);
        Ok(())
    }

    fn apply_non_fx_params(&mut self, params: &[(String, ParamValue)]) {
        // Track whether each LFO lane authors explicit breakpoint arrays,
        // `lfo*.curve.*` samples, explicit `lfo*.shape` mode, or explicit
        // `lfo*.shape.points` so custom contours are not overwritten by a
        // competing `lfo*.waveform` entry and omitted counts infer paired length.
        let mut shape_arrays_authored = [false; 10];
        let mut curve_samples_authored = [false; 10];
        let mut explicit_shape_type = [false; 10];
        let mut explicit_shape_value: [Option<LfoShapeType>; 10] = [None; 10];
        let mut explicit_points: [Option<usize>; 10] = [None; 10];
        for (name, value) in params {
            if let Some((lane, _)) = lfo_shape_field(name)
                && matches!(value, ParamValue::Array(_))
            {
                shape_arrays_authored[lane] = true;
            } else if let Some((lane, _)) = lfo_curve_index(name) {
                curve_samples_authored[lane] = true;
            } else if name == "lfo.shape" {
                explicit_shape_type[0] = true;
                if let Some(n) = param_as_f64_for_schema(name, value) {
                    explicit_shape_value[0] = Some(LfoShapeType::from_value(n));
                }
            } else if name == "lfo.shape.points" {
                if let Some(n) = param_as_f64_for_schema(name, value) {
                    explicit_points[0] = Some(schema_discrete_index(name, n));
                }
            } else if let Some((extra, field)) = extra_lfo_param(name) {
                let lane = extra + 1;
                if field == "shape" {
                    explicit_shape_type[lane] = true;
                    if let Some(n) = param_as_f64_for_schema(name, value) {
                        explicit_shape_value[lane] = Some(LfoShapeType::from_value(n));
                    }
                } else if field == "shape.points" {
                    if let Some(n) = param_as_f64_for_schema(name, value) {
                        explicit_points[lane] = Some(schema_discrete_index(name, n));
                    }
                } else if field.starts_with("curve.") {
                    curve_samples_authored[lane] = true;
                }
            }
        }
        for (name, value) in params {
            // `apply_fx_params` / `resolve_fx_params` already owns `fx.count` and `fx.N.*`
            // with last-write-wins count and module-aware unit conversion.
            if name == "fx.count" || parse_fx_param_name(name).is_some() {
                continue;
            }
            let Some(value) = param_as_f64_for_schema(name, value) else {
                continue;
            };
            let waveform_lane = if name == "lfo.waveform" {
                Some(0)
            } else {
                extra_lfo_param(name)
                    .filter(|(_, field)| *field == "waveform")
                    .map(|(extra, _)| extra + 1)
            };
            if let Some(lane) = waveform_lane {
                let wf = LfoWaveform::from_value(value);
                if matches!(
                    wf,
                    LfoWaveform::Curve | LfoWaveform::Smooth | LfoWaveform::Stepped
                ) && shape_arrays_authored[lane]
                    && !curve_samples_authored[lane]
                {
                    if !explicit_shape_type[lane] {
                        let target_type = if wf == LfoWaveform::Smooth {
                            LfoShapeType::Path
                        } else {
                            LfoShapeType::Curve
                        };
                        if lane == 0 {
                            self.lfo_shape_type = target_type;
                        } else {
                            self.extra_lfos[lane - 1].shape_type = target_type;
                        }
                    }
                    continue;
                }
            }
            self.set_signal_param(name, value);
        }
        // Explicit `lfo*.shape` always takes precedence over a competing
        // `lfo*.waveform` regardless of parameter ordering.
        for (lane, shape_type) in explicit_shape_value.into_iter().enumerate() {
            if let Some(target_type) = shape_type {
                if lane == 0 {
                    self.lfo_shape_type = target_type;
                } else {
                    self.extra_lfos[lane - 1].shape_type = target_type;
                }
            }
        }
        self.apply_lfo_shape_params(params, &explicit_points, &explicit_shape_type);
        self.normalize_shapes();
    }

    /// Shape point arrays arrive as `ParamValue::Array`, not as one number.
    fn apply_lfo_shape_params(
        &mut self,
        params: &[(String, ParamValue)],
        explicit_points: &[Option<usize>; 10],
        explicit_shape_type: &[bool; 10],
    ) {
        let mut x_lens = [None; 10];
        let mut y_lens = [None; 10];
        let mut curve_lens = [None; 10];
        for (name, value) in params {
            let Some((index, field)) = lfo_shape_field(name) else {
                continue;
            };
            let ParamValue::Array(values) = value else {
                continue;
            };
            let shape = if index == 0 {
                Arc::make_mut(&mut self.lfo_shape)
            } else {
                Arc::make_mut(&mut self.extra_lfos[index - 1].shape)
            };
            let target = match field {
                "x" => &mut shape.x,
                "y" => &mut shape.y,
                _ => &mut shape.curve,
            };
            let count = values.len().min(LFO_SHAPE_POINTS);
            for (slot, value) in target.iter_mut().zip(values.iter().take(count)) {
                *slot = value.clamp(0.0, 1.0) as f32;
            }
            match field {
                "x" => x_lens[index] = Some(count),
                "y" => y_lens[index] = Some(count),
                _ => curve_lens[index] = Some(count),
            }
            shape.points = shape.points.max(count).clamp(2, LFO_SHAPE_POINTS);
        }
        // When both coordinates are authored together without an explicit
        // `shape.points` key, match the active point count to the pair so
        // shrinking a shape drops trailing default points.
        for index in 0..10 {
            let has_xy = matches!((x_lens[index], y_lens[index]), (Some(_), Some(_)));
            if let (Some(nx), Some(ny)) = (x_lens[index], y_lens[index]) {
                let target_points = explicit_points[index]
                    .unwrap_or_else(|| nx.min(ny))
                    .clamp(2, LFO_SHAPE_POINTS);
                let shape = if index == 0 {
                    Arc::make_mut(&mut self.lfo_shape)
                } else {
                    Arc::make_mut(&mut self.extra_lfos[index - 1].shape)
                };
                // Reset bend entries beyond any authored `shape.curve` array so
                // expanding breakpoints without a curve array stays linear.
                let curve_end = curve_lens[index].unwrap_or(0);
                if curve_end < target_points {
                    for slot in &mut shape.curve[curve_end..target_points] {
                        *slot = 0.5;
                    }
                }
                shape.points = target_points;
            } else if let Some(explicit) = explicit_points[index]
                && (x_lens[index].is_some()
                    || y_lens[index].is_some()
                    || curve_lens[index].is_some())
            {
                let shape = if index == 0 {
                    Arc::make_mut(&mut self.lfo_shape)
                } else {
                    Arc::make_mut(&mut self.extra_lfos[index - 1].shape)
                };
                shape.points = explicit.clamp(2, LFO_SHAPE_POINTS);
            }
            // If explicit breakpoints were authored alongside a procedural
            // `lfo*.waveform` (e.g. Sample & Hold) without an explicit
            // `lfo*.shape`, select Curve mode so the contour plays.
            if has_xy && !explicit_shape_type[index] {
                let shape_type = if index == 0 {
                    &mut self.lfo_shape_type
                } else {
                    &mut self.extra_lfos[index - 1].shape_type
                };
                if matches!(
                    *shape_type,
                    LfoShapeType::ChaosA | LfoShapeType::ChaosB | LfoShapeType::RandomHold
                ) {
                    *shape_type = LfoShapeType::Curve;
                }
            }
        }
    }

    /// Resolve the numeric waveform selection to the shape the engine reads.
    fn apply_lfo_waveform(&mut self, index: usize, waveform: LfoWaveform) {
        if matches!(
            waveform,
            LfoWaveform::Curve | LfoWaveform::Smooth | LfoWaveform::Stepped
        ) {
            let target_type = if waveform == LfoWaveform::Smooth {
                // Smooth evaluates the user contour with cyclic Catmull-Rom splines.
                LfoShapeType::Path
            } else {
                LfoShapeType::Curve
            };
            let has_curve = index == 0 || self.extra_lfos[index - 1].curve.is_some();
            if has_curve {
                self.rebuild_lfo_curve_shape(index, target_type);
            } else if index > 0 {
                // Preserve an already-authored custom shape on LFO 2..=10.
                self.extra_lfos[index - 1].shape_type = target_type;
            }
            return;
        }
        let (new_shape, new_type) = match waveform {
            LfoWaveform::Sine => (LfoShape::sine(), LfoShapeType::Curve),
            LfoWaveform::Triangle => (LfoShape::triangle(), LfoShapeType::Curve),
            LfoWaveform::Saw => (LfoShape::saw(), LfoShapeType::Curve),
            LfoWaveform::Square => (LfoShape::square(), LfoShapeType::Curve),
            LfoWaveform::SampleAndHold => (LfoShape::triangle(), LfoShapeType::RandomHold),
            LfoWaveform::Curve | LfoWaveform::Smooth | LfoWaveform::Stepped => unreachable!(),
        };
        if index == 0 {
            self.lfo_shape = Arc::new(new_shape);
            self.lfo_shape_type = new_type;
        } else {
            self.extra_lfos[index - 1].shape = Arc::new(new_shape);
            self.extra_lfos[index - 1].shape_type = new_type;
        }
    }

    /// Build an LFO lane's shape from its 256-point curve controls.
    fn rebuild_lfo_curve_shape(&mut self, lane: usize, shape_type: LfoShapeType) {
        let x: Vec<f64> = (0..LFO_CURVE_POINTS)
            .map(|index| index as f64 / LFO_CURVE_POINTS as f64)
            .collect();
        let samples: &[f32; LFO_CURVE_POINTS] = if lane == 0 {
            &self.lfo_curve
        } else if let Some(curve) = self.extra_lfos[lane - 1].curve.as_deref() {
            curve
        } else {
            return;
        };
        let y: Vec<f64> = samples
            .iter()
            .map(|value| 0.5 * (*value as f64 + 1.0))
            .collect();
        let shape = Arc::new(LfoShape::from_points(&x, &y, &[0.5; LFO_CURVE_POINTS]));
        if lane == 0 {
            self.lfo_shape = shape;
            self.lfo_shape_type = shape_type;
        } else {
            self.extra_lfos[lane - 1].shape = shape;
            self.extra_lfos[lane - 1].shape_type = shape_type;
        }
    }

    /// Keep every active shape sorted; array params may arrive in any order.
    fn normalize_shapes(&mut self) {
        Arc::make_mut(&mut self.lfo_shape).sort_points();
        for settings in &mut self.extra_lfos {
            Arc::make_mut(&mut settings.shape).sort_points();
        }
    }

    /// Resolve `fx.count` / `fx.N.*` parameters into a replacement rack without
    /// mutating `self`, returning each resolved module together with its 1-based
    /// pre-compaction source slot so playback, library capture, and GUI
    /// inspection share one authoritative rack contract.
    pub fn resolve_fx_params(
        &self,
        params: &[(String, ParamValue)],
    ) -> Result<Option<ResolvedFxRack>, String> {
        let mut present = false;
        let declared_count = params
            .iter()
            .rev()
            .find(|(name, _)| name == "fx.count")
            .and_then(|(_, value)| param_as_f64(value))
            .map(|value| (value.round().max(0.0) as usize).min(fx::MAX_SYNTH_FX));
        let mut types: [Option<SynthFxType>; fx::MAX_SYNTH_FX] = [None; fx::MAX_SYNTH_FX];
        let mut enabled: [Option<bool>; fx::MAX_SYNTH_FX] = [None; fx::MAX_SYNTH_FX];
        let mut values: [Vec<(&str, &ParamValue)>; fx::MAX_SYNTH_FX] =
            std::array::from_fn(|_| Vec::new());
        for (name, value) in params {
            let Some((slot, field)) = parse_fx_param_name(name) else {
                continue;
            };
            // `fx.N.*` is 1-based like `mod.N.*`; index N-1 into the fixed rack.
            let Some(index) = slot.checked_sub(1) else {
                continue;
            };
            if index >= fx::MAX_SYNTH_FX {
                continue;
            }
            present = true;
            match field {
                "type" => {
                    let Some(fx_type) = fx_type_from_param(value) else {
                        return Err(format!("fx.{slot}.type: unrecognized FX module type"));
                    };
                    types[index] = Some(fx_type);
                }
                "enabled" => {
                    let flag = match value {
                        ParamValue::Bool(b) => Some(*b),
                        ParamValue::Number(n) if n.is_finite() => Some(*n >= 0.5),
                        ParamValue::String(s) => s
                            .trim()
                            .parse::<f64>()
                            .ok()
                            .filter(|n| n.is_finite())
                            .map(|n| n >= 0.5),
                        _ => None,
                    };
                    let Some(flag) = flag else {
                        return Err(format!("fx.{slot}.enabled: expected boolean or 0/1 toggle"));
                    };
                    enabled[index] = Some(flag);
                }
                _ => values[index].push((field, value)),
            }
        }
        if !present && declared_count.is_none() {
            return Ok(None);
        }
        if declared_count == Some(0) {
            return Ok(Some(ResolvedFxRack { slots: Vec::new() }));
        }

        let apply_slot = |index: usize,
                          module: &mut SynthFx,
                          slot_values: &[(&str, &ParamValue)],
                          inherited_slot: bool,
                          source_backed_slot: bool|
         -> Result<(), String> {
            if module.fx_type == SynthFxType::Conv
                && let Some(impulse) = &self.fx_slot_impulses[index]
            {
                module.impulse = Some(Arc::clone(impulse));
            }
            for (field, raw_value) in slot_values {
                let Some(value) = resolve_fx_param_value(
                    index + 1,
                    module.fx_type,
                    field,
                    raw_value,
                    inherited_slot,
                    source_backed_slot,
                )?
                else {
                    continue;
                };
                if module.param(field).is_some() {
                    module.set_param(field, value);
                } else {
                    module.params.push(((*field).to_string(), value));
                }
            }
            Ok(())
        };

        // Pure in-place overrides on an inherited rack (neither `fx.count` nor
        // any `fx.N.type` was authored): preserve inherited slots and refuse
        // any override (bare, dimensioned, or `enabled`) targeting an absent slot.
        if declared_count.is_none() && types.iter().all(Option::is_none) {
            let mut chain = self.fx.clone();
            for (index, slot_values) in values.iter().enumerate() {
                let Some(module) = chain.get_mut(index) else {
                    if let Some((field, _)) = slot_values.first() {
                        return Err(format!(
                            "fx.{}.{field}: FX slot {} is not populated in the loaded patch",
                            index + 1,
                            index + 1
                        ));
                    }
                    if enabled[index].is_some() {
                        return Err(format!(
                            "fx.{}.enabled: FX slot {} is not populated in the loaded patch",
                            index + 1,
                            index + 1
                        ));
                    }
                    continue;
                };
                if let Some(flag) = enabled[index] {
                    module.enabled = flag;
                }
                apply_slot(index, module, slot_values, true, true)?;
            }
            let slots = chain
                .into_iter()
                .enumerate()
                .map(|(index, module)| ResolvedFxSlot {
                    source_slot: index + 1,
                    inherited: true,
                    module,
                })
                .collect();
            return Ok(Some(ResolvedFxRack { slots }));
        }

        let target_count = match declared_count {
            Some(count) => count.min(fx::MAX_SYNTH_FX),
            None => types
                .iter()
                .rposition(Option::is_some)
                .map_or(0, |last| last + 1)
                .max(self.fx.len()),
        };

        // Without an explicit `fx.count` truncation, refuse overrides beyond
        // the active rack so typoed or orphaned slot indices never vanish silently.
        if declared_count.is_none() {
            for (index, slot_values) in values.iter().enumerate().skip(target_count) {
                if let Some((field, _)) = slot_values.first() {
                    return Err(format!(
                        "fx.{}.{field}: FX slot {} is not populated in the loaded patch",
                        index + 1,
                        index + 1
                    ));
                }
                if enabled[index].is_some() {
                    return Err(format!(
                        "fx.{}.enabled: FX slot {} is not populated in the loaded patch",
                        index + 1,
                        index + 1
                    ));
                }
            }
        }

        let mut slots = Vec::with_capacity(target_count);
        for (index, slot_values) in values.iter().enumerate().take(target_count) {
            let (mut module, inherited_slot, source_backed_slot) = if let Some(fx_type) =
                types[index]
            {
                let mut module = SynthFx::new(fx_type);
                let mut source_backed = false;
                if let Some(source) = self
                    .fx
                    .get(index)
                    .filter(|source| source.fx_type == fx_type)
                {
                    if fx_type == SynthFxType::Conv {
                        module.impulse = source.impulse.clone();
                    }
                    module.filter_cutoff = source.filter_cutoff;
                    module.filter_slope = source.filter_slope;
                    module.filter_peak_response = source.filter_peak_response;
                    source_backed = true;
                }
                module.enabled = enabled[index].unwrap_or(true);
                (module, false, source_backed)
            } else if let Some(inherited) = self.fx.get(index) {
                let mut module = inherited.clone();
                if let Some(flag) = enabled[index] {
                    module.enabled = flag;
                }
                (module, true, true)
            } else if declared_count.is_none() && slot_values.is_empty() && enabled[index].is_none()
            {
                // Preserve sparse inline rack compaction (`fx.2.type: reverb`)
                // when no explicit `fx.count` or override references the empty gap.
                continue;
            } else {
                return Err(format!(
                    "fx.{}.type: FX slot {} is not populated in the loaded patch and declares no module type",
                    index + 1,
                    index + 1
                ));
            };
            apply_slot(
                index,
                &mut module,
                slot_values,
                inherited_slot,
                source_backed_slot,
            )?;
            slots.push(ResolvedFxSlot {
                source_slot: index + 1,
                inherited: inherited_slot,
                module,
            });
        }
        Ok(Some(ResolvedFxRack { slots }))
    }

    /// Rebuild or override the rack from `fx.N.*` project parameters.
    /// Called only on load/edit paths.
    fn apply_fx_params(&mut self, params: &[(String, ParamValue)]) {
        match self.resolve_fx_params(params) {
            Ok(Some(rack)) => {
                self.fx = rack.into_modules();
                self.fx_slot_impulses = [const { None }; fx::MAX_SYNTH_FX];
            }
            Ok(None) => {}
            Err(error) => log::warn!("OpenSynth ignored invalid FX parameter override: {error}"),
        }
    }

    fn lfo_point_assignment(&self, bus: u8) -> Option<LfoPointAssignment> {
        let assignment = self
            .lfo_point_assignments
            .get(bus as usize)
            .copied()
            .flatten()?;
        let lane = usize::from(assignment.lane);
        let (shape_type, shape) = if lane == 0 {
            (self.lfo_shape_type, &self.lfo_shape)
        } else {
            let lfo = self.extra_lfos.get(lane - 1)?;
            (lfo.shape_type, &lfo.shape)
        };
        let point = usize::from(assignment.point);
        let valid = point < shape.points.min(LFO_SHAPE_POINTS)
            && match (shape_type, assignment.axis) {
                (
                    LfoShapeType::Curve,
                    LfoPointAxis::Time | LfoPointAxis::Y | LfoPointAxis::Bend,
                ) => true,
                (LfoShapeType::Path, LfoPointAxis::X | LfoPointAxis::Y) => self.lfo_path_y[lane]
                    .as_ref()
                    .is_some_and(|second| point < second.points.min(LFO_SHAPE_POINTS)),
                _ => false,
            };
        valid.then_some(assignment)
    }

    fn clear_lfo_sync_grid(&mut self, slot: usize) {
        if matches!(self.lfo_rate_states[slot], Some(LfoRateState::SyncGrid(_))) {
            self.lfo_rate_states[slot] = None;
        }
    }

    fn set_fx_param(&mut self, slot: usize, field: &str, value: f64) {
        let Some(index) = slot.checked_sub(1) else {
            return;
        };
        if index >= fx::MAX_SYNTH_FX {
            return;
        }
        let Some(module) = self.fx.get_mut(index) else {
            return;
        };
        match field {
            "type" => {
                let Some(fx_type) = SynthFxType::from_index(value) else {
                    return;
                };
                if module.fx_type == fx_type {
                    return;
                }
                let defaults = fx_type.default_params();
                module.fx_type = fx_type;
                module.filter_cutoff = fx::RackFilterCutoff::Native;
                module.filter_slope = None;
                // Reuse entries where possible. A type change can grow or retire storage.
                for (slot, (name, default)) in defaults.iter().enumerate() {
                    if let Some(entry) = module.params.get_mut(slot) {
                        entry.0.clear();
                        entry.0.push_str(name);
                        entry.1 = *default;
                    } else {
                        module.params.push(((*name).to_string(), *default));
                    }
                }
                module.params.truncate(defaults.len());
            }
            "enabled" => module.enabled = value >= 0.5,
            _ => module.set_param(field, value),
        }
    }

    /// Return false for unknown keys or an MPE edit that leaves an invalid layout.
    pub fn set_param(&mut self, name: &str, value: f64) -> bool {
        if let Some(parameter) = MpeParameter::from_name(name) {
            let mut config = self.mpe;
            parameter.apply(&mut config, value);
            if config.is_some_and(|config| config.validate().is_err()) {
                return false;
            }
            self.mpe = config;
            return true;
        }
        self.set_signal_param(name, value)
    }

    fn set_signal_param(&mut self, name: &str, value: f64) -> bool {
        // Invalid automation must not poison persistent patch state or DSP caches.
        if !value.is_finite() {
            return true;
        }
        if let Some((slot, upper)) = oscillator_velocity_param(name) {
            let zones = self.oscillator_velocity_zones.get_or_insert_default();
            let value = schema_discrete_index(name, value) as u8;
            if upper {
                zones[slot].max = value;
            } else {
                zones[slot].min = value;
            }
            return true;
        }
        if let Some((slot, upper)) = oscillator_key_param(name) {
            let zones = self.oscillator_key_zones.get_or_insert_default();
            let value = schema_discrete_index(name, value) as u8;
            if upper {
                zones[slot].max = value;
            } else {
                zones[slot].min = value;
            }
            return true;
        }
        if let Some(index) = oscillator_waveform_slot(name) {
            let waveforms = [
                &mut self.oscillator_a_waveform,
                &mut self.oscillator_b_waveform,
                &mut self.oscillator_c_waveform,
            ];
            *waveforms[index] = waveform_from_value(value);
            return true;
        }
        if let Some((lane, index)) = lfo_curve_index(name) {
            if lane == 0 {
                self.lfo_curve[index] = value.clamp(-1.0, 1.0) as f32;
                let shape_type = if self.lfo_shape_type == LfoShapeType::Path {
                    LfoShapeType::Path
                } else {
                    LfoShapeType::Curve
                };
                self.rebuild_lfo_curve_shape(0, shape_type);
            } else {
                let settings = &mut self.extra_lfos[lane - 1];
                let curve = settings
                    .curve
                    .get_or_insert_with(|| Box::new([0.0; LFO_CURVE_POINTS]));
                curve[index] = value.clamp(-1.0, 1.0) as f32;
                let shape_type = if settings.shape_type == LfoShapeType::Path {
                    LfoShapeType::Path
                } else {
                    LfoShapeType::Curve
                };
                self.rebuild_lfo_curve_shape(lane, shape_type);
            }
            return true;
        }
        if name == "fx.count" {
            let count = (value.round().max(0.0) as usize).min(fx::MAX_SYNTH_FX);
            self.fx.truncate(count);
            return true;
        }
        if let Some((index, field)) = parse_fx_param_name(name) {
            if !(1..=fx::MAX_SYNTH_FX).contains(&index)
                || field == "ir_file"
                || !(oc_dsp::schema::synth::is_known_fx_field(field)
                    || oc_dsp::schema::synth::is_raw_imported_fx_field(field))
            {
                return false;
            }
            self.set_fx_param(index, field, value);
            return true;
        }
        if self.set_oscillator_source_param(name, value) {
            return true;
        }
        if self.set_oscillator_work_param(name, value) {
            return true;
        }
        match name {
            "osc.a.pitch_track" => self.oscillator_pitch_track[0] = value >= 0.5,
            "osc.b.pitch_track" => self.oscillator_pitch_track[1] = value >= 0.5,
            "osc.c.pitch_track" => self.oscillator_pitch_track[2] = value >= 0.5,
            "osc.a.level" => self.oscillator_a_level = schema_dsp_clamp(name, value),
            "osc.a.pulse_width" => self.oscillator_a_pulse_width = schema_dsp_clamp(name, value),
            "osc.a.wavetable_position" => {
                self.oscillator_a_wavetable_position = schema_dsp_clamp(name, value)
            }
            "osc.a.warp_mode" => self.oscillator_a_warp_mode = WarpMode::from_value(value),
            "osc.a.warp_amount" => self.oscillator_a_warp_amount = schema_dsp_clamp(name, value),
            "osc.a.warp_var" => self.oscillator_a_warp_var = schema_dsp_clamp(name, value),
            "osc.a.warp2_mode" => self.oscillator_a_warp2_mode = WarpMode::from_value(value),
            "osc.a.warp2_amount" => self.oscillator_a_warp2_amount = schema_dsp_clamp(name, value),
            "osc.a.warp2_var" => self.oscillator_a_warp2_var = schema_dsp_clamp(name, value),
            "osc.a.pan" => self.oscillator_a_pan = schema_dsp_clamp(name, value),
            "osc.a.semitones" => self.oscillator_a_semitones = value.clamp(-48.0, 48.0),
            "osc.b.semitones" => self.oscillator_b_semitones = schema_dsp_clamp(name, value),
            "osc.b.pulse_width" => self.oscillator_b_pulse_width = schema_dsp_clamp(name, value),
            "osc.b.wavetable_position" => {
                self.oscillator_b_wavetable_position = schema_dsp_clamp(name, value)
            }
            "osc.b.warp_mode" => self.oscillator_b_warp_mode = WarpMode::from_value(value),
            "osc.b.warp_amount" => self.oscillator_b_warp_amount = schema_dsp_clamp(name, value),
            "osc.b.warp_var" => self.oscillator_b_warp_var = schema_dsp_clamp(name, value),
            "osc.b.warp2_mode" => self.oscillator_b_warp2_mode = WarpMode::from_value(value),
            "osc.b.warp2_amount" => self.oscillator_b_warp2_amount = schema_dsp_clamp(name, value),
            "osc.b.warp2_var" => self.oscillator_b_warp2_var = schema_dsp_clamp(name, value),
            "osc.b.pan" => self.oscillator_b_pan = schema_dsp_clamp(name, value),
            "osc.a.detune" => self.detune_cents = schema_dsp_clamp(name, value),
            "osc.b.detune" => self.oscillator_b_detune_cents = schema_dsp_clamp(name, value),
            "osc.a.width" => self.stereo_width = schema_dsp_clamp(name, value),
            "osc.b.width" => self.oscillator_b_stereo_width = schema_dsp_clamp(name, value),
            "osc.c.semitones" => self.oscillator_c_semitones = schema_dsp_clamp(name, value),
            "osc.c.pulse_width" => self.oscillator_c_pulse_width = schema_dsp_clamp(name, value),
            "osc.c.wavetable_position" => {
                self.oscillator_c_wavetable_position = schema_dsp_clamp(name, value)
            }
            "osc.c.warp_mode" => self.oscillator_c_warp_mode = WarpMode::from_value(value),
            "osc.c.warp_amount" => self.oscillator_c_warp_amount = schema_dsp_clamp(name, value),
            "osc.c.warp_var" => self.oscillator_c_warp_var = schema_dsp_clamp(name, value),
            "osc.c.warp2_mode" => self.oscillator_c_warp2_mode = WarpMode::from_value(value),
            "osc.c.warp2_amount" => self.oscillator_c_warp2_amount = schema_dsp_clamp(name, value),
            "osc.c.warp2_var" => self.oscillator_c_warp2_var = schema_dsp_clamp(name, value),
            "osc.c.pan" => self.oscillator_c_pan = schema_dsp_clamp(name, value),
            "osc.c.detune" => self.oscillator_c_detune_cents = schema_dsp_clamp(name, value),
            "osc.c.width" => self.oscillator_c_stereo_width = schema_dsp_clamp(name, value),
            "sub.level" => self.sub_level = schema_dsp_clamp(name, value),
            "sub.semitones" => self.sub_semitones = value.clamp(-48.0, 48.0),
            "sub.fine" | "sub.fine_cents" => self.sub_fine_cents = value.clamp(-100.0, 100.0),
            "sub.pan" => self.sub_pan = value.clamp(-1.0, 1.0),
            "sub.waveform" | "sub.shape" => self.sub_waveform = SubShape::from_value(value),
            "sub.initial_phase" => self.sub_initial_phase = value.clamp(0.0, 1.0),
            "sub.contiguous_phase" => self.sub_contiguous_phase = value >= 0.5,
            "noise.level" => self.noise_level = schema_dsp_clamp(name, value),
            "noise.pan" => self.noise_pan = value.clamp(-1.0, 1.0),
            "noise.color" => self.noise_color = value.clamp(0.0, 1.0),
            "output.gain" | "gain" => self.gain = schema_dsp_clamp(name, value),
            "output.loudness_trim_db" => {
                let db = value.clamp(-60.0, 24.0);
                self.loudness_gain = 10.0_f64.powf(db / 20.0);
            }
            "amp.attack" | "attack" => self.attack = schema_dsp_clamp(name, value),
            "amp.hold" => self.amp_hold = schema_dsp_clamp(name, value),
            "amp.decay" | "decay" => self.decay = schema_dsp_clamp(name, value),
            "amp.sustain" | "sustain" => self.sustain = schema_dsp_clamp(name, value),
            "amp.curve" => {
                self.amp_curve = schema_dsp_clamp(name, value);
                self.envelope_stage_curves[0] = None;
            }
            "amp.damping" => self.amp_damping = schema_dsp_clamp(name, value),
            "voice.amp" => self.voice_amp = schema_dsp_clamp(name, value),
            "velocity.to_amp" => self.velocity_to_amp = schema_dsp_clamp(name, value),
            "unison.detune" | "detune" => self.detune_cents = schema_dsp_clamp(name, value),
            "unison.width" | "stereo_width" => self.stereo_width = schema_dsp_clamp(name, value),
            "filter.cutoff" | "cutoff" => self.filter_cutoff = schema_dsp_clamp(name, value),
            "filter.resonance" | "resonance" => self.filter_resonance = value.clamp(0.0, 1.0),
            "filter.variation" => {
                self.filter_variation = value.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max)
            }
            "filter.drive" => self.filter_drive = value.clamp(0.0, 1.0),
            "filter.wet" => self.filter_wet = value.clamp(0.0, 1.0),
            "filter.mode" => self.filter_mode = filter_mode_from_value(value),
            "filter.model" => self.filter_model = FilterModel::from_value(value),
            "filter.keytrack" => self.filter_keytrack = value.clamp(0.0, 1.0),
            "filter.keytrack.origin" => self.filter_keytrack_origin = value.clamp(0.0, 127.0),
            "filter.env.amount" => self.filter_envelope_amount = schema_dsp_clamp(name, value),
            "filter_env.attack" => self.filter_attack = schema_dsp_clamp(name, value),
            "filter_env.hold" => self.filter_hold = schema_dsp_clamp(name, value),
            "filter_env.decay" => self.filter_decay = schema_dsp_clamp(name, value),
            "filter_env.sustain" => self.filter_sustain = schema_dsp_clamp(name, value),
            "filter_env.release" => self.filter_release = schema_dsp_clamp(name, value),
            "filter_env.curve" => {
                self.filter_curve = schema_dsp_clamp(name, value);
                self.envelope_stage_curves[1] = None;
            }
            "env3.attack" => self.env3_attack = schema_dsp_clamp(name, value),
            "env3.hold" => self.env3_hold = schema_dsp_clamp(name, value),
            "env3.decay" => self.env3_decay = schema_dsp_clamp(name, value),
            "env3.sustain" => self.env3_sustain = schema_dsp_clamp(name, value),
            "env3.release" => self.env3_release = schema_dsp_clamp(name, value),
            "env3.curve" => {
                self.env3_curve = schema_dsp_clamp(name, value);
                self.envelope_stage_curves[2] = None;
            }
            "env4.attack" => self.env4_attack = schema_dsp_clamp(name, value),
            "env4.hold" => self.env4_hold = schema_dsp_clamp(name, value),
            "env4.decay" => self.env4_decay = schema_dsp_clamp(name, value),
            "env4.sustain" => self.env4_sustain = schema_dsp_clamp(name, value),
            "env4.release" => self.env4_release = schema_dsp_clamp(name, value),
            "env4.curve" => {
                self.env4_curve = schema_dsp_clamp(name, value);
                self.envelope_stage_curves[3] = None;
            }
            "filter2.enabled" => self.filter2_enabled = value >= 0.5,
            "filter.level_out" => self.filter_output_level = schema_dsp_clamp(name, value),
            "filter2.level_out" => self.filter2_output_level = schema_dsp_clamp(name, value),
            "filter2.cutoff" => self.filter2_cutoff = schema_dsp_clamp(name, value),
            "filter2.resonance" => self.filter2_resonance = value.clamp(0.0, 1.0),
            "filter2.variation" => {
                self.filter2_variation = value.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max)
            }
            "filter2.drive" => self.filter2_drive = value.clamp(0.0, 1.0),
            "filter2.wet" => self.filter2_wet = value.clamp(0.0, 1.0),
            "filter2.mode" => self.filter2_mode = filter_mode_from_value(value),
            "filter2.model" => self.filter2_model = FilterModel::from_value(value),
            "filter2.keytrack" => self.filter2_keytrack = Some(value.clamp(0.0, 1.0)),
            "filter.routing" => {
                self.filter_routing = match value.round() as i32 {
                    1 => FilterRouting::Parallel,
                    2 => FilterRouting::SerialReverse,
                    _ => FilterRouting::Serial,
                }
            }
            "lfo.rate" => self.lfo_rate = schema_dsp_clamp(name, value),
            "lfo.pitch" => self.lfo_pitch_cents = value.clamp(0.0, 200.0),
            "lfo.waveform" => self.apply_lfo_waveform(0, LfoWaveform::from_value(value)),
            "lfo.shape" => self.lfo_shape_type = LfoShapeType::from_value(value),
            "lfo.shape.points" => {
                Arc::make_mut(&mut self.lfo_shape).points = schema_discrete_index(name, value)
            }
            "lfo.retrigger" => self.lfo_retrigger = value >= 0.5,
            "lfo.sync" => self.lfo_sync = value >= 0.5,
            "lfo.division" => self.lfo_division = schema_discrete_index(name, value),
            "lfo.sync_div" => {
                let division = Some(schema_discrete_index(name, value));
                if self.lfo_sync_div != division {
                    self.clear_lfo_sync_grid(0);
                    self.lfo_sync_div = division;
                }
            }
            "lfo.smooth" => self.lfo_smooth = schema_dsp_clamp(name, value),
            "lfo.rise" => self.lfo_rise = schema_dsp_clamp(name, value),
            "lfo.delay" => self.lfo_delay = schema_dsp_clamp(name, value),
            "lfo.bend" => self.lfo_bend = schema_dsp_clamp(name, value),
            "lfo.phase" => self.lfo_phase = schema_dsp_clamp(name, value),
            "lfo.rate_x10" => self.lfo_rate_x10 = value >= 0.5,
            "step.rate" => self.step_rate = schema_dsp_clamp(name, value),
            "step.sync" => self.step_sync = value >= 0.5,
            "step.division" => self.step_division = schema_discrete_index(name, value),
            "step.smoothing" => self.step_smoothing = schema_dsp_clamp(name, value),
            "voice.mono" => self.monophonic = value >= 0.5,
            "voice.polyphony" => self.polyphony = schema_discrete_index(name, value),
            "voice.legato" => self.legato = value >= 0.5,
            "voice.glide" => self.glide_time = schema_dsp_clamp(name, value),
            "quality.oversampling" => self.oscillator_quality = schema_discrete_index(name, value),
            "osc.start_phase" => self.oscillator_start_phase = value.clamp(0.0, 1.0),
            "osc.random_phase" => self.oscillator_random_phase = value.clamp(0.0, 1.0),
            "tuning.reference_hz" => {
                self.tuning_reference_hz = TUNING_REFERENCE_HZ
                    .clamp(value)
                    .expect("valid tuning domain and finite value")
            }
            "tuning.transpose" => {
                self.tuning_transpose = TUNING_TRANSPOSE
                    .clamp(value)
                    .expect("valid tuning domain and finite value")
            }
            "tuning.fine" => {
                self.tuning_fine_cents = TUNING_FINE
                    .clamp(value)
                    .expect("valid tuning domain and finite value")
            }
            _ => {
                if let Some(index) = indexed_param(name, "macro.", 8) {
                    if index < 4 {
                        self.macros[index] = value.clamp(0.0, 1.0);
                    } else {
                        self.extra_macros[index - 4] = value.clamp(0.0, 1.0);
                    }
                } else if let Some(index) = indexed_param(name, "step.", 16) {
                    self.step_values[index] = schema_dsp_clamp(name, value);
                } else if let Some((index, field)) = extra_lfo_param(name) {
                    if field == "waveform" {
                        self.apply_lfo_waveform(index + 1, LfoWaveform::from_value(value));
                        return true;
                    }
                    let settings = &mut self.extra_lfos[index];
                    match field {
                        "rate" => settings.rate = schema_dsp_clamp(name, value),
                        "shape" => settings.shape_type = LfoShapeType::from_value(value),
                        "shape.points" => {
                            Arc::make_mut(&mut settings.shape).points =
                                schema_discrete_index(name, value)
                        }
                        "sync" => settings.sync = value >= 0.5,
                        "retrigger" => settings.retrigger = value >= 0.5,
                        "division" => settings.division = schema_discrete_index(name, value),
                        "sync_div" => {
                            let division = Some(schema_discrete_index(name, value));
                            if settings.sync_div != division {
                                settings.sync_div = division;
                                self.clear_lfo_sync_grid(index + 1);
                            }
                        }
                        "smooth" => settings.smooth = schema_dsp_clamp(name, value),
                        "rise" => settings.rise = schema_dsp_clamp(name, value),
                        "delay" => settings.delay = schema_dsp_clamp(name, value),
                        "bend" => settings.bend = schema_dsp_clamp(name, value),
                        "phase" => settings.phase = schema_dsp_clamp(name, value),
                        "rate_x10" => settings.rate_x10 = value >= 0.5,
                        _ => return false,
                    }
                } else if let Some((index, field)) = fx_mod_route_param(name) {
                    if index >= self.fx_mod_routes.len() {
                        self.fx_mod_routes.resize(index + 1, FxModRoute::default());
                    }
                    match field {
                        "source" => self.fx_mod_routes[index].source = mod_source_from_value(value),
                        "fx_index" => {
                            self.fx_mod_routes[index].fx_index = value.round().max(0.0) as usize;
                        }
                        "parameter" => {
                            self.fx_mod_routes[index].parameter = fx_param_from_value(value)
                        }
                        "amount" => {
                            self.fx_mod_routes[index].amount = schema_dsp_clamp(name, value)
                        }
                        "bipolar" => self.fx_mod_routes[index].bipolar = value >= 0.5,
                        _ => return false,
                    }
                } else if let Some((index, field)) = route_param(name) {
                    // Writing any high slot materializes the whole 64-slot matrix.
                    if index >= self.mod_routes.len() {
                        self.mod_routes.resize(MAX_MOD_ROUTES, ModRoute::default());
                    }
                    match field {
                        "source" => self.mod_routes[index].source = mod_source_from_value(value),
                        "destination" => {
                            self.mod_routes[index].destination = mod_destination_from_value(value)
                        }
                        "amount" => self.mod_routes[index].amount = schema_dsp_clamp(name, value),
                        "curve" => self.mod_routes[index].curve = schema_dsp_clamp(name, value),
                        "slew_up" => self.mod_routes[index].slew_up = schema_dsp_clamp(name, value),
                        "slew_down" => {
                            self.mod_routes[index].slew_down = schema_dsp_clamp(name, value)
                        }
                        "bipolar" => self.mod_routes[index].bipolar = value >= 0.5,
                        // 0 disables the auxiliary source; other values index the source table at one.
                        "aux" => {
                            let aux = value.round() as i32;
                            self.mod_routes[index].auxiliary = if aux <= 0 {
                                None
                            } else {
                                Some(mod_source_from_value(f64::from(aux) - 1.0))
                            };
                        }
                        "aux_invert" => {
                            self.mod_routes[index].auxiliary_inverted = value >= 0.5;
                        }
                        "pitch_range" => {
                            self.mod_routes[index].pitch_range = schema_dsp_clamp(name, value);
                        }
                        _ => return false,
                    }
                } else {
                    return false;
                }
            }
        }
        true
    }

    /// Estimates oscillator lane-seconds for one gated note. Read only the
    /// scalar controls used by the estimate, without preparing the full patch.
    pub fn estimate_oscillator_work(params: &[(String, ParamValue)], gate_seconds: f64) -> f64 {
        let (lanes, release) = Self::oscillator_work_shape(params);
        (gate_seconds + release) * lanes as f64
    }

    /// Oscillator lanes per voice and release in seconds, for work estimates.
    pub fn oscillator_work_shape(params: &[(String, ParamValue)]) -> (usize, f64) {
        let mut patch = Self::default();
        let modulates_release = Self::params_target_amp_release(params);
        for (name, value) in params {
            if let Some(value) = param_as_f64(value).filter(|value| value.is_finite()) {
                if modulates_release && route_param(name).is_some() {
                    patch.set_param(name, value);
                } else {
                    patch.set_oscillator_work_param(name, value);
                }
            }
        }
        // The primary oscillator's phase loop runs even at zero level.
        let lanes = patch.unison_voices
            + usize::from(patch.oscillator_b_level > 0.0 || patch.ring_mod_level > 0.0)
                * patch.oscillator_b_unison
            + usize::from(patch.oscillator_c_level > 0.0) * patch.oscillator_c_unison;
        (lanes, patch.max_amp_release_seconds())
    }

    fn set_oscillator_source_param(&mut self, name: &str, value: f64) -> bool {
        let Some((slot, rest)) = oscillator_source_slot(name) else {
            return false;
        };
        if let Some(field) = rest.strip_prefix("granular.") {
            if field == "sample" {
                return false;
            }
            let target = self.granular[slot].get_or_insert_default();
            match field {
                "root_note" => target.root_note = schema_dsp_clamp(name, value),
                "density" => target.density = schema_dsp_clamp(name, value),
                "grain_length" => target.grain_length = schema_dsp_clamp(name, value),
                "position" => target.position = schema_dsp_clamp(name, value),
                "loop_start" => target.loop_start = schema_dsp_clamp(name, value),
                "loop_end" => target.loop_end = schema_dsp_clamp(name, value),
                "ping_pong" => target.ping_pong = value >= 0.5,
                "loop_grains" => target.loop_grains = value >= 0.5,
                "scan_rate" => target.scan_rate = schema_dsp_clamp(name, value),
                "window" => target.window = granular::GrainWindow::from_value(value),
                "window_param" => target.window_param = schema_dsp_clamp(name, value),
                "window_skew" => target.window_skew = schema_dsp_clamp(name, value),
                "random_offset" => target.random_offset = schema_dsp_clamp(name, value),
                "random_length" => target.random_length = schema_dsp_clamp(name, value),
                "random_pitch" => target.random_pitch = schema_dsp_clamp(name, value),
                "random_direction" => target.random_direction = schema_dsp_clamp(name, value),
                "random_pan" => target.random_pan = schema_dsp_clamp(name, value),
                "random_gain" => target.random_gain = schema_dsp_clamp(name, value),
                "reverse" => target.reverse = value >= 0.5,
                "pitch_track" => target.pitch_track = value >= 0.5,
                "channel_mode" => {
                    target.channel_mode = granular::source_channel_mode_from_value(value);
                }
                "pitch_mode" => target.pitch_mode = granular::pitch_mode_from_value(value),
                "read_mode" => target.read_mode = granular::read_mode_from_value(value),
                _ => return false,
            }
            return true;
        }
        if let Some(field) = rest.strip_prefix("spectral.") {
            if field == "sample" {
                return false;
            }
            let target = self.spectral[slot].get_or_insert_default();
            match field {
                "root_note" => target.root_note = schema_dsp_clamp(name, value),
                "position" => target.position = schema_dsp_clamp(name, value),
                "loop_start" => target.loop_start = schema_dsp_clamp(name, value),
                "loop_end" => target.loop_end = schema_dsp_clamp(name, value),
                "ping_pong" => target.ping_pong = value >= 0.5,
                "scan_rate" => target.scan_rate = schema_dsp_clamp(name, value),
                "pitch_track" => target.pitch_track = value >= 0.5,
                "warp" => target.warp = spectral::SpectralWarp::from_value(value),
                "morph" => target.morph = schema_dsp_clamp(name, value),
                "warp_var" => target.warp_var = schema_dsp_clamp(name, value),
                "warp2" => target.warp2 = spectral::SpectralWarp::from_value(value),
                "morph2" => target.morph2 = schema_dsp_clamp(name, value),
                "warp2_var" => target.warp2_var = schema_dsp_clamp(name, value),
                "bend" => target.bend = schema_dsp_clamp(name, value),
                "filter_mix" => target.filter_mix = schema_dsp_clamp(name, value),
                "phase_lock" => target.phase_lock = schema_dsp_clamp(name, value),
                "transients" => target.transients = value >= 0.5,
                "low_hz" => target.low_hz = schema_dsp_clamp(name, value),
                "high_hz" => target.high_hz = schema_dsp_clamp(name, value),
                "band_smooth" => target.band_smooth = value >= 0.5,
                _ => return false,
            }
            return true;
        }
        false
    }

    fn set_oscillator_work_param(&mut self, name: &str, value: f64) -> bool {
        match name {
            "osc.a.unison" | "unison.voices" => {
                self.unison_voices = schema_discrete_index(name, value)
            }
            "osc.b.unison" => self.oscillator_b_unison = schema_discrete_index(name, value),
            "osc.c.unison" => self.oscillator_c_unison = schema_discrete_index(name, value),
            "osc.b.level" => self.oscillator_b_level = schema_dsp_clamp(name, value),
            "osc.c.level" => self.oscillator_c_level = schema_dsp_clamp(name, value),
            "ring.level" => self.ring_mod_level = schema_dsp_clamp(name, value),
            "amp.release" | "release" => self.release = schema_dsp_clamp(name, value),
            _ => return false,
        }
        true
    }

    /// Apply host automation, whose parameter payload is normalized to 0.0-1.0.
    pub fn set_normalized_param(&mut self, name: &str, normalized: f64) {
        if !normalized.is_finite() {
            return;
        }
        self.set_param(name, normalized_param_to_physical(name, normalized));
    }
}

/// The discrete controls explicitly mapped by the version-2 automation ABI.
/// Other catalog controls retain their historical unit-fraction fallback until
/// a separately versioned automation migration defines their DSP law.
fn discrete_automation_domain(name: &str) -> Option<oc_device_schema::synth::SynthNumericDomain> {
    let supported = match name {
        "osc.waveform"
        | "waveform"
        | "osc.a.waveform"
        | "osc.b.waveform"
        | "osc.c.waveform"
        | "osc.a.pitch_track"
        | "osc.b.pitch_track"
        | "osc.c.pitch_track"
        | "lfo.waveform"
        | "osc.a.warp_mode"
        | "osc.b.warp_mode"
        | "osc.c.warp_mode"
        | "osc.a.warp2_mode"
        | "osc.b.warp2_mode"
        | "osc.c.warp2_mode"
        | "filter.mode"
        | "filter2.mode"
        | "filter.model"
        | "filter2.model"
        | "filter.routing"
        | "quality.oversampling"
        | "unison.voices"
        | "osc.a.unison"
        | "osc.b.unison"
        | "osc.c.unison"
        | "lfo.division"
        | "step.division"
        | "step.sync"
        | "sub.waveform"
        | "sub.shape"
        | "lfo.shape"
        | "lfo.sync_div"
        | "voice.polyphony" => true,
        name if name.starts_with("mod.") => matches!(
            name.rsplit('.').next(),
            Some("source" | "destination" | "aux" | "bipolar" | "aux_invert")
        ),
        name if name.starts_with("fxmod.") => matches!(
            name.rsplit('.').next(),
            Some("source" | "parameter" | "fx_index")
        ),
        name if parse_fx_param_name(name).is_some_and(|(_, field)| field == "type") => true,
        name if extra_lfo_param(name).is_some_and(|(_, field)| {
            matches!(
                field,
                "shape" | "sync_div" | "waveform" | "rate_x10" | "division"
            )
        }) =>
        {
            true
        }
        _ => false,
    };
    supported
        .then(|| oc_device_schema::synth::numeric_domain(name))
        .flatten()
}

fn filter_mode_from_value(value: f64) -> FilterMode {
    match value.round() as i32 {
        1 => FilterMode::BandPass,
        2 => FilterMode::HighPass,
        3 => FilterMode::Notch,
        4 => FilterMode::Peak,
        5 => FilterMode::Formant,
        6 => FilterMode::MorphLpHp,
        7 => FilterMode::MorphLpBpHp,
        8 => FilterMode::MorphLpNotchHp,
        9 => FilterMode::MorphLpPeakHp,
        10 => FilterMode::MorphBpPeakNotch,
        11 => FilterMode::HighPassPeak,
        12 => FilterMode::DjMixer,
        13 => FilterMode::BandReject,
        _ => FilterMode::LowPass,
    }
}

fn default_oscillator_fraction() -> f64 {
    UNIT_FRACTION.default
}

fn default_lfo_phase() -> f64 {
    schema_dsp_default("lfo.phase")
}

fn default_lfo_bend() -> f64 {
    schema_dsp_default("lfo.bend")
}

fn default_lfo_smooth() -> f64 {
    schema_dsp_default("lfo.smooth")
}

fn default_extra_lfo_phase() -> f64 {
    schema_dsp_default("lfo2.phase")
}

fn default_extra_lfo_bend() -> f64 {
    schema_dsp_default("lfo2.bend")
}

fn default_extra_lfo_smooth() -> f64 {
    schema_dsp_default("lfo2.smooth")
}

fn curves_are_absent(curves: &[Option<ModInputCurve>; 2]) -> bool {
    curves.iter().all(Option::is_none)
}

fn default_mod_route_curve() -> f64 {
    schema_dsp_default("mod.1.curve")
}
fn default_env_curve() -> f64 {
    schema_dsp_default("env3.curve")
}

fn schema_dsp_default(name: &str) -> f64 {
    oc_device_schema::synth::dsp_normalization(name)
        .expect("catalogued DSP control")
        .domain
        .default
}

fn schema_dsp_clamp(name: &str, value: f64) -> f64 {
    oc_device_schema::synth::dsp_normalization(name)
        .expect("catalogued DSP control")
        .domain
        .clamp(value)
        .expect("finite DSP parameter")
}

fn schema_discrete_default(name: &str) -> f64 {
    oc_device_schema::synth::numeric_domain(name)
        .expect("catalogued discrete control")
        .default
}

fn schema_discrete_index(name: &str, value: f64) -> usize {
    oc_device_schema::synth::numeric_domain(name)
        .expect("catalogued discrete control")
        .clamp(value.round())
        .expect("finite discrete parameter") as usize
}

/// Physical value a normalized host-automation position selects for `name`.
pub fn normalized_param_to_physical(name: &str, normalized: f64) -> f64 {
    if !normalized.is_finite() {
        return 0.0;
    }
    let value = normalized.clamp(0.0, 1.0);
    if let Some(domain) = discrete_automation_domain(name) {
        return domain
            .denormalize_linear(value)
            .expect("valid discrete domain");
    }
    if let Some(mapping) = oc_device_schema::synth::dsp_normalization(name) {
        return mapping
            .denormalize(value)
            .expect("valid DSP normalization law");
    }
    match name {
        "lfo.pitch" => value * 200.0,
        name if name.starts_with("lfo.curve.") => value * 2.0 - 1.0,
        "tuning.reference_hz" => TUNING_REFERENCE_HZ
            .denormalize_linear(value)
            .expect("valid tuning domain"),
        "tuning.transpose" => TUNING_TRANSPOSE
            .denormalize_linear(value)
            .expect("valid tuning domain"),
        "tuning.fine" => TUNING_FINE
            .denormalize_linear(value)
            .expect("valid tuning domain"),
        _ => value,
    }
}

/// Whether a patch parameter takes continuous values, so a lane can ramp it.
pub fn patch_param_is_continuous(name: &str) -> bool {
    use oc_device_schema::synth::{SynthValueKind, find_family_field, find_param};
    find_param(name)
        .map(|param| param.kind)
        .or_else(|| find_family_field(name).map(|(_, field)| field.kind))
        .is_some_and(|kind| kind == SynthValueKind::Continuous)
}

/// Normalized host-automation position that selects `physical` for `name`.
///
/// Inverse of [`normalized_param_to_physical`]; `None` when the parameter has no
/// normalized mapping for that physical value.
pub fn physical_param_to_normalized(name: &str, physical: f64) -> Option<f64> {
    if !physical.is_finite() {
        return None;
    }
    if let Some(domain) = discrete_automation_domain(name) {
        return domain.normalize_linear(physical);
    }
    if let Some(mapping) = oc_device_schema::synth::dsp_normalization(name) {
        return mapping.normalize(physical);
    }
    let normalized = match name {
        "lfo.pitch" => physical / 200.0,
        name if name.starts_with("lfo.curve.") => (physical + 1.0) / 2.0,
        "tuning.reference_hz" => TUNING_REFERENCE_HZ.normalize_linear(physical)?,
        "tuning.transpose" => TUNING_TRANSPOSE.normalize_linear(physical)?,
        "tuning.fine" => TUNING_FINE.normalize_linear(physical)?,
        _ if (0.0..=1.0).contains(&physical) => physical,
        _ => return None,
    };
    normalized.is_finite().then(|| normalized.clamp(0.0, 1.0))
}

/// Wavetable interpolation kernel and start-phase alignment convention.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WavetableReadout {
    /// Band-limited mip readout bank with adaptive cutoff bins.
    #[default]
    Standard,
    /// 16-tap polyphase readout with global start-phase group-delay alignment.
    PolyphaseAligned,
}

impl WavetableReadout {
    fn is_standard(&self) -> bool {
        *self == Self::Standard
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomWavetable {
    samples: Arc<Vec<f64>>,
    frame_size: usize,
    frame_count: usize,
    /// Wavetable interpolation kernel and phase-alignment mode.
    #[serde(default, skip_serializing_if = "WavetableReadout::is_standard")]
    readout: WavetableReadout,
    #[serde(skip)]
    mips: Arc<OnceLock<MipChain>>,
}

#[derive(Debug)]
struct MipChain {
    /// Each frame holds the cyclic guard of its readout kernel.
    levels: Vec<Vec<f64>>,
    responses: Vec<ShapeResponses>,
}

#[derive(Debug, Clone, Copy, Default)]
struct MipState {
    level: usize,
    previous: usize,
    blend: u8,
    /// Cutoff bin the default-bank readout just used.
    bin: usize,
    /// Cutoff bin the fade out of is reading. The level and the corner are one
    /// readout choice, so a change to either fades the whole choice.
    previous_bin: usize,
    /// Pitch step that selected the current level and bin.
    dt: f64,
}

impl MipState {
    #[inline]
    fn set_pitch(&mut self, table: &CustomWavetable, max_level: usize, dt: f64) {
        if self.dt == dt {
            return;
        }
        let fresh = self.dt == 0.0;
        self.dt = dt;
        let position = table.level_position(dt);
        let level = (position.floor() as i32).clamp(0, max_level as i32) as usize;
        let bin = match table.readout {
            WavetableReadout::PolyphaseAligned => 0,
            WavetableReadout::Standard => readout_bin(position),
        };
        if level != self.level || (!fresh && bin != self.bin) {
            self.previous = self.level;
            self.previous_bin = if fresh { bin } else { self.bin };
            self.level = level;
            self.blend = MIP_CROSSFADE_SAMPLES;
        }
        self.bin = bin;
    }

    #[inline]
    fn read(&mut self, read_level: impl Fn(usize, usize) -> f64) -> f64 {
        let current = read_level(self.level, self.bin);
        if self.blend == 0 {
            return current;
        }
        let old = read_level(self.previous, self.previous_bin);
        self.fade(current, old)
    }

    #[inline]
    fn fade(&mut self, current: f64, old: f64) -> f64 {
        let weight = f64::from(self.blend) / f64::from(MIP_CROSSFADE_SAMPLES);
        self.blend -= 1;
        current + (old - current) * weight
    }
}

#[derive(Clone, Copy)]
struct WavetableFrames {
    first: usize,
    second: Option<usize>,
    mix: f64,
}

// A fractional-delay kernel interpolates adjacent coefficient rows. For
// the smaller levels of the shared bank we can convolve the row endpoints
// once and interpolate their responses instead. Each sample owns its final
// row because it need not coincide with row zero of the following sample.
const FIRST_RESPONSE_LEVEL: usize = 4;

#[derive(Debug)]
struct ShapeResponses {
    values: Box<[f64]>,
    len: usize,
}

impl ShapeResponses {
    fn new(level: usize, data: &[f64]) -> Self {
        let len = WAVETABLE_SIZE >> level;
        let mut values =
            Vec::with_capacity(READOUT_BINS * DEFAULT_SHAPE_COUNT * len * (READOUT_ROWS + 1));
        for bin in 0..READOUT_BINS {
            let kernel = readout_table(level, bin);
            match kernel.taps {
                READOUT_SHORT_TAPS => {
                    Self::fill::<READOUT_SHORT_TAPS>(&mut values, kernel, len, data)
                }
                READOUT_MID_TAPS => Self::fill::<READOUT_MID_TAPS>(&mut values, kernel, len, data),
                _ => Self::fill::<READOUT_LONG_TAPS>(&mut values, kernel, len, data),
            }
        }
        Self {
            values: values.into_boxed_slice(),
            len,
        }
    }

    fn fill<const TAPS: usize>(
        values: &mut Vec<f64>,
        kernel: &ReadoutTable,
        len: usize,
        data: &[f64],
    ) {
        for frame in data.chunks_exact(len + TAPS - 1) {
            for sample in 0..len {
                for row in 0..=READOUT_ROWS {
                    let point = ReadoutPoint {
                        sample,
                        row: row.min(READOUT_ROWS - 1),
                        mix: if row == READOUT_ROWS { 1.0 } else { 0.0 },
                    };
                    values.push(kernel.read_points::<TAPS, 1>(frame, None, [point], 0.0)[0]);
                }
            }
        }
    }

    #[inline(always)]
    fn read(&self, frames: WavetableFrames, bin: usize, phase: f64) -> f64 {
        let pt = ReadoutPoint::new(self.len, phase);
        let at = |frame: usize| {
            let index = ((bin * DEFAULT_SHAPE_COUNT + frame) * self.len + pt.sample)
                * (READOUT_ROWS + 1)
                + pt.row;
            let a = self.values[index];
            a + (self.values[index + 1] - a) * pt.mix
        };
        let a = at(frames.first);
        match frames.second {
            Some(second) => a + (at(second) - a) * frames.mix,
            None => a,
        }
    }
}

impl MipChain {
    fn response(&self, level: usize) -> Option<&ShapeResponses> {
        self.responses.get(level.checked_sub(FIRST_RESPONSE_LEVEL)?)
    }
}

struct DefaultWavetableLevel {
    response: Option<&'static ShapeResponses>,
    first: &'static [f64],
    second: Option<&'static [f64]>,
    len: usize,
    kernels: &'static [ReadoutTable; READOUT_BINS],
}

/// Direct read windows for one fixed position in the built-in shape bank.
/// Warps and pitch changes choose among these windows without rebuilding them.
struct DefaultWavetableRead {
    position: f64,
    frames: WavetableFrames,
    table: &'static CustomWavetable,
    levels: [DefaultWavetableLevel; MIP_LEVEL_LIMIT],
}

impl DefaultWavetableRead {
    fn new(position: f64) -> Self {
        let table = default_shapes_table();
        let mips = table.prepare_mips();
        let frames = table.position_frames(position);
        let kernels = readout_tables();
        Self {
            position,
            frames,
            table,
            levels: std::array::from_fn(|level| {
                let len = WAVETABLE_SIZE >> level;
                let tier = READOUT_TIER[level];
                let stride = len + READOUT_TAPS[tier] - 1;
                let data = &mips.levels[level];
                DefaultWavetableLevel {
                    response: mips.response(level),
                    first: &data[frames.first * stride..][..stride],
                    second: frames.second.map(|frame| &data[frame * stride..][..stride]),
                    len,
                    kernels: &kernels[tier],
                }
            }),
        }
    }

    #[inline]
    fn sample(&self, mip: &mut MipState, phase: f64, dt: f64) -> f64 {
        mip.set_pitch(self.table, MIP_LEVEL_LIMIT - 1, dt);
        self.read(mip, phase)
    }

    #[inline]
    fn read(&self, mip: &mut MipState, phase: f64) -> f64 {
        if mip.blend != 0 && mip.level == mip.previous && self.levels[mip.level].response.is_none()
        {
            let level = &self.levels[mip.level];
            let [current, old] =
                level.read_bin_pair(mip.bin, mip.previous_bin, phase, self.frames.mix);
            return mip.fade(current, old);
        }
        mip.read(|level, bin| {
            let level = &self.levels[level];
            if let Some(response) = level.response {
                return response.read(self.frames, bin, phase);
            }
            level.kernels[bin].read_padded(
                level.first,
                level.second,
                level.len,
                phase,
                self.frames.mix,
            )
        })
    }

    /// Even/odd reads both halves at one pitch. The second read uses the
    /// remaining fade after the first, without advancing the real voice.
    fn sample_half_cycles(&self, mip: &mut MipState, phase: f64, dt: f64) -> [f64; 2] {
        mip.set_pitch(self.table, MIP_LEVEL_LIMIT - 1, dt);
        let mut opposite = phase + 0.5;
        // The input is wrapped, so the rounded sum is in [0.5, 1.5].
        if opposite >= 1.0 {
            opposite -= 1.0;
        }
        if mip.blend == 0 {
            let level = &self.levels[mip.level];
            if let Some(response) = level.response {
                return [phase, opposite].map(|p| response.read(self.frames, mip.bin, p));
            }
            return level.kernels[mip.bin].read_phase_pair(
                level.first,
                level.second,
                level.len,
                [phase, opposite],
                self.frames.mix,
            );
        }
        let current = self.read(mip, phase);
        let mut scratch = *mip;
        let opposite = self.sample(&mut scratch, opposite, dt);
        [current, opposite]
    }
}

impl DefaultWavetableLevel {
    /// A fade between cutoff bins reads the same position and source taps.
    fn read_bin_pair(&self, bin: usize, old: usize, phase: f64, mix: f64) -> [f64; 2] {
        let current = &self.kernels[bin];
        let previous = &self.kernels[old];
        let point = ReadoutPoint::new(self.len, phase);
        match current.taps {
            READOUT_SHORT_TAPS => {
                self.read_bin_pair_taps::<READOUT_SHORT_TAPS>(current, previous, point, mix)
            }
            READOUT_MID_TAPS => {
                self.read_bin_pair_taps::<READOUT_MID_TAPS>(current, previous, point, mix)
            }
            _ => self.read_bin_pair_taps::<READOUT_LONG_TAPS>(current, previous, point, mix),
        }
    }

    #[inline(always)]
    fn read_bin_pair_taps<const TAPS: usize>(
        &self,
        current: &ReadoutTable,
        previous: &ReadoutTable,
        point: ReadoutPoint,
        mix: f64,
    ) -> [f64; 2] {
        const { assert!(TAPS.is_multiple_of(4)) };
        let first = self.first[point.sample..][..TAPS].as_chunks::<4>().0;
        let current = current.coefficient_rows::<TAPS>(point.row);
        let previous = previous.coefficient_rows::<TAPS>(point.row);
        let rows = current
            .0
            .iter()
            .zip(current.1)
            .zip(previous.0.iter().zip(previous.1));
        let mut samples = [[0.0; 4]; 2];
        if let Some(second) = self.second {
            let second = second[point.sample..][..TAPS].as_chunks::<4>().0;
            let mut next = [[0.0; 4]; 2];
            for ((((base, delta), (old_base, old_delta)), first), second) in
                rows.zip(first).zip(second)
            {
                for lane in 0..4 {
                    let c = base[lane] + delta[lane] * point.mix;
                    let old = old_base[lane] + old_delta[lane] * point.mix;
                    samples[0][lane] += c * first[lane];
                    samples[1][lane] += old * first[lane];
                    next[0][lane] += c * second[lane];
                    next[1][lane] += old * second[lane];
                }
            }
            std::array::from_fn(|kernel| {
                let a = sum_readout_lanes(samples[kernel]);
                let b = sum_readout_lanes(next[kernel]);
                a + (b - a) * mix
            })
        } else {
            for (((base, delta), (old_base, old_delta)), first) in rows.zip(first) {
                for lane in 0..4 {
                    let c = base[lane] + delta[lane] * point.mix;
                    let old = old_base[lane] + old_delta[lane] * point.mix;
                    samples[0][lane] += c * first[lane];
                    samples[1][lane] += old * first[lane];
                }
            }
            samples.map(sum_readout_lanes)
        }
    }
}

const MIP_LEVEL_LIMIT: usize = 12;
const MIP_CROSSFADE_SAMPLES: u8 = 64;
const POLYPHASE_ROWS: usize = 512;
const POLYPHASE_TAPS: usize = 16;
const POLYPHASE_CENTER: usize = 7;
/// Measured imported readout delay at C1..C5, in output samples.
const IMPORTED_READOUT_DELAY: f64 = 10.75;

/// Default-bank readout splits one level of oversampling into this many bins. A
/// bin's corner is the audio Nyquist at the bin's centre, so it stays within
/// +-4 % of it: never far enough below to read dark, never far enough above to
/// fold a harmonic of consequence.
const READOUT_BINS: usize = 8;
/// Row resolution of the default-bank bank; 32 rows sit 90 dB below the fold.
const READOUT_ROWS: usize = 32;
/// Tap tiers, shortest first. The fold content keeps its amplitude as the table
/// halves every level, so the short tables pay for the longer kernel.
const READOUT_SHORT_TAPS: usize = 16;
const READOUT_MID_TAPS: usize = 32;
const READOUT_LONG_TAPS: usize = 48;
const READOUT_TAPS: [usize; 3] = [READOUT_SHORT_TAPS, READOUT_MID_TAPS, READOUT_LONG_TAPS];
/// Tap tier of each mip level.
const READOUT_TIER: [usize; MIP_LEVEL_LIMIT] = [0, 0, 0, 0, 0, 1, 2, 2, 2, 2, 2, 2];
const READOUT_BETA: f64 = 4.0;

#[derive(Clone, Copy)]
struct ReadoutPoint {
    sample: usize,
    row: usize,
    mix: f64,
}

impl ReadoutPoint {
    #[inline(always)]
    fn new(level_len: usize, phase: f64) -> Self {
        let position = wrap_unit(phase) * level_len as f64;
        // Non-negative, so truncating the cast equals `floor` without its cost.
        let integral = position as usize;
        // rem_euclid of a tiny negative value can round up to exactly 1.
        let sample = if integral == level_len { 0 } else { integral };
        let row = (position - integral as f64) * READOUT_ROWS as f64;
        let index = row as usize;
        Self {
            sample,
            row: index,
            mix: row - index as f64,
        }
    }

    #[inline(always)]
    fn frame_taps<const TAPS: usize>(self, frame: &[f64]) -> &[[f64; 4]] {
        frame[self.sample..][..TAPS].as_chunks::<4>().0
    }
}

#[inline(always)]
fn sum_readout_lanes(lanes: [f64; 4]) -> f64 {
    (lanes[0] + lanes[1]) + (lanes[2] + lanes[3])
}

/// Fractional-delay bank for one tap count and cutoff, `READOUT_ROWS + 1` rows.
/// The extra row is the delay one sample later, so the last fraction step keeps
/// interpolating between neighbours instead of wrapping back to delay zero.
struct ReadoutTable {
    taps: usize,
    #[cfg(test)]
    center: usize,
    interpolants: Box<[f64]>,
    #[cfg(test)]
    rows: Box<[f64]>,
}

impl ReadoutTable {
    #[inline(always)]
    fn coefficient_rows<const TAPS: usize>(&self, index: usize) -> (&[[f64; 4]], &[[f64; 4]]) {
        debug_assert_eq!(self.taps, TAPS);
        let row = &self.interpolants[index * (2 * TAPS)..][..2 * TAPS];
        let (base, delta) = row.split_at(TAPS);
        (base.as_chunks::<4>().0, delta.as_chunks::<4>().0)
    }

    fn new(taps: usize, cutoff: f64) -> Self {
        let center = taps / 2 - 1;
        let mut rows = vec![0.0; (READOUT_ROWS + 1) * taps];
        for row in 0..=READOUT_ROWS {
            let delay = center as f64 + row as f64 / READOUT_ROWS as f64;
            let coefficients = &mut rows[row * taps..(row + 1) * taps];
            let mut sum = 0.0;
            for (index, coefficient) in coefficients.iter_mut().enumerate() {
                *coefficient = 2.0 * cutoff * sinc(2.0 * cutoff * (index as f64 - delay));
                *coefficient *= kaiser(index, taps, READOUT_BETA);
                sum += *coefficient;
            }
            for coefficient in coefficients.iter_mut() {
                *coefficient /= sum;
            }
        }
        // Store each base row with the differences to its successor so a
        // fractional read only multiplies and adds per coefficient.
        let mut interpolants = Vec::with_capacity(2 * READOUT_ROWS * taps);
        for row in 0..READOUT_ROWS {
            let first = &rows[row * taps..(row + 1) * taps];
            let second = &rows[(row + 1) * taps..(row + 2) * taps];
            interpolants.extend_from_slice(first);
            interpolants.extend(first.iter().zip(second).map(|(a, b)| b - a));
        }
        Self {
            taps,
            #[cfg(test)]
            center,
            interpolants: interpolants.into_boxed_slice(),
            #[cfg(test)]
            rows: rows.into_boxed_slice(),
        }
    }

    /// Read one position against the position frame(s) it spans. `second` is the
    /// next frame when the table position sits between two of them; both frames
    /// read the same fractional delay, so the blended coefficient row is built
    /// once here instead of once per frame.
    #[inline(always)]
    fn read_padded(
        &self,
        first: &[f64],
        second: Option<&[f64]>,
        level_len: usize,
        phase: f64,
        frame_mix: f64,
    ) -> f64 {
        // One instantiation per tap tier: the window size is a constant, so the
        // coefficient blend and the dot product both unroll.
        match self.taps {
            READOUT_SHORT_TAPS => self
                .read_padded_taps::<READOUT_SHORT_TAPS>(first, second, level_len, phase, frame_mix),
            READOUT_MID_TAPS => self
                .read_padded_taps::<READOUT_MID_TAPS>(first, second, level_len, phase, frame_mix),
            _ => self
                .read_padded_taps::<READOUT_LONG_TAPS>(first, second, level_len, phase, frame_mix),
        }
    }

    #[inline(always)]
    fn read_padded_taps<const TAPS: usize>(
        &self,
        first: &[f64],
        second: Option<&[f64]>,
        level_len: usize,
        phase: f64,
        frame_mix: f64,
    ) -> f64 {
        let point = ReadoutPoint::new(level_len, phase);
        self.read_points::<TAPS, 1>(first, second, [point], frame_mix)[0]
    }

    fn read_phase_pair(
        &self,
        first: &[f64],
        second: Option<&[f64]>,
        level_len: usize,
        phases: [f64; 2],
        frame_mix: f64,
    ) -> [f64; 2] {
        let points = phases.map(|phase| ReadoutPoint::new(level_len, phase));
        match self.taps {
            READOUT_SHORT_TAPS => {
                self.read_phase_pair_taps::<READOUT_SHORT_TAPS>(first, second, points, frame_mix)
            }
            READOUT_MID_TAPS => {
                self.read_phase_pair_taps::<READOUT_MID_TAPS>(first, second, points, frame_mix)
            }
            _ => self.read_phase_pair_taps::<READOUT_LONG_TAPS>(first, second, points, frame_mix),
        }
    }

    #[inline(always)]
    fn read_phase_pair_taps<const TAPS: usize>(
        &self,
        first: &[f64],
        second: Option<&[f64]>,
        [a, b]: [ReadoutPoint; 2],
        frame_mix: f64,
    ) -> [f64; 2] {
        // The half-cycle offset can round the low bits of the second phase.
        // Share coefficient arithmetic only for identical fractional delays.
        if a.row == b.row && a.mix.to_bits() == b.mix.to_bits() {
            self.read_points::<TAPS, 2>(first, second, [a, b], frame_mix)
        } else {
            [a, b].map(|point| self.read_points::<TAPS, 1>(first, second, [point], frame_mix)[0])
        }
    }

    #[inline(always)]
    fn read_points<const TAPS: usize, const POINTS: usize>(
        &self,
        first: &[f64],
        second: Option<&[f64]>,
        points: [ReadoutPoint; POINTS],
        frame_mix: f64,
    ) -> [f64; POINTS] {
        const { assert!(TAPS.is_multiple_of(4)) };
        let coordinate = points[0];
        let (base, delta) = self.coefficient_rows::<TAPS>(coordinate.row);
        let first = points.map(|point| point.frame_taps::<TAPS>(first));
        let mut current = [[0.0; 4]; POINTS];
        if let Some(second) = second {
            let second = points.map(|point| point.frame_taps::<TAPS>(second));
            let mut next = [[0.0; 4]; POINTS];
            for (tap, (base, delta)) in base.iter().zip(delta).enumerate() {
                for lane in 0..4 {
                    let c = base[lane] + delta[lane] * coordinate.mix;
                    for point in 0..POINTS {
                        current[point][lane] += c * first[point][tap][lane];
                        next[point][lane] += c * second[point][tap][lane];
                    }
                }
            }
            std::array::from_fn(|point| {
                let a = sum_readout_lanes(current[point]);
                let b = sum_readout_lanes(next[point]);
                a + (b - a) * frame_mix
            })
        } else {
            for (tap, (base, delta)) in base.iter().zip(delta).enumerate() {
                for lane in 0..4 {
                    let c = base[lane] + delta[lane] * coordinate.mix;
                    for point in 0..POINTS {
                        current[point][lane] += c * first[point][tap][lane];
                    }
                }
            }
            current.map(sum_readout_lanes)
        }
    }
}

/// Pad each frame once so a whole readout window is contiguous
/// even for levels shorter than the kernel. Decimate before padding.
fn pad_readout_frames(data: &[f64], len: usize, taps: usize) -> Vec<f64> {
    debug_assert!(len > 0 && data.len().is_multiple_of(len));
    let stride = len + taps - 1;
    let center = (taps / 2 - 1) % len;
    let mut padded = Vec::with_capacity(data.len() / len * stride);
    for frame in data.chunks_exact(len) {
        padded.extend((0..stride).map(|i| frame[(i + len - center) % len]));
    }
    padded
}

fn readout_taps(level: usize) -> usize {
    READOUT_TAPS[READOUT_TIER[level.min(MIP_LEVEL_LIMIT - 1)]]
}

fn readout_tables() -> &'static [[ReadoutTable; READOUT_BINS]; READOUT_TAPS.len()] {
    static TABLES: OnceLock<[[ReadoutTable; READOUT_BINS]; READOUT_TAPS.len()]> = OnceLock::new();
    TABLES.get_or_init(|| {
        std::array::from_fn(|tier| {
            let taps = READOUT_TAPS[tier];
            std::array::from_fn(|bin| {
                let cutoff = 0.5 / 2f64.powf((bin as f64 + 0.5) / READOUT_BINS as f64);
                ReadoutTable::new(taps, cutoff)
            })
        })
    })
}

/// Cutoff bin for a level position (`log2` of table samples per output sample).
#[inline(always)]
fn readout_bin(level_position: f64) -> usize {
    let fraction = level_position - level_position.floor();
    ((fraction * READOUT_BINS as f64) as usize).min(READOUT_BINS - 1)
}

#[inline(always)]
fn readout_table(level: usize, bin: usize) -> &'static ReadoutTable {
    &readout_tables()[READOUT_TIER[level.min(MIP_LEVEL_LIMIT - 1)]][bin]
}

/// 16-tap fractional-delay bank, 512 rows with linear interpolation between rows.
/// -6 dB at 0.73 of the table Nyquist (measured first cut); Kaiser beta 3 keeps the transition monotone.
struct PolyphaseKernel {
    rows: Box<[[f64; POLYPHASE_TAPS]]>,
    delta: Box<[[f64; POLYPHASE_TAPS]]>,
}

fn polyphase_kernel() -> &'static PolyphaseKernel {
    static KERNEL: OnceLock<PolyphaseKernel> = OnceLock::new();
    KERNEL.get_or_init(|| {
        let cutoff = 0.365;
        let beta = 3.0;
        // Build both shared banks directly on the heap. Preparation can
        // run on a render worker with a small stack.
        let mut rows = vec![[0.0; POLYPHASE_TAPS]; POLYPHASE_ROWS].into_boxed_slice();
        for (row, coefficients) in rows.iter_mut().enumerate() {
            let delay = POLYPHASE_CENTER as f64 + row as f64 / POLYPHASE_ROWS as f64;
            let mut sum = 0.0;
            for (index, coefficient) in coefficients.iter_mut().enumerate() {
                *coefficient = 2.0 * cutoff * sinc(2.0 * cutoff * (index as f64 - delay));
                *coefficient *= kaiser(index, POLYPHASE_TAPS, beta);
                sum += *coefficient;
            }
            for coefficient in coefficients.iter_mut() {
                *coefficient /= sum;
            }
        }
        let delta = (0..POLYPHASE_ROWS)
            .map(|row| {
                let next = (row + 1) & (POLYPHASE_ROWS - 1);
                std::array::from_fn(|tap| rows[next][tap] - rows[row][tap])
            })
            .collect();
        PolyphaseKernel { rows, delta }
    })
}

/// One half-band decimation step for a single periodic block.
fn decimate_half_band(previous: &[f64], previous_len: usize) -> Vec<f64> {
    let out_len = previous_len / 2;
    let kernel = half_band_kernel();
    let mut data = vec![0.0; out_len];
    for (sample, value) in data.iter_mut().enumerate() {
        let center = 2 * sample + HALF_BAND_CENTER;
        let mut sum = 0.0;
        for (tap_index, &tap) in kernel.iter().enumerate() {
            let index =
                (center as isize - tap_index as isize).rem_euclid(previous_len as isize) as usize;
            sum += tap * previous[index];
        }
        *value = sum;
    }
    data
}

/// Read cyclically padded frames with the same fractional-delay coefficients.
fn read_polyphase(
    first: &[f64],
    second: Option<&[f64]>,
    level_len: usize,
    phase: f64,
    frame_mix: f64,
) -> f64 {
    let phase_position = wrap_unit(phase) * level_len as f64;
    // Non-negative, so truncating the cast equals `floor` without its cost.
    let mut first_sample = phase_position as usize;
    if first_sample >= level_len {
        first_sample -= level_len;
    }
    let fraction = phase_position - first_sample as f64;
    let row = fraction * POLYPHASE_ROWS as f64;
    let row_index = row as usize;
    let row_mix = row - row_index as f64;
    let kernel = polyphase_kernel();
    let row_index = row_index & (POLYPHASE_ROWS - 1);
    let base = &kernel.rows[row_index];
    let delta = &kernel.delta[row_index];
    let first = &first[first_sample..][..POLYPHASE_TAPS];
    let mut current = 0.0;
    if let Some(second) = second {
        let second = &second[first_sample..][..POLYPHASE_TAPS];
        let mut next = 0.0;
        for tap in 0..POLYPHASE_TAPS {
            let coefficient = base[tap] + delta[tap] * row_mix;
            current += coefficient * first[tap];
            next += coefficient * second[tap];
        }
        current + (next - current) * frame_mix
    } else {
        for tap in 0..POLYPHASE_TAPS {
            current += (base[tap] + delta[tap] * row_mix) * first[tap];
        }
        current
    }
}

impl MipChain {
    /// Build a single-frame pyramid with the sub oscillator's readout layout.
    fn single_polyphase_table(table: Vec<f64>) -> Self {
        let mut levels = vec![table];
        for _ in 1..MIP_LEVEL_LIMIT {
            let previous = levels.last().expect("the base level always exists");
            if previous.len() < 2 {
                break;
            }
            let next = decimate_half_band(previous, previous.len());
            levels.push(next);
        }
        for data in &mut levels {
            *data = pad_readout_frames(data, data.len(), POLYPHASE_TAPS);
        }
        Self {
            levels,
            responses: Vec::new(),
        }
    }
}

impl CustomWavetable {
    fn shape_bank(samples: Vec<f64>) -> Self {
        debug_assert_eq!(samples.len(), DEFAULT_SHAPE_COUNT * WAVETABLE_SIZE);
        let table = Self {
            samples: Arc::new(samples),
            frame_size: WAVETABLE_SIZE,
            frame_count: DEFAULT_SHAPE_COUNT,
            readout: WavetableReadout::Standard,
            mips: Default::default(),
        };
        table.mips.get_or_init(|| {
            let mut chain = table.build_mips();
            chain.responses = chain
                .levels
                .iter()
                .enumerate()
                .skip(FIRST_RESPONSE_LEVEL)
                .map(|(level, data)| ShapeResponses::new(level, data))
                .collect();
            chain
        });
        table
    }

    fn prepare_mips(&self) -> &MipChain {
        self.mips.get_or_init(|| self.build_mips())
    }

    fn build_mips(&self) -> MipChain {
        let max_level = if self.frame_size.is_power_of_two() {
            (self.frame_size.trailing_zeros() as usize).min(MIP_LEVEL_LIMIT - 1)
        } else {
            0
        };
        let mut levels = Vec::with_capacity(max_level + 1);
        levels.push(self.samples.as_ref().clone());
        for level in 1..=max_level {
            let previous_len = self.frame_size >> (level - 1);
            let out_len = previous_len / 2;
            if out_len == 0 {
                break;
            }
            let mut data = vec![0.0; self.frame_count * out_len];
            for frame in 0..self.frame_count {
                let previous = &levels[level - 1][frame * previous_len..(frame + 1) * previous_len];
                let decimated = decimate_half_band(previous, previous_len);
                data[frame * out_len..(frame + 1) * out_len].copy_from_slice(&decimated);
            }
            levels.push(data);
        }
        for (level, data) in levels.iter_mut().enumerate() {
            *data = pad_readout_frames(data, self.frame_size >> level, self.taps_at(level));
        }
        MipChain {
            levels,
            responses: Vec::new(),
        }
    }

    /// `log2` of table samples per output sample; NaN and non-positive rates
    /// report the base level.
    fn level_position(&self, output_dt: f64) -> f64 {
        if output_dt.is_nan() || output_dt <= 0.0 {
            return 0.0;
        }
        (self.frame_size as f64 * output_dt).log2()
    }

    #[cfg(test)]
    fn level_for(&self, output_dt: f64) -> usize {
        let mips = self
            .mips
            .get()
            .expect("imported mip levels must be prepared before audio");
        let max_level = mips.levels.len().saturating_sub(1);
        let level = self.level_position(output_dt).floor() as i32;
        level.clamp(0, max_level as i32) as usize
    }

    fn sample_mip(
        &self,
        mip: &mut MipState,
        phase: f64,
        position: f64,
        output_dt: f64,
        phase_delay: f64,
    ) -> f64 {
        let mips = self
            .mips
            .get()
            .expect("imported mip levels must be prepared before audio");
        mip.set_pitch(self, mips.levels.len().saturating_sub(1), output_dt);
        let phase = match self.readout {
            WavetableReadout::PolyphaseAligned => phase - phase_delay,
            WavetableReadout::Standard => phase,
        };
        let frames = self.position_frames(position);
        mip.read(|level, bin| self.read_level(mips, level, phase, frames, bin))
    }

    fn position_frames(&self, position: f64) -> WavetableFrames {
        let position =
            position.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max) * (self.frame_count - 1) as f64;
        let first = position as usize;
        let mix = position - first as f64;
        let second = (mix != 0.0).then_some((first + 1).min(self.frame_count - 1));
        WavetableFrames { first, second, mix }
    }

    #[cfg(test)]
    fn sample_level(
        &self,
        mips: &MipChain,
        level: usize,
        phase: f64,
        position: f64,
        bin: usize,
    ) -> f64 {
        self.read_level(mips, level, phase, self.position_frames(position), bin)
    }

    fn read_level(
        &self,
        mips: &MipChain,
        level: usize,
        phase: f64,
        frames: WavetableFrames,
        bin: usize,
    ) -> f64 {
        let level = level.min(mips.levels.len() - 1);
        if let Some(response) = mips.response(level) {
            return response.read(frames, bin, phase);
        }
        let level_len = self.frame_size >> level;
        let data = &mips.levels[level];
        let stride = level_len + self.taps_at(level) - 1;
        let first_block = &data[frames.first * stride..];
        let second_block = frames.second.map(|frame| &data[frame * stride..]);
        if self.readout == WavetableReadout::PolyphaseAligned {
            return read_polyphase(first_block, second_block, level_len, phase, frames.mix);
        }
        // Both position frames read the same fractional delay, so the blended
        // coefficient row is built once here instead of once per frame.
        readout_table(level, bin).read_padded(
            first_block,
            second_block,
            level_len,
            phase,
            frames.mix,
        )
    }

    fn taps_at(&self, level: usize) -> usize {
        match self.readout {
            WavetableReadout::PolyphaseAligned => POLYPHASE_TAPS,
            WavetableReadout::Standard => readout_taps(level),
        }
    }

    /// Construct a wavetable directly from pre-normalized mono frame samples.
    pub fn from_frames(
        samples: Vec<f64>,
        frame_size: usize,
        frame_count: usize,
        readout: WavetableReadout,
    ) -> Result<Self, String> {
        if frame_size == 0
            || frame_count == 0
            || frame_size.checked_mul(frame_count) != Some(samples.len())
            || samples.len() > MAX_CUSTOM_WAVETABLE_SAMPLES
            || samples.iter().any(|sample| !sample.is_finite())
        {
            return Err("invalid custom wavetable frame layout or samples".into());
        }
        Ok(Self {
            samples: Arc::new(samples),
            frame_size,
            frame_count,
            readout,
            mips: Default::default(),
        })
    }

    /// Interpolation kernel and start-phase convention used by this wavetable.
    pub fn readout(&self) -> WavetableReadout {
        self.readout
    }

    pub fn load(path: &str) -> Result<Self, String> {
        Self::load_with_readout(path, WavetableReadout::Standard)
    }

    /// Load a wavetable using the 16-tap polyphase phase-aligned readout.
    pub fn load_polyphase_aligned(path: &str) -> Result<Self, String> {
        Self::load_with_readout(path, WavetableReadout::PolyphaseAligned)
    }

    fn load_with_readout(path: &str, readout: WavetableReadout) -> Result<Self, String> {
        let mut reader = oc_audio::wav::open_reader(std::path::Path::new(path))
            .map_err(|error| format!("failed to open WAV: {error}"))?;
        let spec = reader.spec();
        let channels = spec.channels.max(1) as usize;
        let mut samples = Vec::new();
        match spec.sample_format {
            hound::SampleFormat::Float => {
                for (index, sample) in reader.samples::<f32>().enumerate() {
                    let sample =
                        sample.map_err(|error| format!("invalid float sample: {error}"))?;
                    // Validate all channels, including those not selected for the mono table.
                    // Infinite input can otherwise normalize into NaNs and enter the voice DSP.
                    if !sample.is_finite() {
                        return Err(format!(
                            "non-finite wavetable sample at interleaved index {index}"
                        ));
                    }
                    if index % channels == 0 {
                        if samples.len() >= MAX_CUSTOM_WAVETABLE_SAMPLES {
                            return Err("wavetable exceeds 256 frames of 2048 samples".to_string());
                        }
                        samples.push(sample as f64);
                    }
                }
            }
            hound::SampleFormat::Int => {
                let declared_samples = reader.len() as usize;
                let scale = ((1_i64 << spec.bits_per_sample.saturating_sub(1)) - 1).max(1) as f64;
                let mut short_read_error = None;
                let mut short_read_index = 0usize;
                for (index, sample) in reader.samples::<i32>().enumerate() {
                    match sample {
                        Ok(sample) => {
                            if index % channels == 0 {
                                if samples.len() >= MAX_CUSTOM_WAVETABLE_SAMPLES {
                                    return Err(
                                        "wavetable exceeds 256 frames of 2048 samples".to_string()
                                    );
                                }
                                samples.push(sample as f64 / scale);
                            }
                        }
                        Err(error) => {
                            short_read_error = Some(error);
                            short_read_index = index;
                            break;
                        }
                    }
                }
                if let Some(error) = short_read_error {
                    // Some 16-bit wavetable WAV headers declare a 32-bit byte
                    // count (`2x` actual frames). Accept EOF strictly when the
                    // stream ends on an exact integer count of complete
                    // 2048-sample frames matching half the declared header.
                    let mut inner = reader.into_inner();
                    let mut probe = [0u8; 1];
                    let at_eof = matches!(std::io::Read::read(&mut inner, &mut probe), Ok(0));
                    let frame_aligned_double_header = at_eof
                        && matches!(error, hound::Error::IoError(_))
                        && short_read_index == samples.len() * channels
                        && spec.bits_per_sample == 16
                        && samples.len() >= WAVETABLE_SIZE
                        && samples.len() % WAVETABLE_SIZE == 0
                        && declared_samples == samples.len() * channels * 2;
                    if !frame_aligned_double_header {
                        return Err(format!("invalid integer sample: {error}"));
                    }
                }
            }
        }
        if samples.len() < 32 {
            return Err("wavetable needs at least 32 mono samples".to_string());
        }
        let (frame_size, frame_count) =
            if samples.len() >= WAVETABLE_SIZE && samples.len() % WAVETABLE_SIZE == 0 {
                (WAVETABLE_SIZE, samples.len() / WAVETABLE_SIZE)
            } else {
                (samples.len(), 1)
            };
        // Peak-normalise and clamp only: a frame's mean is part of its waveform.
        let peak = samples
            .iter()
            .fold(0.0_f64, |peak, sample| peak.max(sample.abs()));
        if peak <= f64::EPSILON {
            return Err("wavetable contains only silence".to_string());
        }
        for sample in &mut samples {
            *sample = (*sample / peak).clamp(-1.0, 1.0);
        }
        Ok(Self {
            samples: Arc::new(samples),
            frame_size,
            frame_count,
            readout,
            mips: Default::default(),
        })
    }

    #[cfg(test)]
    fn sample(&self, phase: f64, position: f64) -> f64 {
        self.sample_from(&self.samples, phase, position)
    }

    #[cfg(test)]
    fn sample_from(&self, samples: &[f64], phase: f64, position: f64) -> f64 {
        let frame_position =
            position.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max) * (self.frame_count - 1) as f64;
        let first_frame = frame_position.floor() as usize;
        let second_frame = (first_frame + 1).min(self.frame_count - 1);
        let frame_mix = frame_position.fract();
        let phase_position = phase.rem_euclid(1.0) * self.frame_size as f64;
        let first_sample = phase_position.floor() as usize % self.frame_size;
        let second_sample = (first_sample + 1) % self.frame_size;
        let sample_mix = phase_position.fract();
        let at = |frame: usize, sample: usize| samples[frame * self.frame_size + sample];
        let interpolate = |frame: usize| {
            at(frame, first_sample)
                + (at(frame, second_sample) - at(frame, first_sample)) * sample_mix
        };
        let a = interpolate(first_frame);
        a + (interpolate(second_frame) - a) * frame_mix
    }
}

fn oscillator_velocity_param(name: &str) -> Option<(usize, bool)> {
    match name {
        "osc.a.velocity_min" => Some((0, false)),
        "osc.b.velocity_min" => Some((1, false)),
        "osc.c.velocity_min" => Some((2, false)),
        "osc.a.velocity_max" => Some((0, true)),
        "osc.b.velocity_max" => Some((1, true)),
        "osc.c.velocity_max" => Some((2, true)),
        _ => None,
    }
}

fn oscillator_key_param(name: &str) -> Option<(usize, bool)> {
    match name {
        "osc.a.key_min" => Some((0, false)),
        "osc.b.key_min" => Some((1, false)),
        "osc.c.key_min" => Some((2, false)),
        "noise.key_min" => Some((3, false)),
        "sub.key_min" => Some((4, false)),
        "osc.a.key_max" => Some((0, true)),
        "osc.b.key_max" => Some((1, true)),
        "osc.c.key_max" => Some((2, true)),
        "noise.key_max" => Some((3, true)),
        "sub.key_max" => Some((4, true)),
        _ => None,
    }
}

fn no_amp_env_bypass(bypass: &[bool; 5]) -> bool {
    bypass.iter().all(|&flag| !flag)
}

fn oscillator_waveform_slot(name: &str) -> Option<usize> {
    match name {
        "osc.waveform" | "waveform" | "osc.a.waveform" => Some(0),
        "osc.b.waveform" => Some(1),
        "osc.c.waveform" => Some(2),
        _ => None,
    }
}

fn oscillator_slot_label(slot: usize) -> char {
    ['A', 'B', 'C'][slot.min(2)]
}

fn waveform_from_value(value: f64) -> Waveform {
    match value.round() as i32 {
        0 => Waveform::Sine,
        2 => Waveform::Square,
        3 => Waveform::Triangle,
        4 => Waveform::Wavetable,
        5 => Waveform::Granular,
        6 => Waveform::Spectral,
        _ => Waveform::Saw,
    }
}

fn lfo_curve_index(name: &str) -> Option<(usize, usize)> {
    if let Some(rest) = name.strip_prefix("lfo.curve.") {
        let index: usize = rest.parse().ok()?;
        return (index < LFO_CURVE_POINTS).then_some((0, index));
    }
    let rest = name.strip_prefix("lfo")?;
    let (slot, rest) = rest.split_once(".curve.")?;
    let one_based: usize = slot.parse().ok()?;
    let index: usize = rest.parse().ok()?;
    ((2..=10).contains(&one_based) && index < LFO_CURVE_POINTS).then_some((one_based - 1, index))
}

/// `lfo.shape.x` / `lfoN.shape.x` -> (LFO index, array field).
fn lfo_shape_field(name: &str) -> Option<(usize, &str)> {
    let (index, field) = if let Some(rest) = name.strip_prefix("lfo.") {
        (0, rest.strip_prefix("shape.")?)
    } else {
        let rest = name.strip_prefix("lfo")?;
        let (slot, rest) = rest.split_once('.')?;
        let one_based: usize = slot.parse().ok()?;
        if !(2..=10).contains(&one_based) {
            return None;
        }
        (one_based - 1, rest.strip_prefix("shape.")?)
    };
    matches!(field, "x" | "y" | "curve").then_some((index, field))
}

/// LFO path fields hold arrays and are applied by the patch document loader.
pub fn is_array_param(name: &str) -> bool {
    lfo_shape_field(name).is_some()
}

/// Whether the source's native output can be negative as well as positive.
/// A route's bipolar switch re-centres only naturally unipolar sources.
pub fn mod_source_is_bipolar(source: ModSource) -> bool {
    matches!(
        source,
        ModSource::Step | ModSource::Keytrack | ModSource::PitchBend | ModSource::Timbre
    )
}

/// Compute an auxiliary depth multiplier in the source's native range.
pub fn modulation_auxiliary_depth(
    source: ModSource,
    value: f64,
    curve: Option<&ModInputCurve>,
    inverted: bool,
) -> f64 {
    modulation_auxiliary_depth_curved(source, value, curve, 0.0, inverted)
}

#[inline]
fn modulation_auxiliary_depth_curved(
    source: ModSource,
    value: f64,
    curve: Option<&ModInputCurve>,
    aux_curve: f64,
    inverted: bool,
) -> f64 {
    let value = curve.map_or(value, |curve| curve_mod_input(curve, source, value));
    let value = shape_mod_value(value, aux_curve);
    if !inverted {
        value
    } else if mod_source_is_bipolar(source) {
        -value
    } else {
        1.0 - value
    }
}

/// Numeric `mod.*.source` id of a source: the inverse of `mod_source_from_value`.
pub fn mod_source_value(source: ModSource) -> u8 {
    MOD_SOURCE_TABLE
        .iter()
        .position(|entry| *entry == source)
        .unwrap_or(0) as u8
}

/// Modulation source for macro 1..=8, indexed from zero.
pub fn macro_mod_source(index: usize) -> Option<ModSource> {
    Some(match index {
        0 => ModSource::Macro1,
        1 => ModSource::Macro2,
        2 => ModSource::Macro3,
        3 => ModSource::Macro4,
        4 => ModSource::Macro5,
        5 => ModSource::Macro6,
        6 => ModSource::Macro7,
        7 => ModSource::Macro8,
        _ => return None,
    })
}

fn mod_source_from_value(value: f64) -> ModSource {
    MOD_SOURCE_TABLE
        .get(value.round() as usize)
        .copied()
        .unwrap_or(ModSource::Lfo)
}

/// Project-parameter destination order. Append entries to preserve stored ids.
const MOD_DESTINATION_TABLE: [ModDestination; 125] = [
    ModDestination::FilterCutoff,
    ModDestination::Pitch,
    ModDestination::OscillatorMix,
    ModDestination::Resonance,
    ModDestination::StereoWidth,
    ModDestination::PulseWidthA,
    ModDestination::RingModLevel,
    ModDestination::WavetablePositionA,
    ModDestination::OscillatorBTuning,
    ModDestination::FilterDrive,
    ModDestination::OscillatorCLevel,
    ModDestination::WavetablePositionC,
    ModDestination::Filter2Cutoff,
    ModDestination::Filter2Resonance,
    ModDestination::Filter2Drive,
    ModDestination::VoiceAmp,
    ModDestination::WarpAmountA,
    ModDestination::WarpAmountB,
    ModDestination::WarpAmountC,
    ModDestination::Warp2AmountA,
    ModDestination::Warp2AmountB,
    ModDestination::Warp2AmountC,
    ModDestination::WavetablePositionB,
    ModDestination::SourceDensityA,
    ModDestination::SourceDensityB,
    ModDestination::SourceDensityC,
    ModDestination::SourcePositionA,
    ModDestination::SourcePositionB,
    ModDestination::SourcePositionC,
    ModDestination::SourceMorphA,
    ModDestination::SourceMorphB,
    ModDestination::SourceMorphC,
    ModDestination::SourceBendA,
    ModDestination::SourceBendB,
    ModDestination::SourceBendC,
    ModDestination::OscillatorALevel,
    ModDestination::NoiseLevel,
    ModDestination::SubLevel,
    ModDestination::FilterWet,
    ModDestination::Filter2Wet,
    ModDestination::OscillatorAPitch,
    ModDestination::OscillatorBPitch,
    ModDestination::OscillatorCPitch,
    ModDestination::OscillatorAFineTune,
    ModDestination::OscillatorBFineTune,
    ModDestination::OscillatorCFineTune,
    ModDestination::OscillatorAPan,
    ModDestination::OscillatorBPan,
    ModDestination::OscillatorCPan,
    ModDestination::Env1Attack,
    ModDestination::Env1Decay,
    ModDestination::Env1Sustain,
    ModDestination::Env1Release,
    ModDestination::Env2Attack,
    ModDestination::Env2Decay,
    ModDestination::Env2Sustain,
    ModDestination::Env2Release,
    ModDestination::Env3Attack,
    ModDestination::Env3Decay,
    ModDestination::Env3Sustain,
    ModDestination::Env3Release,
    ModDestination::Env4Attack,
    ModDestination::Env4Decay,
    ModDestination::Env4Sustain,
    ModDestination::Env4Release,
    ModDestination::OscillatorADetune,
    ModDestination::OscillatorBDetune,
    ModDestination::OscillatorCDetune,
    ModDestination::SubPitch,
    ModDestination::SubFineTune,
    ModDestination::Lfo1Rate,
    ModDestination::Lfo2Rate,
    ModDestination::Lfo3Rate,
    ModDestination::Lfo4Rate,
    ModDestination::Lfo5Rate,
    ModDestination::Lfo6Rate,
    ModDestination::Lfo7Rate,
    ModDestination::Lfo8Rate,
    ModDestination::Lfo9Rate,
    ModDestination::Lfo10Rate,
    ModDestination::FilterOutputLevel,
    ModDestination::Filter2OutputLevel,
    ModDestination::Macro1Value,
    ModDestination::Macro2Value,
    ModDestination::Macro3Value,
    ModDestination::Macro4Value,
    ModDestination::Macro5Value,
    ModDestination::Macro6Value,
    ModDestination::Macro7Value,
    ModDestination::Macro8Value,
    ModDestination::FilterVariation,
    ModDestination::Filter2Variation,
    ModDestination::SubPan,
    ModDestination::NoisePan,
    ModDestination::NoiseColor,
    ModDestination::Lfo1Phase,
    ModDestination::Lfo2Phase,
    ModDestination::Lfo3Phase,
    ModDestination::Lfo4Phase,
    ModDestination::Lfo5Phase,
    ModDestination::Lfo6Phase,
    ModDestination::Lfo7Phase,
    ModDestination::Lfo8Phase,
    ModDestination::Lfo9Phase,
    ModDestination::Lfo10Phase,
    ModDestination::Lfo1Smooth,
    ModDestination::Lfo2Smooth,
    ModDestination::Lfo3Smooth,
    ModDestination::Lfo4Smooth,
    ModDestination::Lfo5Smooth,
    ModDestination::Lfo6Smooth,
    ModDestination::Lfo7Smooth,
    ModDestination::Lfo8Smooth,
    ModDestination::Lfo9Smooth,
    ModDestination::Lfo10Smooth,
    ModDestination::Lfo1Delay,
    ModDestination::Lfo2Delay,
    ModDestination::Lfo3Delay,
    ModDestination::Lfo4Delay,
    ModDestination::Lfo5Delay,
    ModDestination::Lfo6Delay,
    ModDestination::Lfo7Delay,
    ModDestination::Lfo8Delay,
    ModDestination::Lfo9Delay,
    ModDestination::Lfo10Delay,
];

pub fn mod_destination_value(destination: ModDestination) -> Option<u8> {
    MOD_DESTINATION_TABLE
        .iter()
        .position(|entry| *entry == destination)
        .map(|index| index as u8)
}

/// Destination for a numeric `mod.N.destination` id; unknown ids fall back to
/// the filter cutoff, matching the project ABI's original behaviour.
pub fn mod_destination_from_value(value: f64) -> ModDestination {
    MOD_DESTINATION_TABLE
        .get(value.round() as i32 as usize)
        .copied()
        .unwrap_or(ModDestination::FilterCutoff)
}

fn indexed_param(name: &str, prefix: &str, count: usize) -> Option<usize> {
    let one_based: usize = name.strip_prefix(prefix)?.parse().ok()?;
    (1..=count).contains(&one_based).then_some(one_based - 1)
}

/// Parse `lfoN.field` for LFO 2..LFO 10 into `extra_lfos` index 0..8.
/// `lfo.rate` (LFO 1) deliberately does not match because its index is empty.
fn extra_lfo_param(name: &str) -> Option<(usize, &str)> {
    let suffix = name.strip_prefix("lfo")?;
    let (index, field) = suffix.split_once('.')?;
    let one_based: usize = index.parse().ok()?;
    (2..=10)
        .contains(&one_based)
        .then_some((one_based - 2, field))
}

fn route_param(name: &str) -> Option<(usize, &str)> {
    let suffix = name.strip_prefix("mod.")?;
    let (index, field) = suffix.split_once('.')?;
    let one_based: usize = index.parse().ok()?;
    (1..=MAX_MOD_ROUTES)
        .contains(&one_based)
        .then_some((one_based - 1, field))
}

/// Parse `fxmod.N.field` for the FX modulation matrix. `N` is 1-based to match
/// `mod.N`/`fx.N`; `fx_index` itself stays zero-based inside the patch.
fn fx_mod_route_param(name: &str) -> Option<(usize, &str)> {
    let suffix = name.strip_prefix("fxmod.")?;
    let (index, field) = suffix.split_once('.')?;
    let one_based: usize = index.parse().ok()?;
    (1..=MAX_FX_MOD_ROUTES)
        .contains(&one_based)
        .then_some((one_based - 1, field))
}

fn is_envelope_duration_param(name: &str) -> bool {
    matches!(
        name,
        "attack"
            | "decay"
            | "sustain"
            | "release"
            | "amp.attack"
            | "amp.hold"
            | "amp.decay"
            | "amp.sustain"
            | "amp.release"
            | "filter_env.attack"
            | "filter_env.hold"
            | "filter_env.decay"
            | "filter_env.sustain"
            | "filter_env.release"
            | "env3.attack"
            | "env3.hold"
            | "env3.decay"
            | "env3.sustain"
            | "env3.release"
            | "env4.attack"
            | "env4.hold"
            | "env4.decay"
            | "env4.sustain"
            | "env4.release"
    )
}

#[derive(Debug, Clone, Copy, Default)]
struct NoteExpression {
    pressure: f64,
    tuning: f64,
    brightness: Option<f64>,
    timbre: Option<f64>,
}

#[derive(Clone, Copy)]
struct HeldNote {
    channel: u8,
    note: u8,
    velocity: u8,
    start_frame: u64,
    ordinal: u64,
    expression: NoteExpression,
}

#[derive(Clone, Copy)]
struct ChannelExpression {
    pitch_bend: f64,
    pressure: f64,
    timbre: f64,
}

#[derive(Debug, Clone)]
struct Voice {
    channel: u8,
    note: u8,
    pitch_note: f64,
    key_down: bool,
    velocity: f64,
    note_ordinal: u64,
    note_random: [f64; 2],
    /// Unison phases 0..6 belong to oscillator A, 7 to B, 8 to the sub
    /// oscillator, and 9 to C (C follows B's single-phase path).
    phases: [f64; PHASE_COUNT],
    /// Extra B/C unison phases; slot 0 lives in `phases[PHASE_B]`/`phases[PHASE_C]`.
    phases_b: [f64; MAX_UNISON_VOICES - 1],
    phases_c: [f64; MAX_UNISON_VOICES - 1],
    /// sync window phase per oscillator and unison voice, advanced by the
    /// unwarped increment; a wrap resets the oscillator phase.
    warp_window: [[f64; MAX_UNISON_VOICES]; 3],
    cross_oscillator_history: warp_mod::CrossOscillatorHistory,
    /// Inline ZDF TPT SVF states `[osc_slot][warp_slot][channel][ic1, ic2]`
    /// for per-oscillator `FilterLpf`/`FilterHpf` warps (zero heap allocation).
    warp_filter: [[[[f64; 2]; 2]; 2]; 3],
    /// Per-lane mip level and 64-sample crossfade state.
    mip_a: [MipState; MAX_UNISON_VOICES],
    mip_b: [MipState; MAX_UNISON_VOICES],
    mip_c: [MipState; MAX_UNISON_VOICES],
    mip_sub: sub_osc::SubMipState,
    amplitude_level: f64,
    amplitude_stage: EnvStage,
    amplitude_phase: f64,
    amplitude_release_start: f64,
    /// Per-note multipliers on the patch's decay and release times.
    amplitude_decay_scale: f64,
    amplitude_release_scale: f64,
    /// De-click gate (1.0 while held, 5 ms linear ramp on release) for non-sampler
    /// sources that bypass the main amplitude envelope (`kParamViaEnv1 = 0`).
    bypass_release_gain: f64,
    /// Render frame the note started on, for the short-note release decision.
    note_on_frame: u64,
    /// Auxiliary envelopes still clocking (filter, Env3, Env4).
    active_aux_envelopes: u8,
    filter_level: f64,
    filter_stage: EnvStage,
    filter_phase: f64,
    filter_release_start: f64,
    /// Free-running ADSR sources 3 and 4; they only feed the mod matrix.
    env3_level: f64,
    env3_stage: EnvStage,
    env3_phase: f64,
    env3_release_start: f64,
    env4_level: f64,
    env4_stage: EnvStage,
    env4_phase: f64,
    env4_release_start: f64,
    /// Filter 1 stereo state. Kept separate from filter 2's state.
    filter: [StateVariableFilter; 2],
    /// Filter 2 stereo state (left/right).
    filter2: [StateVariableFilter; 2],
    /// Each filter topology owns its own processing state.
    filter_ladder: [LadderFilter; 2],
    filter2_ladder: [LadderFilter; 2],
    filter_moog: [MoogLadder; 2],
    filter2_moog: [MoogLadder; 2],
    noise_state: u64,
    noise_cursor: NoiseSampleCursor,
    /// Two cascaded one-pole high-passes remove the noise oscillator's rumble.
    noise_hp: [f64; 2],
    noise_tilt: f64,
    lfo_phase_accumulators: [u64; 10],
    lfo_phases: [f64; 10],
    lfo_hold_values: [f64; 10],
    lfo_random_states: [u64; 10],
    lfo_runtime: [LfoRuntime; 10],
    /// Coefficients for both filters; refreshed at control rate.
    filter_coefficients: FilterCoefficients,
    filter2_coefficients: FilterCoefficients,
    filter_coefficient_age: u8,
    filter_coefficients_valid: bool,
    filter_sample_rate: u32,
    note_expression: NoteExpression,
    channel_pressure: f64,
    /// Normalized channel pitch bend in [-1, 1].
    pitch_bend: f64,
    /// CC74 timbre/slide in [0, 1].
    timbre: f64,
    frequency_hz: f64,
    frequency_valid: bool,
    /// One-pole state per compiled modulation route, in route order.
    route_slew: [f64; MAX_MOD_ROUTES],
    unison_detune: [UnisonDetune; 3],
    /// Source engine per oscillator slot. Boxed so wavetable voices stay small;
    /// the engine is built while a voice sits in the idle set and only re-seeded
    /// at note-on.
    source_voices: [Option<Box<SourceVoice>>; 3],
    age: u64,
}

#[derive(Debug, Clone)]
// The spectral variant's FFT buffers are large; boxing keeps `Voice` small and
// lets the idle set own the allocations instead of note-on.
#[allow(clippy::large_enum_variant)]
enum SourceVoice {
    Granular(granular::GranularVoice),
    Spectral(spectral::SpectralVoice),
}

/// Deterministic per-note seed for a granular source engine.
fn source_seed(patch: &SynthPatch, waveform: Waveform, age: u64, slot: usize, note: u8) -> u64 {
    let patch_seed = match waveform {
        Waveform::Granular => patch.granular[slot]
            .as_ref()
            .map_or(0, |settings| settings.seed),
        Waveform::Spectral => patch.spectral[slot]
            .as_ref()
            .map_or(0, |settings| settings.seed),
        _ => 0,
    };
    patch_seed ^ age.rotate_left(17) ^ ((slot as u64 + 1) << 48) ^ ((note as u64) << 8)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvStage {
    Attack,
    Hold,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone, Copy)]
struct RoutedFilterStage {
    drive: f64,
    gain: f64,
    wet: f64,
    mode: FilterMode,
}

impl Voice {
    fn process_routed_filter(
        &mut self,
        index: usize,
        signal: [f64; 2],
        stage: RoutedFilterStage,
    ) -> [f64; 2] {
        let (filters, ladders, moogs, coefficients) = if index == 0 {
            (
                &mut self.filter,
                &mut self.filter_ladder,
                &mut self.filter_moog,
                self.filter_coefficients,
            )
        } else {
            (
                &mut self.filter2,
                &mut self.filter2_ladder,
                &mut self.filter2_moog,
                self.filter2_coefficients,
            )
        };
        std::array::from_fn(|channel| {
            let input = signal[channel];
            let wet = process_voice_filter(
                &mut filters[channel],
                &mut ladders[channel],
                &mut moogs[channel],
                input,
                stage.drive,
                coefficients,
                stage.mode,
            );
            input + (stage.gain * wet - input) * stage.wet
        })
    }

    fn prepare_filter_history(&mut self, slots: CombLayout) {
        for (filters, prepared) in [&mut self.filter, &mut self.filter2]
            .into_iter()
            .zip(slots.0)
        {
            if prepared {
                for filter in filters {
                    filter.comb.prepare();
                }
            }
        }
    }

    fn restart(&mut self, channel: u8, note: u8, velocity: u8, age: u64) {
        let source_voices = std::mem::take(&mut self.source_voices);
        let mut filter = std::mem::take(&mut self.filter);
        let mut filter2 = std::mem::take(&mut self.filter2);
        for filter in filter.iter_mut().chain(&mut filter2) {
            filter.reset();
        }
        *self = Self {
            source_voices,
            filter,
            filter2,
            ..Self::new(channel, note, velocity, age)
        };
    }

    fn new(channel: u8, note: u8, velocity: u8, age: u64) -> Self {
        let voice = Self {
            channel,
            note,
            pitch_note: note as f64,
            key_down: true,
            velocity: velocity as f64 / 127.0,
            note_ordinal: age,
            note_random: [0.0; 2],
            phases: [0.0; PHASE_COUNT],
            phases_b: [0.0; MAX_UNISON_VOICES - 1],
            phases_c: [0.0; MAX_UNISON_VOICES - 1],
            warp_window: [[0.0; MAX_UNISON_VOICES]; 3],
            cross_oscillator_history: Default::default(),
            warp_filter: [[[[0.0; 2]; 2]; 2]; 3],
            mip_a: [MipState::default(); MAX_UNISON_VOICES],
            mip_b: [MipState::default(); MAX_UNISON_VOICES],
            mip_c: [MipState::default(); MAX_UNISON_VOICES],
            mip_sub: sub_osc::SubMipState::default(),
            amplitude_level: 0.0,
            amplitude_stage: EnvStage::Attack,
            amplitude_phase: 0.0,
            amplitude_release_start: 0.0,
            amplitude_decay_scale: 1.0,
            amplitude_release_scale: 1.0,
            bypass_release_gain: 1.0,
            note_on_frame: 0,
            active_aux_envelopes: 0b111,
            filter_level: 0.0,
            filter_stage: EnvStage::Attack,
            filter_phase: 0.0,
            filter_release_start: 0.0,
            env3_level: 0.0,
            env3_stage: EnvStage::Attack,
            env3_phase: 0.0,
            env3_release_start: 0.0,
            env4_level: 0.0,
            env4_stage: EnvStage::Attack,
            env4_phase: 0.0,
            env4_release_start: 0.0,
            filter: [
                StateVariableFilter::default(),
                StateVariableFilter::default(),
            ],
            filter2: [
                StateVariableFilter::default(),
                StateVariableFilter::default(),
            ],
            filter_ladder: [LadderFilter::default(), LadderFilter::default()],
            filter2_ladder: [LadderFilter::default(), LadderFilter::default()],
            filter_moog: [MoogLadder::default(), MoogLadder::default()],
            filter2_moog: [MoogLadder::default(), MoogLadder::default()],
            noise_cursor: NoiseSampleCursor::default(),
            noise_state: 0x9e37_79b9_7f4a_7c15
                ^ ((channel as u64) << 40)
                ^ ((note as u64) << 24)
                ^ age,
            noise_hp: [0.0; 2],
            noise_tilt: 0.0,
            lfo_phase_accumulators: [0; 10],
            lfo_phases: [0.0; 10],
            lfo_hold_values: [0.0; 10],
            lfo_random_states: std::array::from_fn(|index| {
                0xd1b5_4a32_d192_ed03_u64
                    .wrapping_add((index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                    ^ age
            }),
            lfo_runtime: [LfoRuntime::default(); 10],
            filter_coefficients: FilterCoefficients::default(),
            filter2_coefficients: FilterCoefficients::default(),
            filter_coefficient_age: 0,
            filter_coefficients_valid: false,
            filter_sample_rate: 0,
            note_expression: NoteExpression::default(),
            channel_pressure: 0.0,
            pitch_bend: 0.0,
            timbre: 0.5,
            frequency_hz: 0.0,
            frequency_valid: false,
            route_slew: [0.0; MAX_MOD_ROUTES],
            unison_detune: [UnisonDetune::default(); 3],
            source_voices: [None, None, None],
            age,
        };
        // Unison layout depends on the patch, so `OpenSynth` fills the phases
        // after construction.
        voice
    }

    fn glide_coefficient(time: f64, sample_rate: f64) -> f64 {
        1.0 - (-1.0 / (time * sample_rate)).exp()
    }

    #[inline]
    fn advance_pitch(&mut self, glide_time: f64, coefficient: f64) {
        let target = f64::from(self.note);
        if glide_time <= 0.0 {
            self.pitch_note = target;
        } else if self.pitch_note != target {
            self.pitch_note += (target - self.pitch_note) * coefficient;
        }
    }

    fn select_held_note(&mut self, held: HeldNote, channel: ChannelExpression, damping: f64) {
        self.channel = held.channel;
        self.note = held.note;
        self.velocity = f64::from(held.velocity) / 127.0;
        self.key_down = true;
        self.note_on_frame = held.start_frame;
        self.note_ordinal = held.ordinal;
        self.note_random = random::note_values(held.ordinal);
        self.note_expression = held.expression;
        self.pitch_bend = channel.pitch_bend;
        self.channel_pressure = channel.pressure;
        self.timbre = channel.timbre;
        self.frequency_valid = false;
        self.filter_coefficients_valid = false;
        self.bypass_release_gain = 1.0;
        self.apply_damping(damping);
    }

    fn expressive_timbre(&self) -> f64 {
        self.note_expression.timbre.unwrap_or(self.timbre)
    }

    /// Build the source engine a slot needs. Called outside the render loop.
    fn prepare_source(&mut self, patch: &SynthPatch, slot: usize) {
        let waveform = patch.waveforms()[slot];
        let keep = matches!(
            (waveform, self.source_voices[slot].as_deref()),
            (Waveform::Granular, Some(SourceVoice::Granular(_)))
                | (Waveform::Spectral, Some(SourceVoice::Spectral(_)))
        );
        if keep {
            return;
        }
        let seed = source_seed(patch, waveform, self.age, slot, self.note);
        self.source_voices[slot] = match waveform {
            Waveform::Granular => Some(Box::new(SourceVoice::Granular(
                granular::GranularVoice::new(seed),
            ))),
            Waveform::Spectral => Some(Box::new(SourceVoice::Spectral(
                spectral::SpectralVoice::new(),
            ))),
            _ => None,
        };
    }

    fn prepare_sources(&mut self, patch: &SynthPatch) {
        for slot in 0..3 {
            self.prepare_source(patch, slot);
        }
    }

    /// Re-seed the existing source engines for a new note without allocating.
    fn reset_sources(&mut self, patch: &SynthPatch) {
        for slot in 0..3 {
            self.reset_source(patch, slot);
        }
    }

    fn reset_source(&mut self, patch: &SynthPatch, slot: usize) {
        // Real-time note-on must never allocate or drop a boxed source engine;
        // unprepared slots degrade cleanly to silence until prepared off-thread.
        let waveform = patch.waveforms()[slot];
        let seed = source_seed(patch, waveform, self.age, slot, self.note);
        match (waveform, self.source_voices[slot].as_deref_mut()) {
            (Waveform::Granular, Some(SourceVoice::Granular(engine))) => engine.reset(seed),
            (Waveform::Spectral, Some(SourceVoice::Spectral(engine))) => engine.reset(),
            _ => {}
        }
    }

    /// Shorten this note's decay with the key it starts on.
    fn apply_damping(&mut self, damping: f64) {
        self.amplitude_decay_scale = if damping > 0.0 {
            2f64.powf(-damping * (self.note as f64 - MIDDLE_C) / 12.0)
        } else {
            1.0
        };
    }

    /// Shorten the release with the key and with a short hold, then start it.
    fn release_with(&mut self, damping: f64, now_frame: u64, sample_rate: f64) {
        self.amplitude_release_scale = if damping > 0.0 {
            let octaves = (self.note as f64 - MIDDLE_C) / 12.0;
            let held = now_frame.saturating_sub(self.note_on_frame) as f64 / sample_rate.max(1.0);
            let short = (held / SHORT_NOTE_SECONDS).clamp(0.0, 1.0);
            let pitch = 2f64
                .powf(-RELEASE_KEYTRACK * damping * octaves)
                .clamp(0.25, 2.0);
            pitch * (1.0 - RELEASE_SHORT_DEPTH * damping * (1.0 - short))
        } else {
            1.0
        };
        self.release();
    }

    fn release(&mut self) {
        self.amplitude_stage = EnvStage::Release;
        self.amplitude_phase = 0.0;
        self.amplitude_release_start = self.amplitude_level;
        self.active_aux_envelopes = 0b111;
        self.filter_stage = EnvStage::Release;
        self.filter_phase = 0.0;
        self.filter_release_start = self.filter_level;
        self.env3_stage = EnvStage::Release;
        self.env3_phase = 0.0;
        self.env3_release_start = self.env3_level;
        self.env4_stage = EnvStage::Release;
        self.env4_phase = 0.0;
        self.env4_release_start = self.env4_level;
    }

    fn tick_envelopes<const FIXED: bool>(
        &mut self,
        steps: &EnvelopeSteps,
        curves: &[EnvelopeCurves; 4],
        aux_envelopes: u8,
    ) -> bool {
        let use_env3 = !FIXED && aux_envelopes & 0b010 != 0;
        let use_env4 = !FIXED && aux_envelopes & 0b100 != 0;
        if self.amplitude_stage == EnvStage::Sustain
            && self.filter_stage == EnvStage::Sustain
            && (!use_env3 || self.env3_stage == EnvStage::Sustain)
            && (!use_env4 || self.env4_stage == EnvStage::Sustain)
        {
            self.amplitude_level = steps.amplitude.sustain;
            self.filter_level = steps.filter.sustain;
            if use_env3 {
                self.env3_level = steps.env3.sustain;
            }
            if use_env4 {
                self.env4_level = steps.env4.sustain;
            }
            return true;
        }
        let active = self.tick_amplitude(steps.amplitude, &curves[0]);
        // A completed auxiliary release stays at phase one and level zero,
        // even if its release time changes during the amplitude tail.
        if self.active_aux_envelopes == 0 {
            return active;
        }
        if self.active_aux_envelopes & 0b001 != 0
            && !tick_envelope(
                &mut self.filter_stage,
                &mut self.filter_level,
                &mut self.filter_phase,
                self.filter_release_start,
                steps.filter,
                &curves[1],
            )
        {
            self.active_aux_envelopes &= !0b001;
        }
        if use_env3
            && self.active_aux_envelopes & 0b010 != 0
            && !tick_envelope(
                &mut self.env3_stage,
                &mut self.env3_level,
                &mut self.env3_phase,
                self.env3_release_start,
                steps.env3,
                &curves[2],
            )
        {
            self.active_aux_envelopes &= !0b010;
        }
        if use_env4
            && self.active_aux_envelopes & 0b100 != 0
            && !tick_envelope(
                &mut self.env4_stage,
                &mut self.env4_level,
                &mut self.env4_phase,
                self.env4_release_start,
                steps.env4,
                &curves[3],
            )
        {
            self.active_aux_envelopes &= !0b100;
        }
        active
    }

    #[inline]
    fn tick_amplitude(&mut self, mut steps: EnvelopeStageSteps, curve: &EnvelopeCurves) -> bool {
        // The damping scales are time multipliers, so they divide the phase advance.
        match self.amplitude_stage {
            EnvStage::Decay if self.amplitude_decay_scale != 1.0 => {
                steps.decay /= self.amplitude_decay_scale;
            }
            EnvStage::Release if self.amplitude_release_scale != 1.0 => {
                steps.release /= self.amplitude_release_scale;
            }
            _ => {}
        }
        tick_envelope(
            &mut self.amplitude_stage,
            &mut self.amplitude_level,
            &mut self.amplitude_phase,
            self.amplitude_release_start,
            steps,
            curve,
        )
    }

    fn start_noise_sample(
        &mut self,
        settings: Option<&NoiseSample>,
        sample: Option<&crate::sampler::DecodedSample>,
    ) {
        if let (Some(settings), Some(sample)) = (settings, sample) {
            self.noise_cursor
                .start(sample, settings, self.note, self.note_random[0]);
        }
    }

    fn next_noise(&mut self) -> f64 {
        self.noise_state ^= self.noise_state << 13;
        self.noise_state ^= self.noise_state >> 7;
        self.noise_state ^= self.noise_state << 17;
        self.noise_state as f64 / u64::MAX as f64 * 2.0 - 1.0
    }
}

/// Advance per sample for one envelope's timed stages (attack, optional hold, decay, release).
#[derive(Debug, Clone, Copy, Default)]
struct EnvelopeStageSteps {
    attack: f64,
    /// A floored attack uses a straight ramp so its first sample stays quiet.
    attack_linear: bool,
    /// Hold phase increment per sample; 0.0 skips directly from attack to decay.
    hold: f64,
    decay: f64,
    release: f64,
    sustain: f64,
}

impl EnvelopeStageSteps {
    fn advance(duration: f64, sample_rate: f64) -> f64 {
        if duration <= 0.0 {
            1.0
        } else {
            1.0 / (duration * sample_rate)
        }
    }

    fn hold_advance(duration: f64, sample_rate: f64) -> f64 {
        if duration <= 0.0 {
            0.0
        } else {
            1.0 / (duration * sample_rate)
        }
    }

    /// Zero-length stages complete in one sample and burn no division.
    fn new(
        attack: f64,
        hold: f64,
        decay: f64,
        sustain: f64,
        release: f64,
        sample_rate: f64,
    ) -> Self {
        Self::with_min_attack(attack, hold, decay, sustain, release, sample_rate, 0.0)
    }

    /// Attack durations below `min_attack` become a straight ramp of that length.
    fn with_min_attack(
        attack: f64,
        hold: f64,
        decay: f64,
        sustain: f64,
        release: f64,
        sample_rate: f64,
        min_attack: f64,
    ) -> Self {
        Self {
            attack: Self::advance(attack.max(min_attack), sample_rate),
            attack_linear: attack < min_attack,
            hold: Self::hold_advance(hold, sample_rate),
            decay: Self::advance(decay, sample_rate),
            release: Self::advance(release, sample_rate),
            sustain,
        }
    }
}

/// Phase advances for amplitude, filter, Env3 and Env4.
#[derive(Debug, Clone, Copy, Default)]
struct EnvelopeSteps {
    amplitude: EnvelopeStageSteps,
    filter: EnvelopeStageSteps,
    env3: EnvelopeStageSteps,
    env4: EnvelopeStageSteps,
}

#[inline]
fn tick_envelope(
    stage: &mut EnvStage,
    level: &mut f64,
    phase: &mut f64,
    release_start: f64,
    steps: EnvelopeStageSteps,
    curve: &EnvelopeCurves,
) -> bool {
    match stage {
        EnvStage::Attack => {
            let next = *phase + steps.attack;
            if next < 1.0 {
                *phase = next;
                *level = if steps.attack_linear {
                    next
                } else {
                    1.0 - curve.sample(TimedEnvelopeStage::Attack, next)
                };
            } else {
                *level = 1.0;
                // Hold sustains unity amplitude between attack and decay; a zero
                // hold duration skips straight to decay so ADSR patches stay bit-identical.
                *stage = if steps.hold > 0.0 {
                    EnvStage::Hold
                } else {
                    EnvStage::Decay
                };
                *phase = 0.0;
            }
        }
        EnvStage::Hold => {
            *level = 1.0;
            let next = *phase + steps.hold;
            if next < 1.0 {
                *phase = next;
            } else {
                *stage = EnvStage::Decay;
                *phase = 0.0;
            }
        }
        EnvStage::Decay => {
            let next = *phase + steps.decay;
            if next < 1.0 {
                *phase = next;
                *level = steps.sustain
                    + (1.0 - steps.sustain) * curve.sample(TimedEnvelopeStage::Decay, next);
            } else {
                *phase = 1.0;
                *level = steps.sustain;
                *stage = EnvStage::Sustain;
            }
        }
        EnvStage::Sustain => *level = steps.sustain,
        EnvStage::Release => {
            let next = *phase + steps.release;
            if next < 1.0 {
                *phase = next;
                *level = release_start * curve.sample(TimedEnvelopeStage::Release, next);
            } else {
                *phase = 1.0;
                *level = 0.0;
                return false;
            }
        }
    }
    true
}

/// Native-only events. Tokens increase in note-on playback order and are never
/// reused, so late tail events cannot address a replacement voice.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeVoiceEvent {
    On {
        token: u64,
        channel: u8,
        note: u8,
        velocity: u8,
    },
    Off {
        token: u64,
    },
    Pitch {
        token: u64,
        semitones: f64,
    },
}

/// Independent curve amounts for the timed stages of an envelope.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EnvelopeStageCurves {
    pub attack: f64,
    pub decay: f64,
    pub release: f64,
}

fn shared_envelope_curves(curves: &[Option<EnvelopeStageCurves>; 4]) -> bool {
    curves.iter().all(Option::is_none)
}

enum TimedEnvelopeStage {
    Attack,
    Decay,
    Release,
}

#[derive(Debug, Clone)]
struct EnvelopeCurves {
    shared: EnvelopeCurve,
    independent: Option<Box<[EnvelopeCurve; 3]>>,
    use_independent: bool,
}

impl EnvelopeCurves {
    fn new(shared: f64, stages: Option<EnvelopeStageCurves>) -> Self {
        let build = |amount| {
            let mut curve = EnvelopeCurve::default();
            curve.rebuild(amount);
            curve
        };
        Self {
            shared: build(shared),
            independent: stages
                .map(|stages| Box::new([stages.attack, stages.decay, stages.release].map(build))),
            use_independent: stages.is_some(),
        }
    }

    #[inline]
    fn sample(&self, stage: TimedEnvelopeStage, phase: f64) -> f64 {
        if self.use_independent
            && let Some(curves) = &self.independent
        {
            return curves[stage as usize].sample(phase);
        }
        self.shared.sample(phase)
    }
}

/// Precomputed envelope shape: 1 at the stage start, 0 at the end.
#[derive(Debug, Clone, Default)]
struct EnvelopeCurve {
    values: Vec<f64>,
    linear: bool,
}

/// The envelope curve and the eased value clamp at `1 - 18014/2^53` and `1e-12`.
const CURVE_CLAMP: f64 = 1.0 - 18_014.0 / 9_007_199_254_740_992.0;

// The same eased segment shape is used by envelopes, LFOs and matrix transfer curves.
fn curve_ratio(q: f64) -> f64 {
    if (q - 0.5).abs() < 2e-6 {
        1.0
    } else {
        let q = q.clamp(1e-12, CURVE_CLAMP);
        let x = if q <= 0.5 {
            4.0 * q * q * q
        } else {
            1.0 - 4.0 * (1.0 - q) * (1.0 - q) * (1.0 - q)
        };
        let x = x.clamp(1e-12, CURVE_CLAMP);
        (x / (1.0 - x)).powi(2)
    }
}

impl EnvelopeCurve {
    fn rebuild(&mut self, curve: f64) {
        let c = (curve.clamp(BIPOLAR_MODULATION.min, BIPOLAR_MODULATION.max) + 1.0) * 0.5;
        let q = 1.0 - c;
        let linear = (q - 0.5).abs() < 2e-6;
        self.linear = linear;
        let ratio = curve_ratio(q);
        self.values.resize(ENV_TABLE_SIZE + 1, 0.0);
        if !linear && ratio == 0.0 {
            self.values.fill(0.0);
            self.values[0] = 1.0;
            return;
        }
        for (index, value) in self.values.iter_mut().enumerate() {
            let u = index as f64 / ENV_TABLE_SIZE as f64;
            *value = if linear {
                1.0 - u
            } else {
                let l = ratio.ln();
                if l > 0.0 {
                    ((u - 1.0) * l).exp_m1() / (-l).exp_m1()
                } else {
                    1.0 - (u * l).exp_m1() / l.exp_m1()
                }
            };
        }
        self.values[0] = 1.0;
        self.values[ENV_TABLE_SIZE] = 0.0;
    }

    #[inline]
    fn sample(&self, phase: f64) -> f64 {
        let phase = phase.clamp(0.0, 1.0);
        if self.linear {
            // On the power-of-two grid every table value, index fraction
            // and slope product is exact. The final subtraction rounds
            // identically to the interpolation's final addition.
            return 1.0 - phase;
        }
        let position = phase * ENV_TABLE_SIZE as f64;
        let index = (position as usize).min(ENV_TABLE_SIZE - 1);
        let mix = position - index as f64;
        self.values[index] + (self.values[index + 1] - self.values[index]) * mix
    }
}

/// Pan a mono source while keeping each channel at unity at the centre.
fn mono_source_pan_gains(pan: f64) -> (f64, f64) {
    let p = (pan.clamp(-1.0, 1.0) + 1.0) * 0.5;
    let comp = UNISON_PAN_BASIS * p * (1.0 - p);
    let centre = 0.5 + UNISON_PAN_BASIS * 0.25;
    (((1.0 - p) + comp) / centre, (p + comp) / centre)
}

/// Cubic pan spread: the halfway setting reaches about 0.59 of hard pan.
/// The curve passes through zero and one, preserving mono at zero width.
fn unison_pan_spread(width: f64) -> f64 {
    let width = width.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
    width * (1.245 - 0.245 * width * width)
}

/// Side of one voice, positive = right. Voices alternate sides along the detune
/// ladder instead of grouping by detune sign, and each pair further in swaps
/// sides again, so the pair straddling the centre always opposes. Grouping by
/// detune sign left both channels correlated; this alternation is what makes
/// the stack wide. An odd count keeps its centre voice in the middle.
fn unison_pan_side(position: f64, count: usize) -> f64 {
    if position == 0.0 {
        return 0.0;
    }
    let step = 2.0 / (count.max(2) - 1) as f64;
    let rings = ((1.0 - position.abs()) / step).round();
    let parity = if (rings as i64) % 2 == 0 { 1.0 } else { -1.0 };
    -position.signum() * parity
}

#[cfg(test)]
fn unison_pan(position: f64, count: usize, width: f64) -> f64 {
    unison_pan_side(position, count) * unison_pan_spread(width)
}

/// Quadratic width lift of panned voices relative to the centre voice:
/// `1 + 0.258 w^2`, approximately 2 dB at full width.
const UNISON_PAN_WIDTH_LIFT: f64 = 0.258;

/// L/R gains of one unison voice. The balance keeps `L + R` fixed inside the
/// panned field; the width gain on panned voices is what lifts the outer
/// voices as the width rises. The centre voice is untouched.
fn unison_pan_gains(pan: f64, width: f64) -> (f64, f64) {
    let width = width.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
    let lift = if pan == 0.0 {
        1.0
    } else {
        1.0 + UNISON_PAN_WIDTH_LIFT * width * width
    };
    (lift * (1.0 - pan), lift * (1.0 + pan))
}

fn unison_layout(
    count: usize,
    detune_cents: f64,
) -> ([f64; MAX_UNISON_VOICES], [f64; MAX_UNISON_VOICES], f64) {
    let mut positions = [0.0; MAX_UNISON_VOICES];
    let mut ratios = [1.0; MAX_UNISON_VOICES];
    for oscillator in 0..count {
        let position = if count == 1 {
            0.0
        } else {
            oscillator as f64 / (count - 1) as f64 * 2.0 - 1.0
        };
        positions[oscillator] = position;
        ratios[oscillator] = 2f64.powf(position * detune_cents / 1200.0);
    }
    // The per-voice gain is the measured level table, not a count formula.
    (positions, ratios, unison_voice_gain(count, detune_cents))
}

/// When the C layer sits exactly two octaves above the sub, its fundamental is
/// the sub's fourth harmonic. A shared start phase puts the pair in anti-phase
/// and creates a notch. A small advance in the C start phase reduces the
/// cancellation. See `docs/synth-character.md`.
const SUB_4X_C_PHASE_STEP: f64 = 22.0 / 360.0;

/// The C layer's start-phase step when it is exactly four times the sub. The
/// step only exists for that ratio; every other layout keeps the shared phase.
fn sub_c_phase_offset(patch: &SynthPatch) -> f64 {
    let two_octaves = (patch.oscillator_c_semitones - patch.sub_semitones - 24.0).abs() < 1e-6;
    if two_octaves && patch.sub_level > 0.0 {
        SUB_4X_C_PHASE_STEP
    } else {
        0.0
    }
}

/// Start phase of one voice in a unison stack. The voice index and the
/// oscillator slot give a fixed, dense arrangement; see `UNISON_PHASE_SEED`.
fn unison_voice_phase(seed: u64, slot: u32, index: usize) -> f64 {
    let mut state = seed
        ^ (u64::from(slot) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (index as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    state ^= state >> 30;
    state = state.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    state ^= state >> 27;
    state = state.wrapping_mul(0x94d0_49bb_1331_11eb);
    state ^= state >> 31;
    (state >> 11) as f64 / (1u64 << 53) as f64
}

/// Fixed seed for the voice-to-voice phase arrangement. Excluding note,
/// velocity and voice age gives the same phase image in a solo and in a mix.
/// At full width a two-voice layer has balanced, partially correlated channels.
const UNISON_PHASE_SEED: u64 = 230606;

/// Each detuned unison voice starts at its own fixed phase; the random-phase
/// amount adds further per-voice jitter. A layer at zero detune keeps every
/// voice on the shared start phase: there is no drift to separate them, so an
/// independent start would only cancel the stack instead of widening it.
/// `c_phase_offset` rotates the C layer only, for the 4x sub alignment above.
#[allow(clippy::too_many_arguments)]
fn lay_out_voice_phases(
    voice: &mut Voice,
    start: f64,
    jitter: f64,
    sub_phase: f64,
    c_phase_offset: f64,
    independent: [bool; 3],
    a_count: usize,
    b_count: usize,
    c_count: usize,
) {
    // Never the voice counter, the channel, the note or the velocity: all of
    // them make a source depend on the mix, and the phase image note-specific.
    let seed = UNISON_PHASE_SEED;
    let mut state = seed;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as f64 / u64::MAX as f64
    };
    let mut spread = |slot: u32, index: usize, count: usize| {
        let own = if independent[slot as usize] && count > 1 {
            unison_voice_phase(seed, slot, index)
        } else {
            0.0
        };
        (start + own + jitter * next()).fract()
    };
    let a_count = a_count.clamp(1, MAX_UNISON_VOICES);
    for index in 0..a_count {
        voice.phases[index] = spread(0, index, a_count);
        voice.warp_window[0][index] = voice.phases[index];
    }
    let b_count = b_count.clamp(1, MAX_UNISON_VOICES);
    for index in 0..b_count {
        let phase = spread(1, index, b_count);
        voice.warp_window[1][index] = phase;
        if index == 0 {
            voice.phases[PHASE_B] = phase;
        } else {
            voice.phases_b[index - 1] = phase;
        }
    }
    let c_count = c_count.clamp(1, MAX_UNISON_VOICES);
    for index in 0..c_count {
        let phase = (spread(2, index, c_count) + c_phase_offset).fract();
        voice.warp_window[2][index] = phase;
        if index == 0 {
            voice.phases[PHASE_C] = phase;
        } else {
            voice.phases_c[index - 1] = phase;
        }
    }
    voice.phases[PHASE_SUB] = sub_phase;
    voice.cross_oscillator_history = Default::default();
}

/// The centre voice, or the inner pair of an even stack above two voices, sits
/// 2.45 dB below the outer voices at the same count.
const UNISON_CENTRE_WEIGHT: f64 = 0.754;

/// Voice counts the level table is measured at.
const UNISON_LEVEL_COUNTS: [f64; 8] = [1.0, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0];

/// First measured detune where the stack approaches incoherent summation.
/// Sample layers use the same transition width with their own pan weights.
pub(crate) const UNISON_POWER_SPREAD_CENTS: f64 = 6.0;

/// Detune spreads, in cents, the level table is measured at.
const UNISON_LEVEL_DETUNES: [f64; 4] = [0.0, UNISON_POWER_SPREAD_CENTS, 12.0, 22.0];

/// Steady-state level of an N-voice stack, as the per-voice amplitude factor
/// that puts the stack on one voice's RMS.
///
/// Measured, not derived: whether a stack sums as amplitude or as power (12 dB
/// apart at 16 voices) depends on how its voices beat, and no formula covers
/// the partial coherence between the two. Each cell was measured with one
/// oscillator at C5 (MIDI 72, 48 kHz) at `osc.a.level` 1.0, the filter
/// bypassed, the stereo width at 0 and the patch trim pinned to 0 dB, over the
/// steady RMS from one second after the note-on. It is a level law, not a
/// character curve: it decides how loud a stack is and nothing else.
///
/// Rows follow [`UNISON_LEVEL_COUNTS`], columns [`UNISON_LEVEL_DETUNES`]. The
/// centre-voice weight is not in the table; it still applies on top.
const UNISON_LEVEL_TABLE: [[f64; 4]; 8] = [
    // N       0¢        6¢       12¢       22¢
    [1.000000, 1.000000, 1.000000, 1.000000], // 1
    [0.500000, 0.706864, 0.706253, 0.706568], // 2
    [0.362977, 0.625662, 0.625012, 0.624059], // 3
    [0.285062, 0.568773, 0.567374, 0.565365], // 4
    [0.181488, 0.445131, 0.442960, 0.442166], // 6
    [0.133171, 0.380771, 0.376797, 0.373766], // 8
    [0.086860, 0.299746, 0.302085, 0.295017], // 12
    [0.064473, 0.249347, 0.250496, 0.263425], // 16
];

/// Bracket `value` on a sorted table axis: the two indices and the linear
/// position between them. Values outside the axis clamp to its ends.
fn table_bracket(axis: &[f64], value: f64) -> (usize, usize, f64) {
    let last = axis.len() - 1;
    if value <= axis[0] {
        return (0, 0, 0.0);
    }
    if value >= axis[last] {
        return (last, last, 0.0);
    }
    let upper = axis.partition_point(|entry| *entry < value);
    let lower = upper - 1;
    (
        lower,
        upper,
        (value - axis[lower]) / (axis[upper] - axis[lower]),
    )
}

/// Per-voice gain of an N-voice stack.
///
/// The stack carries one voice's level whatever its count: the table is the
/// measured scale, linear between detune columns and between count rows, which
/// is enough for a coarse law. Cheap and allocation-free, and the result is
/// cached per patch by `refresh_unison_cache`.
fn unison_voice_gain(count: usize, detune_cents: f64) -> f64 {
    let count = count.clamp(1, MAX_UNISON_VOICES) as f64;
    let (row, next_row, row_position) = table_bracket(&UNISON_LEVEL_COUNTS, count);
    let (column, next_column, column_position) =
        table_bracket(&UNISON_LEVEL_DETUNES, detune_cents.abs());
    let cell = |row: usize, column: usize| UNISON_LEVEL_TABLE[row][column];
    let row_gain = |row: usize| {
        let low = cell(row, column);
        low + (cell(row, next_column) - low) * column_position
    };
    let low = row_gain(row);
    low + (row_gain(next_row) - low) * row_position
}

/// Relative gain of voice `index` within a stack of `count`; one and two
/// voices have no centre to pull down.
fn unison_voice_weight(count: usize, index: usize) -> f64 {
    if count <= 2 || index >= count {
        return 1.0;
    }
    let middle = if count % 2 == 1 {
        index == count / 2
    } else {
        index == count / 2 - 1 || index == count / 2
    };
    if middle { UNISON_CENTRE_WEIGHT } else { 1.0 }
}

fn unison_voice_weights(count: usize) -> [f64; MAX_UNISON_VOICES] {
    let count = count.clamp(1, MAX_UNISON_VOICES);
    std::array::from_fn(|index| unison_voice_weight(count, index))
}

/// Per-LFO audio state: shaped output, one-pole memories, fade-in age and the
/// chaotic generator's two most recent map values.
#[derive(Debug, Clone, Copy, Default)]
struct LfoRuntime {
    /// Refreshed with the modulation increments after live patch edits.
    triangle: bool,
    direct_triangle: bool,
    output: f64,
    /// One-pole state for the per-LFO `Smooth` parameter.
    smooth_state: f64,
    path_y: f64,
    /// Seconds since the LFO phase was last reset.
    age: f64,
    smooth_coeff: f64,
    /// Three-state map memory for the chaotic generators.
    chaos: [f64; 3],
    /// Map values at the current and next iteration, for interpolation.
    chaos_curr: f64,
    chaos_next: f64,
    /// Fraction of a map step in the same fixed-point units as LFO phase.
    chaos_phase: u64,
}

impl LfoRuntime {
    /// For a given LFO increment, advancing any partition of the same
    /// span crosses exactly the same number of map steps. The integral
    /// part also covers synced rates above one map step per output frame.
    fn advance_chaos(&mut self, shape: LfoShapeType, increment: u64, frames: usize) {
        let step = u128::from(increment) * LFO_CHAOS_STEPS as u128;
        let phase = u128::from(self.chaos_phase) + u128::from(step as u64) * frames as u128;
        let count = (step >> 64) * frames as u128 + (phase >> 64);
        self.chaos_phase = phase as u64;
        for _ in 0..count {
            self.chaos_curr = self.chaos_next;
            self.chaos_next = chaos_step(shape, &mut self.chaos);
        }
    }

    /// Linear interpolation between the two most recent map values.
    fn chaos_output(&self) -> f64 {
        (self.chaos_curr
            + (self.chaos_next - self.chaos_curr) * phase_from_accumulator(self.chaos_phase))
        .clamp(0.0, 1.0)
    }
}

fn clamp_filter_output_level(value: f64) -> f64 {
    FILTER_OUTPUT_LEVEL
        .clamp(value)
        .unwrap_or(FILTER_OUTPUT_LEVEL.default)
}

/// Starting values for the voice matrix, shared across oscillators and notes.
#[derive(Clone, Copy, Default)]
struct VoiceControls {
    oscillator_mix: f64,
    resonance: f64,
    stereo_width: f64,
    pulse_width_a: f64,
    ring_mod_level: f64,
    wavetable_position_a: f64,
    oscillator_b_tuning: f64,
    filter_drive: f64,
    filter_variation: f64,
    oscillator_c_level: f64,
    wavetable_position_b: f64,
    wavetable_position_c: f64,
    filter2_cutoff_octaves: f64,
    filter2_resonance: f64,
    filter2_drive: f64,
    filter2_variation: f64,
    oscillator_a_level: f64,
    noise_level: f64,
    noise_color: f64,
    sub_level: f64,
    filter_wet: f64,
    filter2_wet: f64,
    filter_output_level: f64,
    filter2_output_level: f64,
    warp_a: f64,
    warp2_a: f64,
    warp_b: f64,
    warp2_b: f64,
    warp_c: f64,
    warp2_c: f64,
}

impl VoiceControls {
    fn from_patch(patch: &SynthPatch) -> Self {
        // Matrix level routes add in the square-root domain.
        let slot = |level: f64| level.max(AMPLITUDE_FRACTION.min).sqrt();
        Self {
            oscillator_mix: slot(patch.oscillator_b_level),
            resonance: patch.filter_resonance,
            stereo_width: patch.stereo_width,
            pulse_width_a: patch.oscillator_a_pulse_width,
            ring_mod_level: patch.ring_mod_level,
            wavetable_position_a: patch.oscillator_a_wavetable_position,
            oscillator_b_tuning: patch.oscillator_b_semitones,
            filter_drive: patch.filter_drive,
            filter_variation: patch.filter_variation,
            oscillator_c_level: slot(patch.oscillator_c_level),
            wavetable_position_b: patch.oscillator_b_wavetable_position,
            wavetable_position_c: patch.oscillator_c_wavetable_position,
            filter2_cutoff_octaves: 0.0,
            filter2_resonance: patch.filter2_resonance,
            filter2_drive: patch.filter2_drive,
            filter2_variation: patch.filter2_variation,
            oscillator_a_level: slot(patch.oscillator_a_level),
            noise_level: slot(patch.noise_level),
            noise_color: patch.noise_color.clamp(0.0, 1.0),
            sub_level: slot(patch.sub_level),
            filter_wet: patch.filter_wet,
            filter2_wet: patch.filter2_wet,
            filter_output_level: clamp_filter_output_level(patch.filter_output_level),
            filter2_output_level: clamp_filter_output_level(patch.filter2_output_level),
            warp_a: patch.oscillator_a_warp_amount,
            warp2_a: patch.oscillator_a_warp2_amount,
            warp_b: patch.oscillator_b_warp_amount,
            warp2_b: patch.oscillator_b_warp2_amount,
            warp_c: patch.oscillator_c_warp_amount,
            warp2_c: patch.oscillator_c_warp2_amount,
        }
    }

    #[inline]
    fn clamp(&mut self) {
        self.oscillator_mix = self
            .oscillator_mix
            .clamp(AMPLITUDE_FRACTION.min, AMPLITUDE_FRACTION.max);
        self.resonance = self.resonance.clamp(0.0, 1.0);
        self.stereo_width = self
            .stereo_width
            .clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        self.pulse_width_a = self.pulse_width_a.clamp(0.05, 0.95);
        self.ring_mod_level = self
            .ring_mod_level
            .clamp(AMPLITUDE_FRACTION.min, AMPLITUDE_FRACTION.max);
        self.wavetable_position_a = self
            .wavetable_position_a
            .clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        self.oscillator_b_tuning = self.oscillator_b_tuning.clamp(-48.0, 48.0);
        self.filter_drive = self.filter_drive.clamp(0.0, 1.0);
        self.filter_variation = self.filter_variation.clamp(0.0, 1.0);
        self.oscillator_c_level = self
            .oscillator_c_level
            .clamp(AMPLITUDE_FRACTION.min, AMPLITUDE_FRACTION.max);
        self.wavetable_position_b = self
            .wavetable_position_b
            .clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        self.wavetable_position_c = self
            .wavetable_position_c
            .clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        self.filter2_resonance = self.filter2_resonance.clamp(0.0, 1.0);
        self.filter2_drive = self.filter2_drive.clamp(0.0, 1.0);
        self.filter2_variation = self.filter2_variation.clamp(0.0, 1.0);
        self.oscillator_a_level = self
            .oscillator_a_level
            .clamp(AMPLITUDE_FRACTION.min, AMPLITUDE_FRACTION.max);
        self.noise_level = self
            .noise_level
            .clamp(AMPLITUDE_FRACTION.min, AMPLITUDE_FRACTION.max);
        self.noise_color = self.noise_color.clamp(0.0, 1.0);
        self.sub_level = self
            .sub_level
            .clamp(AMPLITUDE_FRACTION.min, AMPLITUDE_FRACTION.max);
        self.filter_wet = self.filter_wet.clamp(0.0, 1.0);
        self.filter2_wet = self.filter2_wet.clamp(0.0, 1.0);
        self.filter_output_level = clamp_filter_output_level(self.filter_output_level);
        self.filter2_output_level = clamp_filter_output_level(self.filter2_output_level);
        self.warp_a = self.warp_a.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        self.warp2_a = self.warp2_a.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        self.warp_b = self.warp_b.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        self.warp2_b = self.warp2_b.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        self.warp_c = self.warp_c.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        self.warp2_c = self.warp2_c.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
    }
}

pub struct OpenSynth {
    voice_send_bases: SendLevels,
    comb_layout: CombLayout,
    voice_controls: VoiceControls,
    default_wavetable_reads: [Option<DefaultWavetableRead>; 3],
    arpeggiators: Option<[arpeggiator::Arpeggiator; 16]>,
    arp_sample_rate: u32,
    patch: SynthPatch,
    voices: Vec<Voice>,
    /// Idle voices with their source engines already built. Note-on takes one
    /// and resets it; a finished voice returns here instead of freeing its
    /// engines, so the callback never allocates a spectral voice.
    spare_voices: Vec<Voice>,
    event_voices: Vec<(u64, u64)>,
    last_event_token: Option<u64>,
    age: u64,
    pitch_bend: [f64; 16],
    /// Receiver sensitivity used by the interpreter for every note channel.
    mpe_bend_range: f64,
    /// Zone master for each physical member channel.
    mpe_master: [Option<u8>; 16],
    /// Note-on channel assigned per zone and key; 255 means unassigned.
    mpe_zone_notes: [[u8; 128]; 2],
    /// Round-robin cursor per zone.
    mpe_next: [u8; 2],
    sustain: [bool; 16],
    lfo_phase: f64,
    lfo_phase_accumulator: u64,
    extra_lfo_phases: [f64; 9],
    extra_lfo_phase_accumulators: [u64; 9],
    /// Per-LFO shaped output and one-pole state, refreshed once per sample.
    lfo_runtime: [LfoRuntime; 10],
    /// Live instruments keep every lane ready for later parameter edits.
    lfo_lanes: u16,
    step_phase: f64,
    step_phase_accumulator: u64,
    tempo: f64,
    held_notes: Vec<HeldNote>,
    channel_pressure: [f64; 16],
    timbre: [f64; 16],
    mod_wheel: [f64; 16],
    lfo_hold_value: f64,
    lfo_random_state: u64,
    extra_lfo_hold_values: [f64; 9],
    extra_lfo_random_states: [u64; 9],
    active_mod_routes: [usize; MAX_MOD_ROUTES],
    active_mod_route_count: usize,
    /// Deduplicated routes used by the voice loop.
    // Curve data makes each compiled row large. Allocate the bounded table
    // at preparation, then rewrite rows in place during live edits and reset.
    compiled_mod_routes: Box<[CompiledModRoute]>,
    compiled_mod_route_count: usize,
    /// Consecutive runs of identical routes; duplicates are evaluated once and
    /// added once per member, keeping the accumulation order unchanged.
    route_groups: [RouteGroup; MAX_MOD_ROUTES],
    route_group_count: usize,
    envelope_route_groups: [EnvelopeRouteGroup; MAX_MOD_ROUTES],
    envelope_route_group_count: usize,
    envelope_modulation: EnvelopeModulation,
    lfo_rate_modulation: LfoRateModulation,
    lfo_control_modulation: LfoControlModulation,
    lfo_point_modulation: LfoPointModulation,
    macro_modulation: MacroModulation,
    dynamic_voice_controls: bool,
    /// Patch-rate warp parameters; the voice loop reuses them unless a route
    /// can move a warp amount.
    warp_a_base: WarpParams,
    cross_oscillator_sources: u8,
    warp_b_base: WarpParams,
    warp_c_base: WarpParams,
    warp_a_modulated: bool,
    warp_b_modulated: bool,
    warp_c_modulated: bool,
    /// FX modulation routes, evaluated at [`FX_MOD_CONTROL_INTERVAL`] samples.
    compiled_fx_mod_routes: [CompiledFxModRoute; MAX_FX_MOD_ROUTES],
    compiled_fx_mod_route_count: usize,
    fx_mod_source_mask: u64,
    fx_mod_countdown: u32,
    /// Control-rate one-pole slew states for FX modulation routes.
    fx_route_slew: [f64; MAX_FX_MOD_ROUTES],
    /// Bitmask of FX routes whose slew state has been initialized on their first tick.
    fx_route_slew_initialized: u64,
    /// Bit i is set when any active route uses `MOD_SOURCE_TABLE[i]`.
    active_source_mask: u64,
    envelope_source_mask: u64,
    audio_source_mask: u64,
    /// Auxiliary envelope lanes that can contribute to a fixed offline program.
    aux_envelopes: u8,
    /// Amplitude, filter, Env3 and Env4 curves.
    envelope_curves: [EnvelopeCurves; 4],
    /// Precomputed envelope phase advances for `envelope_steps_sample_rate`.
    envelope_steps: EnvelopeSteps,
    envelope_steps_sample_rate: u32,
    /// Sample-rate derived constants for [`OpenSynth::next_stereo`].
    render_sample_rate: u32,
    inv_sample_rate: f64,
    noise_hp_coeff: f64,
    noise_tilt_coeff: f64,
    glide_coefficient: f64,
    /// Frames rendered so far; note-on and note-off stamp it for damping.
    rendered_frames: u64,
    /// LFO 1, LFO 2..10 and step accumulator advances.
    modulator_increments: [u64; 11],
    modulator_increments_sample_rate: u32,
    pitch_modulated: bool,
    filter_modulated: bool,
    /// Live playback keeps the second filter's coefficients current while bypassed.
    prepare_disabled_filter2: bool,
    fixed_oscillators: bool,
    oscillator_b_tuning_modulated: bool,
    oscillator_pitch_modulated: bool,
    unison_detune_slots: u8,
    stereo_width_modulated: bool,
    oscillator_a_ratio: f64,
    oscillator_b_ratio: f64,
    sub_ratio: f64,
    /// Free-running sub phase; `sub_contiguous_phase` notes start from it.
    sub_free_phase: f64,
    last_sub_increment: f64,
    oscillator_c_ratio: f64,
    /// Fixed pan sides of the stack. The per-voice width can still modulate
    /// their spread without reevaluating the geometry of the layout.
    unison_pan_sides: [f64; MAX_UNISON_VOICES],
    unison_pan_gains: [(f64, f64); MAX_UNISON_VOICES],
    unison_ratios: [f64; MAX_UNISON_VOICES],
    unison_voice_count: usize,
    /// Count-law gain shared by the stack's outer voices.
    unison_scale: f64,
    /// Per-voice share of the count law; the centre voice is lighter.
    unison_weights: [f64; MAX_UNISON_VOICES],
    unison_b_pan_gains: [(f64, f64); MAX_UNISON_VOICES],
    unison_b_ratios: [f64; MAX_UNISON_VOICES],
    unison_b_count: usize,
    unison_b_scale: f64,
    unison_b_weights: [f64; MAX_UNISON_VOICES],
    unison_c_pan_gains: [(f64, f64); MAX_UNISON_VOICES],
    unison_c_ratios: [f64; MAX_UNISON_VOICES],
    unison_c_count: usize,
    unison_c_scale: f64,
    unison_c_weights: [f64; MAX_UNISON_VOICES],
    fx_chain: fx::SynthFxChain,
    /// Optional sample layer played alongside the synth voices. `None` when
    /// the patch has no sampler regions.
    sample_player: Option<crate::sampler::Sampler>,
    /// These slots belong to the sampler even when a note has no matching region.
    sampled_oscillators: [bool; 3],
    /// Per-owner sample output for the current frame. Reserved at construction
    /// so the audio callback never grows it.
    sample_scratch: Vec<crate::sampler::OwnedSample>,
    sources: PreparedSources,
    /// Offline preview only: per-unison contributions for one oscillator slot.
    preview_capture: Option<UnisonCapture>,
}

/// Records one oscillator slot's unison voices while the offline preview
/// renders. `None` on the audio path, so the extra branch in the voice loop
/// is a predictable not-taken check.
#[derive(Debug, Default)]
pub(crate) struct UnisonCapture {
    slot: u8,
    frames: usize,
    voices: usize,
    traces: Vec<Vec<f32>>,
    more_voices: bool,
    resets: usize,
}

impl UnisonCapture {
    #[inline]
    fn record(&mut self, voice: usize, sample: f64) {
        if let Some(trace) = self.traces.get_mut(voice)
            && trace.len() < self.frames
        {
            trace.push(sample as f32);
        }
    }

    #[inline]
    fn record_reset(&mut self) {
        self.resets += 1;
    }
}

#[derive(Debug, Clone, Default)]
struct StateVariableFilter {
    integrator_one: f64,
    integrator_two: f64,
    first_order: f64,
    /// Second biquad pair (24 dB/oct skirt, secondary HP12 peak, BandReject second notch, or F2).
    skirt_one: f64,
    skirt_two: f64,
    /// Third resonator state for the Klatt three-formant vocal-tract mode.
    formant3: [f64; 2],
    phase: PhaseCascade,
    comb: comb::CombState,
}

/// A normalized lattice preserves energy even as the cutoff moves. Each
/// section retains one sample of state and the feedback loop retains one.
#[derive(Debug, Clone, Default)]
struct PhaseCascade {
    states: [f64; 8],
    feedback: f64,
}

#[derive(Debug, Clone, Copy, Default)]
struct PhaseCoefficients {
    reflection: f64,
    transmission: f64,
    resonance: f64,
    /// Prewarped bilinear corner `tan(pi * fc / fs)` for resonant TPT all-pass sections.
    allpass_g: f64,
    /// Damping `k = max(2 - 1.9 * r, 0.1)` controlling group-delay dispersion at `fc`.
    allpass_damping: f64,
    /// Variation `0..=1` smoothly activating 1..=4 cascaded 2-pole all-pass stages (2..8 poles).
    allpass_variation: f64,
}

impl PhaseCascade {
    fn process(&mut self, input: f64, c: PhaseCoefficients, stages: usize, sign: f64) -> f64 {
        let dry = input + c.resonance * self.feedback;
        self.feedback = sign * self.shift(dry, c, stages);
        0.5 * (dry + self.feedback)
    }

    fn shift(&mut self, input: f64, c: PhaseCoefficients, stages: usize) -> f64 {
        let mut wet = input;
        for state in &mut self.states[..stages] {
            let next = c.reflection * wet + c.transmission * *state;
            *state = c.transmission * wet - c.reflection * *state;
            wet = next;
        }
        wet
    }

    /// 1..=4 cascaded 2nd-order TPT SVF all-pass sections using `states[0..8]`.
    /// Each section implements `H_AP2(s) = (s^2 - k*w0*s + w0^2) / (s^2 + k*w0*s + w0^2)`,
    /// guaranteeing exact unity magnitude `|H(e^{j*w})| == 1` across every
    /// cutoff, resonance, and variation value; at `r = 0, v = 0` (`k = 2`), stage 0
    /// reduces identically to the 2-pole lattice.
    fn shift_allpass(&mut self, input: f64, c: PhaseCoefficients) -> f64 {
        let k = c.allpass_damping;
        let mut y = input;
        for stage in 0..4 {
            let g = if stage == 0 {
                c.allpass_g
            } else {
                let scale = (3.0 * c.allpass_variation - (stage - 1) as f64).clamp(0.0, 1.0);
                if scale <= 0.0 {
                    continue;
                }
                c.allpass_g * scale
            };
            let a1 = 1.0 / (1.0 + g * (g + k));
            let a2 = g * a1;
            let a3 = g * a2;
            let s1 = self.states[stage * 2];
            let s2 = self.states[stage * 2 + 1];
            let v3 = y - s2;
            let v1 = a1 * s1 + a2 * v3;
            let v2 = s2 + a2 * s1 + a3 * v3;
            self.states[stage * 2] = 2.0 * v1 - s1;
            self.states[stage * 2 + 1] = 2.0 * v2 - s2;
            y -= 2.0 * k * v1;
        }
        y
    }
}

impl StateVariableFilter {
    fn reset(&mut self) {
        let mut comb = std::mem::take(&mut self.comb);
        comb.reset();
        *self = Self {
            comb,
            ..Self::default()
        };
    }

    #[cfg(test)]
    fn lowpass(&mut self, input: f64, cutoff: f64, resonance: f64, sample_rate: f64) -> f64 {
        let cutoff = cutoff.clamp(
            FILTER_CUTOFF_HZ.min,
            sample_rate * FILTER_RUNTIME_BOUNDS.max_sample_rate_ratio,
        );
        let g = (std::f64::consts::PI * cutoff / sample_rate).sin();
        let damping = svf_damping(resonance, g).max(SVF_MIN_DAMPING);
        self.lowpass_with_coefficients(input, g, damping)
    }

    #[cfg(test)]
    fn lowpass_with_coefficients(&mut self, input: f64, g: f64, damping: f64) -> f64 {
        self.process_with_coefficients(input, g, damping).0
    }

    #[inline]
    fn step_tpt_band(ic1: &mut f64, ic2: &mut f64, input: f64, band: fx::FormantBandCoeffs) -> f64 {
        let v3 = input - *ic2;
        let v1 = band.a1 * *ic1 + band.a2 * v3;
        let v2 = *ic2 + band.a2 * *ic1 + band.a3 * v3;
        *ic1 = 2.0 * v1 - *ic1;
        *ic2 = 2.0 * v2 - *ic2;
        band.norm * v1
    }

    #[inline]
    fn process_formant(&mut self, input: f64, bands: [fx::FormantBandCoeffs; 3]) -> f64 {
        let f1 = Self::step_tpt_band(
            &mut self.integrator_one,
            &mut self.integrator_two,
            input,
            bands[0],
        );
        let f2 = Self::step_tpt_band(&mut self.skirt_one, &mut self.skirt_two, input, bands[1]);
        let [t1, t2] = &mut self.formant3;
        let f3 = Self::step_tpt_band(t1, t2, input, bands[2]);
        fx::FORMANT_WEIGHTS[0] * f1 + fx::FORMANT_WEIGHTS[1] * f2 + fx::FORMANT_WEIGHTS[2] * f3
    }

    /// Same transfer function as `process_with_coefficients`, reusing the
    /// cached denominator reciprocal and only forming the requested output.
    #[allow(clippy::too_many_arguments)]
    fn process_mode_cached(
        &mut self,
        input: f64,
        g: f64,
        damping: f64,
        recip: f64,
        peak_band_gain: f64,
        peak_response: fx::FilterPeakResponse,
        variation: f64,
        mode: FilterMode,
    ) -> f64 {
        let high_raw = input - self.integrator_two;
        let band = (self.integrator_one + g * high_raw) * recip;
        let low = self.integrator_two + g * band;
        self.integrator_one = 2.0 * band - self.integrator_one;
        self.integrator_two = 2.0 * low - self.integrator_two;
        let hp = high_raw - damping * band - g * band;
        match mode {
            FilterMode::LowPass => low,
            FilterMode::BandPass => band,
            FilterMode::HighPass => hp,
            FilterMode::Notch => low + hp,
            FilterMode::Peak => match peak_response {
                fx::FilterPeakResponse::TptResonant => {
                    // TPT peaking transfer `1 + (1 - k) * H_bp(s)`: yields -6 dB at
                    // k = 2 (r = 0) and a smooth resonant boost as k decreases.
                    input + (1.0 - damping) * band
                }
                fx::FilterPeakResponse::Bell => input + peak_band_gain * damping * band,
            },
            FilterMode::MorphLpHp => fx::svf_morph_blend(
                low,
                band,
                hp,
                input,
                damping,
                variation,
                fx::SvfMorphKind::LpHp,
            ),
            FilterMode::MorphLpBpHp => fx::svf_morph_blend(
                low,
                band,
                hp,
                input,
                damping,
                variation,
                fx::SvfMorphKind::LpBpHp,
            ),
            FilterMode::MorphLpNotchHp => fx::svf_morph_blend(
                low,
                band,
                hp,
                input,
                damping,
                variation,
                fx::SvfMorphKind::LpNotchHp,
            ),
            FilterMode::MorphLpPeakHp => fx::svf_morph_blend(
                low,
                band,
                hp,
                input,
                damping,
                variation,
                fx::SvfMorphKind::LpPeakHp,
            ),
            FilterMode::MorphBpPeakNotch => fx::svf_morph_blend(
                low,
                band,
                hp,
                input,
                damping,
                variation,
                fx::SvfMorphKind::BpPeakNotch,
            ),
            FilterMode::Formant
            | FilterMode::HighPassPeak
            | FilterMode::DjMixer
            | FilterMode::BandReject => low,
        }
    }

    /// Nonlinear SVF with saturating bandpass feedback (`Scream`) or CMOS
    /// integrator soft clipping (`Wasp`). Both preserve unity small-signal gain.
    #[allow(clippy::too_many_arguments)]
    fn process_nonlinear_svf(
        &mut self,
        input: f64,
        g: f64,
        damping: f64,
        recip: f64,
        variation: f64,
        mode: FilterMode,
        is_scream: bool,
    ) -> f64 {
        let high_raw = input - self.integrator_two;
        let band = (self.integrator_one + g * high_raw) * recip;
        let low = self.integrator_two + g * band;
        if is_scream {
            // Soft-clipping the bandpass integrator bounds self-oscillation and
            // injects odd harmonics as `variation` increases feedback drive.
            let drive = 1.0 + 3.0 * variation.clamp(0.0, 1.0);
            let band_sat = fast_tanh(band * drive) / drive;
            self.integrator_one = 2.0 * band_sat - self.integrator_one;
            self.integrator_two = 2.0 * low - self.integrator_two;
        } else {
            // Keep both TPT integrators lossless so low-cutoff passbands hold
            // exact unity gain, and apply CMOS odd-order soft saturation only
            // on the bandpass damping feedback signal.
            let band_sat = fast_tanh(band * 1.5) * (1.0 / 1.5);
            self.integrator_one = 2.0 * band_sat - self.integrator_one;
            self.integrator_two = 2.0 * low - self.integrator_two;
        }
        let hp = high_raw - damping * band - g * band;
        match mode {
            FilterMode::BandPass => band,
            FilterMode::HighPass => hp,
            FilterMode::Notch => low + hp,
            _ => low,
        }
    }

    /// Dual-band HP12: 12 dB resonant HP at `cutoff` followed by a variation-swept
    /// secondary peaking biquad reusing the skirt integrator pair.
    #[allow(clippy::too_many_arguments)]
    fn process_high_pass_peak(
        &mut self,
        input: f64,
        g: f64,
        damping: f64,
        recip: f64,
        aux_g: f64,
        aux_damping: f64,
        aux_recip: f64,
        aux_gain: f64,
    ) -> f64 {
        let high_raw = input - self.integrator_two;
        let band = (self.integrator_one + g * high_raw) * recip;
        let low = self.integrator_two + g * band;
        self.integrator_one = 2.0 * band - self.integrator_one;
        self.integrator_two = 2.0 * low - self.integrator_two;
        let hp = high_raw - damping * band - g * band;

        let p_high = hp - self.skirt_two;
        let p_band = (self.skirt_one + aux_g * p_high) * aux_recip;
        let p_low = self.skirt_two + aux_g * p_band;
        self.skirt_one = 2.0 * p_band - self.skirt_one;
        self.skirt_two = 2.0 * p_low - self.skirt_two;
        hp + aux_gain * aux_damping * p_band
    }

    /// Bipolar DJ crossover filter: 12 dB LP below center, flat deadband at
    /// center, 12 dB HP above center.
    fn process_dj_mixer(
        &mut self,
        input: f64,
        g: f64,
        damping: f64,
        recip: f64,
        is_hp: bool,
        wet: f64,
    ) -> f64 {
        let high_raw = input - self.integrator_two;
        let band = (self.integrator_one + g * high_raw) * recip;
        let low = self.integrator_two + g * band;
        self.integrator_one = 2.0 * band - self.integrator_one;
        self.integrator_two = 2.0 * low - self.integrator_two;
        let filtered = if is_hp {
            high_raw - damping * band - g * band
        } else {
            low
        };
        input + wet * (filtered - input)
    }

    /// 4-pole spread band-reject: two cascaded 2-pole notches spaced symmetrically
    /// around `cutoff` by +/-1.5 * variation octaves, keeping unity passband.
    #[allow(clippy::too_many_arguments)]
    fn process_band_reject(
        &mut self,
        input: f64,
        g: f64,
        damping: f64,
        recip: f64,
        aux_g: f64,
        aux_damping: f64,
        aux_recip: f64,
    ) -> f64 {
        let high1 = input - self.integrator_two;
        let band1 = (self.integrator_one + g * high1) * recip;
        let low1 = self.integrator_two + g * band1;
        self.integrator_one = 2.0 * band1 - self.integrator_one;
        self.integrator_two = 2.0 * low1 - self.integrator_two;
        let stage1 = low1 + (high1 - damping * band1 - g * band1);

        let high2 = stage1 - self.skirt_two;
        let band2 = (self.skirt_one + aux_g * high2) * aux_recip;
        let low2 = self.skirt_two + aux_g * band2;
        self.skirt_one = 2.0 * band2 - self.skirt_one;
        self.skirt_two = 2.0 * low2 - self.skirt_two;
        low2 + (high2 - aux_damping * band2 - aux_g * band2)
    }

    /// Resonant core plus one fixed or dynamically damped stage. The extra
    /// stage is unity at DC so the passband and corner survive the cascade.
    // DSP hot path; a parameter struct would be rebuilt per call.
    #[allow(clippy::too_many_arguments)]
    fn process_cascade(
        &mut self,
        input: f64,
        g: f64,
        damping: f64,
        recip: f64,
        skirt_damping: f64,
        skirt_recip: f64,
        peak_band_gain: f64,
        peak_response: fx::FilterPeakResponse,
        variation: f64,
        mode: FilterMode,
        extra_poles: usize,
    ) -> f64 {
        if mode == FilterMode::Peak && extra_poles == 2 {
            if peak_response == fx::FilterPeakResponse::TptResonant {
                // Cascade two identical TPT peaking sections (`P24`), matching the
                // rack SVF second-pair damping law.
                let stage1 = self.process_mode_cached(
                    input,
                    g,
                    damping,
                    recip,
                    peak_band_gain,
                    fx::FilterPeakResponse::TptResonant,
                    variation,
                    FilterMode::Peak,
                );
                let high = stage1 - self.skirt_two;
                let band = (self.skirt_one + g * high) * skirt_recip;
                let low = self.skirt_two + g * band;
                self.skirt_one = 2.0 * band - self.skirt_one;
                self.skirt_two = 2.0 * low - self.skirt_two;
                return stage1 + (1.0 - skirt_damping) * band;
            }
            // Cascade only the band signal, preserving the unfiltered paths
            // above and below the peak.
            let band = self.process_mode_cached(
                input,
                g,
                damping,
                recip,
                0.0,
                fx::FilterPeakResponse::Bell,
                variation,
                FilterMode::BandPass,
            );
            let skirt = self.process_skirt(
                band,
                g,
                skirt_damping,
                skirt_recip,
                variation,
                FilterMode::BandPass,
            );
            return input + peak_band_gain * damping * BUTTERWORTH_DAMPING * skirt;
        }
        let core = self.process_mode_cached(
            input,
            g,
            damping,
            recip,
            peak_band_gain,
            peak_response,
            variation,
            mode,
        );
        if mode == FilterMode::Peak {
            return core;
        }
        if extra_poles == 1 {
            self.process_first_order(core, g, variation, mode)
        } else {
            self.process_skirt(core, g, skirt_damping, skirt_recip, variation, mode)
        }
    }

    /// Two-pole cascade section at the same cutoff (Butterworth by default, or
    /// resonance-coupled damping on wide-headroom SVF4 models).
    fn process_skirt(
        &mut self,
        input: f64,
        g: f64,
        skirt_damping: f64,
        recip: f64,
        variation: f64,
        mode: FilterMode,
    ) -> f64 {
        let high_raw = input - self.skirt_two;
        let band = (self.skirt_one + g * high_raw) * recip;
        let low = self.skirt_two + g * band;
        self.skirt_one = 2.0 * band - self.skirt_one;
        self.skirt_two = 2.0 * low - self.skirt_two;
        let hp = high_raw - skirt_damping * band - g * band;
        match mode {
            FilterMode::LowPass => low,
            FilterMode::BandPass => band,
            FilterMode::HighPass => hp,
            FilterMode::Notch => low + hp,
            FilterMode::Peak => input,
            FilterMode::MorphLpHp => fx::svf_morph_blend(
                low,
                band,
                hp,
                input,
                skirt_damping,
                variation,
                fx::SvfMorphKind::LpHp,
            ),
            FilterMode::MorphLpBpHp => fx::svf_morph_blend(
                low,
                band,
                hp,
                input,
                skirt_damping,
                variation,
                fx::SvfMorphKind::LpBpHp,
            ),
            FilterMode::MorphLpNotchHp => fx::svf_morph_blend(
                low,
                band,
                hp,
                input,
                skirt_damping,
                variation,
                fx::SvfMorphKind::LpNotchHp,
            ),
            FilterMode::MorphLpPeakHp => fx::svf_morph_blend(
                low,
                band,
                hp,
                input,
                skirt_damping,
                variation,
                fx::SvfMorphKind::LpPeakHp,
            ),
            FilterMode::MorphBpPeakNotch => fx::svf_morph_blend(
                low,
                band,
                hp,
                input,
                skirt_damping,
                variation,
                fx::SvfMorphKind::BpPeakNotch,
            ),
            FilterMode::Formant
            | FilterMode::HighPassPeak
            | FilterMode::DjMixer
            | FilterMode::BandReject => input,
        }
    }

    /// First-order tap of the same cutoff; the 6 dB modes have no
    /// resonance (measured flat at res 0.7 and 0.98).
    fn process_first_order(&mut self, input: f64, g: f64, variation: f64, mode: FilterMode) -> f64 {
        let v = (input - self.first_order) * g / (1.0 + g);
        let low = v + self.first_order;
        self.first_order = low + v;
        match mode {
            FilterMode::HighPass => input - low,
            FilterMode::MorphLpHp => {
                let blend = variation.clamp(0.0, 1.0);
                low + ((input - low) - low) * blend
            }
            FilterMode::Peak => input,
            _ => low,
        }
    }

    #[cfg(test)]
    fn process_with_coefficients(&mut self, input: f64, g: f64, damping: f64) -> (f64, f64, f64) {
        let high = input - self.integrator_two;
        let band = (self.integrator_one + g * high) / (1.0 + g * (g + damping));
        let low = self.integrator_two + g * band;
        self.integrator_one = 2.0 * band - self.integrator_one;
        self.integrator_two = 2.0 * low - self.integrator_two;
        (low, band, high - damping * band - g * band)
    }
}

/// Tagged filter coefficient payload so every voice stores only the active
/// topology's constants instead of the union of all filter families.
#[derive(Debug, Clone, Copy)]
enum FilterCoeffKind {
    Svf {
        g: f64,
        damping: f64,
        recip: f64,
        skirt_damping: f64,
        skirt_recip: f64,
        peak_band_gain: f64,
        variation: f64,
        peak_response: fx::FilterPeakResponse,
    },
    DualSvf {
        g: f64,
        damping: f64,
        recip: f64,
        aux_g: f64,
        aux_damping: f64,
        aux_recip: f64,
        aux_gain: f64,
    },
    Dj {
        g: f64,
        damping: f64,
        recip: f64,
        is_hp: bool,
        wet: f64,
    },
    Formant([fx::FormantBandCoeffs; 3]),
    Ladder {
        g: f64,
        k: f64,
    },
    Moog {
        g: f64,
        k: f64,
        feedback: f64,
    },
    Phase(PhaseCoefficients),
    Comb(comb::CombCoefficients),
}

impl Default for FilterCoeffKind {
    fn default() -> Self {
        Self::Svf {
            g: 0.0,
            damping: 1.0,
            recip: 1.0,
            skirt_damping: BUTTERWORTH_DAMPING,
            skirt_recip: 1.0,
            peak_band_gain: 0.0,
            variation: 0.0,
            peak_response: fx::FilterPeakResponse::Bell,
        }
    }
}

/// Coefficients shared by one voice's filter, refreshed at control rate.
#[derive(Debug, Clone, Copy)]
struct FilterCoefficients {
    model: FilterModel,
    kind: FilterCoeffKind,
    drive_input: f64,
    loop_output: f64,
    input_gain: f64,
}

impl Default for FilterCoefficients {
    fn default() -> Self {
        Self {
            model: FilterModel::Svf,
            kind: FilterCoeffKind::default(),
            drive_input: 1.0,
            loop_output: 1.0,
            input_gain: 1.0,
        }
    }
}

impl FilterCoefficients {
    #[cfg(test)]
    fn g(&self) -> f64 {
        match self.kind {
            FilterCoeffKind::Svf { g, .. }
            | FilterCoeffKind::DualSvf { g, .. }
            | FilterCoeffKind::Dj { g, .. } => g,
            _ => 0.0,
        }
    }

    #[cfg(test)]
    fn damping(&self) -> f64 {
        match self.kind {
            FilterCoeffKind::Svf { damping, .. }
            | FilterCoeffKind::DualSvf { damping, .. }
            | FilterCoeffKind::Dj { damping, .. } => damping,
            _ => 0.0,
        }
    }

    #[cfg(test)]
    fn moog_g(&self) -> f64 {
        match self.kind {
            FilterCoeffKind::Moog { g, .. } => g,
            _ => 0.0,
        }
    }

    #[cfg(test)]
    fn moog_k(&self) -> f64 {
        match self.kind {
            FilterCoeffKind::Moog { k, .. } => k,
            _ => 0.0,
        }
    }

    #[cfg(test)]
    fn moog_feedback(&self) -> f64 {
        match self.kind {
            FilterCoeffKind::Moog { feedback, .. } => feedback,
            _ => 0.0,
        }
    }

    #[cfg(test)]
    fn phase(&self) -> PhaseCoefficients {
        match self.kind {
            FilterCoeffKind::Phase(phase) => phase,
            _ => PhaseCoefficients::default(),
        }
    }

    fn new(model: FilterModel, cutoff: f64, resonance: f64, sample_rate: f64) -> Self {
        let angle = std::f64::consts::PI * cutoff / sample_rate;
        let mut coefficients = Self {
            model,
            ..Self::default()
        };
        if model == FilterModel::AllPass || model.phase_parameters().is_some() {
            let (pivot, fb_resonance) = if model == FilterModel::AllPass {
                (angle, 0.0)
            } else {
                (angle * 0.5, resonance.clamp(0.0, 0.95))
            };
            let g = pivot.tan();
            let reflection = (g - 1.0) / (g + 1.0);
            coefficients.kind = FilterCoeffKind::Phase(PhaseCoefficients {
                reflection,
                transmission: (1.0 - reflection * reflection).max(0.0).sqrt(),
                resonance: fb_resonance,
                allpass_g: g,
                allpass_damping: (2.0 - 1.9 * resonance.clamp(0.0, 1.0)).max(0.1),
                allpass_variation: 0.0,
            });
            coefficients.input_gain = (1.0 + fb_resonance).recip();
        } else if model.is_moog() {
            let tan_g = angle.tan();
            let moog_g = tan_g / (1.0 + tan_g);
            let moog_k = MOOG_STAGE_ZERO * moog_g;
            let moog_feedback = moog_feedback(resonance);
            coefficients.kind = FilterCoeffKind::Moog {
                g: moog_g,
                k: moog_k,
                feedback: moog_feedback,
            };
            coefficients.input_gain = 1.0 + moog_feedback;
        } else if model.has_resonance() {
            let g = angle.sin();
            let damping = svf_damping(resonance, g).max(SVF_MIN_DAMPING);
            coefficients.kind = FilterCoeffKind::Svf {
                g,
                damping,
                recip: 1.0 / (1.0 + g * (g + damping)),
                skirt_damping: BUTTERWORTH_DAMPING,
                skirt_recip: 1.0 / (1.0 + g * (g + BUTTERWORTH_DAMPING)),
                peak_band_gain: fx::peak_band_gain(resonance).min(1.0),
                variation: 0.0,
                peak_response: fx::FilterPeakResponse::Bell,
            };
            coefficients.input_gain = svf_input_gain(resonance);
        } else if model == FilterModel::Svf1 {
            coefficients.kind = FilterCoeffKind::Svf {
                g: angle.sin(),
                damping: 1.0,
                recip: 1.0,
                skirt_damping: BUTTERWORTH_DAMPING,
                skirt_recip: 1.0,
                peak_band_gain: 0.0,
                variation: 0.0,
                peak_response: fx::FilterPeakResponse::Bell,
            };
        } else {
            let tan_g = angle.tan();
            coefficients.kind = FilterCoeffKind::Ladder {
                g: tan_g / (1.0 + tan_g),
                k: resonance * model.ladder_max_feedback(),
            };
        }
        coefficients
    }

    fn for_voice(
        model: FilterModel,
        mode: FilterMode,
        cutoff: f64,
        resonance: f64,
        variation: f64,
        sample_rate: f64,
        wide_headroom: bool,
    ) -> Self {
        if let Some(comb) =
            comb::CombCoefficients::new(model, cutoff, resonance, variation, sample_rate)
        {
            return Self {
                model,
                kind: FilterCoeffKind::Comb(comb),
                ..Self::default()
            };
        }
        let mut coefficients = Self::new(model, cutoff, resonance, sample_rate);
        let variation = variation.clamp(0.0, 1.0);
        let resonance = resonance.clamp(0.0, 1.0);
        if model == FilterModel::AllPass
            && let FilterCoeffKind::Phase(phase) = &mut coefficients.kind
        {
            phase.allpass_variation = variation;
            return coefficients;
        }
        let svf_family = matches!(
            model,
            FilterModel::Svf | FilterModel::Svf1 | FilterModel::Svf3 | FilterModel::Svf4
        );
        if svf_family {
            let min_hz = FILTER_CUTOFF_HZ.min;
            let max_hz = FILTER_CUTOFF_HZ.max;
            let u = ((cutoff / min_hz).max(1.0).ln() / (max_hz / min_hz).ln()).clamp(0.0, 1.0);
            match mode {
                FilterMode::Formant => {
                    coefficients.kind = FilterCoeffKind::Formant(fx::formant_band_coeffs(
                        u,
                        variation,
                        resonance,
                        sample_rate,
                    ));
                    coefficients.input_gain = 1.0;
                    return coefficients;
                }
                FilterMode::HighPassPeak => {
                    let g = (std::f64::consts::PI * cutoff / sample_rate).tan();
                    let damping = (2.0 - 2.0 * resonance.sqrt().sqrt()).max(0.1);
                    let f_peak = (cutoff * 2f64.powf(8.0 * (variation - 0.5)))
                        .clamp(20.0, sample_rate * 0.45);
                    let gp = (std::f64::consts::PI * f_peak / sample_rate).tan();
                    let kp = (2.0 - 1.5 * resonance.sqrt()).max(0.25);
                    coefficients.kind = FilterCoeffKind::DualSvf {
                        g,
                        damping,
                        recip: 1.0 / (1.0 + g * (g + damping)),
                        aux_g: gp,
                        aux_damping: kp,
                        aux_recip: 1.0 / (1.0 + gp * (gp + kp)),
                        aux_gain: 1.1 * resonance,
                    };
                    coefficients.input_gain = 1.0;
                    return coefficients;
                }
                FilterMode::DjMixer => {
                    let (is_hp, f_eff, wet) = fx::dj_mixer_remap(u, min_hz, max_hz);
                    let f_eff = f_eff.clamp(20.0, sample_rate * 0.45);
                    let g = (std::f64::consts::PI * f_eff / sample_rate).tan();
                    let damping = (2.0 - 1.9 * resonance).max(0.15);
                    coefficients.kind = FilterCoeffKind::Dj {
                        g,
                        damping,
                        recip: 1.0 / (1.0 + g * (g + damping)),
                        is_hp,
                        wet,
                    };
                    coefficients.input_gain = 1.0;
                    return coefficients;
                }
                FilterMode::BandReject => {
                    let spread = 2f64.powf(1.5 * variation);
                    let f1 = (cutoff / spread).clamp(20.0, sample_rate * 0.45);
                    let f2 = (cutoff * spread).clamp(20.0, sample_rate * 0.45);
                    let damping = (2.0 - 1.8 * resonance).max(0.15);
                    let g1 = (std::f64::consts::PI * f1 / sample_rate).tan();
                    let g2 = (std::f64::consts::PI * f2 / sample_rate).tan();
                    coefficients.kind = FilterCoeffKind::DualSvf {
                        g: g1,
                        damping,
                        recip: 1.0 / (1.0 + g1 * (g1 + damping)),
                        aux_g: g2,
                        aux_damping: damping,
                        aux_recip: 1.0 / (1.0 + g2 * (g2 + damping)),
                        aux_gain: 0.0,
                    };
                    coefficients.input_gain = 1.0;
                    return coefficients;
                }
                FilterMode::MorphLpHp
                | FilterMode::MorphLpBpHp
                | FilterMode::MorphLpNotchHp
                | FilterMode::MorphLpPeakHp
                | FilterMode::MorphBpPeakNotch => {
                    let g = (std::f64::consts::PI * cutoff / sample_rate).tan();
                    let damping = (2.0 - 2.0 * resonance.sqrt().sqrt()).max(0.1);
                    let skirt_damping = 1.0 + (0.5 * damping).powi(2);
                    coefficients.kind = FilterCoeffKind::Svf {
                        g,
                        damping,
                        recip: 1.0 / (1.0 + g * (g + damping)),
                        skirt_damping,
                        skirt_recip: 1.0 / (1.0 + g * (g + skirt_damping)),
                        peak_band_gain: 0.0,
                        variation,
                        peak_response: fx::FilterPeakResponse::Bell,
                    };
                    if wide_headroom {
                        coefficients.drive_input = FILTER_HEADROOM.recip();
                        coefficients.input_gain = FILTER_HEADROOM;
                    } else {
                        coefficients.input_gain = 1.0;
                    }
                    return coefficients;
                }
                _ => {}
            }
        }
        if matches!(model, FilterModel::Scream | FilterModel::Wasp) {
            let g = (std::f64::consts::PI * cutoff / sample_rate).tan();
            let damping = (2.0 - 2.0 * resonance.sqrt().sqrt()).max(0.1);
            coefficients.kind = FilterCoeffKind::Svf {
                g,
                damping,
                recip: 1.0 / (1.0 + g * (g + damping)),
                skirt_damping: BUTTERWORTH_DAMPING,
                skirt_recip: 1.0,
                peak_band_gain: 0.0,
                variation,
                peak_response: fx::FilterPeakResponse::Bell,
            };
            if wide_headroom {
                coefficients.drive_input = FILTER_HEADROOM.recip();
                coefficients.loop_output = FILTER_HEADROOM;
            }
            coefficients.input_gain = 1.0;
            return coefficients;
        }
        if wide_headroom && (model.is_moog() || model.has_resonance() || model.is_ladder()) {
            match &mut coefficients.kind {
                FilterCoeffKind::Moog { g, k, feedback } => {
                    // Leave 10 dB before input saturation and restore it post-loop
                    // so drive knees stay aligned without boosting small signals.
                    coefficients.drive_input = FILTER_HEADROOM.recip();
                    *g /= 1.0 + MOOG_STAGE_ZERO;
                    *k = MOOG_STAGE_ZERO * *g;
                    // Closed-loop DC gain is 1/(1 + k_fb); scaling post-loop by
                    // (1 + v * k_fb) linearly restores passband loss at v = 1
                    // without shifting the internal loop saturator knee.
                    coefficients.loop_output = FILTER_HEADROOM * (1.0 + variation * *feedback);
                    coefficients.input_gain = 1.0;
                }
                FilterCoeffKind::Ladder { k, .. } => {
                    // Keep the ladder's native input saturation knee (`drive_input = 1`)
                    // and apply only linear passband compensation post-loop so subtle
                    // drive harmonics and heavy-drive output ceilings stay calibrated.
                    coefficients.loop_output = 1.0 + variation * *k;
                    coefficients.input_gain = 1.0;
                }
                FilterCoeffKind::Svf {
                    g,
                    damping,
                    recip,
                    skirt_damping,
                    skirt_recip,
                    peak_response,
                    variation: svf_var,
                    ..
                } => {
                    coefficients.drive_input = FILTER_HEADROOM.recip();
                    // Bilinear tangent prewarp and bounded-Q damping k = max(2 - 2*r^0.25, 0.1)
                    // align the voice SVF corner, resonant peak and 24 dB/oct skirt with the rack TPT SVF.
                    let tan_g = (std::f64::consts::PI * cutoff / sample_rate).tan();
                    let k = (2.0 - 2.0 * resonance.sqrt().sqrt()).max(0.1);
                    let sk = 1.0 + (0.5 * k).powi(2);
                    *g = tan_g;
                    *damping = k;
                    *recip = 1.0 / (1.0 + tan_g * (tan_g + k));
                    *skirt_damping = sk;
                    *skirt_recip = 1.0 / (1.0 + tan_g * (tan_g + sk));
                    *peak_response = if mode == FilterMode::Peak {
                        fx::FilterPeakResponse::TptResonant
                    } else {
                        fx::FilterPeakResponse::Bell
                    };
                    *svf_var = variation;
                    // Linear passband compensation interpolates from 1/(1 + 3.5*r)
                    // at variation = 0 to unity at variation = 1.
                    coefficients.input_gain =
                        FILTER_HEADROOM * resonant_passband_gain(resonance, variation);
                }
                _ => {}
            }
        }
        coefficients
    }
}

/// TPT ladder with 1, 3 or 4 stages. The linear feedback is solved zero-delay;
/// the input saturator keeps the loop bounded at maximum resonance.
#[derive(Debug, Clone, Copy, Default)]
struct LadderFilter {
    stage: [f64; 4],
}

impl LadderFilter {
    /// `poles` selects the slope: 1 = 6 dB/oct, 3 = 18 dB/oct, 4 = 24 dB/oct.
    #[inline]
    fn process(&mut self, input: f64, g: f64, feedback: f64, dirty: bool, poles: usize) -> f64 {
        let u = if poles == 4 {
            let g2 = g * g;
            let state_sum = (1.0 - g)
                * (g2 * g * self.stage[0] + g2 * self.stage[1] + g * self.stage[2] + self.stage[3]);
            (input - feedback * state_sum) / (1.0 + feedback * g2 * g2)
        } else {
            let mut weight = 1.0;
            let mut state_sum = 0.0;
            for stage in self.stage.iter().take(poles).rev() {
                state_sum += weight * stage;
                weight *= g;
            }
            let state_sum = state_sum * (1.0 - g);
            (input - feedback * state_sum) / (1.0 + feedback * weight)
        };
        // The dirty path saturates at unity small-signal gain: the drive is
        // the shape, not extra loop gain, so the feedback margin still holds.
        let mut y = if dirty {
            fast_tanh(u * 1.8) * (1.0 / 1.8)
        } else {
            u
        };
        for stage in self.stage.iter_mut().take(poles) {
            let x = if dirty {
                fast_tanh(y * 1.25) * (1.0 / 1.25)
            } else {
                y
            };
            let v = (x - *stage) * g;
            y = v + *stage;
            *stage = y + v;
        }
        y
    }
}

/// Four one-pole stages with a fixed zero at z = -0.29 and a one-sub-step
/// delayed feedback loop, run twice per sample and decimated 1/4, 1/2, 1/4.
#[derive(Debug, Clone, Copy, Default)]
struct MoogLadder {
    /// Stage output and stage input, from the previous sub-step.
    y: [f64; 4],
    x: [f64; 4],
    /// Tap of the previous output sample, for the decimator.
    last_tap: f64,
}

impl MoogLadder {
    /// One oversampled step; `feedback` is the resonance term at the loop
    /// input and `tap` selects the output stage (1..=4).
    #[inline]
    fn substep(&mut self, input: f64, g: f64, k: f64, feedback: f64, tap: usize) -> f64 {
        let decay = 1.0 - g - k;
        let mut stage_input = (input - feedback * self.y[3]).clamp(-5.0 / 3.0, 5.0 / 3.0);
        for stage in 0..4 {
            let output = g * stage_input + k * self.x[stage] + decay * self.y[stage];
            self.x[stage] = stage_input;
            self.y[stage] = output;
            stage_input = output;
        }
        self.y[tap - 1]
    }

    /// Two sub-steps per input sample with the halfband decimator.
    #[inline]
    fn process(&mut self, input: f64, g: f64, k: f64, feedback: f64, tap: usize) -> f64 {
        let half = self.substep(input, g, k, feedback, tap);
        let now = self.substep(input, g, k, feedback, tap);
        let output = 0.25 * self.last_tap + 0.5 * half + 0.25 * now;
        self.last_tap = now;
        output
    }
}

/// Odd rational tanh approximation, clamped outside +/-3 so the ladder loop
/// cannot grow without bound.
#[inline]
fn fast_tanh(value: f64) -> f64 {
    if value <= -3.0 {
        -1.0
    } else if value >= 3.0 {
        1.0
    } else {
        let square = value * value;
        value * (27.0 + square) / (27.0 + 9.0 * square)
    }
}

/// Ceiling on the resonant gain of the state-variable family (+6 dB). A
/// two-pole peak adds `1 / damping` at the corner, so flooring the damping at
/// `1 / MAX_RESONANT_GAIN` bounds the peak without touching the passband. This
/// is the resonance normalisation: the stage may consume the instrument's
/// headroom, never more. See `docs/synth-levels.md`.
const MAX_RESONANT_GAIN: f64 = 2.0;

/// Smallest applied damping, i.e. the linear peak ceiling.
const SVF_MIN_DAMPING: f64 = 1.0 / MAX_RESONANT_GAIN;

/// Corner of the fixed extra stage in the 18/24 dB cascades.
const BUTTERWORTH_DAMPING: f64 = std::f64::consts::SQRT_2;

/// Fixed per-stage zero of the Moog model.
const MOOG_STAGE_ZERO: f64 = 0.29;

/// State-variable damping (reciprocal Q): `min(2 - 2*res^0.25, 1/g - g)`,
/// clamped to [0, 2], where `g` is the sine prewarp of the corner.
#[inline]
fn svf_damping(resonance: f64, g: f64) -> f64 {
    let resonance = resonance.clamp(0.0, 1.0);
    (2.0 - 2.0 * resonance.powf(0.25))
        .min(1.0 / g - g)
        .clamp(0.0, 2.0)
}

/// A source error that prevents part of a patch from being prepared.
#[derive(Debug, PartialEq, Eq)]
pub enum SynthSourcePreparationError {
    Oscillator {
        /// Oscillator index in A/B/C order.
        slot: usize,
        cause: SynthSourceError,
    },
    Sampler(String),
    NoiseSample(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum SynthSourceError {
    Granular(granular::GranularSourceError),
    Spectral(spectral::SpectralSourceError),
}

impl std::fmt::Display for SynthSourcePreparationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (slot, cause) = match self {
            Self::Oscillator { slot, cause } => (oscillator_slot_label(*slot), cause),
            Self::Sampler(error) => return write!(f, "OpenSynth sample layer: {error}"),
            Self::NoiseSample(error) => return write!(f, "OpenSynth noise sample: {error}"),
        };
        let cause: &dyn std::fmt::Display = match cause {
            SynthSourceError::Granular(error) => error,
            SynthSourceError::Spectral(error) => error,
        };
        write!(f, "OpenSynth oscillator {slot}: {cause}")
    }
}

impl std::error::Error for SynthSourcePreparationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Oscillator {
                cause: SynthSourceError::Granular(error),
                ..
            } => Some(error),
            Self::Oscillator {
                cause: SynthSourceError::Spectral(error),
                ..
            } => Some(error),
            Self::Sampler(_) | Self::NoiseSample(_) => None,
        }
    }
}

#[derive(Clone)]
struct PreparedSources {
    granular: [Option<Arc<granular::SourceSample>>; 3],
    spectral: spectral::PreparedSpectral,
    sampler: Option<PreparedSampler>,
    noise_sample: Option<Arc<crate::sampler::DecodedSample>>,
}

impl PreparedSources {
    fn prepare(
        patch: &SynthPatch,
        pool: &mut SamplePool,
        on_error: impl Fn(SynthSourcePreparationError) -> Result<(), SynthSourcePreparationError>,
    ) -> Result<Self, SynthSourcePreparationError> {
        let spectral = spectral::PreparedSpectral::prepare(patch, &on_error)?;
        let mut granular = [None, None, None];
        for (slot, waveform) in patch.waveforms().into_iter().enumerate() {
            if waveform == Waveform::Granular {
                match Self::prepare_granular_slot(patch, slot, &granular) {
                    Ok(source) => granular[slot] = Some(source),
                    Err(error) => on_error(SynthSourcePreparationError::Oscillator {
                        slot,
                        cause: SynthSourceError::Granular(error),
                    })?,
                }
            }
        }
        let mut sampler = None;
        if let Some(patch) = &patch.sampler {
            let prepared = if let Some(missing) = patch.missing_samples.first() {
                Err(format!(
                    "line {}: sample '{}' was not found",
                    missing.line, missing.sample
                ))
            } else {
                PreparedSampler::from_patch_in(patch, pool)
            };
            match prepared {
                Ok(player) => sampler = Some(player),
                Err(error) => on_error(SynthSourcePreparationError::Sampler(error))?,
            }
        }
        let mut noise_sample = None;
        if let Some(settings) = &patch.noise_sample {
            match settings
                .validate()
                .map_err(str::to_owned)
                .and_then(|()| pool.kit_layer(&settings.sample, false))
            {
                Ok(sample) => noise_sample = Some(sample),
                Err(error) => on_error(SynthSourcePreparationError::NoiseSample(error))?,
            }
        }
        Ok(Self {
            granular,
            spectral,
            sampler,
            noise_sample,
        })
    }

    fn prepare_granular_slot(
        patch: &SynthPatch,
        slot: usize,
        prepared: &[Option<Arc<granular::SourceSample>>; 3],
    ) -> Result<Arc<granular::SourceSample>, granular::GranularSourceError> {
        let settings = patch.granular[slot]
            .as_ref()
            .ok_or(granular::GranularSourceError::MissingSource)?;
        settings.validate_source()?;
        for (source, other) in prepared[..slot].iter().zip(&patch.granular[..slot]) {
            if let (Some(source), Some(other)) = (source, other)
                && other.sample == settings.sample
                && other.channel_mode == settings.channel_mode
                && other.read_mode == settings.read_mode
            {
                return Ok(Arc::clone(source));
            }
        }
        granular::SourceSample::load_validated(settings).map(Arc::new)
    }
}

/// A parameter edit that needs resources beyond the prepared instrument.
#[derive(Debug)]
pub enum SynthParameterEditError {
    ChangesSourceEngine(usize),
    SourceUnavailable(usize),
    CombHistoryUnavailable(usize),
}

impl std::fmt::Display for SynthParameterEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::ChangesSourceEngine(slot) => write!(
                f,
                "OpenSynth oscillator {}: waveform automation cannot switch source engines. Prepare the requested waveform and source in the patch.",
                oscillator_slot_label(slot)
            ),
            Self::SourceUnavailable(slot) => write!(
                f,
                "OpenSynth oscillator {}: waveform automation requires a prepared source asset",
                oscillator_slot_label(slot)
            ),
            Self::CombHistoryUnavailable(slot) => write!(
                f,
                "OpenSynth filter {}: comb automation requires prepared delay history",
                slot + 1
            ),
        }
    }
}

impl std::error::Error for SynthParameterEditError {}

/// A patch with validated, shared assets for its selected sources.
#[derive(Clone)]
pub struct PreparedSynthPatch {
    patch: SynthPatch,
    sources: PreparedSources,
}

impl PreparedSynthPatch {
    /// Resolve the patch's source assets off the render path.
    pub fn try_new(patch: SynthPatch) -> Result<Self, SynthSourcePreparationError> {
        Self::try_new_in(patch, &mut SamplePool::default())
    }

    /// Prepare a patch using the decoded sample pool for this graph build.
    pub fn try_new_in(
        patch: SynthPatch,
        pool: &mut SamplePool,
    ) -> Result<Self, SynthSourcePreparationError> {
        let sources = PreparedSources::prepare(&patch, pool, Err)?;
        Ok(Self { patch, sources })
    }

    /// Authored patch for read-only inspection.
    pub fn patch(&self) -> &SynthPatch {
        &self.patch
    }

    /// Build a fresh instrument, sharing prepared assets without reading files.
    pub fn into_instrument(self, tempo: f64) -> OpenSynth {
        OpenSynth::with_prepared_sources(self.patch, tempo, fx::SynthFxChain::new(), self.sources)
    }
}

impl OpenSynth {
    /// Build an instrument at 120 BPM, logging and disabling failed sources.
    pub fn new(patch: SynthPatch) -> Self {
        Self::new_with_tempo(patch, 120.0)
    }

    /// Build an instrument, logging and disabling failed sources.
    pub fn new_with_tempo(patch: SynthPatch, tempo: f64) -> Self {
        Self::new_with_fx_chain(patch, tempo, fx::SynthFxChain::new())
    }

    /// Prepare an instrument for playback, reporting unusable sources.
    pub fn try_new_with_tempo(
        patch: SynthPatch,
        tempo: f64,
    ) -> Result<Self, SynthSourcePreparationError> {
        Ok(PreparedSynthPatch::try_new(patch)?.into_instrument(tempo))
    }

    /// Build with a caller-supplied FX chain so an offline preview can reuse
    /// the rack's buffers instead of allocating them per render.
    fn new_with_fx_chain(patch: SynthPatch, tempo: f64, fx_chain: fx::SynthFxChain) -> Self {
        let sources = PreparedSources::prepare(&patch, &mut SamplePool::default(), |error| {
            log::warn!("{error}. Source disabled.");
            Ok(())
        })
        .expect("permissive preparation logs rejected sources");
        Self::with_prepared_sources(patch, tempo, fx_chain, sources)
    }

    fn with_prepared_sources(
        patch: SynthPatch,
        tempo: f64,
        fx_chain: fx::SynthFxChain,
        mut sources: PreparedSources,
    ) -> Self {
        let mut patch = patch;
        // File and project loaders reject invalid layouts. The infallible
        // typed constructor keeps the instrument playable when called directly.
        if let Some(config) = patch.mpe
            && let Err(error) = config.validate()
        {
            log::warn!("OpenSynth MPE disabled: {error}");
            patch.mpe = None;
        }
        patch.normalize_shapes();
        // Prewarm immutable tables before audio processing so switching to the
        // wavetable oscillator through automation never initializes on the sample path.
        let _ = default_shapes_table();
        let _ = readout_tables();
        if let Some(table) = &patch.custom_wavetable {
            table.prepare_mips();
        }
        for table in [
            patch.oscillator_b_wavetable.as_ref(),
            patch.oscillator_c_wavetable.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            table.prepare_mips();
        }
        // The sub shares the readout kernel and builds its mip pyramids up front.
        sub_osc::prepare();
        let sampled_oscillators = patch
            .sampler
            .as_ref()
            .map_or([false; 3], crate::sampler::SamplerPatch::oscillator_slots);
        let sample_player = sources.sampler.take().map(PreparedSampler::into_sampler);
        let tempo = tempo.clamp(*PROJECT_TEMPO_BPM.start(), *PROJECT_TEMPO_BPM.end());
        let shared_curves = [
            patch.amp_curve,
            patch.filter_curve,
            patch.env3_curve,
            patch.env4_curve,
        ];
        let envelope_curves = std::array::from_fn(|index| {
            EnvelopeCurves::new(shared_curves[index], patch.envelope_stage_curves[index])
        });

        let initial_mod_wheel = patch.initial_mod_wheel.clamp(0.0, 1.0);
        let mut synth = Self {
            voice_send_bases: patch
                .voice_fx_routing
                .as_ref()
                .map_or_else(SendLevels::default, VoiceFxRouting::send_bases),
            comb_layout: CombLayout::new(&patch),
            arpeggiators: patch.arpeggiator.map(|settings| {
                std::array::from_fn(|_| {
                    arpeggiator::Arpeggiator::new(settings, tempo, 48000)
                        .expect("validated arpeggiator patch")
                })
            }),
            arp_sample_rate: 48000,
            voice_controls: VoiceControls::default(),
            default_wavetable_reads: [None, None, None],
            patch,
            voices: Vec::with_capacity(MAX_VOICES),
            spare_voices: Vec::with_capacity(MAX_VOICES),
            event_voices: Vec::with_capacity(MAX_VOICES),
            last_event_token: None,
            age: 0,
            pitch_bend: [0.0; 16],
            mpe_bend_range: DEFAULT_BEND_RANGE_SEMITONES,
            mpe_master: [None; 16],
            mpe_zone_notes: [[MPE_UNASSIGNED; 128]; 2],
            mpe_next: [0; 2],
            sustain: [false; 16],
            lfo_phase: 0.0,
            lfo_phase_accumulator: 0,
            extra_lfo_phases: [0.0; 9],
            extra_lfo_phase_accumulators: [0; 9],
            lfo_runtime: [LfoRuntime::default(); 10],
            lfo_lanes: ALL_LFO_LANES,
            step_phase: 0.0,
            step_phase_accumulator: 0,
            tempo,
            held_notes: Vec::with_capacity(16 * 128),
            channel_pressure: [0.0; 16],
            timbre: [0.5; 16],
            mod_wheel: [initial_mod_wheel; 16],
            lfo_hold_value: 0.0,
            lfo_random_state: 0xd1b5_4a32_d192_ed03,
            extra_lfo_hold_values: [0.0; 9],
            extra_lfo_random_states: std::array::from_fn(|index| {
                0xd1b5_4a32_d192_ed03_u64
                    .wrapping_add((index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15))
            }),
            active_mod_routes: [0; MAX_MOD_ROUTES],
            active_mod_route_count: 0,
            compiled_mod_routes: vec![
                CompiledModRoute {
                    source: 0,
                    auxiliary: None,
                    auxiliary_inverted: false,
                    input_curves: Default::default(),
                    bipolar: false,
                    destination: ModDestination::FilterCutoff,
                    amount: 0.0,
                    curve: 0.0,
                    curve_in: 0.0,
                    aux_curve: 0.0,
                    curve_out: 0.0,
                    slew_up_seconds: 0.0,
                    slew_down_seconds: 0.0,
                    slew_up: 1.0,
                    slew_down: 1.0,
                    pitch_step_semitones: 0.0,
                };
                MAX_MOD_ROUTES
            ]
            .into_boxed_slice(),
            compiled_mod_route_count: 0,
            route_groups: [RouteGroup::default(); MAX_MOD_ROUTES],
            route_group_count: 0,
            envelope_route_groups: [EnvelopeRouteGroup::default(); MAX_MOD_ROUTES],
            envelope_route_group_count: 0,
            envelope_modulation: EnvelopeModulation::default(),
            lfo_rate_modulation: LfoRateModulation::default(),
            lfo_control_modulation: LfoControlModulation::default(),
            lfo_point_modulation: LfoPointModulation::default(),
            macro_modulation: MacroModulation::default(),
            dynamic_voice_controls: false,
            warp_a_base: WarpParams::new(WarpMode::Off, 0.0, 0.0, WarpMode::Off, 0.0, 0.0),
            cross_oscillator_sources: 0,
            warp_b_base: WarpParams::new(WarpMode::Off, 0.0, 0.0, WarpMode::Off, 0.0, 0.0),
            warp_c_base: WarpParams::new(WarpMode::Off, 0.0, 0.0, WarpMode::Off, 0.0, 0.0),
            warp_a_modulated: false,
            warp_b_modulated: false,
            warp_c_modulated: false,
            compiled_fx_mod_routes: std::array::from_fn(|_| CompiledFxModRoute {
                source: 0,
                fx_index: 0,
                parameter: FxParam::Wet,
                amount: 0.0,
                bipolar: false,
                full_sweep_index: None,
                shaped_row: None,
            }),
            compiled_fx_mod_route_count: 0,
            fx_mod_source_mask: 0,
            fx_mod_countdown: 0,
            fx_route_slew: [0.0; MAX_FX_MOD_ROUTES],
            fx_route_slew_initialized: 0,
            active_source_mask: 0,
            envelope_source_mask: 0,
            audio_source_mask: 0,
            aux_envelopes: 0b111,
            envelope_curves,
            envelope_steps: EnvelopeSteps::default(),
            envelope_steps_sample_rate: 0,
            render_sample_rate: 0,
            inv_sample_rate: 0.0,
            noise_hp_coeff: 0.0,
            noise_tilt_coeff: 0.0,
            glide_coefficient: 0.0,
            rendered_frames: 0,
            modulator_increments: [0; 11],
            modulator_increments_sample_rate: 0,
            pitch_modulated: false,
            filter_modulated: false,
            prepare_disabled_filter2: true,
            fixed_oscillators: false,
            oscillator_b_tuning_modulated: false,
            oscillator_pitch_modulated: false,
            unison_detune_slots: 0,
            stereo_width_modulated: false,
            oscillator_a_ratio: 1.0,
            oscillator_b_ratio: 1.0,
            sub_ratio: 0.5,
            sub_free_phase: 0.0,
            last_sub_increment: 0.0,
            oscillator_c_ratio: 1.0,
            unison_pan_sides: [0.0; MAX_UNISON_VOICES],
            unison_pan_gains: [(1.0, 1.0); MAX_UNISON_VOICES],
            unison_ratios: [1.0; MAX_UNISON_VOICES],
            unison_voice_count: 1,
            unison_scale: 1.0,
            unison_weights: [1.0; MAX_UNISON_VOICES],
            unison_b_pan_gains: [(1.0, 1.0); MAX_UNISON_VOICES],
            unison_b_ratios: [1.0; MAX_UNISON_VOICES],
            unison_b_count: 1,
            unison_b_scale: 1.0,
            unison_b_weights: [1.0; MAX_UNISON_VOICES],
            unison_c_pan_gains: [(1.0, 1.0); MAX_UNISON_VOICES],
            unison_c_ratios: [1.0; MAX_UNISON_VOICES],
            unison_c_count: 1,
            unison_c_scale: 1.0,
            unison_c_weights: [1.0; MAX_UNISON_VOICES],
            fx_chain,
            sample_player,
            sampled_oscillators,
            sample_scratch: Vec::with_capacity(crate::sampler::MAX_VOICES),
            sources,
            preview_capture: None,
        };
        synth.refresh_active_mod_routes();
        synth.refresh_oscillator_a_ratio();
        synth.refresh_oscillator_b_ratio();
        synth.refresh_sub_ratio();
        synth.refresh_oscillator_c_ratio();
        synth.refresh_unison_cache();
        // Reserve the rack and its parameter buffers once, outside the audio
        // callback, so live `fx.*` edits cannot grow the patch allocation.
        synth.patch.fx.reserve(fx::MAX_SYNTH_FX);
        synth.fx_chain.set_tempo(synth.tempo);
        synth.fx_chain.sync_from_patch(&synth.patch.fx);
        synth
            .fx_chain
            .prepare_direct_output(
                synth
                    .patch
                    .voice_fx_routing
                    .as_ref()
                    .is_some_and(|routing| {
                        routing
                            .sources
                            .iter()
                            .chain(&routing.filters)
                            .any(|route| route.output == VoiceOutput::Direct)
                    }),
            );
        synth.refresh_fx_mod_routes();
        synth.refresh_mpe_config();
        for index in 0..10 {
            synth.reset_lfo_runtime(index);
        }
        // Source engines are large; build the idle set here so a note-on only
        // re-seeds an existing engine.
        synth.prepare_spare_voices();
        synth
    }

    /// Consume the synth and hand its FX rack back for reuse.
    fn into_fx_chain(self) -> fx::SynthFxChain {
        self.fx_chain
    }

    /// Change musical rate without resetting oscillator/modulator phase or voices.
    pub fn set_tempo(&mut self, tempo: f64, sample_rate: u32) -> Result<(), String> {
        if !valid_tempo(tempo) || sample_rate == 0 {
            return Err("invalid synth tempo/sample rate".into());
        }
        self.modulator_increments_sample_rate = 0;
        if let Some(arps) = &mut self.arpeggiators {
            for arp in arps {
                arp.set_clock(tempo, sample_rate);
            }
            self.arp_sample_rate = sample_rate;
        }
        self.tempo = tempo;
        self.fx_chain.set_tempo(tempo);
        Ok(())
    }

    /// Build the idle set for the current patch. Call outside the callback.
    fn prepare_spare_voices(&mut self) {
        while self.spare_voices.len() < MAX_VOICES {
            let mut voice = Voice::new(0, 0, 0, 0);
            voice.prepare_filter_history(self.comb_layout);
            voice.prepare_sources(&self.patch);
            self.spare_voices.push(voice);
        }
    }

    /// Return a voice that no longer sounds to the idle set, keeping its source
    /// engines for the next note-on.
    fn recycle_voice(&mut self, voice: Voice) {
        // A full set means the voice came from a fallback allocation; dropping
        // it keeps the idle set bounded.
        if self.spare_voices.len() < MAX_VOICES {
            self.spare_voices.push(voice);
        }
    }

    /// Take an idle voice and reset it for a new note. `self.age` must already
    /// hold the voice identity.
    fn take_voice(&mut self, channel: u8, note: u8, velocity: u8) -> Voice {
        let mut voice = match self.spare_voices.pop() {
            Some(voice) => voice,
            None => {
                // Unreachable while the idle set is filled at construction and
                // refilled on every voice removal; keep a working fallback.
                let mut voice = Voice::new(channel, note, velocity, self.age);
                voice.prepare_filter_history(self.comb_layout);
                voice.prepare_sources(&self.patch);
                voice
            }
        };
        voice.restart(channel, note, velocity, self.age);
        voice.reset_sources(&self.patch);
        voice
    }

    /// Drop the voices that fail `keep`, returning them to the idle set.
    fn retain_voices(&mut self, mut keep: impl FnMut(&Voice) -> bool) {
        let mut index = 0;
        while index < self.voices.len() {
            if keep(&self.voices[index]) {
                index += 1;
            } else {
                let voice = self.voices.remove(index);
                self.recycle_voice(voice);
            }
        }
    }

    pub fn note_on(&mut self, channel: u8, note: u8, velocity: u8) {
        if let Some(arps) = &mut self.arpeggiators {
            arps[channel.min(15) as usize].note_on(note, velocity);
            return;
        }
        if velocity == 0 {
            self.note_off(channel, note);
            return;
        }
        let channel = self.mpe_note_on_channel(channel, note);
        self.voice_note_on(channel, note, velocity);
    }

    /// Return the ordered MIDI note events after any inert frame-zero setup.
    ///
    /// The patch must independently satisfy [`SynthPatch::can_shift_fresh_notes`].
    pub fn shiftable_note_program(events: &[MidiEvent]) -> Option<&[MidiEvent]> {
        Self::shiftable_note_start(events.iter()).map(|start| &events[start..])
    }

    fn shiftable_note_start<'a>(events: impl Iterator<Item = &'a MidiEvent>) -> Option<usize> {
        let mut setup_count = 0;
        let mut previous_time = 0;
        for (index, event) in events.enumerate() {
            if index == setup_count
                && event.time_samples == 0
                && Self::is_inert_lane_setup(&event.event)
            {
                setup_count += 1;
                continue;
            }
            let valid_note = match event.event {
                MidiMessage::NoteOn {
                    channel,
                    note,
                    velocity,
                } => channel < 16 && note < 128 && velocity < 128,
                MidiMessage::NoteOff { channel, note } => channel < 16 && note < 128,
                _ => false,
            };
            if !valid_note || event.time_samples < previous_time {
                return None;
            }
            previous_time = event.time_samples;
        }
        Some(setup_count)
    }

    fn is_inert_lane_setup(event: &MidiMessage) -> bool {
        // The engine resolves the native patch and applies lane gain/pan
        // separately. These MIDI setup messages have no native voice effect.
        matches!(
            event,
            MidiMessage::ProgramChange { .. }
                | MidiMessage::ControlChange {
                    controller: 7 | 10,
                    ..
                }
        )
    }

    /// Shared native event dispatch for offline export and bounded GUI playback.
    pub fn send_midi(&mut self, event: &MidiMessage) -> Result<(), String> {
        if Self::is_inert_lane_setup(event) {
            return Ok(());
        }
        match event {
            MidiMessage::NativeVoice(event) => {
                self.send_native_voice(event)?;
            }
            MidiMessage::NoteOn {
                channel,
                note,
                velocity,
            } => self.note_on(*channel, *note, *velocity),
            MidiMessage::NoteOff { channel, note } => self.note_off(*channel, *note),
            MidiMessage::PitchBend { channel, value } => self.set_pitch_bend(*channel, *value),
            MidiMessage::ChannelPressure { channel, pressure } => {
                self.set_channel_pressure(*channel, *pressure)
            }
            MidiMessage::PolyPressure {
                channel,
                note,
                pressure,
            } => self.set_poly_pressure(*channel, *note, *pressure),
            MidiMessage::NoteExpression {
                channel,
                note,
                expression,
                value,
            } => self.set_note_expression(*channel, *note, expression, *value),
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => match controller {
                1 => self.set_mod_wheel(*channel, *value),
                64 => self.set_sustain(*channel, *value >= 64),
                74 => self.set_timbre(*channel, *value),
                120 => self.all_sound_off(*channel),
                121 => self.reset_controllers(*channel),
                123 => self.all_notes_off(*channel),
                _ => {}
            },
            MidiMessage::PluginParam { name, value } => self
                .set_normalized_param(name, *value)
                .map_err(|error| error.to_string())?,
            _ => {}
        }
        Ok(())
    }

    pub fn send_native_voice(&mut self, event: &NativeVoiceEvent) -> Result<bool, String> {
        self.event_voices
            .retain(|(_, id)| self.voices.iter().any(|v| v.age == *id));
        match *event {
            NativeVoiceEvent::On {
                token,
                channel,
                note,
                velocity,
            } => {
                if self
                    .last_event_token
                    .is_some_and(|previous| token <= previous)
                {
                    return Err("native voice tokens must increase without reuse".into());
                }
                let id = self.note_on_identified(channel, note, velocity)?;
                self.event_voices
                    .retain(|(_, old)| self.voices.iter().any(|v| v.age == *old));
                self.event_voices.push((token, id));
                self.last_event_token = Some(token);
                Ok(true)
            }
            NativeVoiceEvent::Off { token } => Ok(self
                .event_voices
                .iter()
                .find(|(t, _)| *t == token)
                .map(|(_, id)| *id)
                .is_some_and(|id| self.note_off_identified(id))),
            NativeVoiceEvent::Pitch { token, semitones } => {
                if !semitones.is_finite()
                    || semitones.abs() > crate::note_pitch_curve::MAX_SEMITONES
                {
                    return Err("native voice pitch outside range".into());
                }
                match self
                    .event_voices
                    .iter()
                    .find(|(t, _)| *t == token)
                    .map(|(_, id)| *id)
                {
                    Some(id) => self.set_identified_pitch(id, semitones),
                    None => Ok(false),
                }
            }
        }
    }

    fn voice_note_on(&mut self, channel: u8, note: u8, velocity: u8) {
        self.voice_note_on_inner(channel, note, velocity, false);
    }

    /// Allocate an identity for polyphonic native expression, including tails.
    /// Identity is per synth instance; stolen/finished voices are never retargeted.
    pub fn note_on_identified(
        &mut self,
        channel: u8,
        note: u8,
        velocity: u8,
    ) -> Result<u64, String> {
        if self.arpeggiators.is_some() || self.patch.monophonic {
            return Err("identified notes require polyphonic non-arpeggiated source".into());
        }
        if channel > 15 || note > 127 || velocity == 0 || velocity > 127 || self.age == u64::MAX {
            return Err("invalid identified note or exhausted voice identity".into());
        }
        self.voice_note_on_inner(channel, note, velocity, true);
        Ok(self.age)
    }

    pub fn note_off_identified(&mut self, id: u64) -> bool {
        let damping = self.patch.amp_damping;
        let (now_frame, sample_rate) = (self.rendered_frames, self.envelope_steps_sample_rate);
        let Some(voice) = self.voices.iter_mut().find(|v| v.age == id) else {
            return false;
        };
        if !voice.key_down {
            return true;
        }
        let (channel, note) = (voice.channel, voice.note);
        voice.key_down = false;
        if !self.sustain[channel as usize] {
            voice.release_with(damping, now_frame, sample_rate as f64);
        }
        if let Some(player) = &mut self.sample_player {
            player.note_off_owned(channel, note, id);
        }
        if !self
            .voices
            .iter()
            .any(|v| v.channel == channel && v.note == note && v.key_down)
        {
            self.held_notes
                .retain(|held| held.channel != channel || held.note != note);
        }
        true
    }

    /// Curve changes apply to the identified voice even during release.
    pub fn set_identified_pitch(&mut self, id: u64, semitones: f64) -> Result<bool, String> {
        if !semitones.is_finite() || semitones.abs() > crate::note_pitch_curve::MAX_SEMITONES {
            return Err("identified pitch outside native range".into());
        }
        let Some(voice) = self.voices.iter_mut().find(|v| v.age == id) else {
            return Ok(false);
        };
        voice.note_expression.tuning = semitones;
        voice.frequency_valid = false;
        Ok(true)
    }

    fn voice_note_on_inner(
        &mut self,
        channel: u8,
        note: u8,
        velocity: u8,
        preserve_same_pitch: bool,
    ) {
        if velocity == 0 {
            self.note_off(channel, note);
            return;
        }
        let start_phase = self.patch.oscillator_start_phase;
        let random_phase = self.patch.oscillator_random_phase.clamp(0.0, 1.0);
        let a_count = self.unison_voice_count.max(1);
        let b_count = self.unison_b_count.max(1);
        let c_count = self.unison_c_count.max(1);
        let sub_phase = if self.patch.sub_contiguous_phase {
            self.sub_free_phase
        } else {
            self.patch.sub_initial_phase.fract()
        };
        let c_phase_offset = sub_c_phase_offset(&self.patch);
        // A layer at zero detune has no drift to separate its voices, so it
        // stays phase-coherent; only a detuned layer gets independent starts.
        let independent = [
            self.patch.detune_cents != 0.0,
            self.patch.oscillator_b_detune_cents != 0.0,
            self.patch.oscillator_c_detune_cents != 0.0,
        ];
        // The voice created below reuses this id, so the sampler can attach its
        // regions to the same filter and amp envelope.
        let owner = self.age.wrapping_add(1);
        if let Some(player) = &mut self.sample_player {
            player.note_on_owned(channel, note, velocity, owner);
        }
        if self.patch.lfo_retrigger {
            self.lfo_phase_accumulator = phase_accumulator(self.lfo_start_phase(0) / 360.0);
            self.lfo_phase = phase_from_accumulator(self.lfo_phase_accumulator);
            self.reset_lfo_runtime(0);
        }
        for index in 0..9 {
            let retrigger = self.patch.extra_lfos[index].retrigger;
            if retrigger {
                self.extra_lfo_phase_accumulators[index] =
                    phase_accumulator(self.lfo_start_phase(index + 1) / 360.0);
                self.extra_lfo_phases[index] =
                    phase_from_accumulator(self.extra_lfo_phase_accumulators[index]);
                self.reset_lfo_runtime(index + 1);
            }
        }
        let held = HeldNote {
            channel,
            note,
            velocity,
            start_frame: self.rendered_frames,
            ordinal: owner,
            expression: NoteExpression::default(),
        };
        self.held_notes
            .retain(|held| held.channel != channel || held.note != note);
        self.held_notes.push(held);
        let expression = self.channel_expression(channel);
        if self.patch.monophonic {
            self.age = self.age.wrapping_add(1);
            if let Some(voice) = self.voices.first_mut() {
                let previous_pitch = voice.pitch_note;
                if self.patch.legato && voice.amplitude_stage != EnvStage::Release {
                    voice.age = self.age;
                } else {
                    voice.restart(channel, note, velocity, self.age);
                    lay_out_voice_phases(
                        voice,
                        start_phase,
                        random_phase,
                        sub_phase,
                        c_phase_offset,
                        independent,
                        a_count,
                        b_count,
                        c_count,
                    );
                    voice.reset_sources(&self.patch);
                }
                voice.select_held_note(held, expression, self.patch.amp_damping);
                voice.start_noise_sample(
                    self.patch.noise_sample.as_ref(),
                    self.sources.noise_sample.as_deref(),
                );
                voice.pitch_note = if self.patch.glide_time > 0.0 {
                    previous_pitch
                } else {
                    note as f64
                };
            } else {
                let mut voice = self.take_voice(channel, note, velocity);
                lay_out_voice_phases(
                    &mut voice,
                    start_phase,
                    random_phase,
                    sub_phase,
                    c_phase_offset,
                    independent,
                    a_count,
                    b_count,
                    c_count,
                );
                voice.select_held_note(held, expression, self.patch.amp_damping);
                voice.start_noise_sample(
                    self.patch.noise_sample.as_ref(),
                    self.sources.noise_sample.as_deref(),
                );
                self.voices.push(voice);
            }
            while self.voices.len() > 1 {
                let voice = self.voices.pop().expect("voice present");
                self.recycle_voice(voice);
            }
            return;
        }
        self.retain_voices(|voice| {
            preserve_same_pitch || voice.channel != channel || voice.note != note
        });
        let voice_limit = self.patch.polyphony.clamp(1, MAX_VOICES);
        if self.voices.len() >= voice_limit {
            let index = self
                .voices
                .iter()
                .enumerate()
                .min_by_key(|(_, voice)| (voice.amplitude_stage != EnvStage::Release, voice.age))
                .map(|(index, _)| index)
                .unwrap_or(0);
            let voice = self.voices.remove(index);
            self.recycle_voice(voice);
        }
        self.age = self.age.wrapping_add(1);
        let mut voice = self.take_voice(channel, note, velocity);
        lay_out_voice_phases(
            &mut voice,
            start_phase,
            random_phase,
            sub_phase,
            c_phase_offset,
            independent,
            a_count,
            b_count,
            c_count,
        );
        voice.select_held_note(held, expression, self.patch.amp_damping);
        voice.start_noise_sample(
            self.patch.noise_sample.as_ref(),
            self.sources.noise_sample.as_deref(),
        );
        self.voices.push(voice);
    }

    pub fn note_off(&mut self, channel: u8, note: u8) {
        if let Some(arps) = &mut self.arpeggiators {
            arps[channel.min(15) as usize].note_off(note);
            return;
        }
        if let Some((zone, range)) = self.mpe_zone_for_master(channel) {
            let member = self.mpe_zone_notes[zone][(note & 0x7f) as usize];
            if member != MPE_UNASSIGNED {
                self.mpe_zone_notes[zone][(note & 0x7f) as usize] = MPE_UNASSIGNED;
                self.voice_note_off(member, note);
            } else {
                let (low, high) = range.bounds();
                for member in low..=high {
                    self.voice_note_off(member, note);
                }
            }
            return;
        }
        for zone in 0..2 {
            if self.mpe_zone_notes[zone][(note & 0x7f) as usize] == channel {
                self.mpe_zone_notes[zone][(note & 0x7f) as usize] = MPE_UNASSIGNED;
            }
        }
        self.voice_note_off(channel, note);
    }

    fn mpe_config(&self) -> Option<MpeConfig> {
        self.patch.mpe.filter(MpeConfig::enabled)
    }

    /// A note-on on a zone master channel allocates a member channel.
    fn mpe_zone_for_master(&self, channel: u8) -> Option<(usize, MpeMemberRange)> {
        let config = self.mpe_config()?;
        match channel.min(15) {
            0 => config.lower.map(|range| (MPE_LOWER_ZONE, range)),
            15 => config.upper.map(|range| (MPE_UPPER_ZONE, range)),
            _ => None,
        }
    }

    /// Wire channels receiving this MPE master's sustain and channel resets.
    pub fn mpe_member_channels(&self, master: u8) -> Option<std::ops::RangeInclusive<u8>> {
        let (_, range) = self.mpe_zone_for_master(master)?;
        let (first, last) = range.bounds();
        Some(first..=last)
    }

    fn controller_channels(&self, channel: u8) -> std::ops::RangeInclusive<u8> {
        let channel = channel.min(15);
        // Resolve the incoming channel once. A physical member never routes
        // the controller again, even if it falls on a master channel number.
        self.mpe_member_channels(channel)
            .unwrap_or(channel..=channel)
    }

    fn mpe_allocate_member(&mut self, zone: usize, range: MpeMemberRange) -> u8 {
        let (low, high) = range.bounds();
        let span = high - low + 1;
        let start = self.mpe_next[zone] % span;
        for offset in 0..span {
            let member = low + (start + offset) % span;
            if !self
                .voices
                .iter()
                .any(|voice| voice.channel == member && voice.key_down)
            {
                self.mpe_next[zone] = (start + offset + 1) % span;
                return member;
            }
        }
        let member = low + start;
        self.mpe_next[zone] = (start + 1) % span;
        member
    }

    fn mpe_note_on_channel(&mut self, channel: u8, note: u8) -> u8 {
        let Some((zone, range)) = self.mpe_zone_for_master(channel) else {
            return channel.min(15);
        };
        let note_index = (note & 0x7f) as usize;
        if self.mpe_zone_notes[zone][note_index] != MPE_UNASSIGNED {
            return self.mpe_zone_notes[zone][note_index];
        }
        let member = self.mpe_allocate_member(zone, range);
        self.mpe_zone_notes[zone][note_index] = member;
        member
    }

    /// Apply live zone configuration without rebuilding the instrument.
    /// Keep existing note assignments until the instrument is idle.
    pub fn set_mpe_config(&mut self, config: Option<MpeConfig>) -> Result<(), MpeConfigError> {
        if let Some(config) = config {
            config.validate()?;
        }
        if MpeConfig::layout(config) != MpeConfig::layout(self.patch.mpe) {
            if !self.is_idle() {
                return Err(MpeConfigError::ActiveVoices);
            }
            self.mpe_zone_notes.fill([MPE_UNASSIGNED; 128]);
            self.mpe_next.fill(0);
        }
        self.patch.mpe = config;
        let previous_bend_range = self.mpe_bend_range;
        self.refresh_mpe_config();
        if self.mpe_bend_range != previous_bend_range {
            self.invalidate_voice_frequencies();
        }
        Ok(())
    }

    fn refresh_mpe_config(&mut self) {
        self.mpe_bend_range = self
            .patch
            .mpe
            .map_or(DEFAULT_BEND_RANGE_SEMITONES, |config| {
                config.bend_range_semitones()
            });
        self.mpe_master.fill(None);
        for master in [0, 15] {
            if let Some(members) = self.mpe_member_channels(master) {
                for member in members {
                    self.mpe_master[usize::from(member)] = Some(master);
                }
            }
        }
    }

    fn voice_note_off(&mut self, channel: u8, note: u8) {
        if let Some(player) = &mut self.sample_player {
            player.note_off(channel, note);
        }
        self.held_notes
            .retain(|held| held.channel != channel || held.note != note);
        let damping = self.patch.amp_damping;
        let (now_frame, sample_rate) = (self.rendered_frames, self.envelope_steps_sample_rate);
        if self.patch.monophonic {
            let replacement = self
                .held_notes
                .last()
                .map(|held| (*held, self.channel_expression(held.channel)));
            if let Some(voice) = self.voices.first_mut()
                && voice.channel == channel
                && voice.note == note
            {
                if let Some((held, expression)) = replacement {
                    voice.select_held_note(held, expression, damping);
                } else {
                    voice.key_down = false;
                    if !self.sustain[channel.min(15) as usize] {
                        voice.release_with(damping, now_frame, sample_rate as f64);
                    }
                }
            }
            return;
        }
        let sustain = self.sustain[channel.min(15) as usize];
        for voice in self
            .voices
            .iter_mut()
            .filter(|voice| voice.channel == channel && voice.note == note)
        {
            voice.key_down = false;
            if !sustain {
                voice.release_with(damping, now_frame, sample_rate as f64);
            }
        }
    }

    fn channel_expression(&self, channel: u8) -> ChannelExpression {
        let index = usize::from(channel.min(15));
        ChannelExpression {
            pitch_bend: self.pitch_bend[index],
            pressure: self.channel_pressure[index],
            timbre: self.timbre[index],
        }
    }

    pub fn set_pitch_bend(&mut self, channel: u8, value: i16) {
        if let Some(player) = &mut self.sample_player {
            player.set_pitch_bend(channel, value);
        }
        let channel = channel.min(15);
        let normalized = (value as f64 / 8192.0).clamp(-1.0, 1.0);
        self.pitch_bend[channel as usize] = normalized;
        for voice in &mut self.voices {
            if voice.channel == channel {
                voice.pitch_bend = normalized;
                voice.frequency_valid = false;
            } else if self.mpe_master[usize::from(voice.channel.min(15))] == Some(channel) {
                voice.frequency_valid = false;
            }
        }
    }

    pub fn set_timbre(&mut self, channel: u8, value: u8) {
        let channel = channel.min(15);
        let timbre = oc_device_schema::midi::centered_control_fraction(value);
        self.timbre[channel as usize] = timbre;
        for held in self
            .held_notes
            .iter_mut()
            .filter(|held| held.channel == channel)
        {
            held.expression.timbre = None;
        }
        for voice in self
            .voices
            .iter_mut()
            .filter(|voice| voice.channel == channel)
        {
            voice.timbre = timbre;
            voice.note_expression.timbre = None;
        }
    }

    pub fn set_sustain(&mut self, channel: u8, enabled: bool) {
        for channel in self.controller_channels(channel) {
            self.set_channel_sustain(channel, enabled);
        }
    }

    fn set_channel_sustain(&mut self, channel: u8, enabled: bool) {
        let channel_index = usize::from(channel);
        if let Some(arps) = &mut self.arpeggiators {
            arps[channel_index].set_sustain(enabled);
            return;
        }
        if let Some(player) = &mut self.sample_player {
            player.set_sustain(channel, enabled);
        }
        let was_enabled = self.sustain[channel_index];
        self.sustain[channel_index] = enabled;
        if was_enabled && !enabled {
            let damping = self.patch.amp_damping;
            let (now_frame, sample_rate) =
                (self.rendered_frames, self.envelope_steps_sample_rate as f64);
            for voice in self
                .voices
                .iter_mut()
                .filter(|voice| voice.channel == channel && !voice.key_down)
            {
                voice.release_with(damping, now_frame, sample_rate);
            }
        }
    }

    /// Return to the state a freshly constructed instrument has, keeping the
    /// patch and its prepared tables.
    ///
    /// A seek that rewinds past audio this instrument already rendered rebuilds
    /// its state instead of the lane, so no wavetable or sample is read again.
    pub fn reset(&mut self) {
        // Both vectors reserve MAX_VOICES during preparation. Move ownership
        // back to the idle pool instead of destroying source engines.
        while let Some(voice) = self.voices.pop() {
            self.spare_voices.push(voice);
        }
        self.event_voices.clear();
        self.last_event_token = None;
        self.age = 0;
        self.held_notes.clear();
        self.pitch_bend.fill(0.0);
        self.mpe_zone_notes.fill([MPE_UNASSIGNED; 128]);
        self.mpe_next.fill(0);
        self.refresh_mpe_config();
        self.sustain.fill(false);
        self.channel_pressure.fill(0.0);
        self.timbre.fill(0.5);
        self.mod_wheel
            .fill(self.patch.initial_mod_wheel.clamp(0.0, 1.0));
        self.lfo_phase = 0.0;
        self.lfo_phase_accumulator = 0;
        self.extra_lfo_phases.fill(0.0);
        self.extra_lfo_phase_accumulators.fill(0);
        self.step_phase = 0.0;
        self.step_phase_accumulator = 0;
        self.lfo_hold_value = 0.0;
        self.lfo_random_state = 0xd1b5_4a32_d192_ed03;
        self.extra_lfo_hold_values.fill(0.0);
        self.extra_lfo_random_states = std::array::from_fn(|index| {
            0xd1b5_4a32_d192_ed03_u64
                .wrapping_add((index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15))
        });
        self.lfo_runtime.fill(LfoRuntime::default());
        self.lfo_rate_modulation.reset();
        self.lfo_control_modulation.reset();
        self.lfo_point_modulation.reset();
        self.macro_modulation.reset(&self.patch);
        for index in 0..10 {
            self.reset_lfo_runtime(index);
        }
        self.fx_mod_countdown = 0;
        self.fx_route_slew.fill(0.0);
        self.fx_route_slew_initialized = 0;
        self.fx_chain.reset();
        self.rendered_frames = 0;
        self.sub_free_phase = 0.0;
        self.last_sub_increment = 0.0;
        // Derived caches contain no history, but invalidate the rate tags so
        // the next render refreshes exactly as on a fresh instance.
        self.envelope_steps = EnvelopeSteps::default();
        self.envelope_steps_sample_rate = 0;
        self.render_sample_rate = 0;
        self.inv_sample_rate = 0.0;
        self.noise_hp_coeff = 0.0;
        self.noise_tilt_coeff = 0.0;
        self.glide_coefficient = 0.0;
        self.modulator_increments_sample_rate = 0;
        self.modulator_increments.fill(0);
        if let Some(player) = &mut self.sample_player {
            player.reset();
        }
        self.sample_scratch.clear();
        if let Some(arps) = &mut self.arpeggiators {
            for arp in arps {
                arp.reset();
                arp.set_clock(self.tempo, 48000);
            }
        }
        self.arp_sample_rate = 48000;
        if let Some(capture) = &mut self.preview_capture {
            for trace in &mut capture.traces {
                trace.clear();
            }
            capture.more_voices = false;
            capture.resets = 0;
        }
    }

    pub fn all_notes_off(&mut self, channel: u8) {
        for channel in self.controller_channels(channel) {
            self.all_channel_notes_off(channel);
        }
    }

    fn all_channel_notes_off(&mut self, channel: u8) {
        if let Some(arps) = &mut self.arpeggiators {
            arps[channel as usize].reset();
        }
        if let Some(player) = &mut self.sample_player {
            player.all_notes_off(channel);
        }
        self.held_notes.retain(|held| held.channel != channel);
        let sustain = self.sustain[channel as usize];
        let damping = self.patch.amp_damping;
        let (now_frame, sample_rate) =
            (self.rendered_frames, self.envelope_steps_sample_rate as f64);
        for voice in self
            .voices
            .iter_mut()
            .filter(|voice| voice.channel == channel)
        {
            voice.key_down = false;
            if !sustain {
                voice.release_with(damping, now_frame, sample_rate);
            }
        }
    }

    pub fn all_sound_off(&mut self, channel: u8) {
        for channel in self.controller_channels(channel) {
            self.all_channel_sound_off(channel);
        }
    }

    fn all_channel_sound_off(&mut self, channel: u8) {
        if let Some(arps) = &mut self.arpeggiators {
            arps[channel as usize].reset();
        }
        if let Some(player) = &mut self.sample_player {
            player.all_sound_off(channel);
        }
        self.held_notes.retain(|held| held.channel != channel);
        self.retain_voices(|voice| voice.channel != channel);
        self.sustain[channel as usize] = false;
        for zone in 0..2 {
            for note in 0..128 {
                if self.mpe_zone_notes[zone][note] == channel {
                    self.mpe_zone_notes[zone][note] = MPE_UNASSIGNED;
                }
            }
        }
    }

    /// Latency the FX rack adds to the voice sum, in samples. The engine does
    /// not delay-compensate synth sources, so a convolution insert shifts the
    /// instrument by this amount.
    pub fn fx_latency_samples(&self) -> usize {
        self.fx_chain.latency_samples()
    }

    pub fn reset_controllers(&mut self, channel: u8) {
        let channel = channel.min(15);
        if self.mpe_member_channels(channel).is_some() {
            // A master bend belongs to the zone and resets with its members.
            self.set_pitch_bend(channel, 0);
        }
        for channel in self.controller_channels(channel) {
            self.reset_channel_controllers(channel);
        }
    }

    fn reset_channel_controllers(&mut self, channel: u8) {
        self.pitch_bend[channel as usize] = 0.0;
        self.channel_pressure[channel as usize] = 0.0;
        self.timbre[channel as usize] = 0.5;
        self.set_mod_wheel(channel, 0);
        self.set_channel_sustain(channel, false);
        for held in self
            .held_notes
            .iter_mut()
            .filter(|held| held.channel == channel)
        {
            held.expression = NoteExpression::default();
        }
        for voice in self
            .voices
            .iter_mut()
            .filter(|voice| voice.channel == channel)
        {
            voice.note_expression = NoteExpression::default();
            voice.channel_pressure = 0.0;
            voice.pitch_bend = 0.0;
            voice.timbre = 0.5;
            voice.frequency_valid = false;
            voice.filter_coefficients_valid = false;
        }
    }

    pub fn set_channel_pressure(&mut self, channel: u8, pressure: u8) {
        let channel = channel.min(15);
        let pressure = pressure.min(127) as f64 / 127.0;
        self.channel_pressure[channel as usize] = pressure;
        for voice in self
            .voices
            .iter_mut()
            .filter(|voice| voice.channel == channel)
        {
            voice.channel_pressure = pressure;
        }
        self.invalidate_channel_filter_coefficients(channel);
    }

    pub fn set_mod_wheel(&mut self, channel: u8, value: u8) {
        self.mod_wheel[channel.min(15) as usize] = value as f64 / 127.0;
        if self.lfo_rate_modulation.cached_mod_wheel() || self.macro_modulation.cached_mod_wheel() {
            self.modulator_increments_sample_rate = 0;
        }
    }

    pub fn set_poly_pressure(&mut self, channel: u8, note: u8, pressure: u8) {
        self.update_note_expression(channel, note, false, |expression| {
            expression.pressure = f64::from(pressure) / 127.0;
        });
    }

    pub fn set_note_expression(&mut self, channel: u8, note: u8, expression: &str, value: f64) {
        self.update_note_expression(channel, note, expression == "pitch_curve", |state| {
            match expression {
                "pitch_curve"
                    // The parser validates authored pitch curves; direct events
                    // must satisfy the same domain.
                    if value.is_finite() && value.abs() <= crate::note_pitch_curve::MAX_SEMITONES =>
                {
                    state.tuning = value;
                }
                "tuning" | "pitch" => state.tuning = value.clamp(-4.0, 4.0),
                "brightness" | "timbre" => {
                    let value = Some(value.clamp(0.0, 1.0));
                    state.brightness = value;
                    state.timbre = value;
                }
                "pressure" | "expression" => state.pressure = value.clamp(0.0, 1.0),
                _ => {}
            }
        });
    }

    fn update_note_expression(
        &mut self,
        channel: u8,
        note: u8,
        held_only: bool,
        apply: impl Fn(&mut NoteExpression),
    ) {
        if self.patch.monophonic {
            for held in self
                .held_notes
                .iter_mut()
                .filter(|held| held.channel == channel && held.note == note)
            {
                apply(&mut held.expression);
            }
        }
        for voice in self.voices.iter_mut().filter(|voice| {
            voice.channel == channel && voice.note == note && (!held_only || voice.key_down)
        }) {
            let previous = voice.note_expression;
            apply(&mut voice.note_expression);
            voice.frequency_valid &= previous.tuning == voice.note_expression.tuning;
            voice.filter_coefficients_valid &= previous.pressure == voice.note_expression.pressure
                && previous.brightness == voice.note_expression.brightness;
        }
    }

    /// Install a measured loudness correction on the patch master.
    pub fn set_loudness_trim_db(&mut self, db: f64) {
        if db.is_finite() {
            self.patch.loudness_gain = 10.0_f64.powf(db / 20.0);
        }
    }

    /// Reserve live modulation storage and prepare the rack at the device rate.
    pub fn prepare_live_parameters(&mut self, sample_rate: u32) {
        self.patch
            .mod_routes
            .reserve(MAX_MOD_ROUTES.saturating_sub(self.patch.mod_routes.len()));
        self.patch
            .fx_mod_routes
            .reserve(MAX_FX_MOD_ROUTES.saturating_sub(self.patch.fx_mod_routes.len()));
        self.fx_chain.prepare_live(f64::from(sample_rate));
    }

    /// Apply an audition parameter without preparing or retiring FX state.
    pub fn set_live_parameter(&mut self, name: &str, value: f64) {
        if name.starts_with("fx.") {
            if let Some((index, field)) = parse_live_fx_parameter(name, |index| {
                self.patch.fx.get(index).map(|module| module.fx_type)
            }) {
                self.patch.set_param(name, value);
                self.fx_chain
                    .sync_live_parameter(index, field, &self.patch.fx[index]);
                self.refresh_fx_mod_routes();
                self.refresh_parameter_caches(name);
            }
        } else if supports_live_voice_parameter(self.patch.waveforms(), name, value)
            && (!name.starts_with("mod.") || self.patch.mod_routes.capacity() >= MAX_MOD_ROUTES)
            && (!name.starts_with("fxmod.")
                || self.patch.fx_mod_routes.capacity() >= MAX_FX_MOD_ROUTES)
        {
            self.set_param(name, value);
        }
    }

    pub fn set_param(&mut self, name: &str, value: f64) {
        if let Some(parameter) = MpeParameter::from_name(name) {
            let mut config = self.patch.mpe;
            parameter.apply(&mut config, value);
            // Live parameters cannot report an error through the audio callback.
            // Keep the last valid configuration when an edit cannot be applied.
            let _ = self.set_mpe_config(config);
            return;
        }
        if self.validate_parameter_edit(name, value).is_err() {
            return;
        }
        self.patch.set_signal_param(name, value);
        if name.starts_with("fx.") {
            self.fx_chain.sync_from_patch(&self.patch.fx);
            self.refresh_fx_mod_routes();
        } else if name.starts_with("fxmod.") {
            self.refresh_fx_mod_routes();
        }
        self.refresh_parameter_caches(name);
    }

    fn refresh_parameter_caches(&mut self, name: &str) {
        if name.starts_with("mod.") {
            self.refresh_active_mod_routes();
        } else {
            self.refresh_voice_controls();
        }
        if matches!(
            name,
            "unison.detune"
                | "detune"
                | "osc.a.detune"
                | "unison.voices"
                | "osc.a.unison"
                | "osc.a.width"
                | "unison.width"
                | "stereo_width"
                | "osc.b.unison"
                | "osc.b.detune"
                | "osc.b.width"
                | "osc.c.unison"
                | "osc.c.detune"
                | "osc.c.width"
        ) {
            self.refresh_unison_cache();
        }
        if name == "osc.a.semitones" {
            self.refresh_oscillator_a_ratio();
        }
        if name == "osc.b.semitones" {
            self.refresh_oscillator_b_ratio();
        }
        if name == "osc.c.semitones" {
            self.refresh_oscillator_c_ratio();
        }
        if name == "sub.semitones" || name == "sub.fine" || name == "sub.fine_cents" {
            self.refresh_sub_ratio();
        }
        if is_envelope_duration_param(name) {
            self.invalidate_envelope_steps();
        }
        if name == "voice.glide" {
            self.render_sample_rate = 0;
        }
        self.modulator_increments_sample_rate = 0;
        if matches!(
            name,
            "amp.curve" | "filter_env.curve" | "env3.curve" | "env4.curve"
        ) {
            self.rebuild_envelope_curves();
        }
        if name == "lfo.pitch" {
            self.refresh_pitch_modulation_state();
        }
        if matches!(name, "voice.polyphony" | "voice.mono") {
            self.enforce_voice_limit();
        }
        if matches!(
            name,
            "tuning.reference_hz" | "tuning.transpose" | "tuning.fine"
        ) {
            self.invalidate_voice_frequencies();
        }
        if matches!(
            name,
            "filter.cutoff"
                | "cutoff"
                | "filter.resonance"
                | "resonance"
                | "filter.keytrack"
                | "filter.keytrack.origin"
                | "filter2.keytrack"
                | "filter2.cutoff"
                | "filter2.resonance"
                | "filter.variation"
                | "filter2.variation"
        ) {
            self.invalidate_filter_coefficients();
        }
        if name == "filter.env.amount" {
            self.refresh_filter_modulation_state();
        }
        self.refresh_warp_cache();
    }

    /// Reserve comb histories for the filter slots used by a declared event
    /// plan. Call off the audio thread before processing the events.
    pub fn prepare_parameter_events<'a>(
        &mut self,
        events: impl IntoIterator<Item = &'a MidiMessage>,
    ) {
        let mut new_slots = CombLayout([false; 2]);
        for event in events {
            if let MidiMessage::PluginParam { name, value } = event
                && value.is_finite()
                && let Some(slot) = CombLayout::filter_slot(name)
                && !self.comb_layout.0[slot]
                && !new_slots.0[slot]
                && FilterModel::from_value(normalized_param_to_physical(name, *value)).is_comb()
            {
                new_slots.0[slot] = true;
            }
        }
        if new_slots.0.into_iter().any(|prepared| prepared) {
            for voice in self.voices.iter_mut().chain(&mut self.spare_voices) {
                voice.prepare_filter_history(new_slots);
            }
            for (prepared, new) in self.comb_layout.0.iter_mut().zip(new_slots.0) {
                *prepared |= new;
            }
        }
    }

    /// Set a normalized control on a prepared instrument.
    pub fn set_normalized_param(
        &mut self,
        name: &str,
        value: f64,
    ) -> Result<(), SynthParameterEditError> {
        if !value.is_finite() {
            return Ok(());
        }
        let physical = normalized_param_to_physical(name, value);
        if MpeConfig::is_parameter(name) {
            self.set_param(name, physical);
            return Ok(());
        }
        self.validate_parameter_edit(name, physical)?;
        self.patch.set_signal_param(name, physical);
        self.refresh_parameter_caches(name);
        Ok(())
    }

    fn validate_parameter_edit(
        &self,
        name: &str,
        value: f64,
    ) -> Result<(), SynthParameterEditError> {
        if let Some(slot) = self.comb_layout.unprepared_slot(name, value) {
            return Err(SynthParameterEditError::CombHistoryUnavailable(slot));
        }
        let Some(slot) = oscillator_waveform_slot(name).filter(|_| value.is_finite()) else {
            return Ok(());
        };
        if !supports_live_voice_parameter(self.patch.waveforms(), name, value) {
            return Err(SynthParameterEditError::ChangesSourceEngine(slot));
        }
        let prepared = match waveform_from_value(value) {
            Waveform::Granular => self.sources.granular[slot].is_some(),
            Waveform::Spectral => {
                self.sources.spectral.sources[slot].is_some()
                    && self.sources.spectral.inverse.is_some()
            }
            _ => true,
        };
        if prepared {
            Ok(())
        } else {
            Err(SynthParameterEditError::SourceUnavailable(slot))
        }
    }

    pub fn is_idle(&self) -> bool {
        self.voices.is_empty()
            && !self
                .arpeggiators
                .as_ref()
                .is_some_and(|arps| arps.iter().any(arpeggiator::Arpeggiator::has_notes))
            && !self.fx_chain.tail_active()
            && !self
                .sample_player
                .as_ref()
                .is_some_and(crate::sampler::Sampler::is_active)
    }

    /// Start recording one oscillator slot's per-unison contributions for the
    /// next `frames` samples. Offline preview only; allocates.
    pub(crate) fn start_unison_capture(&mut self, slot: usize, frames: usize) {
        let slot = slot.min(2);
        let voices = match slot {
            0 => self.unison_voice_count,
            1 => self.unison_b_count,
            _ => self.unison_c_count,
        }
        .clamp(1, MAX_UNISON_VOICES);
        let traced = voices.min(MAX_PREVIEW_TRACES);
        self.preview_capture = Some(UnisonCapture {
            slot: slot as u8,
            frames,
            voices,
            traces: (0..traced).map(|_| Vec::with_capacity(frames)).collect(),
            more_voices: voices > traced,
            resets: 0,
        });
    }

    /// Stop recording and return the captured traces.
    pub(crate) fn take_unison_capture(&mut self) -> Option<UnisonCapture> {
        self.preview_capture.take()
    }

    /// Render an interleaved stereo block without allocation. Entirely idle
    /// spans batch fixed-rate clocks and tick time-varying LFO rate routes.
    /// When an FX rack is active, voice frames are gathered in control-tick
    /// aligned sub-blocks (`<= fx::FX_BLOCK_SIZE`) so the rack processes in
    /// block mode with exact modulation parity to `next_stereo`.
    pub fn render_interleaved(&mut self, output: &mut [f32], sample_rate: u32) {
        let frames = output.len() / 2;
        if self.is_idle() {
            output.fill(0.0);
            self.advance_idle(frames, sample_rate);
            return;
        }
        let use_fx_blocks = self.fx_chain.is_active() || self.patch.voice_fx_routing.is_some();
        let mut frame_index = 0;
        if use_fx_blocks {
            let mut rack = [[0.0f64; 2]; fx::FX_BLOCK_SIZE];
            let mut sends = [[[0.0f64; 2]; 2]; fx::FX_BLOCK_SIZE];
            let mut direct = [[0.0f64; 2]; fx::FX_BLOCK_SIZE];
            let has_sends = self.patch.voice_fx_routing.is_some();
            let fx_modulated = !self.fixed_oscillators
                && self.compiled_fx_mod_route_count > 0
                && self.fx_chain.is_active();
            let sr = f64::from(sample_rate);
            while frame_index < frames {
                if self.is_idle() {
                    output[frame_index * 2..frames * 2].fill(0.0);
                    self.advance_idle(frames - frame_index, sample_rate);
                    break;
                }
                let remaining = frames - frame_index;
                // Keep every sub-block inside a single FX-modulation hold span
                // so block FX processing sees the exact same parameters as per-sample.
                let tick_cap = if fx_modulated {
                    if self.fx_mod_countdown == 0 {
                        FX_MOD_CONTROL_INTERVAL as usize
                    } else {
                        self.fx_mod_countdown as usize
                    }
                } else {
                    fx::FX_BLOCK_SIZE
                };
                let chunk = remaining.min(fx::FX_BLOCK_SIZE).min(tick_cap).max(1);
                for i in 0..chunk {
                    let frame = if self.fixed_oscillators {
                        self.voice_frame::<true>(sample_rate)
                    } else {
                        self.voice_frame::<false>(sample_rate)
                    };
                    rack[i] = frame.rack;
                    if has_sends {
                        sends[i] = frame.sends;
                        direct[i] = frame.direct;
                    }
                }
                if has_sends {
                    self.fx_chain.process_block_with_sends(
                        &mut rack[..chunk],
                        &sends[..chunk],
                        &direct[..chunk],
                        sr,
                    );
                } else if self.fx_chain.is_active() {
                    self.fx_chain.process_block(&mut rack[..chunk], sr);
                }
                for frame in &rack[..chunk] {
                    let [left, right] = self.apply_master(*frame);
                    output[frame_index * 2] = left;
                    output[frame_index * 2 + 1] = right;
                    frame_index += 1;
                }
            }
        } else {
            while frame_index < frames {
                if self.is_idle() {
                    output[frame_index * 2..frames * 2].fill(0.0);
                    self.advance_idle(frames - frame_index, sample_rate);
                    break;
                }
                let [left, right] = self.next_stereo(sample_rate);
                output[frame_index * 2] = left;
                output[frame_index * 2 + 1] = right;
                frame_index += 1;
            }
        }
        if !output.len().is_multiple_of(2) {
            output[output.len() - 1] = 0.0;
        }
    }

    /// Rebuild the cached warp parameters. A route that can move a warp amount
    /// disables the cache for that oscillator, because the amount comes from
    /// the voice loop instead of the patch.
    fn refresh_warp_cache(&mut self) {
        let (mut a, mut b, mut c) = (false, false, false);
        for route in &self.compiled_mod_routes[..self.compiled_mod_route_count] {
            match route.destination {
                ModDestination::WarpAmountA | ModDestination::Warp2AmountA => a = true,
                ModDestination::WarpAmountB | ModDestination::Warp2AmountB => b = true,
                ModDestination::WarpAmountC | ModDestination::Warp2AmountC => c = true,
                _ => {}
            }
        }
        self.warp_a_modulated = a;
        self.warp_b_modulated = b;
        self.warp_c_modulated = c;
        let patch = &self.patch;
        self.warp_a_base = WarpParams::new(
            patch.oscillator_a_warp_mode,
            patch.oscillator_a_warp_amount,
            patch.oscillator_a_warp_var,
            patch.oscillator_a_warp2_mode,
            patch.oscillator_a_warp2_amount,
            patch.oscillator_a_warp2_var,
        );
        self.warp_b_base = WarpParams::new(
            patch.oscillator_b_warp_mode,
            patch.oscillator_b_warp_amount,
            patch.oscillator_b_warp_var,
            patch.oscillator_b_warp2_mode,
            patch.oscillator_b_warp2_amount,
            patch.oscillator_b_warp2_var,
        );
        self.warp_c_base = WarpParams::new(
            patch.oscillator_c_warp_mode,
            patch.oscillator_c_warp_amount,
            patch.oscillator_c_warp_var,
            patch.oscillator_c_warp2_mode,
            patch.oscillator_c_warp2_amount,
            patch.oscillator_c_warp2_var,
        );
        let mut cross_sources = 0;
        for (carrier, warp) in [&self.warp_a_base, &self.warp_b_base, &self.warp_c_base]
            .into_iter()
            .enumerate()
        {
            for slot in [warp.slot1, warp.slot2] {
                if let Some(source) = warp_mod::cross_oscillator_source(slot.mode, carrier) {
                    cross_sources |= 1 << source;
                }
            }
        }
        if cross_sources != self.cross_oscillator_sources {
            self.cross_oscillator_sources = cross_sources;
            for voice in &mut self.voices {
                voice.cross_oscillator_history = Default::default();
            }
        }
    }

    fn refresh_active_mod_routes(&mut self) {
        self.active_mod_route_count = 0;
        self.active_source_mask = 0;
        self.envelope_source_mask = 0;
        self.audio_source_mask = 0;
        let previously_modulated_envelopes = self.envelope_route_group_count != 0;
        self.envelope_route_group_count = 0;
        self.oscillator_b_tuning_modulated = false;
        self.oscillator_pitch_modulated = false;
        self.unison_detune_slots = 0;
        self.stereo_width_modulated = false;
        self.dynamic_voice_controls = false;
        self.compiled_mod_route_count = 0;
        self.lfo_rate_modulation.clear_routes();
        self.lfo_control_modulation.clear_routes();
        self.lfo_point_modulation.clear_routes();
        self.macro_modulation.clear_routes();
        let mut macro_graph = MacroRouteGraph::default();
        for (index, route) in self
            .patch
            .mod_routes
            .iter()
            .take(MAX_MOD_ROUTES)
            .enumerate()
        {
            let point_bus = match route.destination {
                ModDestination::LfoPointBus(bus) => self
                    .patch
                    .lfo_point_assignment(bus)
                    .map(|assignment| (bus, assignment.lane)),
                _ => None,
            };
            let lfo_slot = route.destination.lfo_rate_slot();
            let lfo_control = route.destination.lfo_control_slot();
            let macro_slot = route.destination.macro_slot();
            if route.amount == 0.0
                || ((point_bus.is_some() || lfo_control.is_some())
                    && !route.supports_lfo_rate_sources())
                || (matches!(route.destination, ModDestination::LfoPointBus(_))
                    && point_bus.is_none())
                || (macro_slot.is_some() && macro_graph.try_add(*route).is_err())
                || (matches!(route.destination, ModDestination::VoiceSend(_))
                    && self.patch.voice_fx_routing.is_none())
            {
                continue;
            }
            // Pre-scale units so the voice loop is a plain multiply-add.
            let scale = match route.destination {
                ModDestination::FilterCutoff | ModDestination::Filter2Cutoff => 11.4,
                ModDestination::OscillatorHzOffset(_) => NoteRatioPitch::MAX_HZ_OFFSET,
                ModDestination::FilterOutputLevel | ModDestination::Filter2OutputLevel => {
                    FILTER_OUTPUT_LEVEL.max - FILTER_OUTPUT_LEVEL.min
                }
                ModDestination::Pitch
                | ModDestination::OscillatorAPitch
                | ModDestination::OscillatorBPitch
                | ModDestination::OscillatorCPitch
                | ModDestination::SubPitch => route
                    .pitch_range
                    .clamp(MOD_ROUTE_PITCH_RANGE.min, MOD_ROUTE_PITCH_RANGE.max),
                ModDestination::OscillatorAFineTune
                | ModDestination::OscillatorBFineTune
                | ModDestination::OscillatorCFineTune
                | ModDestination::SubFineTune => TUNING_FINE.max,
                ModDestination::OscillatorADetune
                | ModDestination::OscillatorBDetune
                | ModDestination::OscillatorCDetune => UNISON_DETUNE_HALF_SPAN.max,
                ModDestination::PulseWidthA => 0.45,
                ModDestination::OscillatorBTuning => 24.0,
                ModDestination::SourceDensityA
                | ModDestination::SourceDensityB
                | ModDestination::SourceDensityC => 512.0,
                ModDestination::SourcePositionA
                | ModDestination::SourcePositionB
                | ModDestination::SourcePositionC => 2.0,
                ModDestination::SourceBendA
                | ModDestination::SourceBendB
                | ModDestination::SourceBendC => 24.0,
                _ => 1.0,
            };
            self.active_mod_routes[self.active_mod_route_count] = index;
            self.active_mod_route_count += 1;
            // Keep one compiled record per route instead of summing by
            // `(source, destination)`: two routes that share a source and
            // destination may still differ in polarity, auxiliary scaling or
            // inversion, so they cannot be merged.
            self.compiled_mod_routes[self.compiled_mod_route_count] = CompiledModRoute {
                source: route.source as u8,
                auxiliary: route.auxiliary.map(|source| source as u8),
                auxiliary_inverted: route.auxiliary.is_some() && route.auxiliary_inverted,
                input_curves: route.input_curves,
                bipolar: route.bipolar,
                destination: route.destination,
                amount: route.amount * scale,
                curve: route
                    .curve
                    .clamp(BIPOLAR_MODULATION.min, BIPOLAR_MODULATION.max),
                curve_in: route
                    .curve_in
                    .clamp(BIPOLAR_MODULATION.min, BIPOLAR_MODULATION.max),
                aux_curve: route
                    .aux_curve
                    .clamp(BIPOLAR_MODULATION.min, BIPOLAR_MODULATION.max),
                curve_out: route
                    .curve_out
                    .clamp(BIPOLAR_MODULATION.min, BIPOLAR_MODULATION.max),
                slew_up_seconds: route.slew_up.clamp(0.0, MAX_ROUTE_SLEW_SECONDS),
                slew_down_seconds: route.slew_down.clamp(0.0, MAX_ROUTE_SLEW_SECONDS),
                slew_up: 1.0,
                slew_down: 1.0,
                pitch_step_semitones: route
                    .pitch_step_semitones
                    .clamp(0.0, MOD_ROUTE_PITCH_RANGE.max),
            };
            if let Some(slot) = lfo_slot {
                self.lfo_rate_modulation
                    .add_route(self.compiled_mod_route_count, index, slot);
            } else if let Some(slot) = macro_slot {
                self.macro_modulation
                    .add_route(slot, self.compiled_mod_route_count);
            }
            let compiled_index = self.compiled_mod_route_count;
            self.compiled_mod_route_count += 1;
            let mut sources = 1 << (route.source as usize);
            if let Some(auxiliary) = route.auxiliary {
                sources |= 1 << (auxiliary as usize);
            }
            self.active_source_mask |= sources;
            if let Some((slot, kind)) = lfo_control {
                self.lfo_control_modulation
                    .add_route(compiled_index, index, slot, kind, sources);
                continue;
            }
            if let Some((bus, lane)) = point_bus {
                self.lfo_point_modulation
                    .add_route(compiled_index, index, bus, lane, sources);
                continue;
            }
            if lfo_slot.is_some() || macro_slot.is_some() {
                continue;
            }
            self.oscillator_b_tuning_modulated |=
                route.destination == ModDestination::OscillatorBTuning;
            self.oscillator_pitch_modulated |= route.destination.controls_oscillator_pitch();
            if let Some(slot) = route.destination.oscillator_detune_slot() {
                self.unison_detune_slots |= 1 << slot;
            }
            self.stereo_width_modulated |= route.destination == ModDestination::StereoWidth;
            if route.destination.envelope_slot().is_some() {
                self.envelope_source_mask |= sources;
            } else {
                self.audio_source_mask |= sources;
                self.dynamic_voice_controls |= route.destination.writes_clamped_voice_control();
            }
        }
        self.macro_modulation.prepare(
            macro_graph,
            &self.compiled_mod_routes[..self.compiled_mod_route_count],
        );
        self.route_group_count = 0;
        let mut first = 0;
        while first < self.compiled_mod_route_count {
            let destination = self.compiled_mod_routes[first].destination;
            if destination.lfo_rate_slot().is_some()
                || destination.lfo_control_slot().is_some()
                || destination.macro_slot().is_some()
                || matches!(destination, ModDestination::LfoPointBus(_))
            {
                first += 1;
                continue;
            }
            let mut end = first + 1;
            if self.compiled_mod_routes[first].immediate_slew() {
                while end < self.compiled_mod_route_count
                    && self.compiled_mod_routes[first].same_route(&self.compiled_mod_routes[end])
                {
                    end += 1;
                }
            }
            let route = RouteGroup {
                first: first as u8,
                len: (end - first) as u8,
            };
            if let Some((envelope, control)) =
                self.compiled_mod_routes[first].destination.envelope_slot()
            {
                self.envelope_route_groups[self.envelope_route_group_count] = EnvelopeRouteGroup {
                    route,
                    envelope,
                    control,
                };
                self.envelope_route_group_count += 1;
            } else {
                self.route_groups[self.route_group_count] = route;
                self.route_group_count += 1;
            }
            first = end;
        }
        if !previously_modulated_envelopes && self.envelope_route_group_count != 0 {
            self.invalidate_envelope_steps();
        }
        self.refresh_warp_cache();
        self.refresh_pitch_modulation_state();
        self.refresh_filter_modulation_state();
        self.refresh_voice_controls();
    }

    fn refresh_voice_controls(&mut self) {
        self.voice_controls = VoiceControls::from_patch(&self.patch);
        if !self.dynamic_voice_controls {
            self.voice_controls.clamp();
        }
        let positions = [
            self.patch.oscillator_a_wavetable_position,
            self.patch.oscillator_b_wavetable_position,
            self.patch.oscillator_c_wavetable_position,
        ];
        let custom = [
            self.patch.custom_wavetable.as_ref(),
            self.patch
                .oscillator_b_wavetable
                .as_ref()
                .or(self.patch.custom_wavetable.as_ref()),
            self.patch
                .oscillator_c_wavetable
                .as_ref()
                .or(self.patch.custom_wavetable.as_ref()),
        ];
        for (slot, waveform) in self.patch.waveforms().into_iter().enumerate() {
            let read = &mut self.default_wavetable_reads[slot];
            if waveform != Waveform::Wavetable || custom[slot].is_some() {
                *read = None;
                continue;
            }
            let position = positions[slot].clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
            if read
                .as_ref()
                .is_none_or(|read| read.position.to_bits() != position.to_bits())
            {
                *read = Some(DefaultWavetableRead::new(position));
            }
        }
    }

    /// Recompile the bounded FX modulation matrix into fixed storage.
    fn refresh_fx_mod_routes(&mut self) {
        self.compiled_fx_mod_route_count = 0;
        self.fx_mod_source_mask = 0;
        self.fx_mod_countdown = 0;
        self.fx_route_slew.fill(0.0);
        self.fx_route_slew_initialized = 0;
        for route_index in 0..self.patch.fx_mod_routes.len().min(MAX_FX_MOD_ROUTES) {
            let route = &self.patch.fx_mod_routes[route_index];
            if !route.amount.is_finite() || route.amount == 0.0 {
                continue;
            }
            if route.fx_index >= fx::MAX_SYNTH_FX {
                continue;
            }
            // Drop routes whose destination module no longer exposes the
            // native parameter (for example after a live `fx.N.type` change).
            let Some(module) = self.patch.fx.get(route.fx_index) else {
                continue;
            };
            let name = route.parameter.native_name();
            if !route.parameter.supports_fx_type(module.fx_type)
                || !fx::SynthFxChain::supports_live_parameter(module.fx_type, name)
                || !module.params.iter().any(|(key, _)| key == name)
            {
                continue;
            }
            self.compiled_fx_mod_routes[self.compiled_fx_mod_route_count] = CompiledFxModRoute {
                source: route.source as u8,
                fx_index: route.fx_index as u8,
                parameter: route.parameter,
                amount: route.amount,
                bipolar: route.bipolar,
                shaped_row: (route.input_curve.is_some()
                    || route.auxiliary.is_some()
                    || route.curve_in != 0.0
                    || route.aux_curve != 0.0
                    || route.curve_out != 0.0
                    || route.slew_up > 0.0
                    || route.slew_down > 0.0)
                    .then_some(route_index as u8),
                full_sweep_index: FULL_SWEEP_FX_PARAMS
                    .iter()
                    .position(|parameter| {
                        *parameter == route.parameter
                            && (module.filter_cutoff == fx::RackFilterCutoff::FullRange
                                || module.fx_type == SynthFxType::Multiband)
                    })
                    .map(|index| index as u8),
            };
            self.compiled_fx_mod_route_count += 1;
            self.fx_mod_source_mask |= 1 << (route.source as u32);
            if let Some(auxiliary) = &route.auxiliary {
                self.fx_mod_source_mask |= 1 << (auxiliary.source as u32);
            }
        }
        // Clear any values left by routes that were just removed.
        self.fx_chain.reset_modulation();
    }

    /// Shared source snapshot for the global matrix and FX rack.
    fn global_modulation_sources(&self, mask: u64) -> [f64; MOD_SOURCE_TABLE.len()] {
        self.global_modulation_sources_with_macros(mask, &self.macro_modulation.values)
    }

    fn global_modulation_sources_with_macros(
        &self,
        mask: u64,
        macros: &[f64; 8],
    ) -> [f64; MOD_SOURCE_TABLE.len()] {
        let mut values = [0.0; MOD_SOURCE_TABLE.len()];
        values[ModSource::Lfo as usize] = self.lfo_runtime[0].output;
        for index in 0..9 {
            values[ModSource::Lfo2 as usize + index] = self.lfo_runtime[index + 1].output;
        }
        for (index, runtime) in self.lfo_runtime.iter().enumerate() {
            values[ModSource::LfoY as usize + index] = runtime.path_y;
        }
        if mask & (1 << ModSource::Step as u32) != 0 {
            values[ModSource::Step as usize] = step_value_at(
                &self.patch.step_values,
                self.step_phase,
                self.patch.step_smoothing,
            );
        }
        MacroModulation::put_values(&mut values, macros);
        values[ModSource::Constant as usize] = 1.0;
        if mask & (1 << ModSource::ModWheel as u32) != 0 {
            values[ModSource::ModWheel as usize] =
                self.mod_wheel.iter().copied().fold(0.0, f64::max);
        }
        values
    }

    /// The post-voice-sum rack approximates per-voice sources from the newest
    /// active voice (velocity, keytrack) or the maximum across voices
    /// (envelopes, pressure).
    fn fx_modulation_sources(&self) -> [f64; MOD_SOURCE_TABLE.len()] {
        let mut values = self.global_modulation_sources(self.fx_mod_source_mask);
        let mut newest: Option<&Voice> = None;
        let mut aftertouch = self.channel_pressure.iter().copied().fold(0.0, f64::max);
        for voice in &self.voices {
            values[ModSource::AmpEnvelope as usize] =
                values[ModSource::AmpEnvelope as usize].max(voice.amplitude_level);
            values[ModSource::FilterEnvelope as usize] =
                values[ModSource::FilterEnvelope as usize].max(voice.filter_level);
            values[ModSource::Env3 as usize] =
                values[ModSource::Env3 as usize].max(voice.env3_level);
            values[ModSource::Env4 as usize] =
                values[ModSource::Env4 as usize].max(voice.env4_level);
            aftertouch = aftertouch.max(voice.note_expression.pressure.max(voice.channel_pressure));
            if newest.is_none_or(|current| voice.age > current.age) {
                newest = Some(voice);
            }
        }
        if let Some(voice) = newest {
            for source in [
                ModSource::NoteRandom1,
                ModSource::NoteRandom2,
                ModSource::Alternate1,
                ModSource::Alternate2,
                ModSource::NoteNumber,
            ] {
                values[source as usize] = note_modulation_source(source, voice);
            }
            values[ModSource::Velocity as usize] = voice.velocity;
            values[ModSource::Keytrack as usize] = (voice.note as f64 - 60.0) / 60.0;
            values[ModSource::PitchBend as usize] = voice.pitch_bend;
            values[ModSource::Timbre as usize] = voice.expressive_timbre() * 2.0 - 1.0;
            let mut pv_lanes = self.lfo_rate_modulation.per_voice_lanes();
            while pv_lanes != 0 {
                let slot = pv_lanes.trailing_zeros() as usize;
                pv_lanes &= pv_lanes - 1;
                const LFO_X: [ModSource; 10] = [
                    ModSource::Lfo,
                    ModSource::Lfo2,
                    ModSource::Lfo3,
                    ModSource::Lfo4,
                    ModSource::Lfo5,
                    ModSource::Lfo6,
                    ModSource::Lfo7,
                    ModSource::Lfo8,
                    ModSource::Lfo9,
                    ModSource::Lfo10,
                ];
                const LFO_Y: [ModSource; 10] = [
                    ModSource::LfoY,
                    ModSource::Lfo2Y,
                    ModSource::Lfo3Y,
                    ModSource::Lfo4Y,
                    ModSource::Lfo5Y,
                    ModSource::Lfo6Y,
                    ModSource::Lfo7Y,
                    ModSource::Lfo8Y,
                    ModSource::Lfo9Y,
                    ModSource::Lfo10Y,
                ];
                values[LFO_X[slot] as usize] = voice.lfo_runtime[slot].output;
                values[LFO_Y[slot] as usize] = voice.lfo_runtime[slot].path_y;
            }
        }
        values[ModSource::Aftertouch as usize] = aftertouch;
        if self.macro_modulation.has_per_voice() {
            let base = MacroModulation::base(&self.patch);
            self.macro_modulation.apply_for_fx_snapshot(
                base,
                &mut values,
                &self.compiled_mod_routes,
            );
        }
        values
    }

    /// Apply all compiled FX routes to the rack. Called at control rate, not per
    /// sample. `reset_modulation` restores the imported base values first, so
    /// multiple routes to one destination sum without accumulating over time.
    fn apply_fx_modulation(&mut self) {
        if self.compiled_fx_mod_route_count == 0 {
            return;
        }
        self.fx_chain.reset_modulation();
        let sources = self.fx_modulation_sources();
        let ctrl_sr =
            f64::from(self.render_sample_rate.max(1)) / f64::from(FX_MOD_CONTROL_INTERVAL);
        let mut output_offsets = [None; fx::MAX_SYNTH_FX];
        let mut sweep_offsets = [[None; fx::MAX_SYNTH_FX]; FULL_SWEEP_FX_PARAMS.len()];
        for route_index in 0..self.compiled_fx_mod_route_count {
            let route = self.compiled_fx_mod_routes[route_index];
            let source_enum = MOD_SOURCE_TABLE[route.source as usize];
            let inputs = route
                .shaped_row
                .map(|row| &self.patch.fx_mod_routes[row as usize]);
            let curve_in = inputs.map_or(0.0, |row| row.curve_in);
            let aux_curve = inputs.map_or(0.0, |row| row.aux_curve);
            let curve_out = inputs.map_or(0.0, |row| row.curve_out);
            let source = modulation_primary_value(
                source_enum,
                sources[route.source as usize],
                inputs.and_then(|row| row.input_curve.as_ref()),
                curve_in,
                route.bipolar,
            );
            let fx_index = route.fx_index as usize;
            let depth = inputs
                .and_then(|row| row.auxiliary.as_ref())
                .map_or(1.0, |auxiliary| {
                    modulation_auxiliary_depth_curved(
                        auxiliary.source,
                        sources[auxiliary.source as usize],
                        auxiliary.curve.as_ref(),
                        aux_curve,
                        auxiliary.inverted,
                    )
                });
            let mut offset = shape_mod_value(source * depth, curve_out) * route.amount;
            if let Some(row) = inputs
                && (row.slew_up > 0.0 || row.slew_down > 0.0)
            {
                let bit = 1_u64 << route_index;
                if self.fx_route_slew_initialized & bit == 0 {
                    self.fx_route_slew[route_index] = offset;
                    self.fx_route_slew_initialized |= bit;
                } else {
                    let up =
                        slew_coefficient(row.slew_up.clamp(0.0, MAX_ROUTE_SLEW_SECONDS), ctrl_sr);
                    let down =
                        slew_coefficient(row.slew_down.clamp(0.0, MAX_ROUTE_SLEW_SECONDS), ctrl_sr);
                    self.fx_route_slew[route_index] =
                        slew_step(self.fx_route_slew[route_index], offset, up, down);
                    offset = self.fx_route_slew[route_index];
                }
            }
            if let Some(index) = route.full_sweep_index {
                *sweep_offsets[usize::from(index)][fx_index].get_or_insert(0.0) += offset;
            } else if route.parameter == FxParam::LevelOut {
                // Add every route in the fader coordinate before clamping or squaring.
                *output_offsets[fx_index].get_or_insert(0.0) += offset;
            } else {
                let name = route.parameter.native_name();
                if let Some(base) = self.fx_chain.module_value(fx_index, name) {
                    self.fx_chain.set_module_param(
                        fx_index,
                        name,
                        route.parameter.apply(base, offset),
                    );
                }
            }
        }
        for (parameter, offsets) in FULL_SWEEP_FX_PARAMS.into_iter().zip(sweep_offsets) {
            let name = parameter.native_name();
            for (index, offset) in offsets.into_iter().enumerate() {
                if let Some(offset) = offset
                    && let Some(base) = self.fx_chain.module_value(index, name)
                {
                    let value = if parameter == FxParam::Cutoff {
                        fx::RackFilterCutoff::FullRange.modulated_cutoff(base, offset)
                    } else {
                        let (min, max) = parameter.range();
                        let value = if parameter.is_logarithmic() {
                            base * (max / min).powf(offset)
                        } else {
                            base + (max - min) * offset
                        };
                        value.clamp(min, max)
                    };
                    self.fx_chain.set_module_param(index, name, value);
                }
            }
        }
        let name = FxParam::LevelOut.native_name();
        for (index, offset) in output_offsets.into_iter().enumerate() {
            if let Some(offset) = offset
                && let Some(base) = self.fx_chain.module_value(index, name)
            {
                self.fx_chain
                    .set_module_param(index, name, FxParam::LevelOut.apply(base, offset));
            }
        }
    }

    fn rebuild_envelope_curves(&mut self) {
        let shared = [
            self.patch.amp_curve,
            self.patch.filter_curve,
            self.patch.env3_curve,
            self.patch.env4_curve,
        ];
        for (index, curve) in self.envelope_curves.iter_mut().enumerate() {
            curve.shared.rebuild(shared[index]);
            // Keep the prepared tables resident so a live curve edit does
            // not deallocate on the audio thread.
            curve.use_independent = self.patch.envelope_stage_curves[index].is_some();
        }
    }

    fn rebuild_envelope_steps(&mut self, sample_rate: u32) {
        let sr = sample_rate as f64;
        if self.envelope_route_group_count != 0 {
            self.envelope_modulation = EnvelopeModulation::new(&self.patch);
        }
        self.envelope_steps = EnvelopeSteps {
            amplitude: EnvelopeStageSteps::with_min_attack(
                self.patch.attack,
                self.patch.amp_hold,
                self.patch.decay,
                self.patch.sustain,
                self.patch.release,
                sr,
                MIN_ENVELOPE_ATTACK_SECONDS,
            ),
            filter: EnvelopeStageSteps::new(
                self.patch.filter_attack,
                self.patch.filter_hold,
                self.patch.filter_decay,
                self.patch.filter_sustain,
                self.patch.filter_release,
                sr,
            ),
            env3: EnvelopeStageSteps::new(
                self.patch.env3_attack,
                self.patch.env3_hold,
                self.patch.env3_decay,
                self.patch.env3_sustain,
                self.patch.env3_release,
                sr,
            ),
            env4: EnvelopeStageSteps::new(
                self.patch.env4_attack,
                self.patch.env4_hold,
                self.patch.env4_decay,
                self.patch.env4_sustain,
                self.patch.env4_release,
                sr,
            ),
        };
        self.envelope_steps_sample_rate = sample_rate;
    }

    fn invalidate_envelope_steps(&mut self) {
        self.envelope_steps_sample_rate = 0;
    }

    fn rebuild_modulator_increments(&mut self, sample_rate: u32) {
        let inv_sr = 1.0 / sample_rate as f64;
        let clocks = std::array::from_fn(|slot| self.lfo_clock_rate(slot));
        for (slot, clock) in clocks.iter().enumerate() {
            self.modulator_increments[slot] =
                phase_increment_scaled(clock.effective_hz(0.0), inv_sr);
        }
        self.modulator_increments[10] = phase_increment_scaled(self.step_rate() / 16.0, inv_sr);
        let sr = sample_rate as f64;
        for route in &mut self.compiled_mod_routes[..self.compiled_mod_route_count] {
            route.slew_up = slew_coefficient(route.slew_up_seconds, sr);
            route.slew_down = slew_coefficient(route.slew_down_seconds, sr);
        }
        self.lfo_rate_modulation
            .prepare(clocks, &self.compiled_mod_routes);
        if !self.macro_modulation.needs_ticks() {
            self.refresh_effective_macros();
        }
        if self.lfo_rate_modulation.is_active() && !self.global_modulation_needs_ticks() {
            self.modulator_increments = self.modulated_increments(inv_sr);
        }
        self.rebuild_lfo_runtime(sample_rate);
        self.modulator_increments_sample_rate = sample_rate;
    }

    /// One-pole coefficients for each LFO; called outside the loop.
    fn rebuild_lfo_runtime(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(1) as f64;
        for index in 0..10 {
            let (smooth, shape, bend, rise, delay) = if index == 0 {
                (
                    self.patch.lfo_smooth,
                    &self.patch.lfo_shape,
                    self.patch.lfo_bend,
                    self.patch.lfo_rise,
                    self.patch.lfo_delay,
                )
            } else {
                let settings = &self.patch.extra_lfos[index - 1];
                (
                    settings.smooth,
                    &settings.shape,
                    settings.bend,
                    settings.rise,
                    settings.delay,
                )
            };
            let kind = self.lfo_shape_type(index);
            let runtime = &mut self.lfo_runtime[index];
            runtime.triangle = shape.is_triangle();
            runtime.smooth_coeff = smoothing_coefficient(smooth, MAX_LFO_SMOOTH_SECONDS, sr);
            runtime.direct_triangle = !self.lfo_point_modulation.moves_lane(index)
                && !self.lfo_control_modulation.moves_lane(index)
                && self.patch.lfo_path_y[index].is_none()
                && runtime.triangle
                && matches!(kind, LfoShapeType::Curve | LfoShapeType::Path)
                && bend == 0.0
                && delay <= 0.0
                && rise <= 0.0
                && runtime.smooth_coeff >= 1.0;
        }
    }

    fn refresh_pitch_modulation_state(&mut self) {
        self.pitch_modulated = self.patch.lfo_pitch_cents != 0.0
            || self.active_mod_routes[..self.active_mod_route_count]
                .iter()
                .any(|index| self.patch.mod_routes[*index].destination == ModDestination::Pitch);
    }

    fn invalidate_voice_frequencies(&mut self) {
        for voice in &mut self.voices {
            voice.frequency_valid = false;
        }
    }

    fn refresh_filter_modulation_state(&mut self) {
        self.filter_modulated = self.patch.filter_envelope_amount != 0.0
            || self.active_mod_routes[..self.active_mod_route_count]
                .iter()
                .any(|index| {
                    matches!(
                        self.patch.mod_routes[*index].destination,
                        ModDestination::FilterCutoff
                            | ModDestination::Resonance
                            | ModDestination::Filter2Cutoff
                            | ModDestination::Filter2Resonance
                            | ModDestination::FilterVariation
                            | ModDestination::Filter2Variation
                    )
                });
        self.invalidate_filter_coefficients();
    }

    fn invalidate_filter_coefficients(&mut self) {
        for voice in &mut self.voices {
            voice.filter_coefficients_valid = false;
            voice.filter_coefficient_age = 0;
        }
    }

    fn invalidate_channel_filter_coefficients(&mut self, channel: u8) {
        let channel = channel.min(15);
        for voice in self
            .voices
            .iter_mut()
            .filter(|voice| voice.channel == channel)
        {
            voice.filter_coefficients_valid = false;
            voice.filter_coefficient_age = 0;
        }
    }

    /// Release sample voices whose synth voice ended or was stolen.
    fn prune_sample_owners(&mut self) {
        let mut live = [0u64; MAX_VOICES];
        let mut count = 0;
        for voice in &self.voices {
            if count < live.len() {
                live[count] = voice.age;
                count += 1;
            }
        }
        if let Some(player) = &mut self.sample_player {
            player.retain_owners(&live[..count]);
        }
    }

    fn enforce_voice_limit(&mut self) {
        let limit = if self.patch.monophonic {
            1
        } else {
            self.patch.polyphony.clamp(1, MAX_VOICES)
        };
        while self.voices.len() > limit {
            let index = self
                .voices
                .iter()
                .enumerate()
                .min_by_key(|(_, voice)| (voice.amplitude_stage != EnvStage::Release, voice.age))
                .map(|(index, _)| index)
                .unwrap_or(0);
            let voice = self.voices.remove(index);
            self.recycle_voice(voice);
        }
    }

    fn refresh_sub_ratio(&mut self) {
        let semitones =
            self.patch.sub_semitones + self.patch.sub_fine_cents.clamp(-100.0, 100.0) / 100.0;
        self.sub_ratio = 2f64.powf(semitones / 12.0);
    }

    fn refresh_oscillator_a_ratio(&mut self) {
        self.oscillator_a_ratio = 2f64.powf(self.patch.oscillator_a_semitones / 12.0);
    }

    fn refresh_oscillator_b_ratio(&mut self) {
        self.oscillator_b_ratio = 2f64.powf(self.patch.oscillator_b_semitones / 12.0);
    }

    fn refresh_oscillator_c_ratio(&mut self) {
        self.oscillator_c_ratio = 2f64.powf(self.patch.oscillator_c_semitones / 12.0);
    }

    fn refresh_unison_cache(&mut self) {
        let (positions, ratios, scale) = unison_layout(
            self.patch.unison_voices.clamp(1, MAX_UNISON_VOICES),
            self.patch.detune_cents,
        );
        self.unison_voice_count = self.patch.unison_voices.clamp(1, MAX_UNISON_VOICES);
        self.unison_pan_sides =
            positions.map(|position| unison_pan_side(position, self.unison_voice_count));
        let width = self
            .patch
            .stereo_width
            .clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        let spread = unison_pan_spread(width);
        self.unison_pan_gains = self
            .unison_pan_sides
            .map(|side| unison_pan_gains(side * spread, width));
        self.unison_ratios = ratios;
        self.unison_scale = scale;
        self.unison_weights = unison_voice_weights(self.unison_voice_count);
        let (positions, ratios, scale) = unison_layout(
            self.patch.oscillator_b_unison.clamp(1, MAX_UNISON_VOICES),
            self.patch.oscillator_b_detune_cents,
        );
        self.unison_b_count = self.patch.oscillator_b_unison.clamp(1, MAX_UNISON_VOICES);
        let width = self
            .patch
            .oscillator_b_stereo_width
            .clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        let spread = unison_pan_spread(width);
        self.unison_b_pan_gains = positions.map(|position| {
            unison_pan_gains(
                unison_pan_side(position, self.unison_b_count) * spread,
                width,
            )
        });
        self.unison_b_ratios = ratios;
        self.unison_b_scale = scale;
        self.unison_b_weights = unison_voice_weights(self.unison_b_count);
        let (positions, ratios, scale) = unison_layout(
            self.patch.oscillator_c_unison.clamp(1, MAX_UNISON_VOICES),
            self.patch.oscillator_c_detune_cents,
        );
        self.unison_c_count = self.patch.oscillator_c_unison.clamp(1, MAX_UNISON_VOICES);
        let width = self
            .patch
            .oscillator_c_stereo_width
            .clamp(UNIT_FRACTION.min, UNIT_FRACTION.max);
        let spread = unison_pan_spread(width);
        self.unison_c_pan_gains = positions.map(|position| {
            unison_pan_gains(
                unison_pan_side(position, self.unison_c_count) * spread,
                width,
            )
        });
        self.unison_c_ratios = ratios;
        self.unison_c_scale = scale;
        self.unison_c_weights = unison_voice_weights(self.unison_c_count);
    }

    /// Integer clocks advance by exactly the same phase as individual ticks.
    /// The caller handles wraps when a random or chaotic source observes them.
    fn advance_modulator_clocks(&mut self, increments: [u64; 11], frames: usize) -> [usize; 10] {
        let lfo_increment = increments[0];
        let total_lfo = self.lfo_phase_accumulator as u128 + lfo_increment as u128 * frames as u128;
        let mut wraps = [0usize; 10];
        wraps[0] = (total_lfo >> 64) as usize;
        self.lfo_phase_accumulator = total_lfo as u64;
        self.lfo_phase = phase_from_accumulator(self.lfo_phase_accumulator);
        for index in 0..9 {
            let increment = increments[index + 1];
            let total = self.extra_lfo_phase_accumulators[index] as u128
                + increment as u128 * frames as u128;
            wraps[index + 1] = (total >> 64) as usize;
            self.extra_lfo_phase_accumulators[index] = total as u64;
            self.extra_lfo_phases[index] =
                phase_from_accumulator(self.extra_lfo_phase_accumulators[index]);
        }
        let step_increment = increments[10];
        let total_step =
            self.step_phase_accumulator as u128 + step_increment as u128 * frames as u128;
        self.step_phase_accumulator = total_step as u64;
        self.step_phase = phase_from_accumulator(self.step_phase_accumulator);
        wraps
    }

    fn tick_modulator_clocks(&mut self, increments: &[u64; 11], lanes: u16) {
        if lanes & 1 != 0 {
            let (next_phase, wrapped) = self.lfo_phase_accumulator.overflowing_add(increments[0]);
            if wrapped {
                self.advance_lfo_random();
            }
            self.lfo_phase_accumulator = next_phase;
            self.lfo_phase = phase_from_accumulator(next_phase);
        }
        let mut extra_lanes = lanes >> 1;
        while extra_lanes != 0 {
            let index = extra_lanes.trailing_zeros() as usize;
            extra_lanes &= extra_lanes - 1;
            let (next_phase, wrapped) =
                self.extra_lfo_phase_accumulators[index].overflowing_add(increments[index + 1]);
            if wrapped {
                self.advance_extra_lfo_random(index);
            }
            self.extra_lfo_phase_accumulators[index] = next_phase;
            self.extra_lfo_phases[index] = phase_from_accumulator(next_phase);
        }
        self.step_phase_accumulator = self.step_phase_accumulator.wrapping_add(increments[10]);
        self.step_phase = phase_from_accumulator(self.step_phase_accumulator);
    }

    fn advance_idle(&mut self, frames: usize, sample_rate: u32) {
        if frames == 0 {
            return;
        }
        if self.modulator_increments_sample_rate != sample_rate {
            self.rebuild_modulator_increments(sample_rate);
        }
        let inv_sr = 1.0 / sample_rate.max(1) as f64;
        if self.global_modulation_needs_ticks() || self.lfo_point_modulation.is_active() {
            // Route sources need the same phase, fade and slew history during
            // silence as they do when voices are producing audio.
            for _ in 0..frames {
                let increments = self.current_modulator_increments(inv_sr);
                self.update_lfo_runtime(inv_sr, &increments, ALL_LFO_LANES);
                self.tick_modulator_clocks(&increments, ALL_LFO_LANES);
            }
        } else {
            self.skip_idle_modulators(self.modulator_increments, frames, sample_rate);
        }
        let sub_phase = self.sub_free_phase + self.last_sub_increment * frames as f64;
        self.sub_free_phase = sub_phase.fract();
    }

    fn skip_idle_modulators(&mut self, increments: [u64; 11], frames: usize, sample_rate: u32) {
        let wraps = self.advance_modulator_clocks(increments, frames);
        for _ in 0..wraps[0] {
            self.advance_lfo_random();
        }
        for index in 0..9 {
            for _ in 0..wraps[index + 1] {
                self.advance_extra_lfo_random(index);
            }
        }
        let age_step = frames as f64 / sample_rate.max(1) as f64;
        for runtime in &mut self.lfo_runtime {
            runtime.age += age_step;
        }
        // Keep the chaotic maps and the LFO phases on the same timeline.
        for (index, increment) in increments[..10].iter().copied().enumerate() {
            let shape_type = self.lfo_shape_type(index);
            if matches!(shape_type, LfoShapeType::ChaosA | LfoShapeType::ChaosB) {
                self.lfo_runtime[index].advance_chaos(shape_type, increment, frames);
            }
        }
    }

    fn lfo_clock_rate(&self, slot: usize) -> LfoClockRate {
        let (hz, x10, sync, division, sync_div) = if slot == 0 {
            (
                self.patch.lfo_rate,
                self.patch.lfo_rate_x10,
                self.patch.lfo_sync,
                self.patch.lfo_division,
                self.patch.lfo_sync_div,
            )
        } else {
            let lfo = &self.patch.extra_lfos[slot - 1];
            (lfo.rate, lfo.rate_x10, lfo.sync, lfo.division, lfo.sync_div)
        };
        if sync {
            if let Some(LfoRateState::SyncGrid(grid)) = self.patch.lfo_rate_states[slot] {
                return LfoClockRate::Grid {
                    grid,
                    beats_per_second: self.tempo / 60.0,
                };
            }
            LfoClockRate::Synced {
                hz: synced_lfo_rate(self.tempo, division, sync_div),
            }
        } else {
            let hz = free_lfo_rate(hz, false);
            if self.patch.lfo_rate_states[slot] == Some(LfoRateState::NormalizedFree) {
                LfoClockRate::normalized_free(hz, x10)
            } else {
                LfoClockRate::Free { hz, x10 }
            }
        }
    }

    fn lfo_shape_type(&self, index: usize) -> LfoShapeType {
        if index == 0 {
            self.patch.lfo_shape_type
        } else {
            self.patch.extra_lfos[index - 1].shape_type
        }
    }

    fn lfo_start_phase(&self, index: usize) -> f64 {
        if index == 0 {
            self.patch.lfo_phase
        } else {
            self.patch.extra_lfos[index - 1].phase
        }
    }

    fn step_rate(&self) -> f64 {
        if self.patch.step_sync {
            const BEATS_PER_STEP: [f64; 6] = [0.25, 0.5, 1.0, 2.0, 4.0, 8.0];
            self.tempo / 60.0 / BEATS_PER_STEP[self.patch.step_division.min(5)]
        } else {
            self.patch.step_rate
        }
    }

    fn advance_lfo_random(&mut self) {
        self.lfo_random_state ^= self.lfo_random_state << 13;
        self.lfo_random_state ^= self.lfo_random_state >> 7;
        self.lfo_random_state ^= self.lfo_random_state << 17;
        self.lfo_hold_value = self.lfo_random_state as f64 / u64::MAX as f64;
    }

    fn advance_extra_lfo_random(&mut self, index: usize) {
        let mut state = self.extra_lfo_random_states[index];
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        self.extra_lfo_random_states[index] = state;
        self.extra_lfo_hold_values[index] = state as f64 / u64::MAX as f64;
    }

    /// Restart one LFO's fade-in, one-pole memories and generator after a phase reset.
    fn reset_lfo_runtime(&mut self, index: usize) {
        let shape_type = self.lfo_shape_type(index);
        let seed = lfo_chaos_seed(index);
        if index == 0 {
            if shape_type == LfoShapeType::RandomHold {
                self.lfo_random_state = lfo_random_seed(0);
                self.lfo_hold_value = 0.5;
            }
        } else if shape_type == LfoShapeType::RandomHold {
            self.extra_lfo_random_states[index - 1] = lfo_random_seed(index);
            self.extra_lfo_hold_values[index - 1] = 0.5;
        }
        let runtime = &mut self.lfo_runtime[index];
        runtime.age = 0.0;
        runtime.output = 0.5;
        runtime.smooth_state = 0.5;
        runtime.path_y =
            if shape_type == LfoShapeType::Path && self.patch.lfo_path_y[index].is_some() {
                0.5
            } else {
                0.0
            };
        runtime.chaos = seed;
        runtime.chaos_curr = chaos_step(shape_type, &mut runtime.chaos);
        runtime.chaos_next = chaos_step(shape_type, &mut runtime.chaos);
        runtime.chaos_phase = 0;
    }

    /// LFO sources in the compiled voice and FX routes, plus direct vibrato.
    fn used_lfo_lanes(&self) -> u16 {
        let sources = self.active_source_mask | self.fx_mod_source_mask;
        // Extra LFOs are nine adjacent bits in the modulation-source mask.
        const { assert!(ModSource::Lfo10 as u32 == ModSource::Lfo2 as u32 + 8) };
        let extra_lfos = (sources >> ModSource::Lfo2 as u32) as u16 & (ALL_LFO_LANES >> 1);
        let first_lfo =
            sources & (1 << ModSource::Lfo as u32) != 0 || self.patch.lfo_pitch_cents != 0.0;
        let path_lfos = (sources >> ModSource::LfoY as u32) as u16 & ALL_LFO_LANES;
        (extra_lfos << 1) | first_lfo as u16 | path_lfos
    }

    /// A fixed offline program cannot enable a dormant filter or LFO route.
    fn prepare_fixed_render(&mut self) {
        self.lfo_lanes = self.used_lfo_lanes();
        self.prepare_disabled_filter2 = false;
        let sources = self.active_source_mask | self.fx_mod_source_mask;
        // Keep both primary and auxiliary route sources, including the rack's.
        self.aux_envelopes = 0b001
            | (u8::from(sources & (1 << ModSource::Env3 as u32) != 0) << 1)
            | (u8::from(sources & (1 << ModSource::Env4 as u32) != 0) << 2);
        // Only a fixed offline patch can prove that these optional paths
        // stay disconnected for the complete lifetime of its voices.
        self.fixed_oscillators = self.compiled_mod_route_count == 0
            && self.cross_oscillator_sources == 0
            && self.compiled_fx_mod_route_count == 0
            && self.sample_player.is_none()
            && self.sampled_oscillators == [false; 3]
            && self.arpeggiators.is_none()
            && self.patch.source_filter_routes.is_none()
            && self.patch.voice_fx_routing.is_none()
            && self.patch.oscillator_key_zones.is_none()
            && !self.patch.amp_env_bypass.iter().any(|&bypass| bypass)
            && !self.macro_modulation.has_per_voice()
            && self
                .patch
                .waveforms()
                .iter()
                .all(|waveform| !matches!(waveform, Waveform::Granular | Waveform::Spectral))
            && self.voice_controls.oscillator_c_level == 0.0
            && !self.patch.filter2_enabled;
    }

    /// Shape each running LFO for the current sample.
    fn update_lfo_runtime(&mut self, inv_sample_rate: f64, increments: &[u64; 11], mut lanes: u16) {
        self.update_lfo_point_modulation();
        let control_offsets = if self.lfo_control_modulation.is_active() {
            let sources = self.global_modulation_sources(self.lfo_control_modulation.source_mask());
            self.lfo_control_modulation
                .evaluate(&self.compiled_mod_routes, &sources)
        } else {
            [[0.0; 3]; 10]
        };
        let sr = (1.0 / inv_sample_rate.max(f64::MIN_POSITIVE)).max(1.0);
        while lanes != 0 {
            let index = lanes.trailing_zeros() as usize;
            lanes &= lanes - 1;
            // Straight triangles still advance all state. A live edit can
            // enable a fade or smoothing on the following frame.
            let runtime = &mut self.lfo_runtime[index];
            let first_frame = runtime.age == 0.0;
            runtime.age += inv_sample_rate;
            if runtime.direct_triangle {
                let phase = if index == 0 {
                    self.lfo_phase
                } else {
                    self.extra_lfo_phases[index - 1]
                };
                runtime.output = triangle_value(phase);
                runtime.smooth_state = runtime.output;
                runtime.path_y = 0.0;
                continue;
            }
            let (shape_type, raw_phase, hold, rise, base_delay, bend, base_smooth) = if index == 0 {
                (
                    self.patch.lfo_shape_type,
                    self.lfo_phase,
                    self.lfo_hold_value,
                    self.patch.lfo_rise,
                    self.patch.lfo_delay,
                    self.patch.lfo_bend,
                    self.patch.lfo_smooth,
                )
            } else {
                let settings = &self.patch.extra_lfos[index - 1];
                (
                    settings.shape_type,
                    self.extra_lfo_phases[index - 1],
                    self.extra_lfo_hold_values[index - 1],
                    settings.rise,
                    settings.delay,
                    settings.bend,
                    settings.smooth,
                )
            };
            let [phase_offset, smooth_offset, delay_offset] = control_offsets[index];
            let phase = if phase_offset != 0.0 {
                (raw_phase + phase_offset).rem_euclid(1.0)
            } else {
                raw_phase
            };
            let delay = if delay_offset != 0.0 {
                (base_delay + delay_offset * 5.0).clamp(0.0, 5.0)
            } else {
                base_delay
            };
            let shape = if index == 0 {
                &self.patch.lfo_shape
            } else {
                &self.patch.extra_lfos[index - 1].shape
            };
            let phase = warp_lfo_phase(phase, bend);
            let second = self.patch.lfo_path_y[index]
                .as_ref()
                .filter(|_| shape_type == LfoShapeType::Path);
            let offsets = self.lfo_point_modulation.moves_lane(index).then(|| {
                self.lfo_point_modulation
                    .shape(&self.patch.lfo_point_assignments, index)
            });
            let offsets = offsets.as_ref().filter(|offsets| offsets.is_active());
            let shaped = match shape_type {
                LfoShapeType::Path if second.is_some() => {
                    path_shape_value_with(shape, phase, offsets, LfoPointAxis::X)
                }
                LfoShapeType::Curve if offsets.is_some() => {
                    curve_shape_value_with(shape, phase, offsets)
                }
                // A three-point path uses the same linear segments as a
                // straight curve. Keep the exact interpolation order at 0.5.
                LfoShapeType::Curve | LfoShapeType::Path if self.lfo_runtime[index].triangle => {
                    triangle_value(phase)
                }
                LfoShapeType::Curve => curve_shape_value(shape, phase),
                LfoShapeType::Path => path_shape_value(shape, phase),
                LfoShapeType::ChaosA | LfoShapeType::ChaosB => {
                    let runtime = &mut self.lfo_runtime[index];
                    runtime.advance_chaos(shape_type, increments[index], 1);
                    runtime.chaos_output()
                }
                LfoShapeType::RandomHold => hold.clamp(0.0, 1.0),
            };
            let runtime = &mut self.lfo_runtime[index];
            // Fade around the midpoint, so a starting LFO sits at neutral 0.5.
            let fade = lfo_fade(runtime.age, delay, rise);
            // Start both coordinates at the authored point. Smoothing the
            // reset sentinel would introduce a glide from the centre.
            let smooth = if first_frame && second.is_some() {
                1.0
            } else if smooth_offset != 0.0 {
                smoothing_coefficient(
                    (base_smooth + smooth_offset).clamp(0.0, 1.0),
                    MAX_LFO_SMOOTH_SECONDS,
                    sr,
                )
            } else {
                runtime.smooth_coeff
            };
            if let Some(second) = second {
                let value = path_shape_value_with(second, phase, offsets, LfoPointAxis::Y);
                let target = 0.5 + (value - 0.5) * fade;
                runtime.path_y += (target - runtime.path_y) * smooth;
            } else {
                runtime.path_y = 0.0;
            }
            let faded = if fade >= 1.0 {
                shaped
            } else if fade <= 0.0 {
                0.5
            } else {
                0.5 + (shaped - 0.5) * fade
            };
            if smooth >= 1.0 {
                runtime.smooth_state = faded;
                runtime.output = faded;
            } else {
                runtime.smooth_state += (faded - runtime.smooth_state) * smooth;
                runtime.output = runtime.smooth_state;
            }
        }
    }

    pub fn next_stereo(&mut self, sample_rate: u32) -> [f32; 2] {
        let frame = self.next_stereo_before_master(sample_rate);
        self.apply_master(frame)
    }

    fn next_stereo_before_master(&mut self, sample_rate: u32) -> [f64; 2] {
        let frame = if self.fixed_oscillators {
            self.voice_frame::<true>(sample_rate)
        } else {
            self.voice_frame::<false>(sample_rate)
        };
        if self.patch.voice_fx_routing.is_some() {
            self.fx_chain.process_with_sends(
                frame.rack,
                frame.sends,
                frame.direct,
                f64::from(sample_rate),
            )
        } else if self.fx_chain.is_active() {
            self.fx_chain
                .process(frame.rack[0], frame.rack[1], f64::from(sample_rate))
        } else {
            frame.rack
        }
    }

    fn voice_frame<const FIXED: bool>(&mut self, sample_rate: u32) -> VoiceFxFrame {
        self.rendered_frames = self.rendered_frames.wrapping_add(1);
        if !FIXED && self.arpeggiators.is_some() {
            if self.arp_sample_rate != sample_rate {
                for arp in self.arpeggiators.as_mut().unwrap() {
                    arp.set_clock(self.tempo, sample_rate);
                }
                self.arp_sample_rate = sample_rate;
            }
            for channel in 0..16 {
                let events = self.arpeggiators.as_mut().unwrap()[channel].tick();
                for event in events.into_iter().flatten() {
                    match event {
                        arpeggiator::ArpEvent::On(note, velocity) => {
                            self.voice_note_on(channel as u8, note, velocity)
                        }
                        arpeggiator::ArpEvent::Off(note) => {
                            self.voice_note_off(channel as u8, note)
                        }
                    }
                }
            }
        }
        let sr = sample_rate as f64;
        if self.envelope_steps_sample_rate != sample_rate {
            self.rebuild_envelope_steps(sample_rate);
        }
        if self.render_sample_rate != sample_rate {
            self.render_sample_rate = sample_rate;
            self.inv_sample_rate = 1.0 / sr;
            self.noise_hp_coeff = 1.0 - (-std::f64::consts::TAU * NOISE_HP_HZ / sr).exp();
            // 1 kHz pivot for procedural noise tilt (dark..bright).
            self.noise_tilt_coeff = 1.0 - (-std::f64::consts::TAU * 1000.0 / sr).exp();
            self.glide_coefficient = Voice::glide_coefficient(self.patch.glide_time, sr);
        }
        let inv_sr = self.inv_sample_rate;
        let noise_hp_coeff = self.noise_hp_coeff;
        let noise_tilt_coeff = self.noise_tilt_coeff;
        if self.modulator_increments_sample_rate != sample_rate {
            self.rebuild_modulator_increments(sample_rate);
        }
        let increments = self.current_modulator_increments(inv_sr);
        self.update_lfo_runtime(inv_sr, &increments, self.lfo_lanes);
        // FX parameters are global and evaluated at control rate. The rack
        // itself still runs per sample; only its parameter values step.
        if !FIXED && self.compiled_fx_mod_route_count > 0 && self.fx_chain.is_active() {
            if self.fx_mod_countdown == 0 {
                self.apply_fx_modulation();
                self.fx_mod_countdown = FX_MOD_CONTROL_INTERVAL - 1;
            } else {
                self.fx_mod_countdown -= 1;
            }
        }
        let mut left = 0.0;
        let mut right = 0.0;
        let mut buses = VoiceFxFrame::default();
        // Routes read a unipolar source. Direct vibrato uses its centred value.
        let lfo_pitch =
            (2.0 * self.lfo_runtime[0].output - 1.0) * self.patch.lfo_pitch_cents / 100.0;
        let per_voice_macros = !FIXED && self.macro_modulation.has_per_voice();
        let per_voice_lfo_lanes = if FIXED {
            0
        } else {
            self.lfo_rate_modulation.per_voice_lanes()
        };
        let macro_base = if per_voice_macros {
            MacroModulation::base(&self.patch)
        } else {
            [0.0; 8]
        };
        let has_amp_env_bypass = !FIXED && self.patch.amp_env_bypass.iter().any(|&bypass| bypass);
        let step = if (self.audio_source_mask
            | self.envelope_source_mask
            | self.macro_modulation.per_voice_source_mask())
            & (1 << ModSource::Step as u32)
            != 0
        {
            step_value_at(
                &self.patch.step_values,
                self.step_phase,
                self.patch.step_smoothing,
            )
        } else {
            0.0
        };
        // Sample voices are grouped by owning synth voice so each group is
        // filtered and enveloped once, below.
        let mut sample_owner_count = 0;
        let global_tuning = self.patch.tuning_transpose + self.patch.tuning_fine_cents / 100.0;
        let reference_ratio = self.patch.tuning_reference_hz / TUNING_REFERENCE_HZ.default;
        let tuned_samples = !FIXED
            && self.sample_player.is_some()
            && (self.pitch_modulated
                || self.oscillator_pitch_modulated
                || global_tuning != 0.0
                || reference_ratio != 1.0);
        if !FIXED
            && !tuned_samples
            && let Some(player) = &mut self.sample_player
        {
            sample_owner_count = player.next_owned_stereo(sample_rate, &mut self.sample_scratch);
        }
        let prepare_filter2 =
            !FIXED && (self.patch.filter2_enabled || self.prepare_disabled_filter2);
        let waveforms = self.patch.waveforms();
        let cross_sources = self.cross_oscillator_sources;
        let fixed_pitch_slots = std::array::from_fn(|slot| {
            waveforms[slot] == Waveform::Wavetable && !self.patch.oscillator_pitch_track[slot]
        });
        let has_source_oscillator = !FIXED
            && waveforms
                .iter()
                .any(|waveform| matches!(waveform, Waveform::Granular | Waveform::Spectral));
        let unison_detune_slots = if has_source_oscillator && self.unison_detune_slots != 0 {
            waveforms.iter().enumerate().fold(
                self.unison_detune_slots,
                |slots, (index, waveform)| {
                    if matches!(waveform, Waveform::Granular | Waveform::Spectral) {
                        slots & !(1 << index)
                    } else {
                        slots
                    }
                },
            )
        } else {
            self.unison_detune_slots
        };
        let mut expired = false;
        let matrix_sources = VoiceModulationSources {
            lfos: &self.lfo_runtime,
            macros: &self.macro_modulation.values,
            mod_wheel: &self.mod_wheel,
            step,
        };
        for voice in &mut self.voices {
            if per_voice_lfo_lanes != 0 {
                // Advance per-voice LFO lanes driven by per-voice sources (e.g. velocity,
                // keytrack, envelopes) independently on each voice without heap allocation.
                let mask = self.lfo_rate_modulation.per_voice_source_mask()
                    | if per_voice_macros {
                        self.macro_modulation.per_voice_source_mask()
                    } else {
                        0
                    };
                let mut pv_sources = matrix_sources.values(mask, voice);
                if per_voice_macros {
                    self.macro_modulation.apply_for_fx_snapshot(
                        macro_base,
                        &mut pv_sources,
                        &self.compiled_mod_routes,
                    );
                }
                let voice_inc = self.lfo_rate_modulation.voice_increments(
                    &increments,
                    &self.compiled_mod_routes,
                    &pv_sources,
                    &mut voice.route_slew,
                    inv_sr,
                );
                let mut pending = per_voice_lfo_lanes;
                while pending != 0 {
                    let slot = pending.trailing_zeros() as usize;
                    pending &= pending - 1;
                    let (shape_type, shape, rise, delay, bend) = if slot == 0 {
                        (
                            self.patch.lfo_shape_type,
                            &self.patch.lfo_shape,
                            self.patch.lfo_rise,
                            self.patch.lfo_delay,
                            self.patch.lfo_bend,
                        )
                    } else {
                        let s = &self.patch.extra_lfos[slot - 1];
                        (s.shape_type, &s.shape, s.rise, s.delay, s.bend)
                    };
                    let rt = &mut voice.lfo_runtime[slot];
                    let first_frame = rt.age == 0.0;
                    if first_frame {
                        rt.triangle = self.lfo_runtime[slot].triangle;
                        rt.smooth_coeff = self.lfo_runtime[slot].smooth_coeff;
                        let start = if slot == 0 {
                            self.patch.lfo_phase / 360.0
                        } else {
                            self.patch.extra_lfos[slot - 1].phase / 360.0
                        };
                        voice.lfo_phase_accumulators[slot] = phase_accumulator(start);
                        voice.lfo_phases[slot] =
                            phase_from_accumulator(voice.lfo_phase_accumulators[slot]);
                    }
                    rt.age += inv_sr;
                    let phase = warp_lfo_phase(voice.lfo_phases[slot], bend);
                    let second = self.patch.lfo_path_y[slot]
                        .as_ref()
                        .filter(|_| shape_type == LfoShapeType::Path);
                    let shaped = match shape_type {
                        LfoShapeType::Path if second.is_some() => {
                            path_shape_value_with(shape, phase, None, LfoPointAxis::X)
                        }
                        LfoShapeType::Curve | LfoShapeType::Path if rt.triangle => {
                            triangle_value(phase)
                        }
                        LfoShapeType::Curve => curve_shape_value(shape, phase),
                        LfoShapeType::Path => path_shape_value(shape, phase),
                        LfoShapeType::ChaosA | LfoShapeType::ChaosB => {
                            rt.advance_chaos(shape_type, voice_inc[slot], 1);
                            rt.chaos_output()
                        }
                        LfoShapeType::RandomHold => voice.lfo_hold_values[slot].clamp(0.0, 1.0),
                    };
                    let fade = lfo_fade(rt.age, delay, rise);
                    let smooth = if first_frame && second.is_some() {
                        1.0
                    } else {
                        rt.smooth_coeff
                    };
                    if let Some(second) = second {
                        let y_val = path_shape_value_with(second, phase, None, LfoPointAxis::Y);
                        let target = 0.5 + (y_val - 0.5) * fade;
                        rt.path_y += (target - rt.path_y) * smooth;
                    } else {
                        rt.path_y = 0.0;
                    }
                    let faded = if fade >= 1.0 {
                        shaped
                    } else if fade <= 0.0 {
                        0.5
                    } else {
                        0.5 + (shaped - 0.5) * fade
                    };
                    if smooth >= 1.0 {
                        rt.smooth_state = faded;
                        rt.output = faded;
                    } else {
                        rt.smooth_state += (faded - rt.smooth_state) * smooth;
                        rt.output = rt.smooth_state;
                    }
                    let (next_acc, wrapped) =
                        voice.lfo_phase_accumulators[slot].overflowing_add(voice_inc[slot]);
                    voice.lfo_phase_accumulators[slot] = next_acc;
                    voice.lfo_phases[slot] = phase_from_accumulator(next_acc);
                    if wrapped && shape_type == LfoShapeType::RandomHold {
                        let state = &mut voice.lfo_random_states[slot];
                        *state = state
                            .wrapping_mul(6_364_136_223_846_793_005)
                            .wrapping_add(1_442_695_040_888_963_407);
                        voice.lfo_hold_values[slot] =
                            ((*state >> 11) as f64) * (1.0 / ((1u64 << 53) as f64));
                    }
                }
            }
            let modulated_steps;
            let envelope_steps = if !FIXED && self.envelope_route_group_count != 0 {
                // Envelope-to-envelope routes read the previous frame, so a
                // feedback cycle has a causal sample of delay.
                let mask = if per_voice_macros {
                    self.envelope_source_mask | self.macro_modulation.per_voice_source_mask()
                } else {
                    self.envelope_source_mask
                };
                let mut sources = matrix_sources.values(mask, voice);
                if per_voice_macros {
                    self.macro_modulation.apply_for_fx_snapshot(
                        macro_base,
                        &mut sources,
                        &self.compiled_mod_routes,
                    );
                }
                let mut offsets = [[0.0; 4]; 4];
                for group in &self.envelope_route_groups[..self.envelope_route_group_count] {
                    let route = &self.compiled_mod_routes[group.route.first as usize];
                    let value = group.route.value(route, &sources, &mut voice.route_slew);
                    for _ in 0..group.route.len {
                        offsets[group.envelope][group.control] += value;
                    }
                }
                modulated_steps =
                    self.envelope_modulation
                        .steps(voice, self.envelope_steps, offsets, sr);
                &modulated_steps
            } else {
                &self.envelope_steps
            };
            if !voice.tick_envelopes::<FIXED>(
                envelope_steps,
                &self.envelope_curves,
                self.aux_envelopes,
            ) {
                expired = true;
                continue;
            }
            if has_amp_env_bypass && voice.amplitude_stage == EnvStage::Release {
                // 5 ms linear de-click fade on note-off for continuous sources that bypass Env 1.
                voice.bypass_release_gain = (voice.bypass_release_gain - inv_sr / 0.005).max(0.0);
            }
            expired |= voice.amplitude_stage == EnvStage::Release && voice.amplitude_level <= 0.0;
            let mut bend = voice.pitch_bend * self.mpe_bend_range;
            if let Some(master) = self.mpe_master[usize::from(voice.channel.min(15))] {
                bend += self.pitch_bend[usize::from(master)] * DEFAULT_BEND_RANGE_SEMITONES;
            }
            let filter_model_changed = voice.filter_coefficients.model != self.patch.filter_model;
            let filter2_model_changed =
                prepare_filter2 && voice.filter2_coefficients.model != self.patch.filter2_model;
            let refresh_filter = filter_model_changed
                || filter2_model_changed
                || !voice.filter_coefficients_valid
                || voice.filter_sample_rate != sample_rate
                || (self.filter_modulated && voice.filter_coefficient_age == 0);
            let expressive_pressure = voice.note_expression.pressure.max(voice.channel_pressure);
            // The starting cutoff only contributes on coefficient refreshes.
            // Keep it before the matrix additions to preserve their rounding.
            let shared_cutoff_octaves = if refresh_filter {
                self.patch.filter_envelope_amount * voice.filter_level
                    + (voice.note_expression.brightness.unwrap_or(0.5) - 0.5) * 4.0
                    + expressive_pressure * 1.5
            } else {
                0.0
            };
            let mut cutoff_octaves = shared_cutoff_octaves;
            let mut pitch_semitones = bend + lfo_pitch + voice.note_expression.tuning;
            let mut matrix_pitch = 0.0;
            let mut sub_pitch = 0.0;
            let mut sub_fine = 0.0;
            let mut sub_pan = self.patch.sub_pan;
            let mut noise_pan = self.patch.noise_pan;
            let mut controls = self.voice_controls;
            // Source-oscillator offsets, indexed by oscillator A/B/C.
            let mut source_density = [0.0f64; 3];
            let mut source_position = [0.0f64; 3];
            let mut source_morph = [0.0f64; 3];
            let mut source_morph2 = [0.0f64; 3];
            let mut source_bend = [0.0f64; 3];
            let mut voice_amp = self.patch.voice_amp * MAX_VOICE_AMP;
            let mut send_offsets: Option<SendLevels> = None;
            let mut oscillator_modulation = OscillatorModulation::default();
            if !FIXED && self.route_group_count != 0 {
                let mask = if per_voice_macros {
                    self.audio_source_mask | self.macro_modulation.per_voice_source_mask()
                } else {
                    self.audio_source_mask
                };
                let mut source_values = matrix_sources.values(mask, voice);
                if per_voice_lfo_lanes != 0 {
                    const LFO_X: [ModSource; 10] = [
                        ModSource::Lfo,
                        ModSource::Lfo2,
                        ModSource::Lfo3,
                        ModSource::Lfo4,
                        ModSource::Lfo5,
                        ModSource::Lfo6,
                        ModSource::Lfo7,
                        ModSource::Lfo8,
                        ModSource::Lfo9,
                        ModSource::Lfo10,
                    ];
                    const LFO_Y: [ModSource; 10] = [
                        ModSource::LfoY,
                        ModSource::Lfo2Y,
                        ModSource::Lfo3Y,
                        ModSource::Lfo4Y,
                        ModSource::Lfo5Y,
                        ModSource::Lfo6Y,
                        ModSource::Lfo7Y,
                        ModSource::Lfo8Y,
                        ModSource::Lfo9Y,
                        ModSource::Lfo10Y,
                    ];
                    let mut pending = per_voice_lfo_lanes;
                    while pending != 0 {
                        let slot = pending.trailing_zeros() as usize;
                        pending &= pending - 1;
                        source_values[LFO_X[slot] as usize] = voice.lfo_runtime[slot].output;
                        source_values[LFO_Y[slot] as usize] = voice.lfo_runtime[slot].path_y;
                    }
                }
                if per_voice_macros {
                    self.macro_modulation.apply_for_voice(
                        macro_base,
                        &mut source_values,
                        &self.compiled_mod_routes,
                        &self.active_mod_routes,
                        &mut voice.route_slew,
                    );
                }
                for group in &self.route_groups[..self.route_group_count] {
                    let route = &self.compiled_mod_routes[group.first as usize];
                    let value = group.value(route, &source_values, &mut voice.route_slew);
                    for _ in 0..group.len {
                        match route.destination {
                            ModDestination::VoiceSend(target) => {
                                send_offsets.get_or_insert_default()[target.tap_index()]
                                    [target.bus_index()] += value;
                            }
                            ModDestination::FilterCutoff => cutoff_octaves += value,
                            ModDestination::Pitch => {
                                pitch_semitones += value;
                                matrix_pitch += value;
                            }
                            ModDestination::SubPitch => sub_pitch += value,
                            ModDestination::SubFineTune => sub_fine += value,
                            ModDestination::SubPan => sub_pan += value,
                            ModDestination::NoisePan => noise_pan += value,
                            ModDestination::OscillatorMix => controls.oscillator_mix += value,
                            ModDestination::Resonance => controls.resonance += value,
                            ModDestination::StereoWidth => controls.stereo_width += value,
                            ModDestination::PulseWidthA => controls.pulse_width_a += value,
                            ModDestination::RingModLevel => controls.ring_mod_level += value,
                            ModDestination::WavetablePositionA => {
                                controls.wavetable_position_a += value
                            }
                            ModDestination::OscillatorBTuning => {
                                controls.oscillator_b_tuning += value
                            }
                            ModDestination::FilterDrive => controls.filter_drive += value,
                            ModDestination::OscillatorCLevel => {
                                controls.oscillator_c_level += value
                            }
                            ModDestination::WavetablePositionB => {
                                controls.wavetable_position_b += value
                            }
                            ModDestination::WavetablePositionC => {
                                controls.wavetable_position_c += value
                            }
                            ModDestination::Filter2Cutoff => {
                                controls.filter2_cutoff_octaves += value
                            }
                            ModDestination::FilterVariation => controls.filter_variation += value,
                            ModDestination::Filter2Variation => controls.filter2_variation += value,
                            ModDestination::Filter2Resonance => controls.filter2_resonance += value,
                            ModDestination::Filter2Drive => controls.filter2_drive += value,
                            ModDestination::OscillatorALevel => {
                                controls.oscillator_a_level += value
                            }
                            ModDestination::NoiseLevel => controls.noise_level += value,
                            ModDestination::NoiseColor => controls.noise_color += value,
                            ModDestination::SubLevel => controls.sub_level += value,
                            ModDestination::FilterWet => controls.filter_wet += value,
                            ModDestination::Filter2Wet => controls.filter2_wet += value,
                            ModDestination::FilterOutputLevel => {
                                controls.filter_output_level += value
                            }
                            ModDestination::Filter2OutputLevel => {
                                controls.filter2_output_level += value
                            }
                            // VoiceAmp's centre is 0.5; a bipolar route spans
                            // half the range, a unipolar route the full range.
                            ModDestination::VoiceAmp => {
                                voice_amp += if route.bipolar { value } else { value * 2.0 }
                            }
                            ModDestination::WarpAmountA => controls.warp_a += value,
                            ModDestination::WarpAmountB => controls.warp_b += value,
                            ModDestination::WarpAmountC => controls.warp_c += value,
                            ModDestination::Warp2AmountA => {
                                controls.warp2_a += value;
                                source_morph2[0] += value;
                            }
                            ModDestination::Warp2AmountB => {
                                controls.warp2_b += value;
                                source_morph2[1] += value;
                            }
                            ModDestination::Warp2AmountC => {
                                controls.warp2_c += value;
                                source_morph2[2] += value;
                            }
                            ModDestination::SourceDensityA => source_density[0] += value,
                            ModDestination::SourceDensityB => source_density[1] += value,
                            ModDestination::SourceDensityC => source_density[2] += value,
                            ModDestination::SourcePositionA => source_position[0] += value,
                            ModDestination::SourcePositionB => source_position[1] += value,
                            ModDestination::SourcePositionC => source_position[2] += value,
                            ModDestination::SourceMorphA => source_morph[0] += value,
                            ModDestination::SourceMorphB => source_morph[1] += value,
                            ModDestination::SourceMorphC => source_morph[2] += value,
                            ModDestination::SourceBendA => source_bend[0] += value,
                            ModDestination::SourceBendB => source_bend[1] += value,
                            ModDestination::SourceBendC => source_bend[2] += value,
                            ModDestination::OscillatorAPitch => {
                                oscillator_modulation.pitch[0] += value
                            }
                            ModDestination::OscillatorBPitch => {
                                oscillator_modulation.pitch[1] += value
                            }
                            ModDestination::OscillatorCPitch => {
                                oscillator_modulation.pitch[2] += value
                            }
                            ModDestination::OscillatorAFineTune => {
                                oscillator_modulation.fine[0] += value
                            }
                            ModDestination::OscillatorBFineTune => {
                                oscillator_modulation.fine[1] += value
                            }
                            ModDestination::OscillatorCFineTune => {
                                oscillator_modulation.fine[2] += value
                            }
                            ModDestination::OscillatorAPan => oscillator_modulation.pan[0] += value,
                            ModDestination::OscillatorBPan => oscillator_modulation.pan[1] += value,
                            ModDestination::OscillatorCPan => oscillator_modulation.pan[2] += value,
                            ModDestination::OscillatorADetune => {
                                oscillator_modulation.detune[0] += value
                            }
                            ModDestination::OscillatorBDetune => {
                                oscillator_modulation.detune[1] += value
                            }
                            ModDestination::OscillatorCDetune => {
                                oscillator_modulation.detune[2] += value
                            }
                            ModDestination::OscillatorHzOffset(slot) => {
                                if let Some(offset) =
                                    oscillator_modulation.hz.get_mut(slot as usize)
                                {
                                    *offset += value;
                                }
                            }
                            // Global routes run before the voice matrix.
                            ModDestination::Macro1Value
                            | ModDestination::Macro2Value
                            | ModDestination::Macro3Value
                            | ModDestination::Macro4Value
                            | ModDestination::Macro5Value
                            | ModDestination::Macro6Value
                            | ModDestination::Macro7Value
                            | ModDestination::Macro8Value
                            | ModDestination::Lfo1Rate
                            | ModDestination::Lfo2Rate
                            | ModDestination::Lfo3Rate
                            | ModDestination::Lfo4Rate
                            | ModDestination::Lfo5Rate
                            | ModDestination::Lfo6Rate
                            | ModDestination::Lfo7Rate
                            | ModDestination::Lfo8Rate
                            | ModDestination::Lfo9Rate
                            | ModDestination::Lfo10Rate
                            | ModDestination::Lfo1Phase
                            | ModDestination::Lfo2Phase
                            | ModDestination::Lfo3Phase
                            | ModDestination::Lfo4Phase
                            | ModDestination::Lfo5Phase
                            | ModDestination::Lfo6Phase
                            | ModDestination::Lfo7Phase
                            | ModDestination::Lfo8Phase
                            | ModDestination::Lfo9Phase
                            | ModDestination::Lfo10Phase
                            | ModDestination::Lfo1Smooth
                            | ModDestination::Lfo2Smooth
                            | ModDestination::Lfo3Smooth
                            | ModDestination::Lfo4Smooth
                            | ModDestination::Lfo5Smooth
                            | ModDestination::Lfo6Smooth
                            | ModDestination::Lfo7Smooth
                            | ModDestination::Lfo8Smooth
                            | ModDestination::Lfo9Smooth
                            | ModDestination::Lfo10Smooth
                            | ModDestination::Lfo1Delay
                            | ModDestination::Lfo2Delay
                            | ModDestination::Lfo3Delay
                            | ModDestination::Lfo4Delay
                            | ModDestination::Lfo5Delay
                            | ModDestination::Lfo6Delay
                            | ModDestination::Lfo7Delay
                            | ModDestination::Lfo8Delay
                            | ModDestination::Lfo9Delay
                            | ModDestination::Lfo10Delay
                            | ModDestination::LfoPointBus(_) => {
                                debug_assert!(false, "global route in the voice matrix");
                            }
                            // Envelope routes run before their stages advance.
                            ModDestination::Env1Attack
                            | ModDestination::Env1Decay
                            | ModDestination::Env1Sustain
                            | ModDestination::Env1Release
                            | ModDestination::Env2Attack
                            | ModDestination::Env2Decay
                            | ModDestination::Env2Sustain
                            | ModDestination::Env2Release
                            | ModDestination::Env3Attack
                            | ModDestination::Env3Decay
                            | ModDestination::Env3Sustain
                            | ModDestination::Env3Release
                            | ModDestination::Env4Attack
                            | ModDestination::Env4Decay
                            | ModDestination::Env4Sustain
                            | ModDestination::Env4Release => {
                                debug_assert!(false, "envelope route in the audio matrix");
                            }
                        }
                    }
                }
                // +6 dB: a `VoiceAmp` route is a gain stage, and one route may
                // not carry a macro past the instrument headroom on its own.
                voice_amp = voice_amp.clamp(0.0, MAX_VOICE_AMP);
                if self.dynamic_voice_controls {
                    controls.clamp();
                }
            }
            // Zoning follows the note's attack velocity and gates the result
            // of the matrix, including routes that raise a zero base level.
            if let Some(zones) = self.patch.oscillator_velocity_zones {
                let velocity = (voice.velocity * 127.0).round() as u8;
                let [a, b, c] = zones.map(|zone| (zone.min..=zone.max).contains(&velocity));
                if !a {
                    controls.oscillator_a_level = 0.0;
                }
                if !b {
                    controls.oscillator_mix = 0.0;
                }
                if !c {
                    controls.oscillator_c_level = 0.0;
                }
                if !a || !b {
                    controls.ring_mod_level = 0.0;
                }
            }
            // Key zones gate each oscillator after matrix level modulation so a muted
            // out-of-range split cannot be resurrected by an envelope or macro route.
            if let Some(zones) = self.patch.oscillator_key_zones {
                let [a, b, c, n, s] = zones.map(|zone| (zone.min..=zone.max).contains(&voice.note));
                if !a {
                    controls.oscillator_a_level = 0.0;
                }
                if !b {
                    controls.oscillator_mix = 0.0;
                }
                if !c {
                    controls.oscillator_c_level = 0.0;
                }
                if !n {
                    controls.noise_level = 0.0;
                }
                if !s {
                    controls.sub_level = 0.0;
                }
                if !a || !b {
                    controls.ring_mod_level = 0.0;
                }
            }
            let VoiceControls {
                oscillator_mix,
                resonance,
                stereo_width,
                pulse_width_a,
                ring_mod_level,
                wavetable_position_a,
                oscillator_b_tuning,
                filter_drive,
                filter_variation,
                oscillator_c_level,
                wavetable_position_b,
                wavetable_position_c,
                filter2_cutoff_octaves,
                filter2_resonance,
                filter2_drive,
                filter2_variation,
                oscillator_a_level,
                noise_level,
                noise_color,
                sub_level,
                filter_wet,
                filter2_wet,
                filter_output_level,
                filter2_output_level,
                warp_a,
                warp2_a,
                warp_b,
                warp2_b,
                warp_c,
                warp2_c,
            } = controls;
            let dynamic_warp_a;
            let filter_gain = filter_output_level * filter_output_level;
            let filter2_gain = filter2_output_level * filter2_output_level;
            let warp_a_params = if !FIXED && self.warp_a_modulated {
                dynamic_warp_a = WarpParams::new(
                    self.patch.oscillator_a_warp_mode,
                    warp_a,
                    self.patch.oscillator_a_warp_var,
                    self.patch.oscillator_a_warp2_mode,
                    warp2_a,
                    self.patch.oscillator_a_warp2_var,
                );
                &dynamic_warp_a
            } else {
                &self.warp_a_base
            };
            let dynamic_warp_b;
            let warp_b_params = if !FIXED && self.warp_b_modulated {
                dynamic_warp_b = WarpParams::new(
                    self.patch.oscillator_b_warp_mode,
                    warp_b,
                    self.patch.oscillator_b_warp_var,
                    self.patch.oscillator_b_warp2_mode,
                    warp2_b,
                    self.patch.oscillator_b_warp2_var,
                );
                &dynamic_warp_b
            } else {
                &self.warp_b_base
            };
            let dynamic_warp_c;
            let warp_c_params = if !FIXED && self.warp_c_modulated {
                dynamic_warp_c = WarpParams::new(
                    self.patch.oscillator_c_warp_mode,
                    warp_c,
                    self.patch.oscillator_c_warp_var,
                    self.patch.oscillator_c_warp2_mode,
                    warp2_c,
                    self.patch.oscillator_c_warp2_var,
                );
                &dynamic_warp_c
            } else {
                &self.warp_c_base
            };
            let warp_inputs = [warp_a_params, warp_b_params, warp_c_params];
            let cross_params = (cross_sources != 0).then(|| {
                std::array::from_fn(|carrier| {
                    warp_inputs[carrier]
                        .with_cross_oscillator(carrier, voice.cross_oscillator_history)
                })
            });
            let [warp_a_params, warp_b_params, warp_c_params] = match &cross_params {
                Some([a, b, c]) => [a, b, c],
                None => warp_inputs,
            };
            let target_note = voice.note as f64;
            voice.advance_pitch(self.patch.glide_time, self.glide_coefficient);
            let base = if self.pitch_modulated || voice.pitch_note != target_note {
                voice.frequency_hz = self.patch.tuning_reference_hz
                    * 2f64.powf((voice.pitch_note - 69.0 + pitch_semitones + global_tuning) / 12.0);
                voice.frequency_hz
            } else {
                if !voice.frequency_valid {
                    voice.frequency_hz = self.patch.tuning_reference_hz
                        * 2f64.powf(
                            (target_note - 69.0
                                + bend
                                + voice.note_expression.tuning
                                + global_tuning)
                                / 12.0,
                        );
                    voice.frequency_valid = true;
                }
                voice.frequency_hz
            };
            let [oscillator_a_base, oscillator_b_base, oscillator_c_base] =
                if fixed_pitch_slots == [false; 3] {
                    [base; 3]
                } else {
                    // The fixed oscillator ignores note and glide. Its carrier,
                    // sync clock and wavetable mip selection share this pitch.
                    let fixed_base = self.patch.tuning_reference_hz
                        * 2f64.powf((-69.0 + pitch_semitones + global_tuning) / 12.0);
                    fixed_pitch_slots.map(|fixed| if fixed { fixed_base } else { base })
                };
            let oscillator_b_ratio = if !FIXED && self.oscillator_b_tuning_modulated {
                2f64.powf(oscillator_b_tuning / 12.0)
            } else {
                self.oscillator_b_ratio
            };
            let (oscillator_a_ratio, oscillator_b_ratio, oscillator_c_ratio) =
                if !FIXED && self.oscillator_pitch_modulated {
                    let b_semitones = if self.oscillator_b_tuning_modulated {
                        oscillator_b_tuning
                    } else {
                        self.patch.oscillator_b_semitones
                    };
                    (
                        oscillator_modulation.pitch_ratio(
                            0,
                            self.patch.oscillator_a_semitones,
                            self.oscillator_a_ratio,
                        ),
                        oscillator_modulation.pitch_ratio(1, b_semitones, oscillator_b_ratio),
                        oscillator_modulation.pitch_ratio(
                            2,
                            self.patch.oscillator_c_semitones,
                            self.oscillator_c_ratio,
                        ),
                    )
                } else {
                    (
                        self.oscillator_a_ratio,
                        oscillator_b_ratio,
                        self.oscillator_c_ratio,
                    )
                };
            let frequency = |slot: usize, note_hz, semitone_ratio| {
                if let Some(pitch) = self.patch.note_ratio_pitch[slot]
                    && waveforms[slot] == Waveform::Wavetable
                {
                    pitch.frequency(note_hz, oscillator_modulation.hz[slot], sr)
                } else {
                    note_hz * semitone_ratio
                }
            };
            let oscillator_a_hz = frequency(0, oscillator_a_base, oscillator_a_ratio);
            let oscillator_b_hz = frequency(1, oscillator_b_base, oscillator_b_ratio);
            let oscillator_c_hz = frequency(2, oscillator_c_base, oscillator_c_ratio);
            let increment_b = oscillator_b_hz * inv_sr;
            let sub_ratio = if sub_pitch == 0.0 && sub_fine == 0.0 {
                self.sub_ratio
            } else {
                let fine =
                    (self.patch.sub_fine_cents + sub_fine).clamp(TUNING_FINE.min, TUNING_FINE.max);
                let offset = self.patch.sub_semitones + sub_pitch + fine / 100.0;
                2f64.powf(offset.clamp(NATIVE_PITCH_OFFSET.min, NATIVE_PITCH_OFFSET.max) / 12.0)
            };
            let increment_sub = base * sub_ratio * inv_sr;
            self.last_sub_increment = increment_sub;
            // Oscillator C follows B's single-phase path (no per-oscillator
            // unison stack), but still uses the quality oversampling factor.
            let increment_c = oscillator_c_hz * inv_sr;
            // The sampler already applies the SFZ velocity response, so divide
            // it back out here and let the voice amplitude apply it once.
            let velocity_gain =
                1.0 - self.patch.velocity_to_amp + self.patch.velocity_to_amp * voice.velocity;
            let tuned_frame;
            let sample_frame = if tuned_samples && let Some(player) = &mut self.sample_player {
                // Channel bend is already stored on the sampler voice.
                let common = global_tuning + matrix_pitch + lfo_pitch;
                let ratio = |semitones: f64| {
                    reference_ratio
                        * 2f64.powf(
                            semitones.clamp(NATIVE_PITCH_OFFSET.min, NATIVE_PITCH_OFFSET.max)
                                / 12.0,
                        )
                };
                let common_ratio = ratio(common);
                let slot_ratios = std::array::from_fn(|slot| {
                    let offset = oscillator_modulation.pitch_offset(slot);
                    if offset == 0.0 {
                        common_ratio
                    } else {
                        ratio(common + offset)
                    }
                });
                tuned_frame =
                    player.next_owner_stereo(sample_rate, voice.age, common_ratio, slot_ratios);
                Some(&tuned_frame)
            } else if sample_owner_count == 0 {
                None
            } else {
                self.sample_scratch
                    .iter()
                    .find(|sample| sample.owner == voice.age)
            };
            // Tagged sample layers take ownership even when this note produces
            // no sample. Region tuning and pan supply the sample layer baseline.
            let sampled = if FIXED {
                [false; 3]
            } else {
                self.sampled_oscillators
            };
            let mut source_out = [[0.0f64; 2]; 3];
            let mut source_mono = [0.0f64; 3];
            if sampled != [false; 3]
                && let Some(sample) = sample_frame
            {
                source_out = sample
                    .slots
                    .map(|[left, right]| [left / velocity_gain, right / velocity_gain]);
                for slot in 0..3 {
                    if sampled[slot] {
                        source_mono[slot] = 0.5 * (source_out[slot][0] + source_out[slot][1]);
                    }
                }
            }
            // The continuous source oscillators render through their own engine.
            let mut source_active = sampled;
            if has_source_oscillator {
                for slot in 0..3 {
                    if sampled[slot] {
                        continue;
                    }
                    let audible = match slot {
                        0 => oscillator_a_level > 0.0 || ring_mod_level > 0.0,
                        1 => oscillator_mix > 0.0 || ring_mod_level > 0.0,
                        _ => oscillator_c_level > 0.0,
                    };
                    if !audible && cross_sources & (1 << slot) == 0 {
                        continue;
                    }
                    let root_note = match waveforms[slot] {
                        Waveform::Granular => {
                            self.patch.granular[slot].as_ref().map(|s| s.root_note)
                        }
                        Waveform::Spectral => {
                            self.patch.spectral[slot].as_ref().map(|s| s.root_note)
                        }
                        _ => None,
                    };
                    let Some(root_note) = root_note else {
                        continue;
                    };
                    let root = TUNING_REFERENCE_HZ.default * 2f64.powf((root_note - 69.0) / 12.0);
                    let slot_pitch =
                        [oscillator_a_ratio, oscillator_b_ratio, oscillator_c_ratio][slot];
                    match waveforms[slot] {
                        Waveform::Granular => {
                            let Some(source) = self.sources.granular[slot].as_ref() else {
                                continue;
                            };
                            let Some(settings) = self.patch.granular[slot].as_ref() else {
                                continue;
                            };
                            let pitch_ratio = if settings.pitch_track {
                                base / root.max(1.0e-6)
                            } else {
                                reference_ratio * 2f64.powf((global_tuning + matrix_pitch) / 12.0)
                            } * slot_pitch;
                            let Some(SourceVoice::Granular(engine)) =
                                voice.source_voices[slot].as_deref_mut()
                            else {
                                continue;
                            };
                            let (left, right) = engine.render(
                                source,
                                settings,
                                pitch_ratio,
                                source_density[slot],
                                source_position[slot],
                                sr,
                            );
                            source_out[slot] = [left, right];
                            source_mono[slot] = 0.5 * (left + right);
                            source_active[slot] = true;
                        }
                        Waveform::Spectral => {
                            let Some(source) = self.sources.spectral.sources[slot].as_ref() else {
                                continue;
                            };
                            let Some(settings) = self.patch.spectral[slot].as_ref() else {
                                continue;
                            };
                            let Some(SourceVoice::Spectral(engine)) =
                                voice.source_voices[slot].as_deref_mut()
                            else {
                                continue;
                            };
                            let Some(ifft) = self.sources.spectral.inverse.as_deref() else {
                                continue;
                            };
                            let pitch_ratio = if settings.pitch_track {
                                base / root.max(1.0e-6)
                            } else {
                                reference_ratio * 2f64.powf((global_tuning + matrix_pitch) / 12.0)
                            } * slot_pitch;
                            let value = engine.render(
                                source,
                                settings,
                                pitch_ratio,
                                source_morph[slot],
                                source_morph2[slot],
                                source_bend[slot],
                                sr,
                                ifft,
                            );
                            source_out[slot] = [value, value];
                            source_mono[slot] = value;
                            source_active[slot] = true;
                        }
                        _ => {}
                    }
                }
            }
            // B and C fall back to A's table so patches written before
            // per-oscillator tables keep their original timbre.
            let wavetable_a = self.patch.custom_wavetable.as_ref();
            let wavetable_b = self.patch.oscillator_b_wavetable.as_ref().or(wavetable_a);
            let wavetable_c = self.patch.oscillator_c_wavetable.as_ref().or(wavetable_a);
            let read_a = OscillatorReadout::new(
                wavetable_position_a,
                wavetable_a,
                self.default_wavetable_reads[0].as_ref(),
            );
            let read_b = OscillatorReadout::new(
                wavetable_position_b,
                wavetable_b,
                self.default_wavetable_reads[1].as_ref(),
            );
            let read_c = OscillatorReadout::new(
                wavetable_position_c,
                wavetable_c,
                self.default_wavetable_reads[2].as_ref(),
            );
            let pan_a = oscillator_modulation.pan(0, self.patch.oscillator_a_pan);
            let pan_b = oscillator_modulation.pan(1, self.patch.oscillator_b_pan);
            let pan_c = oscillator_modulation.pan(2, self.patch.oscillator_c_pan);
            let mut unison_left = 0.0;
            let mut unison_right = 0.0;
            let mut unison_mono = 0.0;
            if !sampled[0] {
                let unison_voices = self.unison_voice_count;
                let a_layout = if !FIXED && unison_detune_slots & 0b001 != 0 {
                    voice.unison_detune[0].layout(
                        unison_voices,
                        self.patch.detune_cents,
                        oscillator_modulation.detune[0],
                    )
                } else {
                    None
                };
                let (ratios_a, unison_scale) =
                    a_layout.unwrap_or((&self.unison_ratios, self.unison_scale));
                let oversampling = oscillator_oversampling(
                    self.patch.oscillator_a_waveform,
                    self.patch.oscillator_quality,
                );
                let inv_oversampling = 1.0 / oversampling as f64;
                let spread = if !FIXED && self.stereo_width_modulated {
                    unison_pan_spread(stereo_width)
                } else {
                    0.0
                };
                for (oscillator, &ratio) in ratios_a[..unison_voices].iter().enumerate() {
                    let detuned = oscillator_a_hz * ratio * inv_sr;
                    // Every sync slot scales this shared increment.
                    let increment = (detuned * warp_a_params.sync_factor).min(1.0);
                    let step = increment * inv_oversampling;
                    let fm_rate = warp_a_params.cross_oscillator.fm_rate;
                    let eff_step = step * fm_rate;
                    let read_dt = (step * fm_rate.abs()).min(0.5);
                    let read_inc = (increment * fm_rate.abs()).min(0.5);
                    let (window, restarted) = advance_sync_window(
                        warp_a_params,
                        detuned,
                        &mut voice.warp_window[0][oscillator],
                        &mut voice.phases[oscillator],
                    );
                    let mut sample = 0.0;
                    for _ in 0..oversampling {
                        let phase = voice.phases[oscillator];
                        sample += sample_with_warp(
                            self.patch.oscillator_a_waveform,
                            phase,
                            read_dt,
                            read_inc,
                            pulse_width_a,
                            read_a,
                            warp_a_params,
                            window,
                            &mut voice.mip_a[oscillator],
                        );
                        // Through-zero linear FM may step backward across 0.0;
                        // wrapping into [0, 1) keeps wavetable reads continuous.
                        let next = phase + eff_step;
                        voice.phases[oscillator] = if (0.0..1.0).contains(&next) {
                            next
                        } else {
                            next.rem_euclid(1.0)
                        };
                    }
                    sample *= inv_oversampling * fundamental_gain(detuned);
                    sample *= self.unison_weights[oscillator];
                    if !FIXED
                        && let Some(capture) = self.preview_capture.as_mut()
                        && capture.slot == 0
                    {
                        capture.record(oscillator, sample * unison_scale);
                        if restarted {
                            capture.record_reset();
                        }
                    }
                    let (left_gain, right_gain) = if !FIXED && self.stereo_width_modulated {
                        unison_pan_gains(self.unison_pan_sides[oscillator] * spread, stereo_width)
                    } else {
                        self.unison_pan_gains[oscillator]
                    };
                    unison_left += sample * left_gain;
                    unison_right += sample * right_gain;
                    unison_mono += sample;
                }
                unison_left *= unison_scale;
                unison_right *= unison_scale;
                unison_mono *= unison_scale;
            }
            if source_active[0] {
                unison_left = source_out[0][0];
                unison_right = source_out[0][1];
                unison_mono = source_mono[0];
            }
            if warp_a_params.has_filter_warp
                || (source_active[0]
                    && (warp_a_params.has_dist() || warp_a_params.cross_oscillator.gain != 1.0))
            {
                let [l, r] = apply_post_unison_warp(
                    [unison_left, unison_right],
                    warp_a_params,
                    source_active[0],
                    &mut voice.warp_filter[0],
                    sr,
                );
                unison_left = l;
                unison_right = r;
                unison_mono = 0.5 * (l + r);
            }
            let b_count = self.unison_b_count;
            let c_count = self.unison_c_count;
            let mut sample_b = 0.0;
            let mut b_left = 0.0;
            let mut b_right = 0.0;
            let mut sample_sub = 0.0;
            let oscillator_b_active =
                oscillator_mix > 0.0 || ring_mod_level > 0.0 || cross_sources & 0b010 != 0;
            let sub_active = sub_level > 0.0 || cross_sources & (1 << warp_mod::CROSS_TAP_SUB) != 0;
            if !sampled[1] {
                let b_layout = if !FIXED && unison_detune_slots & 0b010 != 0 {
                    voice.unison_detune[1].layout(
                        b_count,
                        self.patch.oscillator_b_detune_cents,
                        oscillator_modulation.detune[1],
                    )
                } else {
                    None
                };
                let (ratios_b, scale_b) =
                    b_layout.unwrap_or((&self.unison_b_ratios, self.unison_b_scale));
                if oscillator_b_active {
                    let oversampling = oscillator_oversampling(
                        self.patch.oscillator_b_waveform,
                        self.patch.oscillator_quality,
                    );
                    let inv_oversampling = 1.0 / oversampling as f64;
                    for (unison, &ratio) in ratios_b[..b_count].iter().enumerate() {
                        let detuned = oscillator_b_hz * ratio * inv_sr;
                        let increment = (detuned * warp_b_params.sync_factor).min(1.0);
                        let step = increment * inv_oversampling;
                        let fm_rate = warp_b_params.cross_oscillator.fm_rate;
                        let eff_step = step * fm_rate;
                        let read_dt = (step * fm_rate.abs()).min(0.5);
                        let read_inc = (increment * fm_rate.abs()).min(0.5);
                        let oscillator_phase = if unison == 0 {
                            &mut voice.phases[PHASE_B]
                        } else {
                            &mut voice.phases_b[unison - 1]
                        };
                        let (window, restarted) = advance_sync_window(
                            warp_b_params,
                            detuned,
                            &mut voice.warp_window[1][unison],
                            oscillator_phase,
                        );
                        let mut sample = 0.0;
                        for _ in 0..oversampling {
                            let phase = *oscillator_phase;
                            sample += sample_with_warp(
                                self.patch.oscillator_b_waveform,
                                phase,
                                read_dt,
                                read_inc,
                                self.patch.oscillator_b_pulse_width,
                                read_b,
                                warp_b_params,
                                window,
                                &mut voice.mip_b[unison],
                            );
                            let next = phase + eff_step;
                            *oscillator_phase = if (0.0..1.0).contains(&next) {
                                next
                            } else {
                                next.rem_euclid(1.0)
                            };
                        }
                        sample *= inv_oversampling * fundamental_gain(detuned);
                        sample *= self.unison_b_weights[unison];
                        if !FIXED
                            && let Some(capture) = self.preview_capture.as_mut()
                            && capture.slot == 1
                        {
                            capture.record(unison, sample * scale_b);
                            if restarted {
                                capture.record_reset();
                            }
                        }
                        let (left_gain, right_gain) = self.unison_b_pan_gains[unison];
                        b_left += sample * left_gain;
                        b_right += sample * right_gain;
                        sample_b += sample;
                    }
                    b_left *= scale_b;
                    b_right *= scale_b;
                    sample_b *= scale_b;
                } else if !FIXED {
                    // A detune route keeps the inaudible stack advancing at its
                    // effective pitch. The fixed layout retains its idle clock.
                    let increment = if b_layout.is_some() {
                        oscillator_b_hz * ratios_b[0] * inv_sr
                    } else {
                        increment_b
                    };
                    voice.phases[PHASE_B] = (voice.phases[PHASE_B] + increment).fract();
                    for (phase, &ratio) in voice.phases_b[..b_count - 1]
                        .iter_mut()
                        .zip(&ratios_b[1..b_count])
                    {
                        let step = oscillator_b_hz * ratio * inv_sr;
                        *phase = (*phase + step).fract();
                    }
                }
            }
            if source_active[1] {
                b_left = source_out[1][0];
                b_right = source_out[1][1];
                sample_b = source_mono[1];
            }
            if warp_b_params.has_filter_warp
                || (source_active[1]
                    && (warp_b_params.has_dist() || warp_b_params.cross_oscillator.gain != 1.0))
            {
                let [l, r] = apply_post_unison_warp(
                    [b_left, b_right],
                    warp_b_params,
                    source_active[1],
                    &mut voice.warp_filter[1],
                    sr,
                );
                b_left = l;
                b_right = r;
                sample_b = 0.5 * (l + r);
            }
            if sub_active {
                // The table is already band-limited, so the sub is read once
                // per output sample instead of being oversampled.
                sample_sub = sub_osc::sub_sample(
                    self.patch.sub_waveform,
                    &mut voice.mip_sub,
                    voice.phases[PHASE_SUB],
                    increment_sub,
                );
            }
            if !FIXED || sub_active {
                voice.phases[PHASE_SUB] = (voice.phases[PHASE_SUB] + increment_sub).fract();
            }
            let mut c_left = 0.0;
            let mut c_right = 0.0;
            if !sampled[2] {
                let c_layout = if !FIXED && unison_detune_slots & 0b100 != 0 {
                    voice.unison_detune[2].layout(
                        c_count,
                        self.patch.oscillator_c_detune_cents,
                        oscillator_modulation.detune[2],
                    )
                } else {
                    None
                };
                let (ratios_c, scale_c) =
                    c_layout.unwrap_or((&self.unison_c_ratios, self.unison_c_scale));
                if !FIXED && (oscillator_c_level > 0.0 || cross_sources & 0b100 != 0) {
                    let oversampling = oscillator_oversampling(
                        self.patch.oscillator_c_waveform,
                        self.patch.oscillator_quality,
                    );
                    let inv_oversampling = 1.0 / oversampling as f64;
                    for (unison, &ratio) in ratios_c[..c_count].iter().enumerate() {
                        let detuned = oscillator_c_hz * ratio * inv_sr;
                        let increment = (detuned * warp_c_params.sync_factor).min(1.0);
                        let step = increment * inv_oversampling;
                        let fm_rate = warp_c_params.cross_oscillator.fm_rate;
                        let eff_step = step * fm_rate;
                        let read_dt = (step * fm_rate.abs()).min(0.5);
                        let read_inc = (increment * fm_rate.abs()).min(0.5);
                        let oscillator_phase = if unison == 0 {
                            &mut voice.phases[PHASE_C]
                        } else {
                            &mut voice.phases_c[unison - 1]
                        };
                        let (window, restarted) = advance_sync_window(
                            warp_c_params,
                            detuned,
                            &mut voice.warp_window[2][unison],
                            oscillator_phase,
                        );
                        let mut sample = 0.0;
                        for _ in 0..oversampling {
                            let phase = *oscillator_phase;
                            sample += sample_with_warp(
                                self.patch.oscillator_c_waveform,
                                phase,
                                read_dt,
                                read_inc,
                                self.patch.oscillator_c_pulse_width,
                                read_c,
                                warp_c_params,
                                window,
                                &mut voice.mip_c[unison],
                            );
                            let next = phase + eff_step;
                            *oscillator_phase = if (0.0..1.0).contains(&next) {
                                next
                            } else {
                                next.rem_euclid(1.0)
                            };
                        }
                        sample *= inv_oversampling * fundamental_gain(detuned);
                        sample *= self.unison_c_weights[unison];
                        if !FIXED
                            && let Some(capture) = self.preview_capture.as_mut()
                            && capture.slot == 2
                        {
                            capture.record(unison, sample * scale_c);
                            if restarted {
                                capture.record_reset();
                            }
                        }
                        let (left_gain, right_gain) = self.unison_c_pan_gains[unison];
                        c_left += sample * left_gain;
                        c_right += sample * right_gain;
                    }
                    c_left *= scale_c;
                    c_right *= scale_c;
                } else if !FIXED {
                    let increment = if c_layout.is_some() {
                        oscillator_c_hz * ratios_c[0] * inv_sr
                    } else {
                        increment_c
                    };
                    voice.phases[PHASE_C] = (voice.phases[PHASE_C] + increment).fract();
                    for (phase, &ratio) in voice.phases_c[..c_count - 1]
                        .iter_mut()
                        .zip(&ratios_c[1..c_count])
                    {
                        let step = oscillator_c_hz * ratio * inv_sr;
                        *phase = (*phase + step).fract();
                    }
                }
            }
            if source_active[2] {
                c_left = source_out[2][0];
                c_right = source_out[2][1];
            }
            if warp_c_params.has_filter_warp
                || (source_active[2]
                    && (warp_c_params.has_dist() || warp_c_params.cross_oscillator.gain != 1.0))
            {
                let [l, r] = apply_post_unison_warp(
                    [c_left, c_right],
                    warp_c_params,
                    source_active[2],
                    &mut voice.warp_filter[2],
                    sr,
                );
                c_left = l;
                c_right = r;
            }
            let noise = if let Some(settings) = &self.patch.noise_sample {
                let color_offset = noise_color - self.patch.noise_color;
                self.sources
                    .noise_sample
                    .as_deref()
                    .map_or([0.0; 2], |sample| {
                        voice.noise_cursor.next(
                            sample,
                            settings,
                            voice.pitch_note + pitch_semitones + global_tuning,
                            color_offset,
                            inv_sr,
                        )
                    })
            } else if FIXED
                && noise_level == 0.0
                && cross_sources & (1 << warp_mod::CROSS_TAP_NOISE) == 0
            {
                [0.0; 2]
            } else {
                let noise_raw = voice.next_noise();
                voice.noise_hp[0] += noise_hp_coeff * (noise_raw - voice.noise_hp[0]);
                voice.noise_hp[1] += noise_hp_coeff * (voice.noise_hp[0] - voice.noise_hp[1]);
                let mut sample = (noise_raw - voice.noise_hp[1]) * NOISE_RMS_SCALE;
                if (noise_color - 0.5).abs() > 1e-9 {
                    // 1 kHz one-pole complementary tilt filter normalized to unit
                    // white-noise RMS: color = 0 tilts dark (-6 dB/oct), 0.5 is flat,
                    // 1.0 tilts bright (+6 dB/oct).
                    voice.noise_tilt += noise_tilt_coeff * (sample - voice.noise_tilt);
                    let lp = voice.noise_tilt;
                    let hp = sample - lp;
                    let tilt = 2.0 * (noise_color - 0.5);
                    let g_lo = (-2.0 * tilt).exp2();
                    let g_hi = (2.0 * tilt).exp2();
                    let norm = (0.5 * (g_lo * g_lo + g_hi * g_hi)).sqrt();
                    sample = (g_lo * lp + g_hi * hp) / norm;
                }
                [sample; 2]
            };
            let ring = unison_mono * sample_b;
            // Matrix level offsets are in the square-root domain. This
            // squared result multiplies a tagged sample once as linear gain.
            // Balance-style pan: panning attenuates the far channel and leaves
            // the centre exactly at unity, so pan=0 is bit-identical to the
            // pre-pan mix. Multipliers are applied before the original sum
            // order to keep floating-point grouping unchanged.
            let b_gain = oscillator_mix * oscillator_mix;
            let signal_b_left = b_left * b_gain * (1.0 - pan_b.max(0.0));
            let signal_b_right = b_right * b_gain * (1.0 + pan_b.min(0.0));
            let sub_gain = sub_level * sub_level;
            let (sub_left_gain, sub_right_gain) = mono_source_pan_gains(sub_pan);
            let signal_sub_left = sample_sub * sub_gain * sub_left_gain;
            let signal_sub_right = sample_sub * sub_gain * sub_right_gain;
            let c_gain = oscillator_c_level * oscillator_c_level;
            let signal_c_left = c_left * c_gain * (1.0 - pan_c.max(0.0));
            let signal_c_right = c_right * c_gain * (1.0 + pan_c.min(0.0));
            let signal_noise = noise.map(|value| value * (noise_level * noise_level));
            let signal_noise = if noise_pan == 0.0 {
                signal_noise
            } else {
                let (left, right) = mono_source_pan_gains(noise_pan);
                [signal_noise[0] * left, signal_noise[1] * right]
            };
            let signal_ring = ring * ring_mod_level;
            let sample = sample_frame
                .map(|sample| [sample.left / velocity_gain, sample.right / velocity_gain]);
            if filter_model_changed {
                for filter in &mut voice.filter {
                    filter.reset();
                }
                voice.filter_ladder = Default::default();
                voice.filter_moog = Default::default();
            }
            if filter2_model_changed {
                for filter in &mut voice.filter2 {
                    filter.reset();
                }
                voice.filter2_ladder = Default::default();
                voice.filter2_moog = Default::default();
            }
            // Explicit changes take effect on the next frame. Continuous
            // modulation shares a 32-frame refresh cadence across the filters.
            if refresh_filter {
                let keytrack_octaves = (voice.note as f64 - self.patch.filter_keytrack_origin)
                    / 12.0
                    * self.patch.filter_keytrack;
                let octaves = cutoff_octaves + keytrack_octaves;
                let cutoff =
                    FILTER_RUNTIME_BOUNDS.clamp(self.patch.filter_cutoff * 2f64.powf(octaves), sr);
                voice.filter_coefficients = FilterCoefficients::for_voice(
                    self.patch.filter_model,
                    self.patch.filter_mode,
                    cutoff,
                    resonance,
                    filter_variation,
                    sr,
                    self.patch.wide_filter_headroom[0],
                );
                // Expression and the dedicated filter envelope feed both filters;
                // Filter 2 uses its own keytrack when configured, falling back to
                // Filter 1's keytrack for legacy native documents.
                if prepare_filter2 {
                    let keytrack2 = self
                        .patch
                        .filter2_keytrack
                        .unwrap_or(self.patch.filter_keytrack);
                    let keytrack2_octaves =
                        (voice.note as f64 - self.patch.filter_keytrack_origin) / 12.0 * keytrack2;
                    let cutoff2 = FILTER_RUNTIME_BOUNDS.clamp(
                        self.patch.filter2_cutoff
                            * 2f64.powf(
                                shared_cutoff_octaves + keytrack2_octaves + filter2_cutoff_octaves,
                            ),
                        sr,
                    );
                    voice.filter2_coefficients = FilterCoefficients::for_voice(
                        self.patch.filter2_model,
                        self.patch.filter2_mode,
                        cutoff2,
                        filter2_resonance,
                        filter2_variation,
                        sr,
                        self.patch.wide_filter_headroom[1],
                    );
                }
                voice.filter_coefficients_valid = true;
                voice.filter_sample_rate = sample_rate;
                voice.filter_coefficient_age = 31;
            } else if self.filter_modulated {
                voice.filter_coefficient_age -= 1;
            }
            let a_gain = oscillator_a_level * oscillator_a_level;
            let source_a = [
                unison_left * a_gain * (1.0 - pan_a.max(0.0)),
                unison_right * a_gain * (1.0 + pan_a.min(0.0)),
            ];
            let stages = [
                RoutedFilterStage {
                    drive: filter_drive,
                    gain: filter_gain,
                    wet: filter_wet,
                    mode: self.patch.filter_mode,
                },
                RoutedFilterStage {
                    drive: filter2_drive,
                    gain: filter2_gain,
                    wet: filter2_wet,
                    mode: self.patch.filter2_mode,
                },
            ];
            let source_amp = if has_amp_env_bypass {
                std::array::from_fn(|index| {
                    if self.patch.amp_env_bypass[index] {
                        if index < 3 && sampled[index] {
                            1.0
                        } else {
                            voice.bypass_release_gain
                        }
                    } else {
                        voice.amplitude_level
                    }
                })
            } else {
                [1.0; 5]
            };
            let post_filter_amp = if has_amp_env_bypass {
                velocity_gain * voice_amp
            } else {
                velocity_gain * voice_amp * voice.amplitude_level
            };
            let mut voice_left;
            let mut voice_right;
            let mut filter_taps = [0.0; 2];
            if !FIXED
                && (self.patch.source_filter_routes.is_some()
                    || self.patch.voice_fx_routing.is_some())
            {
                let routes = self.patch.source_filter_routes.as_ref();
                let fx_routes = self.patch.voice_fx_routing.as_ref();
                // Preserve the summing order within each destination, including
                // sample layers and ring modulation that enter alongside A.
                let sources = [
                    (0, Some(source_a)),
                    (0, sample),
                    (1, Some([signal_b_left, signal_b_right])),
                    (4, Some([signal_sub_left, signal_sub_right])),
                    (2, Some([signal_c_left, signal_c_right])),
                    (3, Some(signal_noise)),
                    (0, Some([signal_ring, signal_ring])),
                ];
                let mut voice_buses = VoiceFxFrame::default();
                let mut filter_inputs = [[0.0; 2]; 2];
                let mut dry = [0.0; 2];
                for (index, signal) in sources {
                    let Some(signal) = signal else { continue };
                    let signal = if has_amp_env_bypass {
                        let gate = source_amp[index];
                        [signal[0] * gate, signal[1] * gate]
                    } else {
                        signal
                    };
                    let route =
                        routes.map_or_else(SourceFilterRoute::default, |routes| routes[index]);
                    if let Some(fx_routes) = fx_routes {
                        let fx_route = fx_routes.sources[index];
                        voice_buses.add_sends(
                            signal,
                            fx_route,
                            self.voice_send_bases[index],
                            send_offsets
                                .as_ref()
                                .map_or([0.0; 2], |offsets| offsets[index]),
                        );
                        if route.target == SourceFilterTarget::Bypass {
                            voice_buses.add_output(signal, fx_route.output);
                            continue;
                        }
                    }
                    let [filter1, filter2] = &mut filter_inputs;
                    add_routed_source(route, signal, filter1, filter2, &mut dry);
                }
                if !self.patch.filter2_enabled {
                    let [filter1, filter2] = &mut filter_inputs;
                    filter1[0] += filter2[0];
                    filter1[1] += filter2[1];
                    *filter2 = [0.0; 2];
                }
                if let Some(fx_routes) = fx_routes {
                    let order = if fx_routes.filters[1].output == VoiceOutput::OtherFilter {
                        [1, 0]
                    } else {
                        [0, 1]
                    };
                    for index in order {
                        let signal = if index == 0 || self.patch.filter2_enabled {
                            let out = voice.process_routed_filter(
                                index,
                                filter_inputs[index],
                                stages[index],
                            );
                            filter_taps[index] = 0.5 * (out[0] + out[1]);
                            out
                        } else {
                            filter_inputs[index]
                        };
                        let route = fx_routes.filters[index];
                        voice_buses.add_sends(
                            signal,
                            route,
                            self.voice_send_bases[5 + index],
                            send_offsets
                                .as_ref()
                                .map_or([0.0; 2], |offsets| offsets[5 + index]),
                        );
                        if route.output == VoiceOutput::OtherFilter {
                            filter_inputs[1 - index][0] += signal[0];
                            filter_inputs[1 - index][1] += signal[1];
                        } else {
                            voice_buses.add_output(signal, route.output);
                        }
                    }
                    buses.sum_voice(&voice_buses, post_filter_amp);
                    voice_left = voice_buses.rack[0];
                    voice_right = voice_buses.rack[1];
                } else {
                    let [out_left, out_right] = if !self.patch.filter2_enabled {
                        let out = voice.process_routed_filter(0, filter_inputs[0], stages[0]);
                        filter_taps[0] = 0.5 * (out[0] + out[1]);
                        out
                    } else {
                        match self.patch.filter_routing {
                            FilterRouting::Serial => {
                                // Forward cascade (F1 -> F2): process Filter 1
                                // first, then sum its output with sources
                                // assigned directly to Filter 2.
                                let [f1_l, f1_r] =
                                    voice.process_routed_filter(0, filter_inputs[0], stages[0]);
                                filter_taps[0] = 0.5 * (f1_l + f1_r);
                                let f2_in =
                                    [filter_inputs[1][0] + f1_l, filter_inputs[1][1] + f1_r];
                                let out = voice.process_routed_filter(1, f2_in, stages[1]);
                                filter_taps[1] = 0.5 * (out[0] + out[1]);
                                out
                            }
                            FilterRouting::SerialReverse => {
                                // Reverse cascade (F2 -> F1): pre-shape sources
                                // assigned to Filter 2 before summing them into
                                // Filter 1 alongside Filter 1's direct sources.
                                let [f2_l, f2_r] =
                                    voice.process_routed_filter(1, filter_inputs[1], stages[1]);
                                filter_taps[1] = 0.5 * (f2_l + f2_r);
                                let f1_in =
                                    [filter_inputs[0][0] + f2_l, filter_inputs[0][1] + f2_r];
                                let out = voice.process_routed_filter(0, f1_in, stages[0]);
                                filter_taps[0] = 0.5 * (out[0] + out[1]);
                                out
                            }
                            FilterRouting::Parallel => {
                                // Parallel dual-filter sum: each filter runs on
                                // its routed source mix independently.
                                let [f1_l, f1_r] =
                                    voice.process_routed_filter(0, filter_inputs[0], stages[0]);
                                let [f2_l, f2_r] =
                                    voice.process_routed_filter(1, filter_inputs[1], stages[1]);
                                filter_taps[0] = 0.5 * (f1_l + f1_r);
                                filter_taps[1] = 0.5 * (f2_l + f2_r);
                                [f1_l + f2_l, f1_r + f2_r]
                            }
                        }
                    };
                    voice_left = out_left + dry[0];
                    voice_right = out_right + dry[1];
                }
            } else {
                // Legacy global routing: all sources share the same filter path.
                let (mono_left, mono_right) = if has_amp_env_bypass {
                    (
                        signal_b_left * source_amp[1]
                            + signal_sub_left * source_amp[4]
                            + signal_c_left * source_amp[2]
                            + signal_noise[0] * source_amp[3]
                            + signal_ring * source_amp[0],
                        signal_b_right * source_amp[1]
                            + signal_sub_right * source_amp[4]
                            + signal_c_right * source_amp[2]
                            + signal_noise[1] * source_amp[3]
                            + signal_ring * source_amp[0],
                    )
                } else {
                    (
                        signal_b_left
                            + signal_sub_left
                            + signal_c_left
                            + signal_noise[0]
                            + signal_ring,
                        signal_b_right
                            + signal_sub_right
                            + signal_c_right
                            + signal_noise[1]
                            + signal_ring,
                    )
                };
                voice_left = source_a[0] * source_amp[0] + mono_left;
                voice_right = source_a[1] * source_amp[0] + mono_right;
                if let Some(sample) = sample {
                    voice_left += sample[0] * source_amp[0];
                    voice_right += sample[1] * source_amp[0];
                }
                let reverse_serial = !FIXED
                    && self.patch.filter2_enabled
                    && self.patch.filter_routing == FilterRouting::SerialReverse;
                // In reverse serial (F2 -> F1), Filter 2 pre-shapes the oscillator
                // sum before feeding Filter 1; otherwise Filter 1 runs on the
                // summed oscillators first.
                let filter1_input = if reverse_serial {
                    let filter2_left = process_voice_filter(
                        &mut voice.filter2[0],
                        &mut voice.filter2_ladder[0],
                        &mut voice.filter2_moog[0],
                        voice_left,
                        filter2_drive,
                        voice.filter2_coefficients,
                        self.patch.filter2_mode,
                    );
                    let filter2_right = process_voice_filter(
                        &mut voice.filter2[1],
                        &mut voice.filter2_ladder[1],
                        &mut voice.filter2_moog[1],
                        voice_right,
                        filter2_drive,
                        voice.filter2_coefficients,
                        self.patch.filter2_mode,
                    );
                    let f2_out = [
                        voice_left + (filter2_gain * filter2_left - voice_left) * filter2_wet,
                        voice_right + (filter2_gain * filter2_right - voice_right) * filter2_wet,
                    ];
                    filter_taps[1] = 0.5 * (f2_out[0] + f2_out[1]);
                    f2_out
                } else {
                    [voice_left, voice_right]
                };
                let mut filtered_left = process_voice_filter(
                    &mut voice.filter[0],
                    &mut voice.filter_ladder[0],
                    &mut voice.filter_moog[0],
                    filter1_input[0],
                    filter_drive,
                    voice.filter_coefficients,
                    self.patch.filter_mode,
                );
                let mut filtered_right = process_voice_filter(
                    &mut voice.filter[1],
                    &mut voice.filter_ladder[1],
                    &mut voice.filter_moog[1],
                    filter1_input[1],
                    filter_drive,
                    voice.filter_coefficients,
                    self.patch.filter_mode,
                );
                filtered_left = filter1_input[0]
                    + (filter_gain * filtered_left - filter1_input[0]) * filter_wet;
                filtered_right = filter1_input[1]
                    + (filter_gain * filtered_right - filter1_input[1]) * filter_wet;
                filter_taps[0] = 0.5 * (filtered_left + filtered_right);
                if !FIXED && self.patch.filter2_enabled && !reverse_serial {
                    // Serial feeds F1's output into F2; parallel feeds both
                    // filters from the oscillator mix and averages them.
                    let (filter2_input_left, filter2_input_right) = match self.patch.filter_routing
                    {
                        FilterRouting::Serial | FilterRouting::SerialReverse => {
                            (filtered_left, filtered_right)
                        }
                        FilterRouting::Parallel => (voice_left, voice_right),
                    };
                    let filter2_left = process_voice_filter(
                        &mut voice.filter2[0],
                        &mut voice.filter2_ladder[0],
                        &mut voice.filter2_moog[0],
                        filter2_input_left,
                        filter2_drive,
                        voice.filter2_coefficients,
                        self.patch.filter2_mode,
                    );
                    let filter2_right = process_voice_filter(
                        &mut voice.filter2[1],
                        &mut voice.filter2_ladder[1],
                        &mut voice.filter2_moog[1],
                        filter2_input_right,
                        filter2_drive,
                        voice.filter2_coefficients,
                        self.patch.filter2_mode,
                    );
                    let filter2_left = filter2_input_left
                        + (filter2_gain * filter2_left - filter2_input_left) * filter2_wet;
                    let filter2_right = filter2_input_right
                        + (filter2_gain * filter2_right - filter2_input_right) * filter2_wet;
                    filter_taps[1] = 0.5 * (filter2_left + filter2_right);
                    match self.patch.filter_routing {
                        FilterRouting::Serial | FilterRouting::SerialReverse => {
                            filtered_left = filter2_left;
                            filtered_right = filter2_right;
                        }
                        FilterRouting::Parallel => {
                            filtered_left = (filtered_left + filter2_left) * 0.5;
                            filtered_right = (filtered_right + filter2_right) * 0.5;
                        }
                    }
                }
                voice_left = filtered_left;
                voice_right = filtered_right;
            }
            // Publish all seven pre-fader cross-modulation taps after the voice
            // filters complete so oscillator, sub, noise and filter feedback edges
            // share one consistent frame of causal delay.
            if cross_sources != 0 {
                voice.cross_oscillator_history.publish([
                    0.5 * (unison_left + unison_right),
                    0.5 * (b_left + b_right),
                    0.5 * (c_left + c_right),
                    sample_sub,
                    0.5 * (noise[0] + noise[1]),
                    filter_taps[0],
                    filter_taps[1],
                ]);
            }
            left += voice_left * post_filter_amp;
            right += voice_right * post_filter_amp;
        }
        self.tick_modulator_clocks(&increments, self.lfo_lanes);
        self.sub_free_phase = (self.sub_free_phase + self.last_sub_increment).fract();
        // A late-jump attack can sit at exactly 0 for many samples; only a
        // finished release ends the voice.
        if expired {
            self.retain_voices(|voice| {
                voice.amplitude_stage != EnvStage::Release || voice.amplitude_level > 0.0
            });
        }
        if sample_owner_count > 0 || tuned_samples {
            self.prune_sample_owners();
        }
        buses.rack = [left, right];
        buses
    }

    #[inline]
    fn apply_master(&self, [left, right]: [f64; 2]) -> [f32; 2] {
        // The patch master feeds the output safety clip after the FX rack.
        let master = self.patch.effective_master();
        [
            soft_clip(left * master) as f32,
            soft_clip(right * master) as f32,
        ]
    }
}

/// Shared 8192-point sine table; linear interpolation keeps error below 1e-7.
fn sine_table() -> &'static [f32; SINE_TABLE_SIZE + 1] {
    static TABLE: OnceLock<[f32; SINE_TABLE_SIZE + 1]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|index| (TAU * index as f64 / SINE_TABLE_SIZE as f64).sin() as f32)
    })
}

#[inline]
fn sine_lookup_unit(phase: f64) -> f64 {
    if !phase.is_finite() {
        return 0.0;
    }
    let position = phase * SINE_TABLE_SIZE as f64;
    let index = position as usize;
    let mix = position - index as f64;
    let table = sine_table();
    (table[index] + (table[index + 1] - table[index]) * mix as f32) as f64
}

#[inline]
fn triangle_value(phase: f64) -> f64 {
    let phase = wrap_unit(phase);
    if phase < 0.5 {
        // Preserve the interpolator’s positive zero even for phase -0.0.
        0.0 + phase * 2.0
    } else {
        1.0 - (phase - 0.5) * 2.0
    }
}

/// Locate the segment of a cyclic shape that contains `phase`. Returns the
/// breakpoint indices and the local position in `[0, 1]`.
#[inline]
fn shape_segment(
    shape: &LfoShape,
    phase: f64,
    offsets: Option<&PointOffsets>,
) -> (usize, usize, f64) {
    let time = |point| {
        offsets.map_or(f64::from(shape.x[point]), |offsets| {
            offsets.time(shape, point)
        })
    };
    let points = shape.points.clamp(2, LFO_SHAPE_POINTS);
    let phase = wrap_unit(phase);
    let first = time(0);
    let last = time(points - 1);
    if phase >= last || phase < first {
        // Wrap from the last breakpoint to the first one a cycle later.
        let base = if phase >= last { last } else { last - 1.0 };
        let span = first + 1.0 - last;
        let u = if span <= 0.0 {
            0.0
        } else {
            (phase - base) / span
        };
        return (points - 1, 0, u.clamp(0.0, 1.0));
    }
    let mut low = 0;
    let mut high = points - 1;
    while high - low > 1 {
        let middle = (low + high) / 2;
        if time(middle) <= phase {
            low = middle;
        } else {
            high = middle;
        }
    }
    let span = time(high) - time(low);
    let u = if span <= 0.0 {
        0.0
    } else {
        ((phase - time(low)) / span).clamp(0.0, 1.0)
    };
    (low, high, u)
}

/// Bent interpolation for the drawn curve: 0.5 is straight, 0.25 and 0.75
/// bend the segment toward the two endpoints.
#[inline]
fn curve_shape_value(shape: &LfoShape, phase: f64) -> f64 {
    curve_shape_value_with(shape, phase, None)
}

fn curve_shape_value_with(shape: &LfoShape, phase: f64, offsets: Option<&PointOffsets>) -> f64 {
    let (low, high, u) = shape_segment(shape, phase, offsets);
    let bend = offsets.map_or(f64::from(shape.curve[low].clamp(0.0, 1.0)), |offsets| {
        offsets.bend(shape, low)
    });
    let ratio = curve_ratio(bend);
    let u = if ratio == 1.0 {
        u
    } else {
        (ratio.powf(u) - 1.0) / (ratio - 1.0)
    };
    let y = |point| {
        offsets.map_or(f64::from(shape.y[point]), |offsets| {
            offsets.coordinate(shape, point, LfoPointAxis::Y)
        })
    };
    let y0 = y(low);
    let y1 = y(high);
    (y0 + (y1 - y0) * u).clamp(0.0, 1.0)
}

/// Cyclic Catmull-Rom through the active breakpoints; smoother than `Curve`.
#[inline]
fn path_shape_value(shape: &LfoShape, phase: f64) -> f64 {
    path_shape_value_with(shape, phase, None, LfoPointAxis::X)
}

fn path_shape_value_with(
    shape: &LfoShape,
    phase: f64,
    offsets: Option<&PointOffsets>,
    axis: LfoPointAxis,
) -> f64 {
    let points = shape.points.clamp(2, LFO_SHAPE_POINTS);
    let (low, high, u) = shape_segment(shape, phase, None);
    let y = |point| {
        offsets.map_or(f64::from(shape.y[point]), |offsets| {
            offsets.coordinate(shape, point, axis)
        })
    };
    if points < 4 {
        let y0 = y(low);
        let y1 = y(high);
        return (y0 + (y1 - y0) * u).clamp(0.0, 1.0);
    }
    let previous = y((low + points - 1) % points);
    let first = y(low);
    let second = y(high);
    let next = y((high + 1) % points);
    let u2 = u * u;
    let u3 = u2 * u;
    let value = 0.5
        * (2.0 * first
            + (second - previous) * u
            + (2.0 * previous - 5.0 * first + 4.0 * second - next) * u2
            + (3.0 * first - previous - 3.0 * second + next) * u3);
    value.clamp(0.0, 1.0)
}

/// One iteration of our bounded chaotic maps. Both keep their state in `[0, 1]`
/// by construction, so the output is always a valid unipolar modulation source.
fn chaos_step(kind: LfoShapeType, state: &mut [f64; 3]) -> f64 {
    match kind {
        LfoShapeType::ChaosA => {
            // 3.99 is chaotic above 3.57 and still maps [0,1] into itself.
            let logistic = 3.99 * state[0] * (1.0 - state[0]);
            let first = logistic.clamp(0.0, 1.0);
            // Convex echo keeps a slow second scale without leaving the bound.
            let second = (0.86 * state[1] + 0.14 * first).clamp(0.0, 1.0);
            state[0] = first;
            state[1] = second;
            0.65 * first + 0.35 * second
        }
        LfoShapeType::ChaosB => {
            // The tent fold maps [0,1] onto itself, so the mix stays bounded.
            // Unequal weights keep the states from synchronising and collapsing.
            let folded = 1.0 - (2.0 * (0.65 * state[0] + 0.35 * state[1]) - 1.0).abs();
            let follow = 0.5 * state[1] + 0.5 * folded;
            state[0] = folded;
            state[1] = follow;
            folded
        }
        _ => 0.5,
    }
}

/// Incommensurate starting points keep each LFO's attractor out of phase.
fn lfo_chaos_seed(index: usize) -> [f64; 3] {
    let index = index as f64;
    [
        0.11 + 0.07 * index,
        0.37 + 0.03 * index,
        0.53 + 0.05 * index,
    ]
}

/// One fixed seed per LFO keeps sample-and-hold reproducible across renders.
fn lfo_random_seed(index: usize) -> u64 {
    0xd1b5_4a32_d192_ed03_u64.wrapping_add((index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

/// Skew the phase without changing the rate: exponent 0.25..4 follows `bend`.
#[inline]
fn warp_lfo_phase(phase: f64, bend: f64) -> f64 {
    if bend == 0.0 {
        return phase;
    }
    phase.powf(4f64.powf(bend.clamp(-1.0, 1.0)))
}

/// Fade-in gain: silent for `delay` seconds, then linear over `rise` seconds.
fn lfo_fade(age: f64, delay: f64, rise: f64) -> f64 {
    if age < delay {
        return 0.0;
    }
    if rise <= 0.0 {
        return 1.0;
    }
    ((age - delay) / rise).clamp(0.0, 1.0)
}

/// One-pole coefficient for a 0..1 amount and a maximum time constant.
fn smoothing_coefficient(amount: f64, max_seconds: f64, sample_rate: f64) -> f64 {
    if amount <= 0.0 {
        return 1.0;
    }
    let tau = amount.clamp(0.0, 1.0).powi(2) * max_seconds;
    1.0 - (-1.0 / (tau * sample_rate)).exp()
}

fn slew_coefficient(seconds: f64, sample_rate: f64) -> f64 {
    if seconds <= 0.0 {
        return 1.0;
    }
    1.0 - (-1.0 / (seconds * sample_rate)).exp()
}

/// Odd exponent shaper: 0 is identity, -1 softens and +1 sharpens the signal.
fn shape_mod_value(value: f64, curve: f64) -> f64 {
    if curve == 0.0 || value == 0.0 {
        return value;
    }
    value.signum()
        * value
            .abs()
            .powf(4f64.powf(curve.clamp(BIPOLAR_MODULATION.min, BIPOLAR_MODULATION.max)))
}

/// Move one step toward `target`; separate rise/fall coefficients never overshoot.
#[inline]
fn slew_step(state: f64, target: f64, up: f64, down: f64) -> f64 {
    let coefficient = if target > state { up } else { down };
    if coefficient >= 1.0 {
        return target;
    }
    state + (target - state) * coefficient
}

/// Effective free-running rate: the knob is real Hz and `x10` multiplies it.
fn free_lfo_rate(rate: f64, x10: bool) -> f64 {
    rate.clamp(LFO_RATE_HZ.min, LFO_RATE_HZ.max) * if x10 { 10.0 } else { 1.0 }
}

/// Synced rate from the 43-step ladder, or the retired six-step selector.
fn synced_lfo_rate(tempo: f64, division: usize, sync_div: Option<usize>) -> f64 {
    let beats = match sync_div {
        Some(index) => LFO_SYNC_DIVISIONS[index.min(LFO_SYNC_DIVISIONS.len() - 1)],
        None => {
            const LEGACY_BEATS_PER_CYCLE: [f64; 6] = [0.25, 0.5, 1.0, 2.0, 4.0, 8.0];
            LEGACY_BEATS_PER_CYCLE[division.min(5)]
        }
    };
    tempo / 60.0 / beats
}

/// 43 sync divisions in beats per cycle, descending. Entry 22 is one beat.
const fn sync_division_table() -> [f64; 43] {
    let mut table = [0.0f64; 43];
    let mut base = 128.0;
    let mut group = 0;
    while group < 14 {
        table[group * 3] = base * 1.5;
        table[group * 3 + 1] = base;
        table[group * 3 + 2] = base * (2.0 / 3.0);
        base *= 0.5;
        group += 1;
    }
    table[42] = 0.0078125;
    let mut index = 1;
    while index < 43 {
        let value = table[index];
        let mut position = index;
        while position > 0 && table[position - 1] < value {
            table[position] = table[position - 1];
            position -= 1;
        }
        table[position] = value;
        index += 1;
    }
    table
}

/// Global sources sampled by each voice along with its current expression.
struct VoiceModulationSources<'a> {
    lfos: &'a [LfoRuntime; 10],
    macros: &'a [f64; 8],
    mod_wheel: &'a [f64; 16],
    step: f64,
}

impl VoiceModulationSources<'_> {
    #[inline]
    fn values(&self, mut mask: u64, voice: &Voice) -> [f64; MOD_SOURCE_TABLE.len()] {
        let mut values = [0.0; MOD_SOURCE_TABLE.len()];
        let envelopes = [
            voice.amplitude_level,
            voice.filter_level,
            voice.env3_level,
            voice.env4_level,
        ];
        let pressure = voice.note_expression.pressure.max(voice.channel_pressure);
        let wheel = self.mod_wheel[voice.channel.min(15) as usize];
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            values[index] = modulation_source(
                MOD_SOURCE_TABLE[index],
                self.lfos,
                &envelopes,
                voice,
                self.macros,
                pressure,
                wheel,
                self.step,
            );
            mask &= mask - 1;
        }
        values
    }
}

/// Pick one modulation source. `lfos` is `[LFO1..LFO10]` and `envelopes` is
/// `[amp/env1, filter/env2, env3, env4]`, all sampled together by the caller.
// DSP hot path; a parameter struct would be rebuilt per call.
#[allow(clippy::too_many_arguments)]
fn modulation_source(
    source: ModSource,
    lfos: &[LfoRuntime; 10],
    envelopes: &[f64; 4],
    voice: &Voice,
    macros: &[f64; 8],
    expressive_pressure: f64,
    mod_wheel: f64,
    step: f64,
) -> f64 {
    match source {
        ModSource::Lfo => lfos[0].output,
        ModSource::FilterEnvelope => envelopes[1],
        ModSource::Velocity => voice.velocity,
        ModSource::Macro1
        | ModSource::Macro2
        | ModSource::Macro3
        | ModSource::Macro4
        | ModSource::Macro5
        | ModSource::Macro6
        | ModSource::Macro7
        | ModSource::Macro8 => MacroModulation::value_for_source(macros, source),
        ModSource::Keytrack => (voice.note as f64 - 60.0) / 60.0,
        ModSource::Aftertouch => expressive_pressure,
        ModSource::ModWheel => mod_wheel,
        ModSource::Step => step,
        ModSource::Lfo2 => lfos[1].output,
        ModSource::Lfo3 => lfos[2].output,
        ModSource::Lfo4 => lfos[3].output,
        ModSource::Lfo5 => lfos[4].output,
        ModSource::Lfo6 => lfos[5].output,
        ModSource::Lfo7 => lfos[6].output,
        ModSource::Lfo8 => lfos[7].output,
        ModSource::Lfo9 => lfos[8].output,
        ModSource::Lfo10 => lfos[9].output,
        ModSource::Env3 => envelopes[2],
        ModSource::Env4 => envelopes[3],
        ModSource::AmpEnvelope => envelopes[0],
        ModSource::PitchBend => voice.pitch_bend,
        ModSource::Timbre => voice.expressive_timbre() * 2.0 - 1.0,
        ModSource::LfoY
        | ModSource::Lfo2Y
        | ModSource::Lfo3Y
        | ModSource::Lfo4Y
        | ModSource::Lfo5Y
        | ModSource::Lfo6Y
        | ModSource::Lfo7Y
        | ModSource::Lfo8Y
        | ModSource::Lfo9Y
        | ModSource::Lfo10Y => lfos[source as usize - ModSource::LfoY as usize].path_y,
        ModSource::Constant => 1.0,
        ModSource::NoteRandom1
        | ModSource::NoteRandom2
        | ModSource::Alternate1
        | ModSource::Alternate2
        | ModSource::NoteNumber => note_modulation_source(source, voice),
    }
}

#[inline]
fn note_modulation_source(source: ModSource, voice: &Voice) -> f64 {
    match source {
        ModSource::NoteRandom1 => voice.note_random[0],
        ModSource::NoteRandom2 => voice.note_random[1],
        ModSource::Alternate1 => (voice.note_ordinal & 1) as f64,
        ModSource::Alternate2 => (1 - (voice.note_ordinal & 1)) as f64,
        ModSource::NoteNumber => f64::from(voice.note.min(127)) / 127.0,
        _ => 0.0,
    }
}

fn step_value_at(values: &[f64; 16], phase: f64, smoothing: f64) -> f64 {
    let position = phase.fract() * values.len() as f64;
    let index = position.floor() as usize % values.len();
    let next = (index + 1) % values.len();
    let fraction = position.fract();
    let curved = fraction * fraction * (3.0 - 2.0 * fraction);
    let mix = curved * smoothing.clamp(0.0, 1.0);
    values[index] + (values[next] - values[index]) * mix
}

const PHASE_SCALE: f64 = 18_446_744_073_709_551_616.0;

#[inline]
fn phase_increment_scaled(cycles_per_second: f64, inv_sample_rate: f64) -> u64 {
    (cycles_per_second.max(0.0) * inv_sample_rate * PHASE_SCALE)
        .round()
        .clamp(0.0, u64::MAX as f64) as u64
}

fn phase_from_accumulator(accumulator: u64) -> f64 {
    accumulator as f64 / PHASE_SCALE
}

/// Accumulator value for a start phase in `[0, 1)`.
fn phase_accumulator(phase: f64) -> u64 {
    (phase.rem_euclid(1.0) * PHASE_SCALE)
        .round()
        .clamp(0.0, u64::MAX as f64) as u64
}

pub fn render_track(
    events: &[&MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    params: Option<&Vec<(String, ParamValue)>>,
) -> Vec<f32> {
    render_track_with_tempo(events, total_samples, sample_rate, params, 120.0)
}

pub fn render_track_with_tempo(
    events: &[&MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    params: Option<&Vec<(String, ParamValue)>>,
    tempo: f64,
) -> Vec<f32> {
    let mut patch = SynthPatch::default();
    patch.apply_params(params);
    render_track_with_patch(events, total_samples, sample_rate, patch, tempo)
}

pub fn render_track_with_patch(
    events: &[&MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    patch: SynthPatch,
    tempo: f64,
) -> Vec<f32> {
    render_track_with_patch_and_clock(events, total_samples, sample_rate, patch, tempo, None)
}

pub fn render_track_with_patch_and_clock(
    events: &[&MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    patch: SynthPatch,
    tempo: f64,
    clock: Option<&oc_dsl::timing::ProjectClock>,
) -> Vec<f32> {
    render_track_with_constructor(
        events,
        0..total_samples,
        sample_rate,
        tempo,
        clock,
        None,
        None,
        || Ok(OpenSynth::new_with_tempo(patch, tempo)),
    )
    .expect("native render requires validated events")
}

pub fn try_render_track_with_patch_and_clock(
    events: &[&MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    patch: SynthPatch,
    tempo: f64,
    clock: Option<&oc_dsl::timing::ProjectClock>,
) -> Result<Vec<f32>, String> {
    try_render_track_with_patch_and_clock_cancellable(
        events,
        total_samples,
        sample_rate,
        patch,
        tempo,
        clock,
        None,
    )
}

/// Render a track and poll `cancel` between blocks.
///
/// A render with no listener passes `None`, which takes the same path as
/// [`try_render_track_with_patch_and_clock`] with one predictable branch.
pub fn try_render_track_with_patch_and_clock_cancellable(
    events: &[&MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    patch: SynthPatch,
    tempo: f64,
    clock: Option<&oc_dsl::timing::ProjectClock>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<f32>, String> {
    try_render_track_with_pending_trim(
        events,
        total_samples,
        sample_rate,
        patch,
        tempo,
        clock,
        cancel,
        None,
    )
}

/// Render using the calibrated loudness trim returned by the caller's resolver.
///
/// On programs with fixed patch parameters and a nonnegative master gain,
/// some voice and rack processing can run before resolving the trim. The
/// resolver runs on the render thread and is called once for a successful
/// render. Programs with automation resolve it before processing events.
#[allow(clippy::too_many_arguments)]
pub fn try_render_track_with_pending_trim(
    events: &[&MidiEvent],
    total_samples: usize,
    sample_rate: u32,
    patch: SynthPatch,
    tempo: f64,
    clock: Option<&oc_dsl::timing::ProjectClock>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    pending_trim: Option<&dyn Fn() -> f64>,
) -> Result<Vec<f32>, String> {
    render_track_with_constructor(
        events,
        0..total_samples,
        sample_rate,
        tempo,
        clock,
        cancel,
        pending_trim,
        || OpenSynth::try_new_with_tempo(patch, tempo).map_err(|error| error.to_string()),
    )
}

/// Advance the original instrument from the start while retaining a dry
/// interval. The caller admits the elapsed replay and captured PCM separately.
pub fn try_render_track_window_with_history(
    events: &[&MidiEvent],
    window: std::ops::Range<usize>,
    sample_rate: u32,
    patch: SynthPatch,
    tempo: f64,
    clock: Option<&oc_dsl::timing::ProjectClock>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<f32>, String> {
    render_track_with_constructor(
        events,
        RenderSpan {
            start: 0,
            capture: window,
        },
        sample_rate,
        tempo,
        clock,
        cancel,
        None,
        || OpenSynth::try_new_with_tempo(patch, tempo).map_err(|error| error.to_string()),
    )
}

/// Render an interval with an already prepared patch, advancing through
/// any preceding audio to preserve voice and effect state.
#[allow(clippy::too_many_arguments)]
pub fn render_prepared_track(
    events: &[&MidiEvent],
    window: std::ops::Range<usize>,
    sample_rate: u32,
    prepared: PreparedSynthPatch,
    tempo: f64,
    clock: Option<&oc_dsl::timing::ProjectClock>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    pending_trim: Option<&dyn Fn() -> f64>,
) -> Result<Vec<f32>, String> {
    render_track_with_constructor(
        events,
        RenderSpan {
            start: 0,
            capture: window,
        },
        sample_rate,
        tempo,
        clock,
        cancel,
        pending_trim,
        || Ok(prepared.into_instrument(tempo)),
    )
}

struct RenderSpan {
    start: usize,
    capture: std::ops::Range<usize>,
}

impl From<std::ops::Range<usize>> for RenderSpan {
    fn from(capture: std::ops::Range<usize>) -> Self {
        Self {
            start: capture.start,
            capture,
        }
    }
}

/// The delayed path only accepts a fixed, nonnegative master. Zero input
/// left by an idle jump therefore converts to the same positive zero.
fn finish_trim_prefix(
    synth: &mut OpenSynth,
    resolve_trim: &dyn Fn() -> f64,
    start: usize,
    prefix: Vec<[f64; 2]>,
    total_samples: usize,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<f32>, String> {
    synth.set_loudness_trim_db(resolve_trim());
    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
        return Err("render cancelled".into());
    }
    if !synth.patch.effective_master().is_finite() {
        return Err("native render trim produced a nonfinite master gain".into());
    }
    let mut output = vec![0.0; (start + prefix.len()) * 2];
    for (target, source) in output[start * 2..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(&prefix)
    {
        *target = synth.apply_master(*source);
    }
    drop(prefix);
    let output_len = total_samples * 2;
    output.reserve_exact(output_len - output.len());
    output.resize(output_len, 0.0);
    Ok(output)
}

#[allow(clippy::too_many_arguments)]
fn render_track_with_constructor(
    events: &[&MidiEvent],
    span: impl Into<RenderSpan>,
    sample_rate: u32,
    tempo: f64,
    clock: Option<&oc_dsl::timing::ProjectClock>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut pending_trim: Option<&dyn Fn() -> f64>,
    prepare: impl FnOnce() -> Result<OpenSynth, String>,
) -> Result<Vec<f32>, String> {
    if sample_rate == 0 || !valid_tempo(tempo) {
        return Err("invalid native render clock".into());
    }
    let RenderSpan {
        start: process_start,
        capture: window,
    } = span.into();
    if process_start > window.start || window.start > window.end {
        return Err("invalid native render window".into());
    }
    let total_samples = window.len();
    if window.end - process_start > (sample_rate as usize).saturating_mul(600)
        || total_samples.checked_mul(2).is_none()
    {
        return Err("native render exceeds ten-minute allocation limit".into());
    }
    if events
        .windows(2)
        .any(|pair| pair[0].time_samples > pair[1].time_samples)
    {
        return Err("native events must be in timestamp order".into());
    }
    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
        return Err("render cancelled".into());
    }
    let mut synth = prepare()?;
    let automated = events
        .iter()
        .any(|event| matches!(event.event, MidiMessage::PluginParam { .. }));
    // An offline program without parameter edits cannot make an unused
    // modulator audible later. Live and automated renders keep its history.
    if automated {
        synth.prepare_parameter_events(events.iter().map(|event| &event.event));
    } else {
        synth.prepare_fixed_render();
    }
    if (automated || !synth.patch.gain.is_finite() || synth.patch.gain.is_sign_negative())
        && let Some(resolve_trim) = pending_trim.take()
    {
        synth.set_loudness_trim_db(resolve_trim());
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err("render cancelled".into());
        }
    }
    let mut output = if pending_trim.is_none() {
        vec![0.0; total_samples * 2]
    } else {
        Vec::new()
    };
    let mut prefix = Vec::new();
    let mut prefix_start = 0;
    let mut event_index = 0;
    let mut frame = process_start;
    let mut clock_boundary = frame;
    while frame < window.end {
        // A relaxed load per sample costs less than one voice, and keeps the
        // stop latency inside the caller's block bound even when the synth
        // jumps over idle spans.
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err("render cancelled".into());
        }
        if frame == clock_boundary {
            clock_boundary = window.end;
            if let Some(clock) = clock {
                let position = clock.position_at_sample(frame as u64, sample_rate)?;
                synth.set_tempo(position.bpm, sample_rate)?;
                clock_boundary = clock
                    .next_change_sample(frame as u64, sample_rate)?
                    .map(|sample| sample.min(window.end as u64) as usize)
                    .unwrap_or(window.end);
            }
        }
        if synth.is_idle() {
            let next_event_frame = events
                .get(event_index)
                .map(|event| event.time_samples.min(window.end as u64) as usize)
                .unwrap_or(window.end)
                .min(clock_boundary)
                .min(frame.saturating_add(IDLE_POLL_FRAMES));
            if next_event_frame > frame {
                synth.advance_idle(next_event_frame - frame, sample_rate);
                frame = next_event_frame;
                continue;
            }
        }
        while event_index < events.len() && events[event_index].time_samples <= frame as u64 {
            synth.send_midi(&events[event_index].event)?;
            event_index += 1;
        }
        if frame < window.start {
            synth.next_stereo(sample_rate);
            frame += 1;
            continue;
        }
        let output_frame = frame - window.start;
        if let Some(resolve_trim) = pending_trim {
            if prefix.is_empty() {
                prefix_start = output_frame;
                // During conversion both buffers coexist. Count the
                // f64 stereo frame and its f32 result against the normal f32
                // allocation budget, plus the preceding silence in the result.
                const OUTPUT_BYTES: usize = std::mem::size_of::<[f32; 2]>();
                const PREFIX_RATIO: usize =
                    (std::mem::size_of::<[f64; 2]>() + OUTPUT_BYTES).div_ceil(OUTPUT_BYTES);
                let frames = ((total_samples - output_frame) / PREFIX_RATIO)
                    .min((sample_rate as usize).saturating_mul(3));
                prefix = vec![[0.0; 2]; frames];
            }
            if let Some(target) = prefix.get_mut(output_frame - prefix_start) {
                *target = synth.next_stereo_before_master(sample_rate);
                frame += 1;
                continue;
            }
            output = finish_trim_prefix(
                &mut synth,
                resolve_trim,
                prefix_start,
                std::mem::take(&mut prefix),
                total_samples,
                cancel,
            )?;
            pending_trim = None;
        }
        let [left, right] = synth.next_stereo(sample_rate);
        output[output_frame * 2] = left;
        output[output_frame * 2 + 1] = right;
        frame += 1;
    }
    if let Some(resolve_trim) = pending_trim {
        return finish_trim_prefix(
            &mut synth,
            resolve_trim,
            prefix_start,
            prefix,
            total_samples,
            cancel,
        );
    }
    Ok(output)
}

#[cfg(test)]
fn oscillator_sample(waveform: Waveform, phase: f64, dt: f64) -> f64 {
    let mut mip = MipState::default();
    oscillator_sample_with_pulse_width(
        waveform,
        phase,
        dt,
        dt,
        0.5,
        0.0,
        None,
        &mut mip,
        IMPORTED_READOUT_DELAY * dt,
    )
}

/// Table reads are band-limited by their mip chain, so they run once per output
/// sample; analytic waveforms keep the quality oversampling.
#[inline]
fn oscillator_oversampling(waveform: Waveform, quality: usize) -> usize {
    if matches!(waveform, Waveform::Wavetable) {
        1
    } else {
        [1, 2, 4][quality.min(2)]
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn oscillator_sample_with_pulse_width(
    waveform: Waveform,
    phase: f64,
    dt: f64,
    output_dt: f64,
    pulse_width: f64,
    wavetable_position: f64,
    custom_wavetable: Option<&CustomWavetable>,
    mip: &mut MipState,
    phase_delay: f64,
) -> f64 {
    read_warped(
        waveform,
        phase,
        dt,
        output_dt,
        pulse_width,
        OscillatorReadout::new(wavetable_position, custom_wavetable, None),
        mip,
        phase_delay,
    )
}

#[derive(Clone, Copy)]
struct OscillatorReadout<'a> {
    position: f64,
    custom: Option<&'a CustomWavetable>,
    prepared: Option<&'a DefaultWavetableRead>,
}

impl<'a> OscillatorReadout<'a> {
    #[inline]
    fn new(
        position: f64,
        custom: Option<&'a CustomWavetable>,
        prepared: Option<&'a DefaultWavetableRead>,
    ) -> Self {
        Self {
            position,
            custom,
            prepared: prepared.filter(|read| read.position.to_bits() == position.to_bits()),
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn read_warped(
    waveform: Waveform,
    phase: f64,
    dt: f64,
    output_dt: f64,
    pulse_width: f64,
    wavetable: OscillatorReadout<'_>,
    mip: &mut MipState,
    phase_delay: f64,
) -> f64 {
    match waveform {
        Waveform::Sine => sine_lookup_unit(phase),
        Waveform::Saw => 2.0 * phase - 1.0 - poly_blep(phase, dt),
        Waveform::Square => {
            let pulse_width = pulse_width.clamp(0.05, 0.95);
            let raw = if phase < pulse_width { 1.0 } else { -1.0 };
            let mut falling_edge = phase + 1.0 - pulse_width;
            if falling_edge >= 1.0 {
                falling_edge -= 1.0;
            }
            raw + poly_blep(phase, dt) - poly_blep(falling_edge, dt)
        }
        Waveform::Triangle => {
            let raw = 1.0 - 4.0 * (phase - 0.5).abs();
            // Integrate the two-point BLEP residual at the two slope changes.
            // The slopes jump by +8/-8 per cycle, hence 4 times the residual
            // normalized to a slope jump of two. Use output bandwidth even
            // when oscillator substeps are box-averaged.
            raw + 4.0
                * (poly_blamp(phase, output_dt) - poly_blamp((phase + 0.5).fract(), output_dt))
        }
        Waveform::Wavetable => {
            if let Some(read) = wavetable.prepared {
                read.sample(mip, phase, output_dt)
            } else if let Some(table) = wavetable.custom {
                table.sample_mip(mip, phase, wavetable.position, output_dt, phase_delay)
            } else {
                default_shapes_table().sample_mip(mip, phase, wavetable.position, output_dt, 0.0)
            }
        }
        // Source oscillators render through their own engine, never this path.
        Waveform::Granular | Waveform::Spectral => 0.0,
    }
}

/// One active modulation route. Routes are not merged, because polarity,
/// auxiliary scaling and inversion are per-route.
#[derive(Debug, Clone, Copy)]
struct CompiledModRoute {
    source: u8,
    /// Auxiliary source index (`source[1]`); `None` is unity.
    auxiliary: Option<u8>,
    auxiliary_inverted: bool,
    input_curves: [Option<ModInputCurve>; 2],
    bipolar: bool,
    destination: ModDestination,
    /// Amount already scaled into destination units (semitones, octaves, ...).
    amount: f64,
    /// Route shape exponent -1..1, applied before the slew.
    curve: f64,
    /// Normalized primary input power-law bend -1..1 before bipolar recentering.
    curve_in: f64,
    /// Normalized auxiliary depth power-law bend -1..1 before multiplication.
    aux_curve: f64,
    /// Normalized product power-law bend -1..1 before destination scaling.
    curve_out: f64,
    /// One-pole times in seconds; the audio path uses the precomputed coefficients.
    slew_up_seconds: f64,
    slew_down_seconds: f64,
    /// Coefficients for the current sample rate.
    slew_up: f64,
    slew_down: f64,
    /// Optional semitone quantization step for discrete pitch selectors (0 disables).
    pitch_step_semitones: f64,
}

/// One FX-parameter route, flattened for the control-rate update loop.
#[derive(Debug, Clone, Copy)]
struct CompiledFxModRoute {
    source: u8,
    fx_index: u8,
    parameter: FxParam,
    amount: f64,
    bipolar: bool,
    full_sweep_index: Option<u8>,
    // The authored route owns its input shaping. Keep only a bounded row index here.
    shaped_row: Option<u8>,
}

// FX input curves live in the patch rather than expanding the fixed rack table.
const _: () = assert!(std::mem::size_of::<CompiledFxModRoute>() <= 16);

/// A consecutive run of routes that produce the same value every sample.
#[derive(Debug, Clone, Copy, Default)]
struct RouteGroup {
    first: u8,
    len: u8,
}

impl RouteGroup {
    #[inline]
    fn value(
        self,
        route: &CompiledModRoute,
        sources: &[f64; MOD_SOURCE_TABLE.len()],
        slew: &mut [f64; MAX_MOD_ROUTES],
    ) -> f64 {
        let shaped = shape_mod_value(route.value(sources), route.curve);
        if route.immediate_slew() {
            // Preserve each row's target if a live edit enables a slew.
            for offset in 0..self.len as usize {
                slew[self.first as usize + offset] = shaped;
            }
            shaped
        } else {
            let state = &mut slew[self.first as usize];
            *state = slew_step(*state, shaped, route.slew_up, route.slew_down);
            *state
        }
    }
}

impl CompiledModRoute {
    /// True when the route reaches its target in one step, so its slew state is
    /// never read back and adjacent identical routes stay identical.
    #[inline]
    fn immediate_slew(&self) -> bool {
        self.slew_up_seconds <= 0.0 && self.slew_down_seconds <= 0.0
    }

    /// Field-wise identity used to coalesce adjacent routes. The derived slew
    /// coefficients are excluded because they follow the seconds fields.
    fn same_route(&self, other: &Self) -> bool {
        self.source == other.source
            && self.auxiliary == other.auxiliary
            && self.auxiliary_inverted == other.auxiliary_inverted
            && self.input_curves == other.input_curves
            && self.bipolar == other.bipolar
            && self.destination == other.destination
            && self.amount == other.amount
            && self.curve == other.curve
            && self.curve_in == other.curve_in
            && self.aux_curve == other.aux_curve
            && self.curve_out == other.curve_out
            && self.slew_up_seconds == other.slew_up_seconds
            && self.slew_down_seconds == other.slew_down_seconds
            && self.pitch_step_semitones == other.pitch_step_semitones
    }

    /// Evaluate the route for one voice. `sources` holds one value per
    /// [`MOD_SOURCE_TABLE`] entry.
    #[inline]
    fn value(&self, sources: &[f64; MOD_SOURCE_TABLE.len()]) -> f64 {
        let source = MOD_SOURCE_TABLE[self.source as usize];
        let mut value = modulation_primary_value(
            source,
            sources[self.source as usize],
            self.input_curves[0].as_ref(),
            self.curve_in,
            self.bipolar,
        );
        if let Some(auxiliary) = self.auxiliary {
            let index = auxiliary as usize;
            value *= modulation_auxiliary_depth_curved(
                MOD_SOURCE_TABLE[index],
                sources[index],
                self.input_curves[1].as_ref(),
                self.aux_curve,
                self.auxiliary_inverted,
            );
        }
        let mut out = shape_mod_value(value, self.curve_out) * self.amount;
        if self.pitch_step_semitones > 0.0 {
            // Discrete octave selectors step toward zero (`trunc`) so fractional
            // travel below one step holds the current octave rather than jumping early.
            out = (out / self.pitch_step_semitones).trunc() * self.pitch_step_semitones;
        }
        out
    }
}

#[inline]
fn modulation_primary_value(
    source: ModSource,
    value: f64,
    curve: Option<&ModInputCurve>,
    curve_in: f64,
    bipolar: bool,
) -> f64 {
    let value = curve.map_or(value, |curve| curve_mod_input(curve, source, value));
    let value = shape_mod_value(value, curve_in);
    if bipolar && !mod_source_is_bipolar(source) {
        2.0 * value - 1.0
    } else {
        value
    }
}

#[inline]
fn curve_mod_input(curve: &ModInputCurve, source: ModSource, value: f64) -> f64 {
    if mod_source_is_bipolar(source) {
        2.0 * curve.value(0.5 * (value + 1.0)) - 1.0
    } else {
        curve.value(value)
    }
}

/// One warp slot with the knob already mapped through its amount curve.
#[derive(Debug, Clone, Copy)]
struct WarpSlot {
    mode: WarpMode,
    amount: f64,
    var: f64,
    phase: warp_mod::PhaseWarp,
    /// Stage bits resolved once, so the sample loop never classifies the mode.
    flags: u8,
}

const WARP_PHASE: u8 = 1 << 0;
const WARP_FLIP: u8 = 1 << 1;
const WARP_SELFPD: u8 = 1 << 2;
const WARP_EVENODD: u8 = 1 << 3;
const WARP_DIST: u8 = 1 << 4;
const WARP_SYNC: u8 = 1 << 5;
const WARP_RM_GAIN: u8 = 1 << 6;
const WARP_CROSS_OSC: u8 = 1 << 7;

impl WarpSlot {
    fn new(mode: WarpMode, amount: f64, var: f64) -> Self {
        let mut flags = 0;
        if mode.is_phase_warp() {
            flags |= WARP_PHASE;
        }
        if mode == WarpMode::Flip {
            flags |= WARP_FLIP;
        }
        if mode == WarpMode::SelfPd {
            flags |= WARP_SELFPD;
        }
        if mode == WarpMode::EvenOdd {
            flags |= WARP_EVENODD;
        }
        if mode.is_dist() {
            flags |= WARP_DIST;
        }
        if mode == WarpMode::Sync {
            flags |= WARP_SYNC;
        }
        if mode.is_rm_gain() {
            flags |= WARP_RM_GAIN;
        }
        let amount = warp_mod::amount_curve(mode, amount);
        Self {
            mode,
            amount,
            phase: warp_mod::PhaseWarp::new(mode, amount),
            var: if var.is_finite() {
                var.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max)
            } else {
                0.0
            },
            flags,
        }
    }

    #[inline]
    fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }
}

/// Both warp slots of one oscillator, flattened for the audio callback.
#[derive(Debug, Clone, Copy)]
struct WarpParams {
    slot1: WarpSlot,
    slot2: WarpSlot,
    flags: u8,
    has_filter_warp: bool,
    sync_factor: f64,
    pwm_amount: Option<f64>,
    cross_oscillator: warp_mod::CrossOscillatorWarp,
}

impl WarpParams {
    fn new(
        mode1: WarpMode,
        amount1: f64,
        var1: f64,
        mode2: WarpMode,
        amount2: f64,
        var2: f64,
    ) -> Self {
        let slot1 = WarpSlot::new(mode1, amount1, var1);
        let slot2 = WarpSlot::new(mode2, amount2, var2);
        // Both slots scale the same sync increment. Resolve the two-slot
        // topology once per parameter change for all unison members.
        let sync_factor = [slot1, slot2]
            .into_iter()
            .filter(|slot| slot.has(WARP_SYNC))
            .map(|slot| warp_mod::sync_factor(slot.amount))
            .product();
        Self {
            slot1,
            slot2,
            flags: slot1.flags | slot2.flags,
            has_filter_warp: mode1.is_filter_warp() || mode2.is_filter_warp(),
            sync_factor,
            pwm_amount: pwm_slot_amount([slot1, slot2]),
            cross_oscillator: Default::default(),
        }
    }

    fn has_dist(&self) -> bool {
        self.flags & WARP_DIST != 0
    }

    fn with_cross_oscillator(
        mut self,
        carrier: usize,
        history: warp_mod::CrossOscillatorHistory,
    ) -> Self {
        self.cross_oscillator = warp_mod::CrossOscillatorWarp::resolve(
            carrier,
            [
                (self.slot1.mode, self.slot1.amount),
                (self.slot2.mode, self.slot2.amount),
            ],
            history,
        );
        if !self.cross_oscillator.neutral() {
            self.flags |= WARP_CROSS_OSC;
        }
        self
    }

    fn bypass(&self) -> bool {
        // Every mode outside the warp-stage sets is a readout no-op, so an
        // empty flag union is exactly the old `is_bypass()` pair.
        self.flags == 0
    }

    fn has_sync(&self) -> bool {
        self.flags & WARP_SYNC != 0
    }
}

/// Apply post-unison per-oscillator filter warps (`FilterLpf` / `FilterHpf`)
/// and (for sample/granular/spectral sources that bypass the wavetable readout)
/// waveshaping distortion warps in authored slot order.
#[inline]
fn apply_post_unison_warp(
    mut stereo: [f64; 2],
    warp: &WarpParams,
    apply_source_warps: bool,
    filter_states: &mut [[[f64; 2]; 2]; 2],
    sample_rate: f64,
) -> [f64; 2] {
    if apply_source_warps && warp.cross_oscillator.gain != 1.0 {
        stereo[0] *= warp.cross_oscillator.gain;
        stereo[1] *= warp.cross_oscillator.gain;
    }
    for (slot_idx, slot) in [&warp.slot1, &warp.slot2].into_iter().enumerate() {
        if apply_source_warps && slot.has(WARP_DIST) {
            let id = slot.mode.dist_id();
            stereo[0] = warp_mod::shaper(stereo[0], slot.amount, id);
            stereo[1] = warp_mod::shaper(stereo[1], slot.amount, id);
        }
        if slot.mode.is_filter_warp() {
            stereo[0] = warp_mod::process_warp_filter(
                &mut filter_states[slot_idx][0],
                stereo[0],
                slot.mode,
                slot.amount,
                slot.var,
                sample_rate,
            );
            stereo[1] = warp_mod::process_warp_filter(
                &mut filter_states[slot_idx][1],
                stereo[1],
                slot.mode,
                slot.amount,
                slot.var,
                sample_rate,
            );
        }
    }
    stereo
}

/// Fade the played fundamental across the last four percent of the output
/// band. Use the detuned pitch before sync, not a carrier or oversampling
/// substep. Phase and mip state keep advancing during an inaudible sweep.
#[inline]
fn fundamental_gain(cycles_per_frame: f64) -> f64 {
    let pitch = cycles_per_frame.abs();
    if pitch <= 0.48 {
        return 1.0;
    }
    let x = ((0.5 - pitch) * 50.0).max(0.0);
    x * x * (3.0 - 2.0 * x)
}

/// Advance the sync window by the unwarped increment and restart the
/// oscillator when the window wraps. The flag reports that restart.
fn advance_sync_window(
    warp: &WarpParams,
    increment: f64,
    window: &mut f64,
    phase: &mut f64,
) -> (f64, bool) {
    if !warp.has_sync() {
        return (*window, false);
    }
    let next = *window + increment.max(0.0);
    if next >= 1.0 {
        *window = next.rem_euclid(1.0);
        *phase = *window;
        (*window, true)
    } else {
        *window = next;
        (*window, false)
    }
}

/// Exact `rem_euclid(1.0)` with a fast path for values already in `[0, 1)`.
#[inline(always)]
fn wrap_unit(value: f64) -> f64 {
    if (0.0..1.0).contains(&value) {
        value
    } else {
        value.rem_euclid(1.0)
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn oscillator_sample_with_warp(
    waveform: Waveform,
    phase: f64,
    dt: f64,
    output_dt: f64,
    pulse_width: f64,
    wavetable_position: f64,
    custom_wavetable: Option<&CustomWavetable>,
    warp: WarpParams,
    window: f64,
    mip: &mut MipState,
) -> f64 {
    sample_with_warp(
        waveform,
        phase,
        dt,
        output_dt,
        pulse_width,
        OscillatorReadout::new(wavetable_position, custom_wavetable, None),
        &warp,
        window,
        mip,
    )
}

/// Warps slot 2 first, then slot 1. A scratch mip copy keeps extra readouts
/// from advancing the crossfade.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_with_warp(
    waveform: Waveform,
    phase: f64,
    dt: f64,
    output_dt: f64,
    pulse_width: f64,
    wavetable: OscillatorReadout<'_>,
    warp: &WarpParams,
    window: f64,
    mip: &mut MipState,
) -> f64 {
    if warp.bypass() {
        return read_warped(
            waveform,
            phase,
            dt,
            output_dt,
            pulse_width,
            wavetable,
            mip,
            IMPORTED_READOUT_DELAY * output_dt,
        );
    }
    apply_warp(
        waveform,
        phase,
        dt,
        output_dt,
        pulse_width,
        wavetable,
        warp,
        window,
        mip,
    )
}

fn readout_slope(slope: f64) -> f64 {
    if slope.is_finite() && slope > 0.0 {
        slope
    } else {
        1.0
    }
}

// Keep the multi-stage warp kernel shared by all oscillators. The basic
// waveform read stays in the voice loop without duplicating each warp.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn apply_warp(
    waveform: Waveform,
    phase: f64,
    dt: f64,
    output_dt: f64,
    pulse_width: f64,
    wavetable: OscillatorReadout<'_>,
    warp: &WarpParams,
    window: f64,
    mip: &mut MipState,
) -> f64 {
    // Callers pass a phase already in [0, 1); avoid an `fmod` per sample.
    debug_assert!((0.0..=1.0).contains(&phase));
    let phase = if phase.is_finite() { phase } else { 0.0 };
    let flags = warp.flags;
    if let Some(read) = wavetable.prepared
        && waveform == Waveform::Wavetable
    {
        if flags == WARP_EVENODD {
            let [mut output, other] = read.sample_half_cycles(mip, wrap_unit(phase), output_dt);
            for slot in [&warp.slot1, &warp.slot2] {
                if slot.has(WARP_EVENODD) {
                    output += (other + other) * (slot.amount - 0.5);
                }
            }
            return output;
        }
        if flags == WARP_PHASE && warp.pwm_amount.is_none() && warp.slot2.flags == 0 {
            let (warped, slope) = warp.slot1.phase.apply(wrap_unit(phase));
            return read.sample(mip, warped, output_dt * readout_slope(slope));
        }
    }
    // The readout kernel's group delay is a time shift: apply it before the
    // phase map so a folded map is not wrapped past the table edge.
    let readout_delay = match wavetable.custom {
        Some(table) if table.readout == WavetableReadout::PolyphaseAligned => {
            IMPORTED_READOUT_DELAY * output_dt
        }
        _ => 0.0,
    };
    let mut warped = wrap_unit(phase - readout_delay);
    let mut slope = 1.0;
    let mut gain = 1.0;
    for slot in [&warp.slot2, &warp.slot1] {
        if slot.has(WARP_PHASE) {
            let (next, local) = slot.phase.apply(warped);
            warped = next;
            slope *= local;
        }
        if slot.has(WARP_FLIP) {
            gain *= warp_mod::flip_sign(warped, slot.amount);
        }
    }
    let mut fmp_step_dt = 0.0;
    if flags & WARP_CROSS_OSC != 0 {
        warped = wrap_unit(warped + warp.cross_oscillator.phase);
        if warp.cross_oscillator.fmp_depth != 0.0 || warp.cross_oscillator.fmp_step != 0.0 {
            let pi_phi = std::f64::consts::PI * warped;
            let (sin_p, cos_p) = pi_phi.sin_cos();
            let d = warp.cross_oscillator.fmp_depth;
            warped = wrap_unit(warped + d * sin_p);
            slope *= (1.0 + std::f64::consts::PI * d * cos_p).abs().max(1e-3);
            fmp_step_dt = (warp.cross_oscillator.fmp_step * sin_p).abs();
        }
        gain *= warp.cross_oscillator.gain;
    }
    for slot in [&warp.slot1, &warp.slot2] {
        if slot.has(WARP_SELFPD) {
            let mut scratch = *mip;
            let source = read_warped(
                waveform,
                warped,
                dt,
                output_dt,
                pulse_width,
                wavetable,
                &mut scratch,
                0.0,
            );
            warped = wrap_unit(warped + slot.amount * source);
        }
    }
    // Warped rates drive our (deliberate) band-limit selection; a hold or a
    // staircase has no local slope, so it keeps the unwarped rate.
    let slope = readout_slope(slope);
    let mut read_dt = output_dt * slope;
    let mut phase_dt = dt * slope;
    if flags & WARP_CROSS_OSC != 0
        && (warp.cross_oscillator.phase_step != 0.0 || fmp_step_dt != 0.0)
    {
        read_dt = (read_dt + warp.cross_oscillator.phase_step).abs() + fmp_step_dt;
        phase_dt = read_dt * (dt / output_dt.max(f64::MIN_POSITIVE)).clamp(0.0, 1.0);
    }
    let mut output = read_warped(
        waveform,
        warped,
        phase_dt,
        read_dt,
        pulse_width,
        wavetable,
        mip,
        0.0,
    );
    // A PWM map splices a ramp of the default bank onto a hold at the frame's
    // cycle boundary; the read cannot band-limit the two corners that makes.
    if waveform == Waveform::Wavetable
        && wavetable.custom.is_none()
        && let Some(amount) = warp.pwm_amount
    {
        let boundary_slope = default_boundary_slope(mip.level, mip.bin, wavetable.position);
        output += pwm_corner_correction(phase, dt, amount, boundary_slope);
    }
    if flags & (WARP_EVENODD | WARP_DIST | WARP_SYNC | WARP_RM_GAIN) == 0 {
        return output * gain;
    }
    for slot in [&warp.slot1, &warp.slot2] {
        if slot.has(WARP_EVENODD) {
            let mut scratch = *mip;
            let second = read_warped(
                waveform,
                wrap_unit(warped + 0.5),
                dt,
                read_dt,
                pulse_width,
                wavetable,
                &mut scratch,
                0.0,
            );
            output += (second + second) * (slot.amount - 0.5);
        }
    }
    for slot in [&warp.slot1, &warp.slot2] {
        if slot.has(WARP_DIST) {
            output = warp_mod::shaper(output, slot.amount, slot.mode.dist_id());
        }
    }
    for slot in [&warp.slot1, &warp.slot2] {
        if slot.has(WARP_SYNC) {
            gain *= warp_mod::sync_window(window, slot.var);
        }
        if slot.has(WARP_RM_GAIN) {
            gain *= 1.0 - slot.amount;
        }
    }
    output * gain
}

fn poly_blamp(phase: f64, dt: f64) -> f64 {
    let dt = dt.abs().min(0.5);
    if dt == 0.0 {
        return 0.0;
    }
    let distance = phase.min(1.0 - phase);
    if distance < dt {
        let x = 1.0 - distance / dt;
        dt * x * x * x / 3.0
    } else {
        0.0
    }
}

/// The one phase-warp slot when it is a PWM map below the identity amount.
/// Chained phase maps and `amount == 1` (a full-width ramp) have no corners of
/// their own, so they keep the plain readout.
fn pwm_slot_amount(slots: [WarpSlot; 2]) -> Option<f64> {
    let mut amount = None;
    for slot in slots {
        if slot.has(WARP_PHASE) {
            if slot.mode != WarpMode::Pwm || amount.is_some() {
                return None;
            }
            amount = Some(slot.amount);
        }
    }
    amount.filter(|amount| *amount < 1.0)
}

/// Band-limit the corners the PWM map makes in the default bank. The map runs a
/// ramp of the frame out at `1 / amount` and then holds, so both corners are
/// slope jumps of `+/- boundary_slope / amount`; neither is a step, because the
/// readout is a continuous periodic function of table phase. `boundary_slope` is
/// the readout's own slope across the frame's cycle boundary, so the residual is
/// in signal units whatever frame, position and mip level are playing.
#[inline(always)]
fn pwm_corner_correction(phase: f64, dt: f64, amount: f64, boundary_slope: f64) -> f64 {
    let slope = boundary_slope / (2.0 * amount);
    let at_amount = if phase < amount {
        phase - amount + 1.0
    } else {
        phase - amount
    };
    slope * (poly_blamp(phase, dt) - poly_blamp(at_amount, dt))
}

const WAVETABLE_SIZE: usize = 2_048;
const MAX_CUSTOM_WAVETABLE_SAMPLES: usize = WAVETABLE_SIZE * 256;
/// Frames in the built-in table a wavetable oscillator plays when the patch
/// names no table: saw, sine, triangle, double saw, square, then four pulses.
const DEFAULT_SHAPE_COUNT: usize = 9;

/// The default table is a basic-shapes bank, not a single frame: a tableless
/// slot still has to respond to the position control. Frames are sampled from
/// their analytic shape and normalised once; the mip chain band-limits them.
fn default_shapes_table() -> &'static CustomWavetable {
    static TABLE: OnceLock<CustomWavetable> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut samples = Vec::with_capacity(DEFAULT_SHAPE_COUNT * WAVETABLE_SIZE);
        for shape in 0..DEFAULT_SHAPE_COUNT {
            let mut frame: Vec<f64> = (0..WAVETABLE_SIZE)
                .map(|sample| default_shape_sample(shape, sample as f64 / WAVETABLE_SIZE as f64))
                .collect();
            let peak = frame
                .iter()
                .fold(0.0_f64, |peak, sample| peak.max(sample.abs()));
            if peak > f64::EPSILON {
                for sample in &mut frame {
                    *sample /= peak;
                }
            }
            samples.extend(frame);
        }
        CustomWavetable::shape_bank(samples)
    })
}

/// Slope of the default bank's readout across the cycle boundary, per mip level,
/// cutoff bin and frame, in signal units per table cycle. The PWM map splices the
/// ramp to the hold there, so the corner residual needs the readout's slope, not
/// the raw frame's. One bank, built once with the table.
fn default_boundary_slopes()
-> &'static [[[f64; DEFAULT_SHAPE_COUNT]; READOUT_BINS]; MIP_LEVEL_LIMIT] {
    static SLOPES: OnceLock<[[[f64; DEFAULT_SHAPE_COUNT]; READOUT_BINS]; MIP_LEVEL_LIMIT]> =
        OnceLock::new();
    SLOPES.get_or_init(|| {
        let mut slopes = [[[0.0; DEFAULT_SHAPE_COUNT]; READOUT_BINS]; MIP_LEVEL_LIMIT];
        for (level, data) in default_shapes_table()
            .prepare_mips()
            .levels
            .iter()
            .enumerate()
        {
            let level_len = WAVETABLE_SIZE >> level;
            let epsilon = 0.5 / level_len as f64;
            for (bin, row) in slopes[level].iter_mut().enumerate() {
                let table = readout_table(level, bin);
                for (frame, slope) in row.iter_mut().enumerate() {
                    let block = &data[frame * (level_len + table.taps - 1)..];
                    let after = table.read_padded(block, None, level_len, epsilon, 0.);
                    let before = table.read_padded(block, None, level_len, 1.0 - epsilon, 0.);
                    *slope = (after - before) / (2.0 * epsilon);
                }
            }
        }
        slopes
    })
}

/// The default bank's boundary slope at the level and cutoff bin the readout just
/// used, blended across the two frames the position sits between.
fn default_boundary_slope(level: usize, bin: usize, position: f64) -> f64 {
    let slopes = default_boundary_slopes();
    let frame =
        position.clamp(UNIT_FRACTION.min, UNIT_FRACTION.max) * (DEFAULT_SHAPE_COUNT - 1) as f64;
    let first = (frame.floor() as usize).min(DEFAULT_SHAPE_COUNT - 1);
    let second = (first + 1).min(DEFAULT_SHAPE_COUNT - 1);
    let mix = frame.fract();
    let row = &slopes[level.min(MIP_LEVEL_LIMIT - 1)][bin.min(READOUT_BINS - 1)];
    row[first] + (row[second] - row[first]) * mix
}

/// One cycle of a default frame. Shapes run from the full-band saw through the
/// narrowest pulse so the position control has a continuous timbre path.
fn default_shape_sample(shape: usize, phase: f64) -> f64 {
    match shape {
        0 => 2.0 * ((phase + 0.5) % 1.0) - 1.0,
        1 => (TAU * phase).sin(),
        2 => 1.0 - 4.0 * (((phase + 0.25) % 1.0) - 0.5).abs(),
        3 => {
            if phase < 0.5 {
                1.0 - 2.0 * phase
            } else {
                2.0 * phase - 2.0
            }
        }
        4 => {
            if phase < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        _ => {
            let duty = 0.5_f64.powi(shape as i32 - 3);
            if phase >= 0.5 - duty && phase < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
    }
}

fn poly_blep(t: f64, dt: f64) -> f64 {
    if dt <= 0.0 {
        return 0.0;
    }
    if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    } else {
        0.0
    }
}

/// Peak ceiling of the instrument output (-6.2 dBFS) and the level below which
/// it passes the signal untouched. Every gain-raising stage is bounded so this
/// master stage only ever sees the summed worst case; a preview therefore
/// never has to render and measure the figure to stay under the headroom. The
/// transparent knee covers every pinned render. See `docs/synth-levels.md`.
const OUTPUT_CEILING: f64 = 0.49;
const OUTPUT_CEILING_KNEE: f64 = 0.9 * OUTPUT_CEILING;

fn soft_clip(value: f64) -> f64 {
    let magnitude = value.abs();
    if magnitude <= OUTPUT_CEILING_KNEE {
        return value;
    }
    let span = OUTPUT_CEILING - OUTPUT_CEILING_KNEE;
    let shaped = OUTPUT_CEILING - span * (-(magnitude - OUTPUT_CEILING_KNEE) / span).exp();
    shaped.copysign(value)
}

/// The noise oscillator is a bright source; its low end is removed so the
/// noise layer does not dominate the sub/bass bands.
const NOISE_HP_HZ: f64 = 500.0;

/// The BrightWhite sample is a little quieter than the engine's uniform
/// generator; matching its RMS keeps the noise layer at the authored level.
const NOISE_RMS_SCALE: f64 = 0.860;

/// Largest voice-amplitude multiplier a `VoiceAmp` route may reach (+6 dB).
const MAX_VOICE_AMP: f64 = 2.0;

/// Shared filter input stage: gain `(1 + drive)^4`, hard clamp at `+/-1.5`,
/// then `x - (4/27)x^3`; drive 0 stays transparent for unity gain. The cubic
/// clamp is the stage's normalisation: the input gain reaches +24 dB, but the
/// output peak cannot pass `saturate(1.5) = 1.0`, and the master ceiling bounds
/// what is left. See `docs/synth-levels.md`.
#[inline]
fn drive_gain(drive: f64) -> f64 {
    (1.0 + drive.clamp(0.0, 1.0)).powi(4)
}

/// The saturator itself; shared by the drive stage and the Moog input.
#[inline]
fn saturate(value: f64) -> f64 {
    let x = value.clamp(-1.5, 1.5);
    x - (4.0 / 27.0) * x * x * x
}

fn drive_signal(value: f64, drive: f64) -> f64 {
    if drive <= f64::EPSILON {
        return value;
    }
    saturate(value * drive_gain(drive))
}

/// One source's stereo contribution to the dual-filter inputs, or to the dry
/// voice output when the route bypasses both filters.
#[inline]
fn add_routed_source(
    route: SourceFilterRoute,
    source: [f64; 2],
    filter1: &mut [f64; 2],
    filter2: &mut [f64; 2],
    dry: &mut [f64; 2],
) {
    match route.target {
        SourceFilterTarget::Filter1 => {
            filter1[0] += source[0];
            filter1[1] += source[1];
        }
        SourceFilterTarget::Filter2 => {
            filter2[0] += source[0];
            filter2[1] += source[1];
        }
        SourceFilterTarget::Both => {
            let balance = route.balance.clamp(0.0, 1.0);
            let to_filter1 = 1.0 - balance;
            filter1[0] += source[0] * to_filter1;
            filter1[1] += source[1] * to_filter1;
            filter2[0] += source[0] * balance;
            filter2[1] += source[1] * balance;
        }
        SourceFilterTarget::Bypass => {
            dry[0] += source[0];
            dry[1] += source[1];
        }
    }
}

/// Run one channel through the selected voice filter model with cached
/// coefficients; shared by the legacy mix and the per-source path.
#[inline]
fn process_voice_filter(
    svf: &mut StateVariableFilter,
    ladder: &mut LadderFilter,
    moog: &mut MoogLadder,
    input: f64,
    drive: f64,
    coefficients: FilterCoefficients,
    mode: FilterMode,
) -> f64 {
    let model = coefficients.model;
    let input = input * coefficients.drive_input;
    // The drive stage precedes every model. The Moog saturator is always on;
    // the other families keep drive 0 transparent.
    let input = if model.is_moog() {
        saturate(input * drive_gain(drive)) * coefficients.input_gain
    } else {
        drive_signal(input, drive) * coefficients.input_gain
    };
    match coefficients.kind {
        FilterCoeffKind::Comb(comb) => svf.comb.process(input, comb),
        FilterCoeffKind::Phase(phase) => {
            if model == FilterModel::AllPass {
                svf.phase.shift_allpass(input, phase)
            } else {
                let (stages, sign) = model.phase_parameters().expect("phase filter family");
                svf.phase.process(input, phase, stages, sign)
            }
        }
        FilterCoeffKind::Formant(bands) => svf.process_formant(input, bands),
        FilterCoeffKind::DualSvf {
            g,
            damping,
            recip,
            aux_g,
            aux_damping,
            aux_recip,
            aux_gain,
        } => {
            if mode == FilterMode::HighPassPeak {
                svf.process_high_pass_peak(
                    input,
                    g,
                    damping,
                    recip,
                    aux_g,
                    aux_damping,
                    aux_recip,
                    aux_gain,
                )
            } else {
                svf.process_band_reject(input, g, damping, recip, aux_g, aux_damping, aux_recip)
            }
        }
        FilterCoeffKind::Dj {
            g,
            damping,
            recip,
            is_hp,
            wet,
        } => svf.process_dj_mixer(input, g, damping, recip, is_hp, wet),
        FilterCoeffKind::Svf {
            g,
            damping,
            recip,
            skirt_damping,
            skirt_recip,
            peak_band_gain,
            variation,
            peak_response,
        } => match model {
            FilterModel::Scream | FilterModel::Wasp => {
                svf.process_nonlinear_svf(
                    input,
                    g,
                    damping,
                    recip,
                    variation,
                    mode,
                    model == FilterModel::Scream,
                ) * coefficients.loop_output
            }
            FilterModel::Svf1 => svf.process_first_order(input, g, variation, mode),
            FilterModel::Svf3 | FilterModel::Svf4 => svf.process_cascade(
                input,
                g,
                damping,
                recip,
                skirt_damping,
                skirt_recip,
                peak_band_gain,
                peak_response,
                variation,
                mode,
                model.poles() - 2,
            ),
            _ => svf.process_mode_cached(
                input,
                g,
                damping,
                recip,
                peak_band_gain,
                peak_response,
                variation,
                mode,
            ),
        },
        FilterCoeffKind::Ladder { g, k } => {
            ladder.process(
                input,
                g,
                k,
                model == FilterModel::DirtyLadder,
                model.poles(),
            ) * coefficients.loop_output
        }
        FilterCoeffKind::Moog { g, k, feedback } => {
            moog.process(input, g, k, feedback, model.poles()) * coefficients.loop_output
        }
    }
}

fn param_as_f64(value: &ParamValue) -> Option<f64> {
    match value {
        // A switch is a 0/1 parameter: without this arm `lfo.sync: true` was
        // silently dropped while `lfo.sync: 1` worked.
        ParamValue::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        ParamValue::String(text) => text.parse().ok(),
        other => other.as_f64(),
    }
}

fn is_dimensioned_param(value: &ParamValue) -> bool {
    matches!(
        value,
        ParamValue::Time(_)
            | ParamValue::Frequency(_)
            | ParamValue::Db(_)
            | ParamValue::Percentage(_)
            | ParamValue::Cents(_)
    )
}

/// One resolved rack module paired with its 1-based pre-compaction slot.
#[derive(Debug, Clone)]
pub struct ResolvedFxSlot {
    /// 1-based `fx.<slot>.*` index this module originated from (`1..=fx::MAX_SYNTH_FX`).
    pub source_slot: usize,
    /// True when the module type came from the loaded base rack rather than an inline `fx.<slot>.type`.
    pub inherited: bool,
    pub module: SynthFx,
}

/// Complete resolved FX rack produced by applying `fx.count` / `fx.N.*` parameters.
#[derive(Debug, Clone)]
pub struct ResolvedFxRack {
    pub slots: Vec<ResolvedFxSlot>,
}

impl ResolvedFxRack {
    pub fn into_modules(self) -> Vec<SynthFx> {
        self.slots.into_iter().map(|slot| slot.module).collect()
    }

    /// True when any resolved module carries non-parameter state (embedded Conv
    /// impulse or rack filter cutoff/slope metadata) that must stay in the
    /// frozen base patch state alongside parameter overrides.
    pub fn requires_base_fx_preservation(&self) -> bool {
        self.slots.iter().any(|slot| {
            slot.module.impulse.is_some()
                || slot.module.filter_slope.is_some()
                || slot.module.filter_peak_response.is_some()
                || slot.module.filter_cutoff != fx::RackFilterCutoff::Native
        })
    }
}

/// Convert one `ParamValue` against a concrete FX module's schema in
/// `oc-device-schema`. Inherited slot overrides enforce the same schema field
/// constraints for bare and dimensioned values; raw imported `kParam*` keys
/// stay pass-through on numeric project round-trips.
fn resolve_fx_param_value(
    slot: usize,
    fx_type: SynthFxType,
    field: &str,
    raw: &ParamValue,
    inherited_slot: bool,
    source_backed_slot: bool,
) -> Result<Option<f64>, String> {
    use oc_dsp::schema::synth::{SynthUnit, SynthValueKind, find_fx_param};
    if field == "ir_file" {
        if fx_type != SynthFxType::Conv {
            return Err(format!(
                "fx.{slot}.ir_file: parameter is not defined on FX type '{}'",
                fx_type.label()
            ));
        }
        return Ok(None);
    }
    let Some(spec) = find_fx_param(fx_type.label(), field) else {
        if oc_dsp::schema::synth::is_raw_imported_fx_field(field) {
            if source_backed_slot && !is_dimensioned_param(raw) {
                return Ok(param_as_f64(raw));
            }
            return Err(format!(
                "fx.{slot}.{field}: parameter is not defined on FX type '{}'",
                fx_type.label()
            ));
        }
        if inherited_slot || is_dimensioned_param(raw) {
            return Err(format!(
                "fx.{slot}.{field}: parameter is not defined on FX type '{}'",
                fx_type.label()
            ));
        }
        return Ok(param_as_f64(raw));
    };
    if spec.kind == SynthValueKind::String {
        return Ok(None);
    }
    let converted = match (spec.unit, raw) {
        (_, ParamValue::Number(n)) if n.is_finite() => Some(*n),
        (_, ParamValue::Bool(b)) if spec.kind == SynthValueKind::Bool => {
            Some(if *b { 1.0 } else { 0.0 })
        }
        (_, ParamValue::String(label)) if !spec.options.is_empty() => {
            let label = label.trim();
            label
                .parse::<f64>()
                .ok()
                .or_else(|| match_synth_enum_label(spec.options, label))
        }
        (_, ParamValue::String(text)) => text.trim().parse::<f64>().ok(),
        (SynthUnit::Percent, ParamValue::Percentage(p)) if p.is_finite() => Some(*p),
        (_, ParamValue::Percentage(p)) if (0.0..=100.0).contains(p) => {
            Some(spec.min + (*p / 100.0) * (spec.max - spec.min))
        }
        (SynthUnit::Seconds, ParamValue::Time(secs)) if secs.is_finite() => Some(*secs),
        (SynthUnit::Ms, ParamValue::Time(secs)) if secs.is_finite() => Some(*secs * 1000.0),
        (SynthUnit::Hz, ParamValue::Frequency(hz)) if hz.is_finite() => Some(*hz),
        (SynthUnit::Db, ParamValue::Db(db)) if db.is_finite() => Some(*db),
        (SynthUnit::Cents, ParamValue::Cents(c)) if c.is_finite() => Some(*c),
        (SynthUnit::Semitones, ParamValue::Cents(c)) if c.is_finite() => Some(*c / 100.0),
        _ => None,
    };
    let Some(value) = converted else {
        return Err(format!(
            "fx.{slot}.{field}: incompatible value for FX type '{}' ({}..={}{})",
            fx_type.label(),
            spec.min,
            spec.max,
            spec.unit.definition().write_suffix
        ));
    };
    let enforce_range =
        inherited_slot || !matches!(raw, ParamValue::Number(_) | ParamValue::Bool(_));
    if enforce_range && !(spec.min..=spec.max).contains(&value) {
        return Err(format!(
            "fx.{slot}.{field}: value {value} is outside {}..={}{} for FX type '{}'",
            spec.min,
            spec.max,
            spec.unit.definition().write_suffix,
            fx_type.label()
        ));
    }
    if enforce_range && spec.kind == SynthValueKind::Bool && value != 0.0 && value != 1.0 {
        return Err(format!(
            "fx.{slot}.{field}: expected boolean or 0/1 toggle for FX type '{}'",
            fx_type.label()
        ));
    }
    if enforce_range
        && spec.kind == SynthValueKind::Enum
        && (value.fract() != 0.0 || !spec.options.iter().any(|o| o.id as f64 == value))
    {
        return Err(format!(
            "fx.{slot}.{field}: invalid enum option {value} for FX type '{}'",
            fx_type.label()
        ));
    }
    Ok(Some(value))
}

/// Convert a score `ParamValue` into the physical unit the DSP engine reads.
/// `.ocp` parses `ms` suffixes into `ParamValue::Time(seconds)`, so millisecond
/// controls multiply by 1000 here to stay aligned with schema validation.
fn match_synth_enum_label(
    options: &[oc_dsp::schema::synth::SynthEnumOption],
    label: &str,
) -> Option<f64> {
    oc_dsp::schema::synth::match_enum_label(options, label).map(|id| id as f64)
}

fn param_as_f64_for_schema(name: &str, value: &ParamValue) -> Option<f64> {
    let schema = oc_dsp::schema::synth::find_param(name)
        .map(|param| (param.unit, param.min, param.max, param.enum_id))
        .or_else(|| {
            oc_dsp::schema::synth::find_family_field(name)
                .map(|(_, field)| (field.unit, field.min, field.max, field.enum_id))
        });
    if let Some((unit, min, max, enum_id)) = schema {
        match (unit, value) {
            (oc_dsp::schema::synth::SynthUnit::Ms, ParamValue::Time(seconds)) => {
                return Some(*seconds * 1000.0);
            }
            (oc_dsp::schema::synth::SynthUnit::Semitones, ParamValue::Cents(cents))
                if cents.is_finite() =>
            {
                return Some(*cents / 100.0);
            }
            (unit, ParamValue::Percentage(percent))
                if unit != oc_dsp::schema::synth::SynthUnit::Percent
                    && (0.0..=100.0).contains(percent) =>
            {
                return Some(min + (*percent / 100.0) * (max - min));
            }
            (_, ParamValue::String(label)) => {
                if let Ok(parsed) = label.trim().parse::<f64>() {
                    return Some(parsed);
                }
                if let Some(options) = enum_id
                    .and_then(oc_dsp::schema::synth::find_enum)
                    .map(|enumeration| enumeration.options)
                {
                    return match_synth_enum_label(options, label);
                }
                return None;
            }
            _ => {}
        }
    }
    param_as_f64(value)
}

/// Slots with delay storage reserved for comb processing.
#[derive(Clone, Copy)]
struct CombLayout([bool; 2]);

impl CombLayout {
    fn new(patch: &SynthPatch) -> Self {
        Self([patch.filter_model.is_comb(), patch.filter2_model.is_comb()])
    }

    fn filter_slot(name: &str) -> Option<usize> {
        match name {
            "filter.model" => Some(0),
            "filter2.model" => Some(1),
            _ => None,
        }
    }

    fn unprepared_slot(self, name: &str, value: f64) -> Option<usize> {
        let slot = Self::filter_slot(name)?;
        (!self.0[slot] && FilterModel::from_value(value).is_comb()).then_some(slot)
    }
}

/// Admission snapshot of the source engines and rack prepared for audition.
/// Admitted edits preserve the prepared source engines and rack types.
pub struct LiveParameterLayout {
    comb_layout: CombLayout,
    waveforms: [Waveform; 3],
    fx: [Option<SynthFxType>; fx::MAX_SYNTH_FX],
}

impl LiveParameterLayout {
    pub fn new(patch: &SynthPatch) -> Self {
        Self {
            comb_layout: CombLayout::new(patch),
            waveforms: patch.waveforms(),
            fx: std::array::from_fn(|index| patch.fx.get(index).map(|module| module.fx_type)),
        }
    }

    pub fn supports_parameter(&self, name: &str, value: f64) -> bool {
        if name.starts_with("fx.") {
            parse_live_fx_parameter(name, |index| self.fx[index]).is_some()
        } else {
            self.comb_layout.unprepared_slot(name, value).is_none()
                && supports_live_voice_parameter(self.waveforms, name, value)
        }
    }
}

fn supports_live_voice_parameter(waveforms: [Waveform; 3], name: &str, value: f64) -> bool {
    if let Some(parameter) = MpeParameter::from_name(name) {
        // Zone edits require a checked patch reload so they cannot orphan held notes.
        return matches!(parameter, MpeParameter::BendRange);
    }
    if let Some(index) = oscillator_waveform_slot(name) {
        let current = waveforms[index];
        let next = waveform_from_value(value);
        let uses_source_engine =
            |waveform| matches!(waveform, Waveform::Granular | Waveform::Spectral);
        return current == next || (!uses_source_engine(current) && !uses_source_engine(next));
    }
    // Changing granular channel or read mode requires rebuilding prepared source buffers.
    if oscillator_source_slot(name)
        .is_some_and(|(_, rest)| matches!(rest, "granular.channel_mode" | "granular.read_mode"))
    {
        return false;
    }
    // Waveform and curve controls replace the shape. Construction unshares the
    // existing shapes, so a point-count edit can update its shape in place.
    name != "lfo.waveform"
        && lfo_curve_index(name).is_none()
        && extra_lfo_param(name).is_none_or(|(_, field)| field != "waveform")
}

fn oscillator_source_slot(name: &str) -> Option<(usize, &str)> {
    let rest = name.strip_prefix("osc.")?;
    let (slot, field) = rest.split_once('.')?;
    let index = match slot {
        "a" => 0,
        "b" => 1,
        "c" => 2,
        _ => return None,
    };
    Some((index, field))
}

fn parse_live_fx_parameter(
    name: &str,
    fx_type: impl FnOnce(usize) -> Option<SynthFxType>,
) -> Option<(usize, &str)> {
    let (slot, name) = parse_fx_param_name(name)?;
    let index = slot
        .checked_sub(1)
        .filter(|&index| index < fx::MAX_SYNTH_FX)?;
    fx::SynthFxChain::supports_live_parameter(fx_type(index)?, name).then_some((index, name))
}

/// Split `fx.<index>.<field>` using `oc-device-schema` as the single owner.
fn parse_fx_param_name(name: &str) -> Option<(usize, &str)> {
    oc_dsp::schema::synth::parse_fx_key(name)
}

fn fx_type_from_param(value: &ParamValue) -> Option<SynthFxType> {
    match value {
        ParamValue::String(text) => SynthFxType::from_label(text)
            .or_else(|| text.parse().ok().and_then(SynthFxType::from_index)),
        _ => param_as_f64(value).and_then(SynthFxType::from_index),
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod unit_fraction_tests;
