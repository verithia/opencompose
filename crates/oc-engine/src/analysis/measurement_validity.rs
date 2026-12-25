//! Support for offline measurements. Numeric legacy fallbacks are kept in the
//! original report, while these readings represent measurements and bounds.

use std::ops::Range;

use serde::Serialize;

use super::{
    Alignment, AudioBuffer, DtwMetrics, LogMelDistance, LsdMetrics, SpectralPeak, StereoMetrics,
    complete_frames,
};

pub const SCHEMA: &str = "oc.audio_measurement_validity.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    InsufficientFrames,
    Disabled,
    BelowFloor,
    OutOfBand,
    PartialBand,
    MissingChannel,
    LowCoherence,
    Unavailable,
}

#[derive(Debug, Clone, Serialize)]
pub struct Measurement<T> {
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    pub value: Option<T>,
}

impl<T> Measurement<T> {
    pub(super) fn exact(value: T) -> Self {
        Self {
            valid: true,
            reason: None,
            value: Some(value),
        }
    }

    pub(super) fn missing(reason: Reason) -> Self {
        Self {
            valid: false,
            reason: Some(reason),
            value: None,
        }
    }

    pub(super) fn from_option(value: Option<T>, reason: Reason) -> Self {
        value.map_or_else(|| Self::missing(reason), Self::exact)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Scalar {
    #[serde(flatten)]
    pub measurement: Measurement<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lower_bound_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upper_bound_db: Option<f64>,
}

impl Scalar {
    pub(super) fn exact(value: f64) -> Self {
        Self {
            measurement: if value.is_finite() {
                Measurement::exact(value)
            } else {
                Measurement::missing(Reason::Unavailable)
            },
            lower_bound_db: None,
            upper_bound_db: None,
        }
    }

    pub(super) fn missing(reason: Reason) -> Self {
        Self {
            measurement: Measurement::missing(reason),
            lower_bound_db: None,
            upper_bound_db: None,
        }
    }

    pub(super) fn from_option(value: Option<f64>, reason: Reason) -> Self {
        value.map_or_else(|| Self::missing(reason), Self::exact)
    }

    pub(super) fn bounded(lower_bound_db: Option<f64>, upper_bound_db: Option<f64>) -> Self {
        Self {
            measurement: Measurement::missing(Reason::BelowFloor),
            lower_bound_db,
            upper_bound_db,
        }
    }

    pub(super) fn at_floor(value: f64, floor_db: f64) -> Self {
        if value <= floor_db {
            Self::bounded(None, Some(floor_db))
        } else {
            Self::exact(value)
        }
    }

    pub(super) fn delta(reference: &Self, candidate: &Self) -> Self {
        if let (Some(reference), Some(candidate)) = (reference.value(), candidate.value()) {
            return Self::exact(candidate - reference);
        }
        let lower = candidate
            .value()
            .or(candidate.lower_bound_db)
            .zip(reference.value().or(reference.upper_bound_db))
            .map(|(candidate, reference)| candidate - reference);
        let upper = candidate
            .value()
            .or(candidate.upper_bound_db)
            .zip(reference.value().or(reference.lower_bound_db))
            .map(|(candidate, reference)| candidate - reference);
        if lower.is_some() || upper.is_some() {
            return Self::bounded(lower, upper);
        }
        Self::missing(
            reference
                .reason()
                .or(candidate.reason())
                .unwrap_or(Reason::Unavailable),
        )
    }

    pub(super) fn reason(&self) -> Option<Reason> {
        self.measurement.reason
    }

    pub(super) fn value(&self) -> Option<f64> {
        self.measurement.value
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Window {
    pub window_frames: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fft_size: Option<usize>,
    pub hop_frames: usize,
    pub analysis_frame_count: usize,
    pub sample_rate_hz: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution_hz: Option<f64>,
    pub context: &'static str,
}

impl Window {
    pub(super) fn new(rate: u32, frames: usize, size: usize, hop: usize) -> Self {
        Self {
            window_frames: size,
            fft_size: None,
            hop_frames: hop,
            analysis_frame_count: if size == 0 || hop == 0 {
                0
            } else {
                complete_frames(frames, size, hop)
            },
            sample_rate_hz: rate,
            resolution_hz: None,
            context: "complete_unpadded_windows",
        }
    }

    pub(super) fn fft(rate: u32, frames: usize, size: usize, hop: usize) -> Self {
        Self {
            fft_size: Some(size),
            resolution_hz: Some(f64::from(rate) / size as f64),
            ..Self::new(rate, frames, size, hop)
        }
    }

    pub(super) fn reason(self, minimum_count: usize) -> Option<Reason> {
        (self.analysis_frame_count < minimum_count).then_some(Reason::InsufficientFrames)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Windowed<T> {
    #[serde(flatten)]
    pub window: Window,
    #[serde(flatten)]
    pub measurement: Measurement<T>,
}

impl<T> Windowed<T> {
    pub(super) fn new(window: Window, value: T, reason: Option<Reason>) -> Self {
        Self {
            window,
            measurement: match reason {
                Some(reason) => Measurement::missing(reason),
                None => Measurement::exact(value),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct BandCoverage {
    pub nominal_hz: [f64; 2],
    pub observed_hz: Option<[f64; 2]>,
    pub coverage: f64,
}

impl BandCoverage {
    pub(super) fn new(nominal_hz: [f64; 2], window: Window, ceiling_hz: f64) -> Self {
        let bins = window.fft_size.map_or(0, |size| size / 2 + 1);
        let resolution = window.resolution_hz.unwrap_or_default();
        Self::with_bins(
            nominal_hz,
            resolution,
            ceiling_hz,
            band_bins(nominal_hz, resolution, bins),
        )
    }

    pub(super) fn with_bins(
        nominal_hz: [f64; 2],
        resolution: f64,
        ceiling_hz: f64,
        selected: Range<usize>,
    ) -> Self {
        let [low, high] = nominal_hz;
        let observed_high = high.min(ceiling_hz);
        let observed_hz = (low < observed_high).then_some([low, observed_high]);
        // For a resampled input, only bins at or below the native Nyquist
        // frequency represent potential source content.
        let native_bins = (ceiling_hz / resolution).floor() as usize;
        let has_bin = resolution > 0.0 && !selected.is_empty() && selected.start <= native_bins;
        Self {
            nominal_hz,
            observed_hz: observed_hz.filter(|_| has_bin),
            coverage: if has_bin && observed_hz.is_some() {
                (observed_high - low) / (high - low)
            } else {
                0.0
            },
        }
    }

    pub(super) fn reason(self) -> Option<Reason> {
        if self.coverage == 0.0 {
            Some(Reason::OutOfBand)
        } else if self.coverage < 1.0 {
            Some(Reason::PartialBand)
        } else {
            None
        }
    }

    pub(super) fn reading(self, window: Window, db: f64, floor_db: f64) -> Scalar {
        match self.reason().or(window.reason(1)) {
            Some(reason) => Scalar::missing(reason),
            None => Scalar::at_floor(db, floor_db),
        }
    }
}

/// Half-open bin range for the mean-power analyzers.
pub(super) fn band_bins(edges: [f64; 2], bin_hz: f64, bins: usize) -> Range<usize> {
    let [first, last] = edges.map(|hz| ((hz / bin_hz).ceil() as usize).min(bins));
    first..last
}

#[derive(Debug, Clone, Serialize)]
pub struct BandReading {
    pub center_hz: f64,
    #[serde(flatten)]
    pub coverage: BandCoverage,
    #[serde(flatten)]
    pub reading: Scalar,
}

#[derive(Debug, Clone, Serialize)]
pub struct BandDelta {
    pub center_hz: Option<f64>,
    pub reference_coverage: BandCoverage,
    pub candidate_coverage: BandCoverage,
    pub reference: Scalar,
    pub candidate: Scalar,
    pub delta: Scalar,
}

impl BandDelta {
    pub(super) fn new(
        center_hz: Option<f64>,
        reference_coverage: BandCoverage,
        candidate_coverage: BandCoverage,
        reference: Scalar,
        candidate: Scalar,
    ) -> Self {
        let delta = match reference_coverage.reason().or(candidate_coverage.reason()) {
            Some(reason) => Scalar::missing(reason),
            None => Scalar::delta(&reference, &candidate),
        };
        Self {
            center_hz,
            reference_coverage,
            candidate_coverage,
            reference,
            candidate,
            delta,
        }
    }

    pub(super) fn paired(reference: BandReading, candidate: BandReading) -> Self {
        Self::new(
            Some(reference.center_hz),
            reference.coverage,
            candidate.coverage,
            reference.reading,
            candidate.reading,
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BandAnalysis<R> {
    #[serde(flatten)]
    pub support: Windowed<Vec<Option<f64>>>,
    pub bands: Vec<R>,
}

impl<R> BandAnalysis<R> {
    fn new(window: Window, bands: Vec<R>, value: impl Fn(&R) -> Option<f64>) -> Self {
        let values = bands.iter().map(value).collect();
        Self {
            support: Windowed::new(window, values, window.reason(1)),
            bands,
        }
    }
}

impl BandAnalysis<BandReading> {
    pub(super) fn single(window: Window, bands: Vec<BandReading>) -> Self {
        Self::new(window, bands, |band| band.reading.value())
    }
}

impl BandAnalysis<BandDelta> {
    pub(super) fn paired(window: Window, bands: Vec<BandDelta>) -> Self {
        Self::new(window, bands, |band| band.delta.value())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelOrigin {
    PcmInput,
    DecodedNative,
    DecodedMonoDuplicated,
    DecodedToStereo,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceGeometry {
    pub sample_rate_hz: u32,
    pub pcm_frames: usize,
    pub channels: usize,
    pub source_channels: Option<usize>,
    pub channel_origin: ChannelOrigin,
    pub source_bandwidth_hz: Option<f64>,
    pub comparison_sample_rate_hz: u32,
    pub comparison_channels: usize,
    pub level_pcm_frames: usize,
    pub aligned_start_frame: usize,
    pub aligned_end_frame_exclusive: usize,
    pub nyquist_ceiling_hz: f64,
}

impl SourceGeometry {
    pub(super) fn new(buffer: &AudioBuffer) -> Self {
        Self {
            sample_rate_hz: buffer.sample_rate,
            pcm_frames: buffer.frames(),
            channels: buffer.channel_count(),
            source_channels: Some(buffer.channel_count()),
            channel_origin: ChannelOrigin::PcmInput,
            source_bandwidth_hz: None,
            comparison_sample_rate_hz: buffer.sample_rate,
            comparison_channels: buffer.channel_count(),
            level_pcm_frames: buffer.frames(),
            aligned_start_frame: 0,
            aligned_end_frame_exclusive: buffer.frames(),
            nyquist_ceiling_hz: f64::from(buffer.sample_rate) * 0.5,
        }
    }

    pub(super) fn set_comparison_span(
        &mut self,
        buffer: &AudioBuffer,
        start_frame: usize,
        frames: usize,
    ) {
        self.comparison_sample_rate_hz = buffer.sample_rate;
        self.comparison_channels = buffer.channel_count();
        self.level_pcm_frames = buffer.frames();
        self.aligned_start_frame = start_frame;
        self.aligned_end_frame_exclusive = start_frame + frames;
        self.nyquist_ceiling_hz = f64::from(self.sample_rate_hz.min(buffer.sample_rate)) * 0.5;
    }

    pub fn mark_channel_provenance_unknown(&mut self) {
        self.source_channels = None;
        self.channel_origin = ChannelOrigin::DecodedToStereo;
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LoudnessReading {
    #[serde(flatten)]
    pub reading: Scalar,
    #[serde(flatten)]
    pub window: Window,
}

#[derive(Debug, Clone, Serialize)]
pub struct LevelMeasurementValidity {
    pub peak_dbfs: Scalar,
    pub rms_dbfs: Scalar,
    pub crest_db: Scalar,
    pub integrated_lufs: LoudnessReading,
    pub short_term_max_lufs: LoudnessReading,
}

#[derive(Debug, Clone, Serialize)]
pub struct LevelDeltaValidity {
    pub peak_dbfs: Scalar,
    pub rms_dbfs: Scalar,
    pub crest_db: Scalar,
    pub integrated_lufs: Scalar,
    pub short_term_max_lufs: Scalar,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompareLevelValidity {
    pub reference: LevelMeasurementValidity,
    pub candidate: LevelMeasurementValidity,
    pub delta: LevelDeltaValidity,
}

impl CompareLevelValidity {
    pub(super) fn new(
        reference: LevelMeasurementValidity,
        candidate: LevelMeasurementValidity,
    ) -> Self {
        let delta = LevelDeltaValidity {
            peak_dbfs: Scalar::delta(&reference.peak_dbfs, &candidate.peak_dbfs),
            rms_dbfs: Scalar::delta(&reference.rms_dbfs, &candidate.rms_dbfs),
            crest_db: Scalar::delta(&reference.crest_db, &candidate.crest_db),
            integrated_lufs: Scalar::delta(
                &reference.integrated_lufs.reading,
                &candidate.integrated_lufs.reading,
            ),
            short_term_max_lufs: Scalar::delta(
                &reference.short_term_max_lufs.reading,
                &candidate.short_term_max_lufs.reading,
            ),
        };
        Self {
            reference,
            candidate,
            delta,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StereoValidity {
    #[serde(flatten)]
    pub measurement: Measurement<StereoMetrics>,
    pub correlation: Scalar,
    pub mid_side_ratio_db: Scalar,
}

impl StereoValidity {
    pub(super) fn missing(reason: Reason) -> Self {
        Self {
            measurement: Measurement::missing(reason),
            correlation: Scalar::missing(reason),
            mid_side_ratio_db: Scalar::missing(reason),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SingleMetrics {
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub level: Option<LevelMeasurementValidity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub true_peak_dbfs: Option<Scalar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub octave: Option<BandAnalysis<BandReading>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spectral_peaks: Option<Windowed<Vec<SpectralPeak>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stereo: Option<StereoValidity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silence: Option<Windowed<usize>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sections: Option<Windowed<usize>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mono_fold: Option<BandAnalysis<BandDelta>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SingleMeasurementValidity {
    pub schema: &'static str,
    pub pcm_frames: usize,
    pub source: SourceGeometry,
    pub metrics: SingleMetrics,
}

impl SingleMeasurementValidity {
    pub(super) fn new(buffer: &AudioBuffer, metrics: SingleMetrics) -> Self {
        Self {
            schema: SCHEMA,
            pcm_frames: buffer.frames(),
            source: SourceGeometry::new(buffer),
            metrics,
        }
    }

    pub fn mark_decoded_to_stereo(&mut self) {
        self.source.mark_channel_provenance_unknown();
        if let Some(stereo) = &mut self.metrics.stereo {
            *stereo = StereoValidity::missing(Reason::Unavailable);
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AlignmentValidity {
    #[serde(flatten)]
    pub support: Windowed<Alignment>,
    pub measured_lag_samples: Scalar,
    pub applied_lag_samples: i64,
    pub lag_ms: Scalar,
    pub spectral_corr: Scalar,
}

#[derive(Debug, Clone, Serialize)]
pub struct SampleValidity {
    pub max_abs_difference: Scalar,
    pub correlation: Scalar,
}

#[derive(Debug, Clone, Serialize)]
pub struct BodyValidity {
    #[serde(flatten)]
    pub rms: BandAnalysis<BandDelta>,
    pub peak: BandAnalysis<BandDelta>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TiltValidity {
    #[serde(flatten)]
    pub tilt_db: Scalar,
    pub low_mean_delta_db: Scalar,
    pub high_mean_delta_db: Scalar,
    pub low_eligible_bands: usize,
    pub high_eligible_bands: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThirdOctaveValidity {
    #[serde(flatten)]
    pub octave: BandAnalysis<BandDelta>,
    pub rms_db: Scalar,
    pub level_matched_rms_db: Scalar,
    pub eligible_bands: usize,
    pub minimum_eligible_bands: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct MfccValidity {
    #[serde(flatten)]
    pub mean_cosine_distance: Scalar,
    #[serde(flatten)]
    pub window: Window,
    pub mean_vector_cosine_distance: Scalar,
    pub usable_rows: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct OnsetValidity {
    #[serde(flatten)]
    pub density_ratio_db: Scalar,
    #[serde(flatten)]
    pub window: Window,
    pub reference_count: Measurement<usize>,
    pub candidate_count: Measurement<usize>,
    pub best_correlation: Scalar,
    pub best_lag_ms: Scalar,
    pub onset_strength_median_db: Scalar,
    pub density_score_eligibility: Measurement<bool>,
    pub zero_event_match: bool,
    pub flux_count: usize,
    pub reported_lattice_hz: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompareMetricsValidity {
    pub level: CompareLevelValidity,
    pub alignment: AlignmentValidity,
    pub sample: SampleValidity,
    pub envelope_correlation: Windowed<f64>,
    pub log_mel: Windowed<LogMelDistance>,
    pub lsd: Windowed<LsdMetrics>,
    pub mfcc: MfccValidity,
    pub octave: BandAnalysis<BandDelta>,
    pub body: BodyValidity,
    pub tilt: TiltValidity,
    pub third_octave: ThirdOctaveValidity,
    pub transient: Windowed<f64>,
    pub onset: OnsetValidity,
    pub harmonics: Windowed<f64>,
    pub dtw: Windowed<DtwMetrics>,
    pub pitch: Windowed<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoverageScore {
    pub value: Option<f64>,
    pub label: Option<&'static str>,
    pub eligible_weight: f64,
    pub total_weight: f64,
    pub eligible_count: usize,
    pub silence_rule: SilenceRule,
    pub components: std::collections::BTreeMap<&'static str, CoverageScoreComponent>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SilenceRule {
    NearSilentInput,
    Inactive,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoverageScoreComponent {
    pub term: Option<f64>,
    pub weight: f64,
    pub eligible: bool,
    pub reason: Option<Reason>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompareMeasurementValidity {
    pub schema: &'static str,
    pub aligned_pcm_frames: usize,
    pub reference: SourceGeometry,
    pub candidate: SourceGeometry,
    pub metrics: CompareMetricsValidity,
    pub score: CoverageScore,
}

impl CoverageScore {
    pub(super) fn new(metrics: &CompareMetricsValidity, near_silent: bool) -> Self {
        use super::{
            CREST_SCALE_DB, DENSITY_SCALE_DB, HARMONIC_SCALE_DB, LEVEL_SCALE_LU, MFCC_SCALE,
            ONSET_SCALE_DB, SCORE_WEIGHTS, SPECTRAL_SCALE_DB, THIRD_OCTAVE_SCALE_DB, TILT_SCALE_DB,
            absolute_term, body_score_term, clamped_distance_term, distance_term, eligible_weight,
            envelope_score_term, lsd_score_term, score_label, weighted_distance,
        };
        let level = metrics
            .level
            .delta
            .integrated_lufs
            .value()
            .or_else(|| metrics.level.delta.rms_dbfs.value())
            .map(|value| clamped_distance_term(value.abs(), LEVEL_SCALE_LU));
        let body = &metrics.body.rms.bands;
        let body_term = body[0]
            .delta
            .value()
            .zip(body[1].delta.value())
            .map(|(low, mid)| body_score_term(low, mid));
        let spectral = &metrics.log_mel.measurement;
        let envelope = &metrics.envelope_correlation.measurement;
        let harmonics = &metrics.harmonics.measurement;
        let lsd = &metrics.lsd.measurement;
        let density = &metrics.onset.density_score_eligibility;

        let entries = [
            (
                "spectral",
                spectral.value.as_ref().map(|value| {
                    clamped_distance_term(value.mean_abs_delta_db_level_matched, SPECTRAL_SCALE_DB)
                }),
                spectral.reason,
            ),
            (
                "level",
                level,
                metrics.level.delta.rms_dbfs.reason().or(metrics
                    .level
                    .delta
                    .integrated_lufs
                    .reason()),
            ),
            (
                "envelope",
                envelope.value.map(envelope_score_term),
                envelope.reason,
            ),
            (
                "body",
                body_term,
                body[0].delta.reason().or(body[1].delta.reason()),
            ),
            (
                "tilt",
                metrics
                    .tilt
                    .tilt_db
                    .value()
                    .map(|value| absolute_term(value, TILT_SCALE_DB)),
                metrics.tilt.tilt_db.reason(),
            ),
            (
                "crest_attack",
                metrics
                    .level
                    .delta
                    .crest_db
                    .value()
                    .map(|value| absolute_term(value, CREST_SCALE_DB)),
                metrics.level.delta.crest_db.reason(),
            ),
            (
                "harmonic",
                harmonics
                    .value
                    .map(|value| distance_term(value, HARMONIC_SCALE_DB)),
                harmonics.reason,
            ),
            (
                "mfcc",
                metrics
                    .mfcc
                    .mean_cosine_distance
                    .value()
                    .map(|value| distance_term(value, MFCC_SCALE)),
                metrics.mfcc.mean_cosine_distance.reason(),
            ),
            (
                "third_octave",
                metrics
                    .third_octave
                    .level_matched_rms_db
                    .value()
                    .map(|value| distance_term(value, THIRD_OCTAVE_SCALE_DB)),
                metrics.third_octave.level_matched_rms_db.reason(),
            ),
            (
                "lsd",
                lsd.value
                    .as_ref()
                    .map(|value| lsd_score_term(value.level_matched_db)),
                lsd.reason,
            ),
            (
                "onset",
                metrics
                    .onset
                    .onset_strength_median_db
                    .value()
                    .map(|value| absolute_term(value, ONSET_SCALE_DB)),
                metrics.onset.onset_strength_median_db.reason(),
            ),
            (
                "density",
                metrics
                    .onset
                    .density_ratio_db
                    .value()
                    .or(metrics.onset.zero_event_match.then_some(0.0))
                    .filter(|_| density.valid)
                    .map(|value| absolute_term(value, DENSITY_SCALE_DB)),
                density.reason,
            ),
        ];
        let terms = entries.map(|(_, term, _)| term.filter(|value| value.is_finite()));
        let eligible_weight = eligible_weight(&terms, &SCORE_WEIGHTS);
        let eligible_count = terms.iter().filter(|term| term.is_some()).count();
        let value = (eligible_count > 0).then(|| {
            if near_silent {
                0.0
            } else {
                100.0 * (1.0 - weighted_distance(&terms, &SCORE_WEIGHTS))
            }
        });
        Self {
            value,
            label: value.map(score_label),
            eligible_weight,
            total_weight: SCORE_WEIGHTS.into_iter().sum(),
            eligible_count,
            silence_rule: if near_silent {
                SilenceRule::NearSilentInput
            } else {
                SilenceRule::Inactive
            },
            components: entries
                .into_iter()
                .zip(terms)
                .zip(SCORE_WEIGHTS)
                .map(|(((name, _, reason), term), weight)| {
                    (
                        name,
                        CoverageScoreComponent {
                            term,
                            weight,
                            eligible: term.is_some(),
                            reason: term
                                .is_none()
                                .then_some(reason.unwrap_or(Reason::Unavailable)),
                        },
                    )
                })
                .collect(),
        }
    }
}
