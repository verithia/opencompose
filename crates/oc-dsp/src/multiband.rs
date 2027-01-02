//! Mode-dependent multiband compander.
//!
//! Four bands at most, split by `MultibandCrossover`. Each band has a static
//! gain law around two thresholds: down-compression above `threshold` and
//! up-compression below `threshold_below`, with `range` a bipolar clamp on the
//! gain change. A positive range clamps the change to `[-range, +range]`,
//! a negative value clamps it to `[range, 0]` (cut only), and zero is neutral.
//! Between the thresholds the band is neutral; a band with `ratio_below = 1`
//! and `threshold_below` at the floor has no up-compression.
//!
//! The detector is a stereo-linked peak follower with a fixed fast attack; its
//! release follows the band release. The user attack/release also shape the
//! gain-change envelope, where the slow stage carries sustained reduction.
//!
//! `detector = programme` adds a fast stage beside that envelope: it carries
//! whatever the user attack has not delivered yet and releases in tens of
//! milliseconds. A transient is therefore reduced at its onset, while a
//! sustained level settles on the same reduction as `detector = peak`.

use super::AudioEffect;
use super::audition::{RESIDUAL, settling_steps};
use super::crossover::{
    LINEAR_DELAY, LINEAR_MAX_BLOCK, MAX_BANDS, MIN_FREQ_HZ, MultibandCrossover, PhaseMode, Slope,
};
use super::detector::{db_to_linear, knee_excess};
use oc_audio::AuditionHistory;

/// Lowest value a band range control accepts, in dB.
pub const MIN_RANGE_DB: f64 = -60.0;
/// Highest value a band range control accepts, in dB.
pub const MAX_RANGE_DB: f64 = 60.0;
/// Lowest supported band threshold, in dBFS.
pub const MIN_THRESHOLD_DB: f64 = -60.0;
/// Extended synth-rack band threshold floor for high-depth global threshold sweeps.
pub const SYNTH_MIN_THRESHOLD_DB: f64 = -120.0;
/// Highest supported band threshold, in dBFS.
pub const MAX_THRESHOLD_DB: f64 = 14.2;
const MIN_RATIO: f64 = 1.0;
const MAX_RATIO: f64 = 20.0;
/// Extended synth-rack band ratio ceiling for brickwall imported multiband bands.
pub const SYNTH_MAX_RATIO: f64 = 1_000.0;
const MIN_ATTACK_MS: f64 = 0.1;
const MAX_ATTACK_MS: f64 = 500.0;
const MIN_RELEASE_MS: f64 = 10.0;
const MAX_RELEASE_MS: f64 = 2_000.0;
const MIN_KNEE_DB: f64 = 0.0;
const MAX_KNEE_DB: f64 = 24.0;
const MIN_MAKEUP_DB: f64 = -12.0;
/// Extended synth-rack per-band makeup floor (`-24 dB`) matching imported band trims.
pub const SYNTH_MIN_MAKEUP_DB: f64 = -24.0;
const MAX_MAKEUP_DB: f64 = 24.0;
const MAX_CROSSOVER_HZ: f64 = 20_000.0;
/// Longest shared lookahead line the device allocates, and its control range.
const MAX_LOOKAHEAD_MS: f64 = 20.0;
const KEY_SILENCE_DB: f64 = -600.0;

/// Share of a gain change carried by the fast ballistic stage.
const FAST_SHARE: f64 = 0.35;
/// Fast detector attack; the detector release follows the module release.
const DETECTOR_ATTACK_MS: f64 = 0.1;
/// Slow-stage release time as a multiple of the release knob.
const SLOW_RELEASE_MULTIPLIER: f64 = 3.0;
/// Attack of the fast stage in `detector = programme`. It is fast enough to
/// have delivered the reduction before a low note reaches its first peak.
const PROGRAMME_FAST_ATTACK_MS: f64 = 1.0;
/// Release of the fast stage: a transient's share is gone in tens of
/// milliseconds, so a short event never holds gain through a gap.
const PROGRAMME_FAST_RELEASE_MS: f64 = 40.0;

/// Whether a parameter id names a crossover frequency.
pub fn frequency_param(name: &str) -> bool {
    crossover_frequency_index(name).is_some()
}

fn crossover_frequency_index(name: &str) -> Option<usize> {
    match name {
        "crossover_1" => Some(0),
        "crossover_2" => Some(1),
        "crossover_3" => Some(2),
        _ => None,
    }
}

/// Whether a parameter id names a per-band dB value.
pub fn db_param(name: &str) -> bool {
    matches!(
        band_field(name),
        Some((
            _,
            "threshold" | "threshold_below" | "knee" | "makeup" | "range"
        ))
    )
}

/// Whether a parameter id names a per-band time in milliseconds.
pub fn time_ms_param(name: &str) -> bool {
    matches!(
        band_field(name),
        Some((_, "attack" | "release" | "lookahead"))
    )
}

/// Whether a parameter id names a per-band ratio.
pub fn ratio_param(name: &str) -> bool {
    matches!(band_field(name), Some((_, "ratio" | "ratio_below")))
}

/// Whether a parameter id names a per-band switch.
pub fn switch_param(name: &str) -> bool {
    matches!(band_field(name), Some((_, "enabled" | "solo" | "mute")))
}

/// True for a per-band detector-lookahead control.
pub fn lookahead_param(name: &str) -> bool {
    matches!(band_field(name), Some((_, "lookahead")))
}

/// Parse a `numerator:denominator` ratio into its quotient.
pub fn ratio_code(text: &str) -> Option<f64> {
    let (numerator, denominator) = text.split_once(':')?;
    let numerator = numerator.trim().parse::<f64>().ok()?;
    let denominator = denominator.trim().parse::<f64>().ok()?;
    (numerator.is_finite() && denominator.is_finite() && numerator > 0.0 && denominator > 0.0)
        .then_some(numerator / denominator)
}

/// Map a detector name to its selector code.
pub fn detector_code(text: &str) -> Option<f64> {
    match normalize_choice(text).as_str() {
        "peak" => Some(0.0),
        "programme" | "program" => Some(1.0),
        _ => None,
    }
}

/// Map a band-count label to its selector code.
pub fn band_count_code(name: &str) -> Option<f64> {
    match normalize_choice(name).as_str() {
        "2" | "2_bands" | "two_bands" => Some(0.0),
        "3" | "3_bands" | "three_bands" => Some(1.0),
        "4" | "4_bands" | "four_bands" => Some(2.0),
        _ => None,
    }
}

/// Map a slope label to its selector code.
pub fn slope_code(name: &str) -> Option<f64> {
    match normalize_choice(name).as_str() {
        "6" | "6db" | "6_db" | "6db_oct" | "6_db_oct" | "6db_per_oct" | "6_db_per_oct" => Some(0.0),
        "12" | "12db" | "12_db" | "12db_oct" | "12_db_oct" | "12db_per_oct" | "12_db_per_oct" => {
            Some(1.0)
        }
        "24" | "24db" | "24_db" | "24db_oct" | "24_db_oct" | "24db_per_oct" | "24_db_per_oct" => {
            Some(2.0)
        }
        "36" | "36db" | "36_db" | "36db_oct" | "36_db_oct" | "36db_per_oct" | "36_db_per_oct" => {
            Some(3.0)
        }
        "48" | "48db" | "48_db" | "48db_oct" | "48_db_oct" | "48db_per_oct" | "48_db_per_oct" => {
            Some(4.0)
        }
        _ => None,
    }
}

/// Map a phase-mode label to its selector code.
pub fn phase_mode_code(name: &str) -> Option<f64> {
    match normalize_choice(name).as_str() {
        "minimum" | "minimum_phase" | "min" => Some(0.0),
        "dynamic" | "dynamic_phase" | "dyn" => Some(1.0),
        "linear" | "linear_phase" => Some(2.0),
        _ => None,
    }
}

fn normalize_choice(text: &str) -> String {
    text.trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn band_field(name: &str) -> Option<(usize, &'static str)> {
    let rest = name.strip_prefix("band")?;
    let (index, field) = rest.split_once('_')?;
    let index: usize = index.parse().ok()?;
    if !(1..=MAX_BANDS).contains(&index) {
        return None;
    }
    let field = match field {
        "threshold" => "threshold",
        "threshold_below" => "threshold_below",
        "range" => "range",
        "ratio" => "ratio",
        "ratio_below" => "ratio_below",
        "attack" => "attack",
        "release" => "release",
        "knee" => "knee",
        "makeup" => "makeup",
        "enabled" => "enabled",
        "lookahead" => "lookahead",
        "solo" => "solo",
        "mute" => "mute",
        "detector" => "detector",
        _ => return None,
    };
    Some((index - 1, field))
}

/// Detector law of the whole device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectorMode {
    /// One stereo-linked peak follower with a fixed fast attack and release
    /// controlled by the band release parameter.
    Peak,
    /// A fast stage delivers the reduction the attack has not reached yet, so
    /// a transient is reduced at its onset and a sustained level settles on
    /// the same law.
    Programme,
}

/// Where one band reads its detector level from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DetectorSource {
    /// The band's own split signal, the historical behaviour.
    #[default]
    InBand,
    /// The audio key input, so another track's level ducks this band only.
    Key,
}

impl DetectorSource {
    fn from_code(code: f64) -> Self {
        if code >= 0.5 { Self::Key } else { Self::InBand }
    }

    fn code(self) -> f64 {
        match self {
            Self::InBand => 0.0,
            Self::Key => 1.0,
        }
    }
}

impl DetectorMode {
    fn from_code(value: f64) -> Self {
        if value >= 0.5 {
            Self::Programme
        } else {
            Self::Peak
        }
    }

    fn code(self) -> f64 {
        if self == Self::Programme { 1.0 } else { 0.0 }
    }
}

#[derive(Debug, Clone, Copy)]
struct Band {
    enabled: bool,
    threshold_db: f64,
    threshold_below_db: f64,
    ratio: f64,
    ratio_below: f64,
    attack_ms: f64,
    release_ms: f64,
    knee_db: f64,
    makeup_db: f64,
    range_db: f64,
    detector_db: f64,
    /// Linear-domain peak envelope state (Giannoulis et al. 2012 Fig. 7), avoiding
    /// log-domain zero-crossing singularity drag on high-crest HF bands.
    detector_lin: f64,
    fast_down: f64,
    slow_down: f64,
    fast_up: f64,
    slow_up: f64,
    detector_attack: f64,
    detector_release: f64,
    mode: DetectorMode,
    /// Fast stage of `detector = programme`.
    fast_attack: f64,
    fast_release: f64,
    attack_coefficient: f64,
    release_coefficient: f64,
    slow_release_coefficient: f64,
    last_gr_db: f64,
}

impl Band {
    fn new(sample_rate: u32) -> Self {
        let mut band = Self {
            enabled: true,
            threshold_db: 0.0,
            threshold_below_db: MIN_THRESHOLD_DB,
            ratio: 1.0,
            ratio_below: 1.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            knee_db: 6.0,
            makeup_db: 0.0,
            range_db: 0.0,
            detector_db: -96.0,
            detector_lin: 0.0,
            fast_down: 0.0,
            slow_down: 0.0,
            fast_up: 0.0,
            slow_up: 0.0,
            detector_attack: 0.0,
            detector_release: 0.0,
            mode: DetectorMode::Peak,
            fast_attack: 0.0,
            fast_release: 0.0,
            attack_coefficient: 0.0,
            release_coefficient: 0.0,
            slow_release_coefficient: 0.0,
            last_gr_db: 0.0,
        };
        band.update_times(sample_rate);
        band
    }

    fn update_times(&mut self, sample_rate: u32) {
        let sr = sample_rate as f64;
        self.detector_attack = time_coefficient(DETECTOR_ATTACK_MS, sr);
        self.detector_release = time_coefficient(self.release_ms, sr);
        self.fast_attack = time_coefficient(PROGRAMME_FAST_ATTACK_MS, sr);
        self.fast_release = time_coefficient(PROGRAMME_FAST_RELEASE_MS, sr);
        self.attack_coefficient = time_coefficient(self.attack_ms, sr);
        self.release_coefficient = time_coefficient(self.release_ms, sr);
        self.slow_release_coefficient =
            time_coefficient(self.release_ms * SLOW_RELEASE_MULTIPLIER, sr);
    }

    fn reset(&mut self) {
        self.detector_db = -96.0;
        self.detector_lin = 0.0;
        self.fast_down = 0.0;
        self.slow_down = 0.0;
        self.fast_up = 0.0;
        self.slow_up = 0.0;
        self.last_gr_db = 0.0;
    }

    fn bounds(&self) -> (f64, f64) {
        let limit = self.range_db.abs();
        if self.range_db >= 0.0 {
            (-limit, limit)
        } else {
            (-limit, 0.0)
        }
    }

    fn audition_history(&self) -> Option<u64> {
        let cut = self.enabled && self.range_db != 0.0 && self.ratio > 1.0;
        let boost = self.enabled && self.range_db > 0.0 && self.ratio_below > 1.0;
        if !cut && !boost {
            return Some(0);
        }
        // These states are in dB. A tighter relative residue accounts for
        // the detector's wide level range and conversion back to linear gain.
        let settle = |pole| settling_steps(pole, RESIDUAL.powi(2));
        let detector = settle(self.detector_attack.max(self.detector_release))?;
        let mirrored = || settle(self.attack_coefficient.max(self.slow_release_coefficient));
        let envelopes = if self.mode == DetectorMode::Peak {
            mirrored()?
        } else {
            let cut_frames = if cut {
                // The fast cut follows the part the sustained stage has not
                // delivered yet, so those two stages must settle in series.
                let sustained = settle(self.attack_coefficient.max(self.release_coefficient))?;
                let transient = settle(self.fast_attack.max(self.fast_release))?;
                sustained.saturating_add(transient)
            } else {
                0
            };
            cut_frames.max(if boost { mirrored()? } else { 0 })
        };
        Some(detector.saturating_add(envelopes))
    }

    /// Static gain change in dB: down-compression above `threshold`, up
    /// compression below `threshold_below`, neutral in between.
    fn gain_law(&self, level_db: f64) -> f64 {
        // Keep both authored values intact when two moving thresholds cross.
        // Overlapping knees contribute continuously to the same gain target.
        let lower = self.threshold_below_db.min(self.threshold_db);
        let boost = (1.0 - self.ratio_below.recip()) * knee_excess(lower - level_db, self.knee_db);
        let cut =
            (1.0 - self.ratio.recip()) * knee_excess(level_db - self.threshold_db, self.knee_db);
        boost - cut
    }

    fn process(&mut self, level_db: f64, linear_peak: bool) -> f64 {
        if !self.enabled {
            self.last_gr_db = 0.0;
            return 0.0;
        }
        if linear_peak {
            // Smooth rectified linear amplitude before taking log10 so zero
            // crossings (0.0 instead of -600 dB) do not drag the HF peak detector down.
            let level_lin = db_to_linear(level_db);
            let coefficient = if level_lin > self.detector_lin {
                self.detector_attack
            } else {
                self.detector_release
            };
            self.detector_lin = coefficient * self.detector_lin + (1.0 - coefficient) * level_lin;
            self.detector_db = 20.0 * self.detector_lin.max(1e-30).log10();
        } else {
            let coefficient = if level_db > self.detector_db {
                self.detector_attack
            } else {
                self.detector_release
            };
            self.detector_db = coefficient * self.detector_db + (1.0 - coefficient) * level_db;
        }
        if self.mode == DetectorMode::Programme {
            return self.process_programme();
        }

        let target = self
            .gain_law(self.detector_db)
            .clamp(self.bounds().0, self.bounds().1);
        let down_target = (-target).max(0.0);
        let up_target = target.max(0.0);
        self.fast_down = follow(
            self.fast_down,
            down_target * FAST_SHARE,
            self.attack_coefficient,
            self.release_coefficient,
        );
        self.slow_down = follow(
            self.slow_down,
            down_target * (1.0 - FAST_SHARE),
            self.attack_coefficient,
            self.slow_release_coefficient,
        );
        // The boost is the mirror of the reduction: it builds with the release
        // time and yields with the attack time, so it never rides a transient.
        self.fast_up = follow(
            self.fast_up,
            up_target * FAST_SHARE,
            self.release_coefficient,
            self.attack_coefficient,
        );
        self.slow_up = follow(
            self.slow_up,
            up_target * (1.0 - FAST_SHARE),
            self.slow_release_coefficient,
            self.attack_coefficient,
        );
        let down = self.fast_down + self.slow_down;
        let up = self.fast_up + self.slow_up;
        let (lower, upper) = self.bounds();
        let gain_change = (up - down).clamp(lower, upper);
        self.last_gr_db = down - up;
        gain_change + self.makeup_db
    }

    /// Programme law: the sustained stage keeps the peak law and carries the
    /// sustained reduction with the user attack and release. The fast stage
    /// carries whatever the sustained stage has not delivered yet and lets go
    /// in tens of milliseconds, so a transient is reduced at its onset while a
    /// sustained level settles on exactly the peak law's reduction.
    fn process_programme(&mut self) -> f64 {
        let target = self
            .gain_law(self.detector_db)
            .clamp(self.bounds().0, self.bounds().1);
        let down_target = (-target).max(0.0);
        let up_target = target.max(0.0);
        self.slow_down = follow(
            self.slow_down,
            down_target,
            self.attack_coefficient,
            self.release_coefficient,
        );
        let undelivered = (down_target - self.slow_down).max(0.0);
        self.fast_down = follow(
            self.fast_down,
            undelivered,
            self.fast_attack,
            self.fast_release,
        );
        // The boost keeps the mirror of the peak law, so up-compression below
        // `threshold_below` behaves the same in both modes.
        self.fast_up = follow(
            self.fast_up,
            up_target * FAST_SHARE,
            self.release_coefficient,
            self.attack_coefficient,
        );
        self.slow_up = follow(
            self.slow_up,
            up_target * (1.0 - FAST_SHARE),
            self.slow_release_coefficient,
            self.attack_coefficient,
        );
        let down = self.fast_down + self.slow_down;
        let up = self.fast_up + self.slow_up;
        let (lower, upper) = self.bounds();
        let gain_change = (up - down).clamp(lower, upper);
        self.last_gr_db = -gain_change;
        gain_change + self.makeup_db
    }
}

fn follow(value: f64, target: f64, attack: f64, release: f64) -> f64 {
    let coefficient = if target > value { attack } else { release };
    coefficient * value + (1.0 - coefficient) * target
}

fn time_coefficient(ms: f64, sample_rate: f64) -> f64 {
    (-1.0 / (ms.max(0.01) * 0.001 * sample_rate)).exp()
}

/// Sample `frames` positions behind `position` in a ring written once per frame.
fn ring_at<T: Copy>(ring: &[T], position: usize, frames: usize) -> T {
    ring[(position + ring.len() - frames) % ring.len()]
}

#[derive(Clone, Copy, Default)]
enum KeyLevel {
    #[default]
    Preroll,
    Disconnected,
    Connected(f64),
}

#[derive(Clone, Copy, Default)]
struct DetectorFrame {
    full_peak: f64,
    key: KeyLevel,
}

/// Only automated linear-phase controls need storage. Each registered name
/// owns one bounded row. At most one value wins per frame, in writer order.
struct LinearLane {
    parameter: &'static str,
    frequency_index: Option<usize>,
    values: Box<[f64]>,
    end: usize,
}

/// A band-split compressor with per-band threshold, ratio, time and makeup.
pub struct MultibandCompressor {
    band_count: usize,
    crossover: MultibandCrossover,
    crossover_freqs: [f64; MAX_BANDS - 1],
    slope: Slope,
    phase: PhaseMode,
    bands: [Band; MAX_BANDS],
    mix: f64,
    wet_gain: f64,
    detector_link: f64,
    detector: DetectorMode,
    linear_peak_detector: bool,
    sample_rate: u32,
    last_gr_db: f64,
    in_left: Vec<f64>,
    in_right: Vec<f64>,
    linear_bands: Vec<f64>,
    linear_lanes: Vec<LinearLane>,
    audition_automated: bool,
    dry_left: Vec<f64>,
    dry_right: Vec<f64>,
    dry_pos: usize,
    lookahead_ms: f64,
    /// Authored limit on how far any band can advance its detector tap.
    lookahead_frames: usize,
    lookahead_reserved: bool,
    band_lookahead_ms: [f64; MAX_BANDS],
    band_lookahead_frames: [usize; MAX_BANDS],
    band_solo: [bool; MAX_BANDS],
    band_mute: [bool; MAX_BANDS],
    band_detector: [DetectorSource; MAX_BANDS],
    /// Per-band audio line, written at `delay_pos` and read back by offset.
    band_delay: [[Vec<f64>; 2]; MAX_BANDS],
    delay_pos: usize,
    /// Broadband detectors bypass the split, so this line also covers its latency.
    detector_delay: Vec<DetectorFrame>,
    detector_pos: usize,
}

impl MultibandCompressor {
    /// Prepare a two-band compressor with 1 kHz and 4 kHz crossovers.
    pub fn new(sample_rate: u32) -> Self {
        let capacity = ((sample_rate as f64 * MAX_LOOKAHEAD_MS * 0.001) as usize).max(1);
        let mut compressor = Self {
            band_count: 2,
            crossover: MultibandCrossover::new(sample_rate),
            crossover_freqs: [1_000.0, 4_000.0, 10_000.0],
            slope: Slope::Oct24,
            phase: PhaseMode::Minimum,
            bands: std::array::from_fn(|_| Band::new(sample_rate)),
            mix: 1.0,
            wet_gain: 1.0,
            detector_link: 0.0,
            detector: DetectorMode::Peak,
            linear_peak_detector: false,
            sample_rate,
            last_gr_db: 0.0,
            in_left: vec![0.0; LINEAR_MAX_BLOCK],
            in_right: vec![0.0; LINEAR_MAX_BLOCK],
            linear_bands: vec![0.0; MAX_BANDS * 2 * LINEAR_MAX_BLOCK],
            linear_lanes: Vec::new(),
            audition_automated: false,
            dry_left: vec![0.0; LINEAR_DELAY + capacity],
            dry_right: vec![0.0; LINEAR_DELAY + capacity],
            dry_pos: 0,
            lookahead_ms: 0.0,
            lookahead_frames: 0,
            lookahead_reserved: false,
            band_lookahead_ms: [0.0; MAX_BANDS],
            band_lookahead_frames: [0; MAX_BANDS],
            band_solo: [false; MAX_BANDS],
            band_mute: [false; MAX_BANDS],
            band_detector: [DetectorSource::InBand; MAX_BANDS],
            band_delay: std::array::from_fn(|_| [vec![0.0; capacity + 1], vec![0.0; capacity + 1]]),
            delay_pos: 0,
            detector_delay: vec![DetectorFrame::default(); LINEAR_DELAY + capacity + 1],
            detector_pos: 0,
        };
        compressor.configure_crossover();
        compressor
    }

    fn configure_crossover(&mut self) {
        self.crossover.configure(
            self.band_count,
            self.crossover_freqs,
            self.slope,
            self.phase,
        );
    }

    /// Signed gain change of one band in dB; positive is attenuation.
    pub fn band_gain_reduction_db(&self, band: usize) -> f64 {
        self.bands.get(band).map_or(0.0, |band| band.last_gr_db)
    }

    /// Set the makeup in decibels applied to the sum of the compressed bands.
    pub fn set_wet_makeup_db(&mut self, db: f64) {
        let gain = db_to_linear(db);
        if gain.is_finite() {
            self.wet_gain = gain;
        }
    }

    /// Enable the Giannoulis linear-domain peak envelope detector (eliminates
    /// log-domain zero-crossing droop on high-crest HF bands).
    pub fn set_linear_peak_detector(&mut self, enabled: bool) {
        self.linear_peak_detector = enabled;
    }

    /// Update the IIR sample rate in place without heap allocations.
    pub fn set_sample_rate_rt(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(8_000);
        if self.sample_rate == sr {
            return;
        }
        self.sample_rate = sr;
        self.crossover.set_sample_rate_rt(sr);
        for band in &mut self.bands {
            band.update_times(sr);
        }
        self.lookahead_frames =
            ((sr as f64 * self.lookahead_ms * 0.001) as usize).min(self.lookahead_capacity());
        self.refresh_band_lookahead();
        self.reset_delays();
    }

    /// Set a band's downward and upward thresholds with the extended synth-rack
    /// floor (`-120 dBFS`), keeping `up_db <= down_db`.
    pub fn set_synth_band_thresholds_db(&mut self, band: usize, down_db: f64, up_db: f64) {
        if let Some(item) = self.bands.get_mut(band)
            && down_db.is_finite()
            && up_db.is_finite()
        {
            let down = down_db.clamp(SYNTH_MIN_THRESHOLD_DB, MAX_THRESHOLD_DB);
            let up = up_db.clamp(SYNTH_MIN_THRESHOLD_DB, down);
            item.threshold_db = down;
            item.threshold_below_db = up;
        }
    }

    /// Set a band's downward and upward ratios with the extended synth-rack
    /// ceiling (`1000:1`).
    pub fn set_synth_band_ratio(&mut self, band: usize, ratio: f64, ratio_below: f64) {
        if let Some(item) = self.bands.get_mut(band) {
            if ratio.is_finite() {
                item.ratio = ratio.clamp(MIN_RATIO, SYNTH_MAX_RATIO);
            }
            if ratio_below.is_finite() {
                item.ratio_below = ratio_below.clamp(MIN_RATIO, SYNTH_MAX_RATIO);
            }
        }
    }

    /// Set a band's static makeup trim with the extended synth-rack range (`-24..24 dB`).
    pub fn set_synth_band_makeup_db(&mut self, band: usize, db: f64) {
        if let Some(item) = self.bands.get_mut(band)
            && db.is_finite()
        {
            item.makeup_db = db.clamp(SYNTH_MIN_MAKEUP_DB, MAX_MAKEUP_DB);
        }
    }

    /// Process one native-`f64` stereo frame in IIR mode (`Minimum`/`Dynamic`),
    /// avoiding `f32` truncation and block-dispatch overhead in per-sample racks.
    pub fn process_frame(&mut self, left: f64, right: f64) -> (f64, f64) {
        if self.phase.is_linear() {
            let mut buffer = [left as f32, right as f32];
            self.process(&mut buffer, self.sample_rate);
            return (f64::from(buffer[0]), f64::from(buffer[1]));
        }
        let split = self.crossover.process_frame(left, right);
        self.write_detectors(left, right, None, 0);
        let any_solo = self.any_solo();
        let linear_peak = self.linear_peak_detector;
        let mut neutral = [0.0; 2];
        let mut wet_left = 0.0;
        let mut wet_right = 0.0;
        let mut max_gr: f64 = 0.0;
        for (index, &[split_left, split_right]) in split[..self.band_count].iter().enumerate() {
            let [audio_left, audio_right, detector_left, detector_right] =
                self.delay_band(index, split_left, split_right);
            neutral[0] += audio_left;
            neutral[1] += audio_right;
            let level_db = self.detector_level_db(index, detector_left, detector_right, 0, false);
            let gain_db = self.bands[index].process(level_db, linear_peak);
            if self.audible(index, any_solo) {
                let gain = db_to_linear(gain_db);
                wet_left += audio_left * gain;
                wet_right += audio_right * gain;
                max_gr = max_gr.max(self.bands[index].last_gr_db.max(0.0));
            }
        }
        self.last_gr_db = max_gr;
        let (dry_left, dry_right) = self.dry_delayed(left, right, self.audio_delay());
        let [out_left, out_right] = self.crossover.mix_bands(
            [dry_left, dry_right],
            neutral,
            [wet_left * self.wet_gain, wet_right * self.wet_gain],
            self.mix,
        );
        self.advance_delays();
        (out_left, out_right)
    }

    /// Process a stereo `f64` block in place without allocation. In Linear
    /// phase mode, packs up to 32 frames per FIR/FFT split dispatch instead of
    /// dispatching one frame at a time.
    pub fn process_block_f64(&mut self, block: &mut [[f64; 2]]) {
        if block.is_empty() {
            return;
        }
        if self.phase.is_linear() {
            let mut interleaved = [0.0f32; 64];
            let sr = self.sample_rate;
            for chunk in block.chunks_mut(32) {
                let n = chunk.len();
                for (i, frame) in chunk.iter().enumerate() {
                    interleaved[i * 2] = frame[0] as f32;
                    interleaved[i * 2 + 1] = frame[1] as f32;
                }
                self.process(&mut interleaved[..n * 2], sr);
                for (i, frame) in chunk.iter_mut().enumerate() {
                    frame[0] = f64::from(interleaved[i * 2]);
                    frame[1] = f64::from(interleaved[i * 2 + 1]);
                }
            }
            return;
        }
        for frame in block.iter_mut() {
            let (l, r) = self.process_frame(frame[0], frame[1]);
            frame[0] = l;
            frame[1] = r;
        }
    }

    /// Configured split slope.
    pub fn slope(&self) -> Slope {
        self.slope
    }

    /// Configured phase mode.
    pub fn phase(&self) -> PhaseMode {
        self.phase
    }

    fn set_band_field(&mut self, band: usize, field: &str, value: f64) {
        match field {
            "lookahead" => {
                self.band_lookahead_ms[band] = value.clamp(0.0, MAX_LOOKAHEAD_MS);
                self.refresh_band_lookahead();
                return;
            }
            "solo" => {
                self.band_solo[band] = value >= 0.5;
                return;
            }
            "mute" => {
                self.band_mute[band] = value >= 0.5;
                return;
            }
            "detector" => {
                self.band_detector[band] = DetectorSource::from_code(value);
                return;
            }
            _ => {}
        }
        let item = &mut self.bands[band];
        match field {
            "threshold" => item.threshold_db = value.clamp(MIN_THRESHOLD_DB, MAX_THRESHOLD_DB),
            "threshold_below" => {
                item.threshold_below_db = value.clamp(MIN_THRESHOLD_DB, MAX_THRESHOLD_DB)
            }
            "range" => item.range_db = value.clamp(MIN_RANGE_DB, MAX_RANGE_DB),
            "ratio" => item.ratio = value.clamp(MIN_RATIO, MAX_RATIO),
            "ratio_below" => item.ratio_below = value.clamp(MIN_RATIO, MAX_RATIO),
            "attack" => {
                item.attack_ms = value.clamp(MIN_ATTACK_MS, MAX_ATTACK_MS);
                item.update_times(self.sample_rate);
            }
            "release" => {
                item.release_ms = value.clamp(MIN_RELEASE_MS, MAX_RELEASE_MS);
                item.update_times(self.sample_rate);
            }
            "knee" => item.knee_db = value.clamp(MIN_KNEE_DB, MAX_KNEE_DB),
            "makeup" => item.makeup_db = value.clamp(MIN_MAKEUP_DB, MAX_MAKEUP_DB),
            "enabled" => item.enabled = value >= 0.5,
            _ => {}
        }
    }

    /// Clamp every per-band detector tap to the shared line length.
    fn refresh_band_lookahead(&mut self) {
        let sr = self.sample_rate as f64;
        for band in 0..MAX_BANDS {
            self.band_lookahead_frames[band] =
                ((sr * self.band_lookahead_ms[band] * 0.001) as usize).min(self.lookahead_frames);
        }
    }

    fn lookahead_capacity(&self) -> usize {
        self.band_delay[0][0].len() - 1
    }

    /// A prepared lane moves detector taps within a constant audio delay.
    fn audio_delay(&self) -> usize {
        if self.lookahead_reserved {
            self.lookahead_capacity()
        } else {
            self.lookahead_frames
        }
    }

    fn reset_delays(&mut self) {
        for band in &mut self.band_delay {
            band[0].fill(0.0);
            band[1].fill(0.0);
        }
        self.delay_pos = 0;
        self.detector_delay.fill(DetectorFrame::default());
        self.detector_pos = 0;
    }

    /// Audio and detector samples of one band. The audio is delayed by the
    /// whole line; the detector tap moves towards the live input by that band's
    /// own lookahead.
    fn delay_band(&mut self, index: usize, left: f64, right: f64) -> [f64; 4] {
        let frames = self.audio_delay();
        if frames == 0 {
            return [left, right, left, right];
        }
        let position = self.delay_pos;
        let detector_frames = frames - self.band_lookahead_frames[index];
        let ring = &mut self.band_delay[index];
        ring[0][position] = left;
        ring[1][position] = right;
        [
            ring_at(&ring[0], position, frames),
            ring_at(&ring[1], position, frames),
            ring_at(&ring[0], position, detector_frames),
            ring_at(&ring[1], position, detector_frames),
        ]
    }

    fn write_detectors(
        &mut self,
        left: f64,
        right: f64,
        sidechain: Option<&[[f32; 2]]>,
        frame: usize,
    ) {
        // A connected key is padded with silence when the caller supplies
        // fewer frames than the program block.
        let key = match sidechain {
            Some(key) => KeyLevel::Connected(key.get(frame).map_or(KEY_SILENCE_DB, |[l, r]| {
                20.0 * f64::from(l.abs().max(r.abs())).max(1e-30).log10()
            })),
            None => KeyLevel::Disconnected,
        };
        self.detector_delay[self.detector_pos] = DetectorFrame {
            full_peak: left.abs().max(right.abs()),
            key,
        };
    }

    /// Apply the same advance to a band's in-band, linked, and keyed detectors.
    fn detector_level_db(
        &self,
        index: usize,
        left: f64,
        right: f64,
        crossover_frames: usize,
        key_connected: bool,
    ) -> f64 {
        let band_db = 20.0 * left.abs().max(right.abs()).max(1e-30).log10();
        let keyed = self.band_detector[index] == DetectorSource::Key;
        if !keyed && self.detector_link <= 0.0 {
            return band_db;
        }
        let detector_frames =
            crossover_frames + self.audio_delay() - self.band_lookahead_frames[index];
        let detector = ring_at(&self.detector_delay, self.detector_pos, detector_frames);
        if keyed {
            match detector.key {
                KeyLevel::Connected(level) => return level,
                KeyLevel::Preroll if key_connected => return KEY_SILENCE_DB,
                _ => {}
            }
        }
        if self.detector_link <= 0.0 {
            return band_db;
        }
        let full_db = 20.0 * detector.full_peak.max(1e-30).log10();
        band_db + self.detector_link * (full_db - band_db)
    }

    fn advance_delays(&mut self) {
        if self.audio_delay() > 0 {
            self.delay_pos = (self.delay_pos + 1) % self.band_delay[0][0].len();
        }
        self.detector_pos += 1;
        if self.detector_pos == self.detector_delay.len() {
            self.detector_pos = 0;
        }
    }

    /// True when no solo is active, so every unmuted band is audible.
    fn any_solo(&self) -> bool {
        self.band_solo[..self.band_count].iter().any(|solo| *solo)
    }

    fn audible(&self, index: usize, any_solo: bool) -> bool {
        !self.band_mute[index] && (!any_solo || self.band_solo[index])
    }

    fn process_iir(
        &mut self,
        buffer: &mut [f32],
        sidechain: Option<&[[f32; 2]]>,
        slot: Option<&[f32]>,
    ) {
        let mut frame = 0;
        while frame + 1 < buffer.len() {
            let dry_left = buffer[frame] as f64;
            let dry_right = buffer[frame + 1] as f64;
            let split = self.crossover.process_frame(dry_left, dry_right);
            self.write_detectors(dry_left, dry_right, sidechain, frame / 2);
            let any_solo = self.any_solo();
            let mut neutral = [0.0; 2];
            let mut wet_left = 0.0;
            let mut wet_right = 0.0;
            let mut max_gr: f64 = 0.0;
            for (index, &[split_left, split_right]) in split[..self.band_count].iter().enumerate() {
                let [audio_left, audio_right, detector_left, detector_right] =
                    self.delay_band(index, split_left, split_right);
                neutral[0] += audio_left;
                neutral[1] += audio_right;
                let level_db = self.detector_level_db(
                    index,
                    detector_left,
                    detector_right,
                    0,
                    sidechain.is_some(),
                );
                let gain_db = self.bands[index].process(level_db, self.linear_peak_detector);
                let audible = self.audible(index, any_solo);
                if audible {
                    let gain = db_to_linear(gain_db);
                    wet_left += audio_left * gain;
                    wet_right += audio_right * gain;
                    max_gr = max_gr.max(self.bands[index].last_gr_db.max(0.0));
                }
            }
            self.last_gr_db = max_gr;
            let (dry_left, dry_right) = self.dry_delayed(dry_left, dry_right, self.audio_delay());
            let mix = self.mix * slot.map_or(1.0, |values| f64::from(values[frame / 2]));
            let [output_left, output_right] = self.crossover.mix_bands(
                [dry_left, dry_right],
                neutral,
                [wet_left * self.wet_gain, wet_right * self.wet_gain],
                mix,
            );
            buffer[frame] = output_left as f32;
            buffer[frame + 1] = output_right as f32;
            self.advance_delays();
            frame += 2;
        }
    }

    /// Delay the dry path by `frames` samples; 0 reads the current sample.
    fn dry_delayed(&mut self, left: f64, right: f64, frames: usize) -> (f64, f64) {
        let length = self.dry_left.len();
        if frames == 0 || length == 0 {
            return (left, right);
        }
        let position = self.dry_pos;
        let read = (position + length - frames.min(length)) % length;
        let output = (self.dry_left[read], self.dry_right[read]);
        self.dry_left[position] = left;
        self.dry_right[position] = right;
        self.dry_pos = (position + 1) % length;
        output
    }

    fn set_crossover_frequencies(&mut self, frequencies: [f64; MAX_BANDS - 1]) {
        if frequencies != self.crossover_freqs {
            self.crossover_freqs = frequencies;
            self.crossover.set_frequencies(frequencies);
        }
    }

    fn consume_linear_frequencies(&mut self, lanes: &mut [LinearLane], start: usize, end: usize) {
        let mut frequencies = self.crossover_freqs;
        for lane in lanes {
            if let Some(index) = lane.frequency_index
                && start < lane.end
            {
                let values = &mut lane.values[start..end.min(lane.end)];
                if let Some(&value) = values.iter().rev().find(|value| value.is_finite()) {
                    frequencies[index] = value.clamp(MIN_FREQ_HZ, MAX_CROSSOVER_HZ);
                }
                values.fill(f64::NAN);
            }
        }
        self.set_crossover_frequencies(frequencies);
    }

    fn process_linear(&mut self, buffer: &mut [f32], sidechain: Option<&[[f32; 2]]>) {
        let mut lanes = std::mem::take(&mut self.linear_lanes);
        let frames = buffer.len() / 2;
        let mut offset = 0;
        let mut max_gr: f64 = 0.0;
        while offset < frames {
            let block_offset = offset % LINEAR_MAX_BLOCK;
            if block_offset == 0 {
                max_gr = 0.0;
            }
            let mut block = (frames - offset).min(LINEAR_MAX_BLOCK - block_offset);
            let has_frequencies = lanes
                .iter()
                .any(|lane| lane.frequency_index.is_some() && offset < lane.end);
            if has_frequencies {
                // A point at the first frame participates in a clock update there.
                // Points inside the span can only affect the next update.
                block = block.min(self.crossover.linear_frames_until_update());
                self.consume_linear_frequencies(&mut lanes, offset, offset + 1);
            }
            for frame in 0..block {
                self.in_left[frame] = buffer[(offset + frame) * 2] as f64;
                self.in_right[frame] = buffer[(offset + frame) * 2 + 1] as f64;
            }
            self.crossover.linear_split(
                &self.in_left[..block],
                &self.in_right[..block],
                &mut self.linear_bands,
                block,
            );
            for frame in 0..block {
                let absolute_frame = offset + frame;
                for lane in &mut lanes {
                    if lane.frequency_index.is_none() && absolute_frame < lane.end {
                        let value = std::mem::replace(&mut lane.values[absolute_frame], f64::NAN);
                        if value.is_finite() {
                            self.set_param(lane.parameter, value);
                        }
                    }
                }
                let any_solo = self.any_solo();
                let dry_in_left = self.in_left[frame];
                let dry_in_right = self.in_right[frame];
                self.write_detectors(dry_in_left, dry_in_right, sidechain, absolute_frame);
                let mut wet_left = 0.0;
                let mut wet_right = 0.0;
                for index in 0..self.band_count {
                    let base = (index * 2) * LINEAR_MAX_BLOCK + frame;
                    let left = self.linear_bands[base];
                    let right = self.linear_bands[base + LINEAR_MAX_BLOCK];
                    let [audio_left, audio_right, detector_left, detector_right] =
                        self.delay_band(index, left, right);
                    let level_db = self.detector_level_db(
                        index,
                        detector_left,
                        detector_right,
                        LINEAR_DELAY,
                        sidechain.is_some(),
                    );
                    let gain_db = self.bands[index].process(level_db, self.linear_peak_detector);
                    if self.audible(index, any_solo) {
                        let gain = db_to_linear(gain_db);
                        wet_left += audio_left * gain;
                        wet_right += audio_right * gain;
                        max_gr = max_gr.max(self.bands[index].last_gr_db.max(0.0));
                    }
                }
                let (dry_left, dry_right) =
                    self.dry_delayed(dry_in_left, dry_in_right, LINEAR_DELAY + self.audio_delay());
                let mix = self.mix;
                wet_left *= self.wet_gain;
                wet_right *= self.wet_gain;
                let output_left = if mix >= 1.0 {
                    wet_left
                } else if mix <= 0.0 {
                    dry_left
                } else {
                    dry_left + (wet_left - dry_left) * mix
                };
                let output_right = if mix >= 1.0 {
                    wet_right
                } else if mix <= 0.0 {
                    dry_right
                } else {
                    dry_right + (wet_right - dry_right) * mix
                };
                let position = absolute_frame * 2;
                buffer[position] = output_left as f32;
                buffer[position + 1] = output_right as f32;
                self.advance_delays();
            }
            if has_frequencies && block > 1 {
                self.consume_linear_frequencies(&mut lanes, offset + 1, offset + block);
            }
            self.last_gr_db = max_gr;
            offset += block;
        }
        // A short final or transport-split block owns only its own events.
        // Discard any over-scheduled points without clearing whole rows.
        for lane in &mut lanes {
            if frames < lane.end {
                lane.values[frames..lane.end].fill(f64::NAN);
            }
            lane.end = 0;
        }
        self.linear_lanes = lanes;
    }

    fn process_input(&mut self, buffer: &mut [f32], sidechain: Option<&[[f32; 2]]>) {
        if self.phase.is_linear() {
            self.process_linear(buffer, sidechain);
        } else {
            self.process_iir(buffer, sidechain, None);
        }
    }
}

impl AudioEffect for MultibandCompressor {
    fn audition_history(&self) -> Option<u64> {
        self.audition_history_parts()
            .map(AuditionHistory::total_frames)
    }

    fn audition_history_parts(&self) -> Option<AuditionHistory> {
        if self.audition_automated
            || self.lookahead_reserved
            || !self.crossover.audition_mix_is_settled(self.mix)
        {
            return None;
        }
        let mut signal_frames = 0;
        if self.mix > 0.0 {
            let crossover = self.crossover.audition_history()?;
            let any_solo = self.any_solo();
            let neutral_path = !self.phase.is_linear() && self.mix < 1.0;
            for (index, &history) in crossover[..self.band_count].iter().enumerate() {
                if self.audible(index, any_solo) {
                    let dynamics = self.bands[index].audition_history()?;
                    // The reported latency already covers the whole audio
                    // line. The detector reads ahead by this prepared tap.
                    let needed = dynamics.saturating_sub(self.band_lookahead_frames[index] as u64);
                    signal_frames = signal_frames.max(history.saturating_add(needed));
                } else if neutral_path {
                    signal_frames = signal_frames.max(history);
                }
            }
        }
        // A band's level follower depends on the split and feeds its gain
        // followers. Keep their warm-up in order across the graph.
        Some(AuditionHistory {
            signal_frames,
            feedback_frames: 0,
            gain_frames: 0,
        })
    }

    fn prepare_block(&mut self, _max_frames: usize) -> Result<(), oc_audio::BlockPreparationError> {
        self.crossover.prepare_linear();
        Ok(())
    }

    fn process_parallel(
        &mut self,
        buffer: &mut [f32],
        context: oc_audio::AudioProcessContext<'_>,
        mix: oc_audio::ParallelMix<'_>,
    ) {
        if self.phase.is_linear() {
            self.process_with_context(buffer, context);
            mix.blend(buffer);
            return;
        }
        let key = match context.input {
            oc_audio::AudioProcessInput::Sidechain(samples) => Some(samples.as_chunks::<2>().0),
            _ => None,
        };
        self.process_iir(buffer, key, Some(mix.wet));
    }

    fn supports_sidechain(&self) -> bool {
        true
    }

    fn process_with_sidechain(
        &mut self,
        buffer: &mut [f32],
        sidechain: &[f32],
        _sample_rate: u32,
        _transport: Option<oc_audio::PluginTransport>,
    ) {
        self.process_input(buffer, Some(sidechain.as_chunks::<2>().0));
    }

    fn process(&mut self, buffer: &mut [f32], _sample_rate: u32) {
        self.process_input(buffer, None);
    }

    fn process_with_context(
        &mut self,
        buffer: &mut [f32],
        context: oc_audio::AudioProcessContext<'_>,
    ) {
        let key = match context.input {
            oc_audio::AudioProcessInput::Sidechain(samples) => Some(samples.as_chunks::<2>().0),
            _ => None,
        };
        self.process_input(buffer, key);
    }

    fn set_param(&mut self, name: &str, value: f64) {
        if !value.is_finite() {
            return;
        }
        if let Some(index) = crossover_frequency_index(name) {
            let mut frequencies = self.crossover_freqs;
            frequencies[index] = value.clamp(MIN_FREQ_HZ, MAX_CROSSOVER_HZ);
            self.set_crossover_frequencies(frequencies);
            return;
        }
        match name {
            "band_count" => {
                let bands = 2 + value.round().clamp(0.0, 2.0) as usize;
                if bands != self.band_count {
                    self.band_count = bands;
                    self.configure_crossover();
                }
            }
            "slope" => {
                if let Some(slope) = Slope::from_code(value)
                    && slope != self.slope
                {
                    self.slope = slope;
                    self.configure_crossover();
                }
            }
            "phase_mode" => {
                if let Some(phase) = PhaseMode::from_code(value)
                    && phase != self.phase
                {
                    self.phase = phase;
                    self.configure_crossover();
                }
            }
            "mix" => self.mix = value.clamp(0.0, 1.0),
            "detector_link" => self.detector_link = value.clamp(0.0, 1.0),
            "detector" => {
                self.detector = DetectorMode::from_code(value);
                for band in &mut self.bands {
                    band.mode = self.detector;
                }
            }
            "lookahead" => {
                let ms = value.clamp(0.0, MAX_LOOKAHEAD_MS);
                let frames = ((self.sample_rate as f64 * ms * 0.001) as usize)
                    .min(self.lookahead_capacity());
                self.lookahead_ms = ms;
                if frames != self.lookahead_frames {
                    self.lookahead_frames = frames;
                    if !self.lookahead_reserved {
                        self.reset_delays();
                    }
                }
                self.refresh_band_lookahead();
            }
            _ => {
                if let Some((band, field)) = band_field(name) {
                    self.set_band_field(band, field, value);
                }
            }
        }
    }

    fn prepare_parameter(&mut self, name: &str) -> Option<oc_audio::PreparedParameterHandle> {
        self.lookahead_reserved |=
            oc_device_schema::automation::reserves_latency("multiband", name);
        let param = oc_device_schema::find_device("multiband")?.param(name)?;
        self.audition_automated |= !param.static_only;
        if self.phase.is_linear()
            && !param.static_only
            && !self
                .linear_lanes
                .iter()
                .any(|lane| lane.parameter == param.id)
        {
            self.linear_lanes.push(LinearLane {
                parameter: param.id,
                frequency_index: crossover_frequency_index(param.id),
                values: vec![f64::NAN; LINEAR_MAX_BLOCK].into_boxed_slice(),
                end: 0,
            });
        }
        None
    }

    fn parameter_clock(&self, name: &str) -> Option<(u32, u32)> {
        (self.supports_param_offsets() && crossover_frequency_index(name).is_some())
            .then(|| self.crossover.linear_parameter_clock())
    }

    fn supports_param_offsets(&self) -> bool {
        self.phase.is_linear() && !self.linear_lanes.is_empty()
    }

    fn max_block_frames(&self) -> u32 {
        if self.supports_param_offsets() {
            LINEAR_MAX_BLOCK as u32
        } else {
            u32::MAX
        }
    }

    fn queue_param_at(&mut self, name: &str, value: f64, offset: u32) -> bool {
        let offset = offset as usize;
        if !value.is_finite() || !self.phase.is_linear() || offset >= LINEAR_MAX_BLOCK {
            return false;
        }
        let Some(lane) = self
            .linear_lanes
            .iter_mut()
            .find(|lane| lane.parameter == name)
        else {
            return false;
        };
        lane.values[offset] = value;
        lane.end = lane.end.max(offset + 1);
        true
    }

    fn get_param(&self, name: &str) -> Option<f64> {
        match name {
            "band_count" => Some((self.band_count - 2) as f64),
            "slope" => Some(self.slope.code()),
            "phase_mode" => Some(self.phase.code()),
            "crossover_1" => Some(self.crossover_freqs[0]),
            "crossover_2" => Some(self.crossover_freqs[1]),
            "crossover_3" => Some(self.crossover_freqs[2]),
            "mix" => Some(self.mix),
            "detector_link" => Some(self.detector_link),
            "detector" => Some(self.detector.code()),
            "lookahead" => Some(self.lookahead_ms),
            _ => {
                let (index, field) = band_field(name)?;
                if field == "lookahead" {
                    return Some(self.band_lookahead_ms[index]);
                }
                if field == "solo" {
                    return Some(if self.band_solo[index] { 1.0 } else { 0.0 });
                }
                if field == "mute" {
                    return Some(if self.band_mute[index] { 1.0 } else { 0.0 });
                }
                if field == "detector" {
                    return Some(self.band_detector[index].code());
                }
                let band = self.bands.get(index)?;
                match field {
                    "threshold" => Some(band.threshold_db),
                    "threshold_below" => Some(band.threshold_below_db),
                    "range" => Some(band.range_db),
                    "ratio" => Some(band.ratio),
                    "ratio_below" => Some(band.ratio_below),
                    "attack" => Some(band.attack_ms),
                    "release" => Some(band.release_ms),
                    "knee" => Some(band.knee_db),
                    "makeup" => Some(band.makeup_db),
                    "enabled" => Some(if band.enabled { 1.0 } else { 0.0 }),
                    _ => None,
                }
            }
        }
    }

    fn reset(&mut self) {
        self.crossover.reset();
        for lane in &mut self.linear_lanes {
            lane.values.fill(f64::NAN);
            lane.end = 0;
        }
        for band in &mut self.bands {
            band.reset();
        }
        self.dry_left.fill(0.0);
        self.dry_right.fill(0.0);
        self.dry_pos = 0;
        self.reset_delays();
        self.last_gr_db = 0.0;
    }

    fn latency_samples(&self) -> u32 {
        self.crossover.latency_samples() + self.audio_delay() as u32
    }

    fn tail_samples(&self) -> u32 {
        self.crossover.latency_samples()
    }

    fn gain_reduction_db(&self) -> f64 {
        self.last_gr_db
    }

    fn name(&self) -> &str {
        "Multiband Compander"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crossover::LINEAR_TAPS;

    const SR: u32 = 48_000;

    fn sine(freq: f64, amplitude: f64, frames: usize) -> Vec<f32> {
        let mut buffer = vec![0.0f32; frames * 2];
        for frame in 0..frames {
            let value = (std::f64::consts::TAU * freq * frame as f64 / SR as f64).sin() * amplitude;
            buffer[frame * 2] = value as f32;
            buffer[frame * 2 + 1] = value as f32;
        }
        buffer
    }

    fn rms(buffer: &[f32], start_frame: usize) -> f64 {
        let samples = &buffer[start_frame * 2..];
        (samples.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
    }

    fn compressor(bands: usize, slope: Slope, phase: PhaseMode) -> MultibandCompressor {
        let mut compressor = MultibandCompressor::new(SR);
        compressor.set_param("band_count", (bands - 2) as f64);
        compressor.set_param("slope", slope.code());
        compressor.set_param("phase_mode", phase.code());
        compressor
    }

    #[test]
    fn audition_history_uses_fir_support_filter_targets_and_detector_lookahead() {
        let mut linear = compressor(3, Slope::Oct24, PhaseMode::Linear);
        let fir_history = (LINEAR_TAPS - 1 - LINEAR_DELAY) as u64;
        assert_eq!(linear.audition_history(), Some(fir_history));
        linear.set_param("lookahead", 12.0);
        assert_eq!(linear.audition_history(), Some(fir_history));
        assert_eq!(
            linear.latency_samples(),
            LINEAR_DELAY as u32 + linear.audio_delay() as u32
        );

        linear.set_param("band1_range", -20.0);
        linear.set_param("band1_ratio", 4.0);
        let delayed_detector = linear.audition_history().unwrap();
        linear.set_param("band1_lookahead", 8.0);
        assert_eq!(
            linear.audition_history(),
            Some(delayed_detector - linear.band_lookahead_frames[0] as u64)
        );
        linear.set_param("band1_release", 240.0);
        assert!(linear.audition_history().unwrap() > delayed_detector);
        linear.set_param("mix", 0.0);
        assert_eq!(linear.audition_history(), Some(0));

        let mut minimum = compressor(3, Slope::Oct48, PhaseMode::Minimum);
        minimum.set_param("crossover_1", 170.0);
        let first = minimum.audition_history().unwrap();
        minimum.set_param("crossover_1", 1_700.0);
        let second = minimum.audition_history().unwrap();
        assert!(first > second);
        minimum.process(&mut [0.0; 2], SR);
        assert_eq!(minimum.audition_history(), Some(second));
    }

    #[test]
    fn audition_history_declines_moving_crossovers_and_transient_alignment() {
        let mut dynamic = compressor(2, Slope::Oct24, PhaseMode::Dynamic);
        assert!(dynamic.audition_history().is_some());
        dynamic.set_param("band_count", 1.0);
        assert!(dynamic.audition_history().is_none());

        for phase in [PhaseMode::Minimum, PhaseMode::Linear] {
            let mut moving = compressor(3, Slope::Oct24, phase);
            moving.process(&mut [0.0; 2], SR);
            moving.set_param("crossover_1", 920.0);
            assert!(moving.audition_history().is_none());

            let mut automated = compressor(3, Slope::Oct24, phase);
            let _ = automated.prepare_parameter("crossover_1");
            assert!(automated.audition_history().is_none());
        }

        let mut bypass = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        bypass.process(&mut [0.0; 2], SR);
        bypass.set_param("mix", 0.0);
        assert!(bypass.audition_history().is_none());
        bypass.reset();
        assert_eq!(bypass.audition_history(), Some(0));
    }

    #[test]
    fn cold_multiband_audition_warms_split_and_keyed_gain_for_the_retained_slice() {
        const RATE: u32 = 8_000;
        const START: usize = 10_503;
        const OUTPUT: usize = 390;
        for phase in [PhaseMode::Minimum, PhaseMode::Linear] {
            for mode in [DetectorMode::Peak, DetectorMode::Programme] {
                let construct = || {
                    let mut effect = MultibandCompressor::new(RATE);
                    for (param, value) in [
                        ("phase_mode", phase.code()),
                        ("band_count", 1.0),
                        ("crossover_1", 170.0),
                        ("crossover_2", 1_100.0),
                        ("lookahead", 12.0),
                        ("band1_lookahead", 8.0),
                        ("band1_detector", 1.0),
                        ("band1_threshold", -25.0),
                        ("band1_ratio", 4.0),
                        ("band1_range", -18.0),
                        ("band1_release", 24.0),
                        ("band2_threshold_below", -30.0),
                        ("band2_ratio_below", 2.0),
                        ("band2_range", 8.0),
                        ("band2_release", 20.0),
                        ("detector", mode.code()),
                        ("detector_link", 0.31),
                        ("mix", 0.83),
                    ] {
                        effect.set_param(param, value);
                    }
                    effect.prepare_block(257).unwrap();
                    effect
                };
                let mut continuous = construct();
                let mut cold = construct();
                let history = cold.audition_history().unwrap() as usize;
                let latency = cold.latency_samples() as usize;
                let raw_start = START + history + latency;
                let frames = raw_start + OUTPUT;
                let mut seed = 0xa165_6c17_u32;
                let mut reference: Vec<f32> = (0..frames * 2)
                    .map(|sample| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        let scale = if sample / 2 % 4211 < 3701 { 0.7 } else { 0.08 };
                        ((seed >> 8) as f32 / 8_388_608.0 - 1.0) * scale
                    })
                    .collect();
                let key: Vec<f32> = (0..frames * 2)
                    .map(|i| if i / 2 % 2_507 < 957 { 0.53 } else { 0.04 })
                    .collect();
                let mut replay = reference[START * 2..].to_vec();
                cold.seek_audition(START as u64);
                for (block, key) in replay.chunks_mut(386).zip(key[START * 2..].chunks(386)) {
                    cold.process_with_sidechain(block, key, RATE, None);
                }
                for (block, key) in reference.chunks_mut(514).zip(key.chunks(514)) {
                    continuous.process_with_sidechain(block, key, RATE, None);
                }

                let expected = &reference[raw_start * 2..];
                let actual = &replay[(history + latency) * 2..];
                assert_eq!(actual.len(), expected.len());
                assert!(expected.iter().any(|sample| sample.abs() > 0.2));
                let error = actual
                    .iter()
                    .zip(expected)
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0, f32::max);
                assert!(
                    error < 0.001,
                    "{phase:?} {mode:?} replay differs by {error}"
                );
            }
        }
    }

    fn configured_band(
        compressor: &mut MultibandCompressor,
        band: usize,
        range: f64,
        threshold: f64,
        ratio: f64,
    ) {
        let prefix = format!("band{band}");
        compressor.set_param(&format!("{prefix}_threshold"), threshold);
        compressor.set_param(&format!("{prefix}_range"), range);
        compressor.set_param(&format!("{prefix}_ratio"), ratio);
        compressor.set_param(&format!("{prefix}_knee"), 0.0);
        compressor.set_param(&format!("{prefix}_attack"), 1.0);
        compressor.set_param(&format!("{prefix}_release"), 50.0);
    }

    fn measured_gain(compressor: &mut MultibandCompressor, freq: f64, amplitude: f64) -> f64 {
        let frames = 48_000;
        let input = sine(freq, amplitude, frames);
        let reference = rms(&input, 24_000);
        let mut output = input.clone();
        compressor.process(&mut output, SR);
        let latency = compressor.latency_samples() as usize;
        let measured = rms(&output, 24_000 + latency);
        20.0 * (measured / reference).log10()
    }

    #[test]
    fn neutral_setting_is_level_neutral_for_every_mode_and_slope() {
        let frequencies = [60.0, 250.0, 1_000.0, 3_000.0, 8_000.0, 14_000.0];
        for phase in PhaseMode::ALL {
            for slope in Slope::ALL {
                for bands in 2..=4 {
                    let mut compressor = compressor(bands, slope, phase);
                    for freq in frequencies {
                        compressor.reset();
                        let frames = if phase == PhaseMode::Dynamic {
                            72_000
                        } else {
                            48_000
                        };
                        let input = sine(freq, 0.2, frames);
                        let start = frames / 2;
                        let reference = rms(&input, start);
                        let mut output = input.clone();
                        compressor.process(&mut output, SR);
                        let latency = compressor.latency_samples() as usize;
                        let measured = rms(&output, start + latency);
                        let deviation = 20.0 * (measured / reference).log10();
                        assert!(
                            deviation.abs() <= 0.1,
                            "{phase:?} {slope:?} {bands} bands at {freq} Hz deviated {deviation} dB"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn two_knees_have_continuous_gain_and_slope_and_no_unrequested_lift() {
        let mut band = Band::new(SR);
        band.threshold_db = -20.0;
        band.ratio = 4.0;
        band.knee_db = 12.0;
        for (input, gain) in [(-26.0, 0.0), (-20.0, -1.125), (-14.0, -4.5), (-8.0, -9.0)] {
            assert_eq!(band.gain_law(input), gain);
        }
        for level in -90..=0 {
            assert!(band.gain_law(level as f64) <= 0.0);
        }
        band.threshold_below_db = -40.0;
        band.ratio_below = 2.0;
        assert_eq!(band.gain_law(-40.0), 0.75);
        assert_eq!(band.gain_law(-50.0), 5.0);
        let step = 1.0e-5;
        for edge in [-46.0, -34.0, -26.0, -14.0] {
            let center = band.gain_law(edge);
            let left = (center - band.gain_law(edge - step)) / step;
            let right = (band.gain_law(edge + step) - center) / step;
            assert!(
                (left - right).abs() < 1e-6,
                "knee at {edge}: {left} vs {right}"
            );
        }
        band.knee_db = 0.0;
        band.threshold_below_db = -10.0;
        assert_eq!(band.gain_law(-20.0), 0.0);
        assert_eq!(band.gain_law(-24.0), 2.0);
        assert_eq!(band.gain_law(-16.0), -3.0);
    }

    #[test]
    fn positive_range_allows_boost_and_cut() {
        let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("crossover_1", 1_000.0);
        configured_band(&mut compressor, 1, 6.0, -20.0, 10.0);
        compressor.set_param("band1_threshold_below", -30.0);
        compressor.set_param("band1_ratio_below", 10.0);
        let cut = measured_gain(&mut compressor, 200.0, 0.9);
        println!("range +6 cut: {cut:.3} dB");
        assert!(
            (cut + 6.0).abs() < 0.4,
            "positive range cut was {cut} dB, expected -6"
        );
        compressor.reset();
        let boost = measured_gain(&mut compressor, 200.0, 0.01);
        println!("range +6 boost: {boost:.3} dB");
        assert!(
            (boost - 6.0).abs() < 0.6,
            "positive range boost was {boost} dB, expected +6"
        );
    }

    #[test]
    fn boost_does_not_ride_a_note_onset() {
        // The boost is for sustained quiet programme. A note that rises into
        // the up region must settle at the same boost as a steady tone, not
        // carry the start-of-signal transient into the attack.
        let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("crossover_1", 1_000.0);
        configured_band(&mut compressor, 1, 60.0, -10.0, 4.0);
        compressor.set_param("band1_threshold_below", -30.0);
        compressor.set_param("band1_ratio_below", 2.0);
        compressor.set_param("band1_attack", 90.0);
        compressor.set_param("band1_release", 250.0);

        let frames = 48_000;
        let mut onset = sine(200.0, 0.02, frames);
        for frame in 0..2_880 {
            let ramp = (frame as f32 / 2_880.0).powi(2);
            onset[frame * 2] *= ramp;
            onset[frame * 2 + 1] = onset[frame * 2];
        }
        let mut gains = Vec::new();
        for start in (0..frames).step_by(48) {
            let mut block = onset[start * 2..(start + 48) * 2].to_vec();
            compressor.process(&mut block, SR);
            gains.push(compressor.band_gain_reduction_db(0));
        }
        let settled = gains[gains.len() - 1];
        let peak = gains.iter().copied().fold(0.0f64, f64::min);
        assert!(
            peak >= settled - 1.0,
            "onset boost peaked at {peak} dB against settled {settled} dB"
        );
    }

    #[test]
    fn below_threshold_ratio_adds_a_measured_boost() {
        let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("crossover_1", 1_000.0);
        configured_band(&mut compressor, 1, 60.0, -10.0, 4.0);
        compressor.set_param("band1_threshold_below", -30.0);
        compressor.set_param("band1_ratio_below", 2.0);
        // A -40 dB band sits 10 dB under the up threshold; ratio 2:1 boosts 5 dB.
        let gain = measured_gain(&mut compressor, 200.0, 0.01);
        assert!((gain - 5.0).abs() < 0.5, "up-compression gain {gain} dB");
    }

    #[test]
    fn linked_detector_follows_the_full_band_level() {
        let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("crossover_1", 1_000.0);
        configured_band(&mut compressor, 1, 60.0, -20.0, 4.0);
        compressor.set_param("band1_attack", 1.0);
        compressor.set_param("band1_release", 50.0);
        compressor.set_param("band2_range", 0.0);
        let frames = 24_000;
        let mut buffer = vec![0.0f32; frames * 2];
        for frame in 0..frames {
            let t = frame as f64 / SR as f64;
            let value = 0.02 * (std::f64::consts::TAU * 200.0 * t).sin()
                + 0.8 * (std::f64::consts::TAU * 5_000.0 * t).sin();
            buffer[frame * 2] = value as f32;
            buffer[frame * 2 + 1] = value as f32;
        }
        let mut unlinked = buffer.clone();
        compressor.process(&mut unlinked, SR);
        let independent = compressor.band_gain_reduction_db(0);
        compressor.reset();
        compressor.set_param("detector_link", 1.0);
        let mut linked = buffer.clone();
        compressor.process(&mut linked, SR);
        let shared = compressor.band_gain_reduction_db(0);
        assert!(
            independent.abs() < 0.5,
            "unlinked low band moved {independent}"
        );
        assert!(shared > 5.0, "linked low band reduction {shared} dB");
    }

    #[test]
    fn negative_range_clamps_downward_and_blocks_boost() {
        let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("crossover_1", 1_000.0);
        configured_band(&mut compressor, 1, -6.0, -20.0, 10.0);
        compressor.set_param("band1_threshold_below", -30.0);
        compressor.set_param("band1_ratio_below", 10.0);
        let cut = measured_gain(&mut compressor, 200.0, 0.9);
        println!("range -6 cut: {cut:.3} dB");
        assert!(
            (cut + 6.0).abs() < 0.4,
            "negative range cut was {cut} dB, expected -6"
        );
        compressor.reset();
        let boost = measured_gain(&mut compressor, 200.0, 0.01);
        println!("range -6 boost: {boost:.3} dB");
        assert!(
            boost.abs() < 0.4,
            "negative range boosted quiet content by {boost} dB"
        );
    }

    #[test]
    fn attack_and_release_are_measured_against_the_knob() {
        let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("crossover_1", 1_000.0);
        configured_band(&mut compressor, 1, -12.0, -24.0, 10.0);
        compressor.set_param("band1_attack", 5.0);
        compressor.set_param("band1_release", 100.0);
        compressor.set_param("band2_range", 0.0);

        let frames = 48_000;
        let step = frames / 3;
        let mut buffer = sine(200.0, 0.7, frames);
        for frame in 0..step {
            buffer[frame * 2] = 0.0;
            buffer[frame * 2 + 1] = 0.0;
        }
        for frame in (2 * step)..frames {
            buffer[frame * 2] = 0.0;
            buffer[frame * 2 + 1] = 0.0;
        }

        let mut attack_63 = None;
        let mut release_start = None;
        let mut release_63 = None;
        for frame in 0..frames {
            let start = frame * 2;
            let mut chunk = [buffer[start], buffer[start + 1]];
            compressor.process(&mut chunk, SR);
            buffer[start] = chunk[0];
            buffer[start + 1] = chunk[1];
            if frame == 2 * step {
                release_start = Some(compressor.band_gain_reduction_db(0));
            } else if frame > 2 * step {
                let gr = compressor.band_gain_reduction_db(0);
                if release_63.is_none()
                    && let Some(start_gr) = release_start
                    && gr <= start_gr * 0.63
                {
                    release_63 = Some(frame - 2 * step);
                }
            } else if frame > step && attack_63.is_none() {
                let gr = compressor.band_gain_reduction_db(0);
                if gr >= 0.63 * 12.0 {
                    attack_63 = Some(frame - step);
                }
            }
        }
        let attack =
            attack_63.expect("gain reduction never reached 63%") as f64 / SR as f64 * 1000.0;
        println!("attack 63%: {attack:.2} ms for a 5 ms knob");
        assert!(
            (3.5..=6.5).contains(&attack),
            "attack 63% was {attack} ms for a 5 ms knob"
        );
        let release = release_63.expect("gain reduction never released to 63% of its initial value")
            as f64
            / SR as f64
            * 1000.0;
        println!("release to 63% of initial GR: {release:.2} ms for a 100 ms knob");
        assert!(
            (60.0..=150.0).contains(&release),
            "release to 63% of initial GR was {release} ms for a 100 ms knob"
        );
    }

    #[test]
    fn disabled_band_applies_no_gain_change() {
        let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("crossover_1", 1_000.0);
        configured_band(&mut compressor, 1, -12.0, -24.0, 10.0);
        compressor.set_param("band1_enabled", 0.0);
        let gain = measured_gain(&mut compressor, 200.0, 0.9);
        assert!(
            gain.abs() < 0.05,
            "disabled band changed level by {gain} dB"
        );
    }

    #[test]
    fn a_tone_in_band_one_only_moves_band_one() {
        for phase in [PhaseMode::Minimum, PhaseMode::Linear] {
            let mut compressor = compressor(2, Slope::Oct24, phase);
            compressor.set_param("crossover_1", 1_000.0);
            configured_band(&mut compressor, 1, -12.0, -30.0, 8.0);
            configured_band(&mut compressor, 2, -12.0, -30.0, 8.0);
            let input = sine(200.0, 0.6, 24_000);
            let mut output = input;
            compressor.process(&mut output, SR);
            let low_gr = compressor.band_gain_reduction_db(0);
            let high_gr = compressor.band_gain_reduction_db(1);
            assert!(low_gr > 5.0, "{phase:?} low band moved {low_gr} dB");
            assert!(
                high_gr < 0.5,
                "{phase:?} high band moved {high_gr} dB from a 200 Hz tone"
            );
        }
    }

    #[test]
    fn latency_is_reported_and_linear_impulse_lands_on_it() {
        for phase in PhaseMode::ALL {
            let compressor = compressor(2, Slope::Oct24, phase);
            let reported = compressor.latency_samples();
            let expected = if phase == PhaseMode::Linear {
                LINEAR_DELAY as u32
            } else {
                0
            };
            println!("latency {phase:?}: {reported} frames");
            assert_eq!(reported, expected, "{phase:?} latency");
        }

        let mut compressor = compressor(4, Slope::Oct48, PhaseMode::Linear);
        compressor.set_param("crossover_1", 200.0);
        compressor.set_param("crossover_2", 2_000.0);
        compressor.set_param("crossover_3", 8_000.0);
        let frames = LINEAR_TAPS * 2;
        let mut buffer = vec![0.0f32; frames * 2];
        buffer[0] = 0.5;
        buffer[1] = 0.5;
        compressor.process(&mut buffer, SR);
        let mut peak = 0.0;
        let mut peak_frame = 0;
        for frame in 0..frames {
            let value = buffer[frame * 2].abs();
            if value > peak {
                peak = value;
                peak_frame = frame;
            }
        }
        assert!(
            (peak_frame as i64 - LINEAR_DELAY as i64).abs() <= 2,
            "impulse peaked at {peak_frame}, expected {}",
            LINEAR_DELAY
        );
        assert!(peak > 0.49, "impulse peak was {peak}");
    }

    #[test]
    fn linear_mode_does_not_overshoot_the_declared_ceiling() {
        let mut compressor = compressor(4, Slope::Oct48, PhaseMode::Linear);
        compressor.set_param("crossover_1", 150.0);
        compressor.set_param("crossover_2", 1_500.0);
        compressor.set_param("crossover_3", 9_000.0);
        let frames = 48_000;
        let mut input = sine(100.0, 0.95, frames);
        // A step at the sine crest pushes the peak to 0.99 FS; the linear-phase
        // split must not ring above the declared 1.0 ceiling.
        for frame in 12_120..12_220 {
            let envelope = 1.0 - (frame - 12_120) as f64 / 100.0;
            let value = (input[frame * 2] as f64 + 0.04 * envelope).min(0.99) as f32;
            input[frame * 2] = value;
            input[frame * 2 + 1] = value;
        }
        let mut output = input.clone();
        compressor.process(&mut output, SR);
        let latency = compressor.latency_samples() as usize;
        let ceiling = 1.0;
        let peak = output[latency * 2..]
            .iter()
            .fold(0.0f64, |peak, sample| peak.max(sample.abs() as f64));
        println!("linear mode peak amplitude: {peak:.6}");
        assert!(
            peak <= ceiling,
            "linear mode peaked at {peak} above the {ceiling} ceiling"
        );
        // After latency compensation the output is the input, sample for sample.
        let mut worst = 0.0f64;
        for frame in 0..frames - latency {
            let expected = input[frame * 2] as f64;
            let actual = output[(frame + latency) * 2] as f64;
            worst = worst.max((actual - expected).abs());
        }
        assert!(worst < 1e-6, "linear reconstruction error was {worst}");
    }

    #[test]
    fn parallel_mix_preserves_neutral_splits_and_the_exact_dry_endpoint() {
        let mut input = sine(1_000.0, 0.1, 2_400);
        input[1] = -0.3;
        for phase in [PhaseMode::Minimum, PhaseMode::Dynamic] {
            for slope in Slope::ALL {
                for count in 2..=4 {
                    let mut fx = compressor(count, slope, phase);
                    let mut wet = input.clone();
                    fx.process(&mut wet, SR);
                    for mix in [0.0, 0.25, 0.5, 0.75] {
                        fx.reset();
                        fx.set_param("mix", mix);
                        let mut output = input.clone();
                        fx.process(&mut output, SR);
                        let expected = if mix == 0.0 { &input } else { &wet };
                        assert!(
                            output
                                .iter()
                                .zip(expected)
                                .all(|(a, b)| (a - b).abs() < 1e-6),
                            "{phase:?}, {slope:?}, {count} bands, mix {mix}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn crossing_the_dry_endpoint_does_not_flip_phase_in_one_frame() {
        let mut fx = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        fx.set_param("crossover_1", 1_000.0);
        let input = sine(1_000.0, 0.3, 2_400);
        let mut output = input.clone();
        // Toggle at the crest so a raw/allpass switch would jump by 0.6.
        let start = 972 * 2;
        let end = 1_932 * 2;
        fx.set_param("mix", 0.0);
        fx.process(&mut output[..start], SR);
        fx.set_param("mix", 1e-6);
        fx.process(&mut output[start..end], SR);
        fx.set_param("mix", 0.0);
        fx.process(&mut output[end..], SR);
        assert_eq!(&output[..start], &input[..start]);
        assert!(output[end - 96] < -0.29);
        let settled = end + 2 * 144;
        assert_eq!(&output[settled..], &input[settled..]);
        for edge in [start, end] {
            assert!((output[edge] - output[edge - 2]).abs() < 0.02);
        }
        fx.reset();
        fx.set_param("mix", 1.0);
        let mut restart = input.clone();
        fx.process(&mut restart, SR);
        assert_ne!(&restart[..96], &input[..96]);
    }

    #[test]
    fn linear_mix_keeps_the_dry_path_latency_aligned() {
        let mut compressor = compressor(3, Slope::Oct24, PhaseMode::Linear);
        compressor.set_param("mix", 0.5);
        let frames = 24_000;
        let input = sine(500.0, 0.3, frames);
        let mut output = input.clone();
        compressor.process(&mut output, SR);
        let latency = compressor.latency_samples() as usize;
        let mut worst = 0.0f64;
        for frame in 0..frames - latency {
            let expected = input[frame * 2] as f64;
            let actual = output[(frame + latency) * 2] as f64;
            worst = worst.max((actual - expected).abs());
        }
        assert!(
            worst < 1e-6,
            "dry/wet path misalignment was {worst} after latency"
        );
    }

    #[test]
    fn reset_is_deterministic_for_every_mode() {
        for phase in PhaseMode::ALL {
            let input = sine(1_000.0, 0.3, 9_600);
            let mut compressor = compressor(3, Slope::Oct36, phase);
            configured_band(&mut compressor, 1, -9.0, -24.0, 4.0);
            let mut first = input.clone();
            compressor.process(&mut first, SR);
            compressor.reset();
            let mut second = input.clone();
            compressor.process(&mut second, SR);
            assert_eq!(first, second, "{phase:?} reset was not deterministic");
        }
    }

    #[test]
    fn extreme_settings_stay_finite() {
        for phase in PhaseMode::ALL {
            let input = sine(100.0, 1.0, 24_000);
            let mut output = input.clone();
            let mut compressor = compressor(4, Slope::Oct48, phase);
            for band in 1..=4 {
                let prefix = format!("band{band}");
                compressor.set_param(&format!("{prefix}_threshold"), -60.0);
                compressor.set_param(&format!("{prefix}_range"), 60.0);
                compressor.set_param(&format!("{prefix}_ratio"), 20.0);
                compressor.set_param(&format!("{prefix}_attack"), 0.1);
                compressor.set_param(&format!("{prefix}_release"), 10.0);
                compressor.set_param(&format!("{prefix}_knee"), 24.0);
                compressor.set_param(&format!("{prefix}_makeup"), 24.0);
                compressor.set_param(&format!("{prefix}_lookahead"), 20.0);
                compressor.set_param(&format!("{prefix}_solo"), 1.0);
                compressor.set_param(&format!("{prefix}_mute"), 1.0);
            }
            compressor.set_param("lookahead", 20.0);
            compressor.set_param("mix", 1.0);
            compressor.process(&mut output, SR);
            assert!(output.iter().all(|value| value.is_finite()));
        }
    }

    #[test]
    fn solo_and_mute_select_which_bands_sum() {
        let mut compressor = compressor(3, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("crossover_1", 500.0);
        compressor.set_param("crossover_2", 4_000.0);
        for frequency in [100.0, 1_000.0, 8_000.0] {
            let gain = measured_gain(&mut compressor, frequency, 0.2);
            println!("neutral {frequency} Hz: {gain:.2} dB");
            assert!(
                gain.abs() < 0.1,
                "{frequency} Hz was not neutral: {gain} dB"
            );
        }

        compressor.set_param("band2_solo", 1.0);
        let low = measured_gain(&mut compressor, 100.0, 0.2);
        let mid = measured_gain(&mut compressor, 1_000.0, 0.2);
        let high = measured_gain(&mut compressor, 8_000.0, 0.2);
        println!("band 2 solo: {low:.2} / {mid:.2} / {high:.2} dB");
        assert!(low < -40.0, "solo left the low band at {low} dB");
        assert!(high < -20.0, "solo left the high band at {high} dB");
        assert!(
            mid.abs() < 1.0,
            "the soloed band moved {mid} dB from its own magnitude"
        );

        compressor.reset();
        compressor.set_param("band2_solo", 0.0);
        compressor.set_param("band1_mute", 1.0);
        let low = measured_gain(&mut compressor, 100.0, 0.2);
        let mid = measured_gain(&mut compressor, 1_000.0, 0.2);
        println!("band 1 mute: {low:.2} / {mid:.2} dB");
        assert!(low < -40.0, "mute left the low band at {low} dB");
        assert!(mid.abs() < 1.0, "mute moved the mid band by {mid} dB");
    }

    #[test]
    fn mute_wins_over_solo() {
        let mut compressor = compressor(3, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("crossover_1", 500.0);
        compressor.set_param("crossover_2", 4_000.0);
        compressor.set_param("band1_solo", 1.0);
        compressor.set_param("band1_mute", 1.0);
        let low = measured_gain(&mut compressor, 100.0, 0.2);
        let mid = measured_gain(&mut compressor, 1_000.0, 0.2);
        println!("solo plus mute: {low:.2} / {mid:.2} dB");
        assert!(low < -40.0, "a muted solo still summed at {low} dB");
        assert!(mid < -20.0, "the solo did not keep the other bands out");
    }

    #[test]
    fn lookahead_is_the_reported_latency_and_delays_the_output() {
        let mut compressor = compressor(3, Slope::Oct24, PhaseMode::Linear);
        compressor.set_param("lookahead", 5.0);
        let frames = LINEAR_TAPS * 2;
        let mut buffer = vec![0.0f32; frames * 2];
        buffer[0] = 0.5;
        buffer[1] = 0.5;
        compressor.process(&mut buffer, SR);
        let expected = LINEAR_DELAY + (SR as usize * 5 / 1_000);
        assert_eq!(compressor.latency_samples() as usize, expected);
        let mut peak = 0.0;
        let mut peak_frame = 0;
        for frame in 0..frames {
            let value = buffer[frame * 2].abs();
            if value > peak {
                peak = value;
                peak_frame = frame;
            }
        }
        println!("lookahead 5 ms impulse: frame {peak_frame} of {expected}");
        assert!(
            (peak_frame as i64 - expected as i64).abs() <= 2,
            "impulse peaked at {peak_frame}, expected {expected}"
        );
        assert!(peak > 0.49, "impulse peak was {peak}");
    }

    #[test]
    fn lookahead_delays_the_dry_path_in_minimum_mode() {
        let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("lookahead", 5.0);
        compressor.set_param("mix", 0.0);
        let frames = 4_800;
        let mut buffer = vec![0.0f32; frames * 2];
        buffer[200 * 2] = 0.5;
        buffer[200 * 2 + 1] = 0.5;
        compressor.process(&mut buffer, SR);
        let expected = 200 + SR as usize * 5 / 1_000;
        assert_eq!(compressor.latency_samples() as usize, expected - 200);
        let mut peak = 0.0;
        let mut peak_frame = 0;
        for frame in 0..frames {
            let value = buffer[frame * 2].abs();
            if value > peak {
                peak = value;
                peak_frame = frame;
            }
        }
        println!("dry impulse: frame {peak_frame} of {expected}");
        assert_eq!(
            peak_frame, expected,
            "dry path was not delayed by lookahead"
        );
    }

    #[test]
    fn automated_multiband_lookahead_keeps_a_fixed_dry_and_wet_delay() {
        let main = sine(137.0, 0.3, 4_800);
        let key = sine(320.0, 0.8, 4_800);
        for phase in [PhaseMode::Minimum, PhaseMode::Linear] {
            let crossover = if phase.is_linear() { LINEAR_DELAY } else { 0 };
            let latency = crossover + SR as usize * 20 / 1_000;
            for mix in [0.0, 1.0] {
                for external in [false, true] {
                    let mut fx = compressor(2, Slope::Oct24, phase);
                    fx.set_param("band1_detector", 1.0);
                    fx.set_param("band1_lookahead", 20.0);
                    fx.set_param("mix", mix);
                    fx.set_param("lookahead", 0.0);
                    assert_eq!(fx.latency_samples() as usize, crossover);
                    assert!(fx.prepare_parameter("lookahead").is_none());
                    assert_eq!(fx.latency_samples() as usize, latency);

                    let render = |fx: &mut MultibandCompressor, out: &mut [f32], animated: bool| {
                        for (i, (out, key)) in out.chunks_mut(746).zip(key.chunks(746)).enumerate()
                        {
                            if animated {
                                let value = [0.0, 12.0, 50.0, 7.0, -4.0, 20.0][i % 6];
                                fx.set_param("lookahead", value);
                                fx.set_param("lookahead", f64::NAN);
                                assert_eq!(fx.get_param("lookahead"), Some(value.clamp(0.0, 20.0)));
                            }
                            assert_eq!(fx.latency_samples() as usize, latency);
                            if external {
                                fx.process_with_sidechain(out, key, SR, None);
                            } else {
                                fx.process(out, SR);
                            }
                        }
                    };
                    let mut reference = main.clone();
                    let mut automated = main.clone();
                    let mut reset = main.clone();
                    assert_eq!(
                        oc_test_support::operations(|| {
                            render(&mut fx, &mut reference, false);
                            fx.reset();
                            render(&mut fx, &mut automated, true);
                            fx.reset();
                            render(&mut fx, &mut reset, true);
                        }),
                        0
                    );
                    assert_eq!(
                        automated, reference,
                        "phase {phase:?}, mix {mix}, key {external}"
                    );
                    assert_eq!(automated, reset);
                    if mix == 0.0 {
                        assert!(automated[..latency * 2].iter().all(|sample| *sample == 0.0));
                        assert_eq!(&automated[latency * 2..], &main[..main.len() - latency * 2]);
                    }
                }
            }
        }
    }

    #[test]
    fn automated_multiband_lookahead_moves_only_the_aligned_detector_tap() {
        let marker = 55;
        let mut input = [0.0; 2 * 2_400];
        input[marker * 2..marker * 2 + 2].copy_from_slice(&[0.9, -0.5]);
        for phase in [PhaseMode::Minimum, PhaseMode::Linear] {
            for external in [false, true] {
                let mut fx = compressor(2, Slope::Oct24, phase);
                fx.set_param("band1_lookahead", 15.0);
                fx.set_param("band1_detector", if external { 1.0 } else { 0.0 });
                fx.set_param("detector_link", if external { 0.0 } else { 1.0 });
                fx.prepare_parameter("lookahead");
                let latency = fx.latency_samples() as usize;
                for value in [0.0f64, 7.5, 20.0] {
                    fx.set_param("lookahead", 0.0);
                    fx.reset();
                    let mut output = input;
                    let mut process = |fx: &mut MultibandCompressor, start: usize, end: usize| {
                        let span = start * 2..end * 2;
                        if external {
                            fx.process_with_sidechain(
                                &mut output[span.clone()],
                                &input[span],
                                SR,
                                None,
                            );
                        } else {
                            fx.process(&mut output[span], SR);
                        }
                    };
                    process(&mut fx, 0, marker + 1);
                    // The detector's input is already queued when the lane changes.
                    fx.set_param("lookahead", value);
                    assert_eq!(fx.latency_samples() as usize, latency);
                    let advance = (value.min(15.0) * f64::from(SR) / 1_000.0) as usize;
                    let onset = marker + latency - advance;
                    process(&mut fx, marker + 1, onset);
                    let before = fx.bands[0].detector_db;
                    process(&mut fx, onset, onset + 1);
                    assert!(
                        fx.bands[0].detector_db > before + 1.0,
                        "phase {phase:?}, key {external}, lookahead {value} ms, onset {onset}"
                    );
                }
            }
        }
    }

    #[test]
    fn per_band_lookahead_cannot_exceed_the_shared_line() {
        let input = sine(100.0, 0.2, 9_600);
        let mut plain = input.clone();
        compressor(2, Slope::Oct24, PhaseMode::Minimum).process(&mut plain, SR);
        let mut clamped = input.clone();
        let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("band1_lookahead", 20.0);
        compressor.process(&mut clamped, SR);
        assert_eq!(
            plain, clamped,
            "a per-band lookahead above the line length changed the output"
        );
        assert_eq!(compressor.get_param("band1_lookahead"), Some(20.0));
        assert_eq!(compressor.latency_samples(), 0);
    }

    #[test]
    fn per_band_lookahead_anticipates_that_bands_detector() {
        // A 100 Hz burst enters band 1 ten milliseconds in. With the band's own
        // lookahead the detector reads it before the audio reaches the output,
        // so the first 5 ms of the burst are already reduced.
        let mut input = vec![0.0f32; 24_000 * 2];
        let burst_start = 2_400;
        for frame in burst_start..burst_start + 4_800 {
            let value = 0.5
                * (std::f64::consts::TAU * 100.0 * (frame - burst_start) as f64 / SR as f64).sin();
            input[frame * 2] = value as f32;
            input[frame * 2 + 1] = value as f32;
        }

        let measure = |band_lookahead: f64| {
            let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
            compressor.set_param("crossover_1", 500.0);
            configured_band(&mut compressor, 1, -12.0, -30.0, 4.0);
            compressor.set_param("band1_attack", 10.0);
            compressor.set_param("lookahead", 5.0);
            compressor.set_param("band1_lookahead", band_lookahead);
            let mut output = input.clone();
            compressor.process(&mut output, SR);
            let start = burst_start + compressor.latency_samples() as usize;
            let end = start + SR as usize * 5 / 1_000;
            let window = &output[start * 2..end * 2];
            let sum: f64 = window.iter().map(|s| (*s as f64).powi(2)).sum();
            (sum / window.len() as f64).sqrt()
        };

        let immediate = measure(0.0);
        let advanced = measure(5.0);
        let difference = 20.0 * (advanced / immediate).log10();
        println!("first 5 ms of the burst: {immediate:.5} vs {advanced:.5} ({difference:.2} dB)");
        assert!(
            difference < -1.2,
            "per-band lookahead changed the attack by only {difference} dB"
        );
    }

    #[test]
    fn neutral_band_sums_have_stable_phase_across_mixes() {
        // A neutral split sums to the same allpass at any nonzero mix.
        let frames = 24_000;
        let mut input = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let t = n as f64 / SR as f64;
            let left = 0.55 * (std::f64::consts::TAU * 110.0 * t).sin()
                + 0.25 * (std::f64::consts::TAU * 1_000.0 * t).sin()
                + 0.15 * (std::f64::consts::TAU * 7_000.0 * t + 0.4).sin();
            let right = 0.45 * (std::f64::consts::TAU * 220.0 * t + 0.9).sin()
                + 0.2 * (std::f64::consts::TAU * 3_000.0 * t).sin();
            input.push(left as f32);
            input.push(right as f32);
        }
        let input_hash = fnv1a(&input);
        assert_eq!(input_hash, 0xa744_179c_c4e3_4298, "multiband golden input");
        let mut actual_hashes = Vec::new();
        let mut expected_hashes = Vec::new();
        for (phase, mix, expected) in [
            (0.0, 1.0, 0x09ce_a6a1_7ea4_e4da_u64),
            (0.0, 0.4, 0x09ce_a6a1_7ea4_e4da),
            (1.0, 1.0, 0x957b_76d5_0ac5_348f),
            (1.0, 0.6, 0x957b_76d5_0ac5_348f),
            (
                2.0,
                1.0,
                crate::golden_references::select(
                    0x1581_1173_f78c_3d7d,
                    0xe21b_a3b0_4eb4_d085,
                    0x887b_c703_c73f_d09b,
                ),
            ),
        ] {
            let mut compressor = compressor(3, Slope::Oct24, PhaseMode::Minimum);
            compressor.set_param("phase_mode", phase);
            compressor.set_param("mix", mix);
            let mut output = input.clone();
            compressor.process(&mut output, SR);
            let actual = fnv1a(&output);
            let (power, max_abs) =
                output
                    .iter()
                    .fold((0.0_f64, 0.0_f64), |(power, max_abs), &sample| {
                        let value = f64::from(sample);
                        (power + value * value, max_abs.max(value.abs()))
                    });
            let rms = (power / output.len() as f64).sqrt();
            let nonfinite = output.iter().filter(|sample| !sample.is_finite()).count();
            eprintln!(
                "multiband golden phase={phase} mix={mix} samples={} input_hash={input_hash:016x} output_hash={actual:016x} expected={expected:016x} output_rms={rms:.12e} output_max_abs={max_abs:.12e} nonfinite={nonfinite}",
                output.len()
            );
            actual_hashes.push(actual);
            expected_hashes.push(expected);
        }
        assert_eq!(
            actual_hashes, expected_hashes,
            "all multiband golden cases in declared order"
        );
    }

    fn fnv1a(samples: &[f32]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for sample in samples {
            for byte in sample.to_bits().to_le_bytes() {
                hash ^= byte as u64;
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        hash
    }

    // ----------------------------------------------------------------------
    // Law diagnosis harness. Ignored so the suite stays fast; run with
    // `cargo test -p oc-dsp --lib -- multiband::tests::diagnose --ignored
    //  --nocapture` (single test) or `-- --ignored --nocapture` for all.
    // It isolates one band from a preset and compares it with the static
    // `gain_law` math on the same band signal, so a difference can only come
    // from the detector, the clamp or the makeup placement.
    // ----------------------------------------------------------------------

    /// The low band of `low-end-grip`: the preset that showed the largest gap.
    /// `mode` selects the detector law through the (opt-in) `detector` control.
    fn low_end_grip(mode: f64) -> MultibandCompressor {
        let mut compressor = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        compressor.set_param("crossover_1", 120.0);
        compressor.set_param("detector", mode);
        for (field, value) in [
            ("threshold", -26.0),
            ("range", -6.0),
            ("ratio", 3.0),
            ("attack", 15.0),
            ("release", 220.0),
            ("knee", 6.0),
            ("makeup", 1.0),
        ] {
            compressor.set_param(&format!("band1_{field}"), value);
        }
        // Band 2 is muted so the measured output is band 1 alone; the mute does
        // not touch band 1's detector or gain law.
        compressor.set_param("band2_mute", 1.0);
        compressor
    }

    #[derive(Clone, Copy, PartialEq)]
    enum StaticLevel {
        /// The law sees the instantaneous sample peak, no ballistics at all.
        Instant,
        /// The law sees a 10 ms sliding RMS, the textbook static compander.
        Rms10ms,
    }

    impl StaticLevel {
        fn label(self) -> &'static str {
            match self {
                Self::Instant => "static/instant",
                Self::Rms10ms => "static/rms10",
            }
        }
    }

    #[derive(Clone, Copy)]
    struct Reading {
        lufs: f64,
        crest_db: f64,
        rms_db: f64,
    }

    impl Reading {
        /// Loudness relative to RMS: the part a level match cannot remove, and
        /// the analogue of the harness's matched ΔLUFS.
        fn lufs_relative(&self) -> f64 {
            self.lufs - (self.rms_db - 0.691)
        }
    }

    fn read(mono: &[f64]) -> Reading {
        let mut weight = crate::kweight::KWeightChannel::new(SR as f64);
        let mut energy = 0.0;
        let mut peak = 0.0f64;
        for &sample in mono {
            let weighted = weight.process(sample);
            energy += weighted * weighted;
            peak = peak.max(sample.abs());
        }
        let frames = mono.len().max(1) as f64;
        let power = energy / frames;
        let lufs = if power <= 1e-12 {
            f64::NEG_INFINITY
        } else {
            -0.691 + 10.0 * power.log10()
        };
        let rms = (mono.iter().map(|sample| sample * sample).sum::<f64>() / frames).sqrt();
        Reading {
            lufs,
            crest_db: 20.0 * (peak / rms.max(1e-30)).log10(),
            rms_db: 20.0 * rms.max(1e-30).log10(),
        }
    }

    /// Band 1 of the same crossover the device uses, so both sides see one signal.
    fn band_one(input: &[f32]) -> Vec<f64> {
        let mut crossover = MultibandCrossover::new(SR);
        let mut freqs = [120.0; MAX_BANDS - 1];
        freqs[1] = 4_000.0;
        freqs[2] = 10_000.0;
        crossover.configure(2, freqs, Slope::Oct24, PhaseMode::Minimum);
        let frames = input.len() / 2;
        let mut band = Vec::with_capacity(frames);
        for frame in 0..frames {
            let split =
                crossover.process_frame(input[frame * 2] as f64, input[frame * 2 + 1] as f64);
            band.push(split[0][0]);
        }
        band
    }

    fn run_device(compressor: &mut MultibandCompressor, input: &[f32]) -> (Vec<f64>, Vec<f64>) {
        let frames = input.len() / 2;
        let mut output = Vec::with_capacity(frames);
        let mut reduction = Vec::with_capacity(frames);
        for frame in 0..frames {
            let mut block = [input[frame * 2], input[frame * 2 + 1]];
            compressor.process(&mut block, SR);
            output.push(block[0] as f64);
            reduction.push(compressor.band_gain_reduction_db(0));
        }
        (output, reduction)
    }

    fn run_static(
        band: &[f64],
        compressor: &MultibandCompressor,
        level: StaticLevel,
    ) -> (Vec<f64>, Vec<f64>) {
        let definition = &compressor.bands[0];
        let (lower, upper) = definition.bounds();
        let window = (SR as f64 * 0.010) as usize;
        let mut squares = std::collections::VecDeque::with_capacity(window + 1);
        let mut sum = 0.0;
        let mut output = Vec::with_capacity(band.len());
        let mut reduction = Vec::with_capacity(band.len());
        for &sample in band {
            let level_db = match level {
                StaticLevel::Instant => 20.0 * sample.abs().max(1e-30).log10(),
                StaticLevel::Rms10ms => {
                    let square = sample * sample;
                    squares.push_back(square);
                    sum += square;
                    if squares.len() > window {
                        sum -= squares.pop_front().unwrap_or(0.0);
                    }
                    let mean = sum / squares.len().max(1) as f64;
                    10.0 * mean.max(1e-30).log10()
                }
            };
            let change = definition.gain_law(level_db).clamp(lower, upper);
            // `band_gain_reduction_db` excludes makeup, so the static side does
            // too and the two traces are directly comparable.
            reduction.push(-change);
            output.push(sample * 10f64.powf((change + definition.makeup_db) / 20.0));
        }
        (output, reduction)
    }

    fn mean(values: &[f64]) -> f64 {
        if values.is_empty() {
            0.0
        } else {
            values.iter().sum::<f64>() / values.len() as f64
        }
    }

    fn peak(values: &[f64]) -> f64 {
        values.iter().copied().fold(0.0f64, f64::max)
    }

    /// One 60 Hz burst train: 40 ms on, 160 ms off, ten bursts.
    fn burst_programme() -> Vec<f32> {
        let frames = SR as usize * 2;
        let mut input = vec![0.0f32; frames * 2];
        let period = SR as usize / 5;
        let on = SR as usize * 40 / 1_000;
        for burst in 0..10 {
            let start = burst * period + SR as usize / 20;
            for frame in start..(start + on).min(frames) {
                let value =
                    0.5 * (std::f64::consts::TAU * 60.0 * (frame - start) as f64 / SR as f64).sin();
                input[frame * 2] = value as f32;
                input[frame * 2 + 1] = value as f32;
            }
        }
        input
    }

    /// A quiet 55 Hz bed with eight loud 30 ms hits every 250 ms: a transient
    /// over a steady programme, which is what a band compressor meets in a mix.
    fn transient_steady_programme() -> Vec<f32> {
        let frames = SR as usize * 2;
        let mut input = vec![0.0f32; frames * 2];
        for frame in 0..frames {
            let bed = 0.06
                * (std::f64::consts::TAU * 55.0 * frame as f64 / SR as f64
                    + 0.3 * (std::f64::consts::TAU * 0.7 * frame as f64 / SR as f64).sin())
                .sin();
            input[frame * 2] = bed as f32;
            input[frame * 2 + 1] = bed as f32;
        }
        for hit in 0..8 {
            let start = SR as usize / 4 + hit * (SR as usize / 4);
            for frame in start..(start + SR as usize * 30 / 1_000).min(frames) {
                let value = 0.55
                    * (std::f64::consts::TAU * 55.0 * (frame - start) as f64 / SR as f64).sin();
                input[frame * 2] = value as f32;
                input[frame * 2 + 1] = value as f32;
            }
        }
        input
    }

    fn report_row(label: &str, output: &[f64], reduction: &[f64]) -> String {
        let reading = read(output);
        format!(
            "  {label:<22} LUFS {:>8.2}  LU/RMS {:>6.2}  crest {:>6.2} dB  rms {:>8.2} dB  \
             GR mean {:>6.2} max {:>6.2} dB",
            reading.lufs,
            reading.lufs_relative(),
            reading.crest_db,
            reading.rms_db,
            mean(reduction),
            peak(reduction)
        )
    }

    fn print_programme(label: &str, input: &[f32], mode: f64) {
        let band = band_one(input);
        println!("\n{label}: detector mode {mode}");
        let input_reading = read(&band);
        println!(
            "  {:<22} LUFS {:>8.2}  LU/RMS {:>6.2}  crest {:>6.2} dB  rms {:>8.2} dB",
            "input band 1",
            input_reading.lufs,
            input_reading.lufs_relative(),
            input_reading.crest_db,
            input_reading.rms_db
        );
        let mut device = low_end_grip(mode);
        let (device_output, device_reduction) = run_device(&mut device, input);
        println!(
            "{}",
            report_row("device", &device_output, &device_reduction)
        );
        for level in [StaticLevel::Instant, StaticLevel::Rms10ms] {
            let (static_output, static_reduction) = run_static(&band, &low_end_grip(mode), level);
            println!(
                "{}",
                report_row(level.label(), &static_output, &static_reduction)
            );
            let difference: Vec<f64> = device_reduction
                .iter()
                .zip(&static_reduction)
                .map(|(device, static_gr)| (device - static_gr).abs())
                .collect();
            println!(
                "    mean |device GR - {}| = {:.2} dB",
                level.label(),
                mean(&difference)
            );
        }
        // Makeup: it is added after the clamp in every band, so with three or
        // four bands the preset's makeups sum in the output.
        let mut no_makeup = low_end_grip(mode);
        no_makeup.set_param("band1_makeup", 0.0);
        let (plain, plain_reduction) = run_device(&mut no_makeup, input);
        println!(
            "{}",
            report_row("device, makeup 0", &plain, &plain_reduction)
        );
        println!(
            "    makeup delta: {:.2} dB of level, {:.2} dB of crest",
            read(&device_output).lufs - read(&plain).lufs,
            read(&device_output).crest_db - read(&plain).crest_db
        );
        // Clamp: opening the range to +-60 dB removes the cut-only ceiling.
        let mut open = low_end_grip(mode);
        open.set_param("band1_range", 60.0);
        let (open_output, open_reduction) = run_device(&mut open, input);
        println!(
            "{}",
            report_row("device, range +60", &open_output, &open_reduction)
        );
        println!(
            "    clamp delta: mean GR {:.2} dB, max GR {:.2} dB",
            mean(&open_reduction) - mean(&device_reduction),
            peak(&open_reduction) - peak(&device_reduction)
        );
    }

    /// Gain reduction and output level around the first burst: how much of a
    /// transient the device actually attenuates, against the static law.
    fn active_input() -> Vec<f32> {
        let frames = 24_000;
        let mut input = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let t = n as f64 / SR as f64;
            let burst = if (n / 2_400) % 2 == 0 { 1.0 } else { 0.25 };
            let left = burst
                * (0.55 * (std::f64::consts::TAU * 55.0 * t).sin()
                    + 0.25 * (std::f64::consts::TAU * 900.0 * t).sin()
                    + 0.15 * (std::f64::consts::TAU * 6_000.0 * t + 0.4).sin());
            let right = burst
                * (0.45 * (std::f64::consts::TAU * 110.0 * t + 0.9).sin()
                    + 0.2 * (std::f64::consts::TAU * 2_500.0 * t).sin());
            input.push(left as f32);
            input.push(right as f32);
        }
        input
    }

    /// Exercise the gain law on an active band without selecting a detector.
    fn active_low_band() -> MultibandCompressor {
        let mut device = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        device.set_param("crossover_1", 120.0);
        for (field, value) in [
            ("threshold", -26.0),
            ("range", -6.0),
            ("ratio", 3.0),
            ("attack", 15.0),
            ("release", 220.0),
            ("knee", 6.0),
            ("makeup", 1.0),
        ] {
            device.set_param(&format!("band1_{field}"), value);
        }
        device.set_param("band2_mute", 1.0);
        device
    }

    fn active_digest(device: &mut MultibandCompressor) -> u64 {
        let mut output = active_input();
        device.process(&mut output, SR);
        fnv1a(&output)
    }

    #[test]
    fn default_detector_matches_explicit_peak_and_differs_from_programme() {
        let mut untouched = active_low_band();
        assert_eq!(untouched.get_param("detector"), Some(0.0));
        let default_digest = active_digest(&mut untouched);
        // Pin a render with both ballistics and the quadratic knee active.
        assert_eq!(default_digest, 0x2d19_7c11_657a_e473);

        let mut explicit = active_low_band();
        explicit.set_param("detector", 0.0);
        assert_eq!(active_digest(&mut explicit), default_digest);

        let mut programme = active_low_band();
        programme.set_param("detector", 1.0);
        assert_ne!(
            active_digest(&mut programme),
            default_digest,
            "the programme mode must change the render"
        );
        assert_eq!(programme.get_param("detector"), Some(1.0));
    }

    #[test]
    fn programme_mode_reduces_crest_on_a_transient_programme() {
        let input = transient_steady_programme();
        let crest = |mode: f64| {
            let mut device = low_end_grip(mode);
            let (output, _) = run_device(&mut device, &input);
            read(&output).crest_db
        };
        let peak = crest(0.0);
        let programme = crest(1.0);
        let margin = peak - programme;
        println!(
            "crest: peak mode {peak:.2} dB, programme mode {programme:.2} dB ({margin:.2} dB down)"
        );
        assert!(
            margin >= 2.0,
            "programme mode reduced the crest by only {margin:.2} dB"
        );
    }

    #[test]
    fn programme_mode_matches_the_peak_law_on_a_steady_tone() {
        // A sustained level must settle on the same reduction in both modes;
        // only the transient response may differ.
        for amplitude_db in [-30.0, -26.0, -22.0, -18.0, -14.0, -10.0] {
            let amplitude = 10f64.powf(amplitude_db / 20.0);
            let input = sine(60.0, amplitude, 24_000);
            let settled = |mode: f64| {
                let (_, reduction) = run_device(&mut low_end_grip(mode), &input);
                reduction[reduction.len() - 1]
            };
            let peak = settled(0.0);
            let programme = settled(1.0);
            println!("{amplitude_db} dBFS: peak {peak:.3} dB, programme {programme:.3} dB");
            assert!(
                (peak - programme).abs() <= 0.2,
                "{amplitude_db} dBFS settled at {peak:.3} vs {programme:.3} dB"
            );
        }
    }

    #[test]
    fn programme_mode_still_boosts_below_threshold_below() {
        let mut device = compressor(2, Slope::Oct24, PhaseMode::Minimum);
        device.set_param("crossover_1", 1_000.0);
        configured_band(&mut device, 1, 60.0, -10.0, 4.0);
        device.set_param("band1_threshold_below", -30.0);
        device.set_param("band1_ratio_below", 2.0);
        device.set_param("detector", 1.0);
        let gain = measured_gain(&mut device, 200.0, 0.01);
        println!("programme mode up-compression gain: {gain:.2} dB");
        assert!((gain - 5.0).abs() < 0.6, "up-compression gain {gain} dB");
    }

    #[test]
    fn programme_mode_respects_the_range_clamp() {
        let input = transient_steady_programme();
        for range in [-3.0, 4.0] {
            let mut device = low_end_grip(0.0);
            device.set_param("band1_range", range);
            device.set_param("detector", 1.0);
            let (_, reduction) = run_device(&mut device, &input);
            let worst = reduction.iter().copied().fold(0.0f64, f64::max);
            let worst = (-reduction.iter().copied().fold(0.0f64, f64::min)).max(worst);
            println!("range {range}: worst |GR| {worst:.2} dB");
            assert!(
                worst <= range.abs() + 1e-6,
                "range {range} let the reduction reach {worst} dB"
            );
        }
    }

    #[test]
    #[ignore = "measurement harness; run with --ignored --nocapture"]
    fn diagnose_burst_onset() {
        let input = burst_programme();
        let band = band_one(&input);
        let static_definition = low_end_grip(0.0);
        for mode in [0.0, 1.0] {
            let mut device = low_end_grip(mode);
            let (output, reduction) = run_device(&mut device, &input);
            let (static_output, static_reduction) =
                run_static(&band, &static_definition, StaticLevel::Rms10ms);
            let onset = SR as usize / 20;
            // 0.5, 2, 5, 10, 20 and 39 ms into the 40 ms burst, then 60 ms
            // into the gap that follows it.
            let marks = [24usize, 96, 240, 480, 960, 1_872, 2_880];
            let mut line = format!("  detector mode {mode}:");
            for mark in marks {
                line.push_str(&format!(
                    "\n    +{:<5.1} ms  device GR {:>5.2}  static GR {:>5.2}  output {:>7.2} vs {:>7.2} dBFS",
                    mark as f64 * 1_000.0 / SR as f64,
                    reduction[onset + mark],
                    static_reduction[onset + mark],
                    20.0 * output[onset + mark].abs().max(1e-30).log10(),
                    20.0 * static_output[onset + mark].abs().max(1e-30).log10()
                ));
            }
            println!("{line}");
        }
    }

    #[test]
    #[ignore = "measurement harness; run with --ignored --nocapture"]
    fn diagnose_programme_law() {
        for mode in [0.0, 1.0] {
            print_programme("tone bursts 60 Hz", &burst_programme(), mode);
            print_programme(
                "transient + steady programme",
                &transient_steady_programme(),
                mode,
            );
        }

        // Transfer curve on a steady tone: the law without ballistics.
        println!("\nsteady 60 Hz transfer curve, device vs static law");
        let mut device = low_end_grip(0.0);
        let definition = low_end_grip(0.0);
        for step in 0..11 {
            let amplitude = 10f64.powf((-50.0 + 4.0 * step as f64) / 20.0);
            let input = sine(60.0, amplitude, 24_000);
            let (output, reduction) = run_device(&mut device, &input);
            let band = band_one(&input);
            let (static_output, static_reduction) =
                run_static(&band, &definition, StaticLevel::Instant);
            let settled = reduction.len() - 1;
            let static_settled = static_reduction.len() - 1;
            println!(
                "  {:>6.1} dBFS: device GR {:>6.2} dB  static {:>6.2} dB  \
                 output {:>7.2} vs {:>7.2} dB  crest {:>5.2} dB",
                -50.0 + 4.0 * step as f64,
                reduction[settled],
                static_reduction[static_settled],
                read(&output).rms_db,
                read(&static_output).rms_db,
                read(&output).crest_db
            );
        }
    }

    fn tone_amplitude(samples: &[f32], rate: u32, hz: f64) -> f64 {
        let mut re = 0.0;
        let mut im = 0.0;
        for (index, sample) in samples.iter().enumerate() {
            let phase = 2.0 * std::f64::consts::PI * hz * index as f64 / f64::from(rate);
            re += f64::from(*sample) * phase.cos();
            im += f64::from(*sample) * phase.sin();
        }
        let len = samples.len().max(1) as f64;
        2.0 * (re * re + im * im).sqrt() / len
    }

    /// A keyed band follows the sidechain while its neighbours stay in band.
    #[test]
    fn an_external_key_ducks_only_its_own_band() {
        let rate = 48_000u32;
        let frames = 24_000;
        let mut signal = vec![0.0f32; frames * 2];
        for frame in 0..frames {
            let time = frame as f64 / f64::from(rate);
            let low = (2.0 * std::f64::consts::PI * 100.0 * time).sin() * 0.3;
            let high = (2.0 * std::f64::consts::PI * 5_000.0 * time).sin() * 0.3;
            let value = (low + high) as f32;
            signal[frame * 2] = value;
            signal[frame * 2 + 1] = value;
        }
        let key = |loud: bool| -> Vec<f32> {
            let mut buffer = vec![0.0f32; frames * 2];
            if loud {
                for frame in frames / 2..frames {
                    let time = frame as f64 / f64::from(rate);
                    let value = (2.0 * std::f64::consts::PI * 1_000.0 * time).sin() * 0.9;
                    buffer[frame * 2] = value as f32;
                    buffer[frame * 2 + 1] = value as f32;
                }
            }
            buffer
        };
        let build = || {
            let mut compressor = MultibandCompressor::new(rate);
            compressor.set_param("band_count", 1.0);
            compressor.set_param("crossover_1", 300.0);
            compressor.set_param("crossover_2", 3_000.0);
            compressor.set_param("mix", 1.0);
            compressor.set_param("band1_detector", 1.0);
            compressor.set_param("band1_threshold", -40.0);
            compressor.set_param("band1_ratio", 8.0);
            compressor.set_param("band1_range", -24.0);
            compressor.set_param("band1_attack", 1.0);
            compressor.set_param("band1_release", 60.0);
            compressor
        };
        let run = |loud_key: bool| {
            let mut compressor = build();
            let mut buffer = signal.clone();
            compressor.process_with_sidechain(&mut buffer, &key(loud_key), rate, None);
            let left: Vec<f32> = buffer.chunks_exact(2).map(|frame| frame[0]).collect();
            let second_half = &left[frames / 2..];
            (
                tone_amplitude(&{ second_half.to_vec() }, rate, 100.0),
                tone_amplitude(&{ second_half.to_vec() }, rate, 5_000.0),
            )
        };
        let (low_quiet, high_quiet) = run(false);
        let (low_loud, high_loud) = run(true);
        assert!(
            low_loud < low_quiet * 0.4,
            "the keyed band barely ducked: {low_loud} vs {low_quiet}"
        );
        assert!(
            (high_loud / high_quiet - 1.0).abs() < 0.1,
            "the neighbour band moved: {high_loud} vs {high_quiet}"
        );
    }

    #[test]
    fn broadband_detectors_follow_each_bands_lookahead_and_crossover_latency() {
        let advances = [
            ("band1_lookahead", 20.0),
            ("band2_lookahead", 7.5),
            ("band3_lookahead", 0.0),
        ];
        let key_frame = 63;
        let key: Vec<f32> = (0..3_000)
            .flat_map(|frame| {
                if frame == key_frame {
                    [-0.7, 1.0]
                } else {
                    [0.0; 2]
                }
            })
            .collect();
        for phase in [PhaseMode::Minimum, PhaseMode::Dynamic, PhaseMode::Linear] {
            for external in [true, false] {
                let mut fx = compressor(3, Slope::Oct24, phase);
                fx.set_param("lookahead", 20.0);
                if external {
                    for param in ["band1_detector", "band2_detector", "band3_detector"] {
                        fx.set_param(param, 1.0);
                    }
                } else {
                    fx.set_param("detector_link", 1.0);
                }
                for (param, ms) in advances {
                    fx.set_param(param, ms);
                }
                let mut audio = key.clone();
                let mut process = |fx: &mut MultibandCompressor, start, end| {
                    let region = start * 2..end * 2;
                    if external {
                        fx.process_with_sidechain(
                            &mut audio[region.clone()],
                            &key[region],
                            SR,
                            None,
                        );
                    } else {
                        fx.process(&mut audio[region], SR);
                    }
                };

                let mut cursor = 0;
                for (band, (_, ms)) in advances.into_iter().enumerate() {
                    let band_advance = (ms * f64::from(SR) / 1000.0) as usize;
                    let onset = key_frame + fx.latency_samples() as usize - band_advance;
                    process(&mut fx, cursor, onset);
                    let before = fx.bands[band].detector_db;
                    process(&mut fx, onset, onset + 1);
                    assert!(
                        fx.bands[band].detector_db > before + 1.0,
                        "phase {phase:?}, external {external}, band {band}, expected onset {onset}"
                    );
                    cursor = onset + 1;
                }
            }
        }
    }

    #[test]
    fn keyed_multiband_distinguishes_short_silent_and_disconnected_keys() {
        let main = sine(100.0, 0.25, 9_600);
        let mut short = vec![0.8; 111];
        let mut padded = vec![0.0; main.len()];
        padded[..110].copy_from_slice(&short[..110]);
        // A trailing sample without its stereo partner is not a frame.
        short[110] = 0.9;
        for phase in [PhaseMode::Minimum, PhaseMode::Linear] {
            let mut fx = compressor(2, Slope::Oct24, phase);
            configured_band(&mut fx, 1, -18.0, -35.0, 8.0);
            fx.set_param("lookahead", 20.0);
            fx.set_param("band1_lookahead", 5.0);
            fx.set_param("band1_detector", 1.0);
            let mut run = |key: Option<&[f32]>| {
                fx.reset();
                let mut output = main.clone();
                match key {
                    Some(key) => fx.process_with_sidechain(&mut output, key, SR, None),
                    None => fx.process(&mut output, SR),
                }
                output
            };
            let connected_short = run(Some(&short));
            assert_eq!(connected_short, run(Some(&padded)), "{phase:?}");
            let silent_key = run(Some(&[]));
            assert_eq!(silent_key, run(Some(&vec![0.0; main.len()])), "{phase:?}");
            assert_ne!(connected_short, silent_key, "{phase:?}");
            let disconnected = run(None);
            assert!(rms(&disconnected, 7_000) < 0.5 * rms(&silent_key, 7_000));

            fx.set_param("band1_detector", 0.0);
            fx.reset();
            let mut in_band = main.clone();
            fx.process(&mut in_band, SR);
            assert_eq!(disconnected, in_band, "{phase:?}");
        }
    }

    #[test]
    fn linear_controls_keep_exact_offsets_across_splits_without_stale_events_or_allocations() {
        let mut fx = compressor(4, Slope::Oct24, PhaseMode::Linear);
        for name in [
            "band1_makeup",
            "band1_makeup",
            "band1_mute",
            "crossover_1",
            "phase_mode",
        ] {
            fx.prepare_parameter(name);
        }
        assert!(fx.supports_param_offsets());
        assert_eq!(fx.linear_lanes.len(), 3);
        assert!(!fx.queue_param_at("phase_mode", 0.0, 0));
        assert!(!fx.queue_param_at("band1_makeup", 1.0, LINEAR_MAX_BLOCK as u32));
        assert!(!fx.queue_param_at("band1_makeup", f64::NAN, 0));
        fx.set_param("band1_solo", 1.0);
        let input = sine(230.0, 0.1, LINEAR_MAX_BLOCK);
        let mut reference = input.clone();
        fx.process(&mut reference, SR);
        let mut actual = input;
        let makeup = |frame: usize| (frame % 19) as f64 - 9.0;
        let ops = oc_test_support::operations(|| {
            assert!(fx.queue_param_at("band1_mute", 1.0, 1200));
            fx.reset();
            for i in 0..LINEAR_MAX_BLOCK {
                assert!(fx.queue_param_at("band1_makeup", -12.0, i as u32));
                assert!(fx.queue_param_at("band1_makeup", makeup(i), i as u32));
            }
            // The excursion returns to the held cutoff before its next clock update.
            assert!(fx.queue_param_at("crossover_1", 200.0, 257));
            assert!(fx.queue_param_at("crossover_1", 1_000.0, 511));
            assert!(fx.queue_param_at("crossover_1", 1_000.0, 1537));
            assert!(fx.queue_param_at("band1_mute", 1.0, 1601));
            assert!(fx.queue_param_at("band1_mute", 0.0, 1717));
            fx.process(&mut actual, SR);
        });
        assert_eq!(ops, 0);
        assert!(reference[2400..].iter().any(|x| x.abs() > 0.05));
        for (i, (&plain, &out)) in reference.iter().zip(&actual).enumerate() {
            let frame = i / 2;
            let gain = if (1601..1717).contains(&frame) {
                0.0
            } else {
                db_to_linear(makeup(frame))
            };
            assert!(
                (f64::from(plain) * gain - f64::from(out)).abs() < 1e-6,
                "frame {frame}"
            );
        }
        assert_eq!(
            fx.get_param("band1_makeup"),
            Some(makeup(LINEAR_MAX_BLOCK - 1))
        );
        assert!(
            fx.linear_lanes
                .iter()
                .all(|lane| lane.values.iter().all(|v| v.is_nan()))
        );
        assert!(fx.queue_param_at("band1_mute", 1.0, 17));
        assert!(fx.queue_param_at("crossover_1", 900.0, 17));
        fx.process(&mut actual[..16], SR);
        fx.process(&mut actual[..64], SR);
        assert_eq!(fx.get_param("band1_mute"), Some(0.0));
        assert_eq!(fx.get_param("crossover_1"), Some(1_000.0));
    }

    #[test]
    fn queued_linear_frequencies_match_the_absolute_update_clock_with_sidechain() {
        let frequency_events = [
            (71, "crossover_2", 3_500.0),
            (511, "crossover_1", 600.0),
            (512, "crossover_1", 450.0),
            (512, "crossover_1", 500.0),
            (513, "crossover_3", 7_000.0),
            (1023, "crossover_1", 2_000.0),
            (1219, "crossover_2", 4_500.0),
            (1536, "crossover_2", 6_000.0),
            (1955, "crossover_3", 13_000.0),
        ];
        let update_frames = [
            (512, "crossover_1", 500.0),
            (512, "crossover_2", 3_500.0),
            (1024, "crossover_1", 2_000.0),
            (1024, "crossover_3", 7_000.0),
            (1536, "crossover_2", 6_000.0),
            (2048, "crossover_3", 13_000.0),
        ];
        let frames = 4608;
        let mut input = sine(1_200.0, 0.2, frames);
        for freq in [3_100.0, 8_300.0] {
            for (sample, tone) in input.iter_mut().zip(sine(freq, 0.15, frames)) {
                *sample += tone;
            }
        }
        let key = sine(98.0, 0.9, 1_379);
        let new_effect = || {
            let mut fx = compressor(4, Slope::Oct24, PhaseMode::Linear);
            configured_band(&mut fx, 1, -18.0, -35.0, 8.0);
            fx.set_param("band1_detector", 1.0);
            fx.set_param("band2_makeup", 4.0);
            fx.set_param("band3_makeup", -5.0);
            fx
        };
        let process =
            |fx: &mut MultibandCompressor, output: &mut [f32], start: usize, end: usize| {
                let key_start = key.len().min(start * 2);
                let key_end = key.len().min(end * 2);
                fx.process_with_sidechain(
                    &mut output[start * 2..end * 2],
                    &key[key_start..key_end],
                    SR,
                    None,
                );
            };
        let render_queued = |sizes: &[usize]| {
            let mut fx = new_effect();
            for name in ["crossover_1", "crossover_2", "crossover_3"] {
                fx.prepare_parameter(name);
            }
            let mut output = input.clone();
            let ops = oc_test_support::operations(|| {
                let mut start = 0;
                for size in sizes.iter().cycle() {
                    let end = (start + size).min(frames);
                    for (frame, name, value) in frequency_events {
                        if (start..end).contains(&frame) {
                            assert!(fx.queue_param_at(name, value, (frame - start) as u32));
                        }
                    }
                    process(&mut fx, &mut output, start, end);
                    start = end;
                    if start == frames {
                        break;
                    }
                }
            });
            assert_eq!(ops, 0);
            assert_eq!(fx.get_param("crossover_1"), Some(2_000.0));
            assert_eq!(fx.get_param("crossover_2"), Some(6_000.0));
            assert_eq!(fx.get_param("crossover_3"), Some(13_000.0));
            output
        };
        let mut fx = new_effect();
        let mut expected = input.clone();
        let mut start = 0;
        for (frame, name, value) in update_frames {
            if frame > start {
                process(&mut fx, &mut expected, start, frame);
                start = frame;
            }
            fx.set_param(name, value);
        }
        process(&mut fx, &mut expected, start, frames);

        for output in [
            render_queued(&[LINEAR_MAX_BLOCK]),
            render_queued(&[193, 683, 247, 514]),
        ] {
            for (sample, (&actual, &reference)) in output.iter().zip(&expected).enumerate() {
                assert!((actual - reference).abs() < 3e-6, "sample {sample}");
            }
        }
        let mut unchanged = input;
        process(&mut new_effect(), &mut unchanged, 0, frames);
        assert!(
            expected
                .iter()
                .zip(unchanged)
                .any(|(a, b)| (a - b).abs() > 0.02)
        );
    }

    #[test]
    fn prepared_keyed_multiband_processing_and_reset_allocate_nothing() {
        let main = sine(130.0, 0.3, 4_800);
        let mut key = sine(170.0, 0.9, 4_800);
        key[..726].fill(0.0);
        for phase in [PhaseMode::Minimum, PhaseMode::Linear] {
            let mut fx = compressor(3, Slope::Oct24, phase);
            configured_band(&mut fx, 1, -18.0, -35.0, 8.0);
            configured_band(&mut fx, 2, -18.0, -25.0, 5.0);
            fx.set_param("lookahead", 20.0);
            fx.set_param("band1_lookahead", 0.0);
            fx.set_param("band2_lookahead", 12.5);
            fx.set_param("band1_detector", 1.0);
            fx.set_param("band2_detector", 1.0);
            fx.prepare_block(main.len() / 2).unwrap();
            let mut whole = main.clone();
            let mut partitioned = main.clone();
            let operations = oc_test_support::operations(|| {
                fx.process_with_sidechain(&mut whole, &key, SR, None);
                fx.reset();
                for (main, key) in partitioned.chunks_mut(866).zip(key.chunks(866)) {
                    fx.process_with_sidechain(main, key, SR, None);
                }
            });
            assert_eq!(operations, 0, "{phase:?}");
            for (a, b) in whole.into_iter().zip(partitioned) {
                assert!((a - b).abs() < 1e-6, "{phase:?} {a} vs {b}");
            }
        }
    }
}
