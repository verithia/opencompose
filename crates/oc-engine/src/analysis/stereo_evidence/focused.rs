//! One bounded, native-rate measurement of a requested frequency interval.
use super::*;

/// The energy is averaged in the power domain before conversion to dBFS.
#[derive(Debug, Serialize)]
pub struct BandEvidence {
    pub source: StereoSource,
    pub passage: FrameSpan,
    pub window: Window,
    pub taper: &'static str,
    /// One extra full transform covers a tail off the regular hop grid.
    pub extra_window_start_frame: Option<usize>,
    pub band: BandCoverage,
    pub floor_dbfs: f64,
    pub channel_mean_dbfs: Scalar,
    pub stereo: StereoBandReading,
}

/// Read the source channels as recorded, independently of any listening copy.
pub fn analyze_band(
    path: &Path,
    passage: StereoPassage,
    hz: [f64; 2],
    cancelled: &dyn Fn() -> bool,
) -> Result<BandEvidence, String> {
    if !hz[0].is_finite() || !hz[1].is_finite() || hz[0] < 0.0 || hz[0] >= hz[1] {
        return Err(
            "Band limits must be finite and increasing from a nonnegative frequency".into(),
        );
    }
    let cancel = ComparisonCancellation::with_message(cancelled, CANCELLED);
    let (buffer, first_frame, channel_origin) =
        read_file(path, passage, audio_clip::AUDITION_MAX_SECONDS, cancel)?;
    measure_band(
        StereoInput {
            buffer: &buffer,
            first_frame,
            channel_origin,
        },
        hz,
        cancel,
    )
}

pub(super) fn measure_band(
    input: StereoInput<'_>,
    hz: [f64; 2],
    cancel: ComparisonCancellation<'_>,
) -> Result<BandEvidence, String> {
    let (source, passage, channel_reason) = describe(input, audio_clip::AUDITION_MAX_SECONDS)?;
    let rate = source.sample_rate_hz;
    let frames = input.buffer.frames();
    // Short attacks use only actual samples. Longer passages keep enough
    // frequency resolution for bass while bounding the transform workspace.
    let size = (1usize << frames.ilog2())
        .min((rate as usize).next_power_of_two())
        .max(4);
    let hop = size / 2;
    let window = Window::fft(rate, frames, size, hop);
    let regular = window.analysis_frame_count;
    let last = frames.checked_sub(size).filter(|offset| offset % hop != 0);
    let count = regular + usize::from(last.is_some());
    let width = f64::from(rate) / size as f64;
    let bins = band_bins(hz, width, size / 2 + 1);
    let band = BandCoverage::with_bins(hz, width, source.nyquist_ceiling_hz, bins.clone());
    let invalid = window
        .reason(1)
        .or_else(|| band.reason())
        .or_else(|| (hz[1] - hz[0] < width).then_some(Reason::InsufficientFrames));
    let (channel_mean_dbfs, stereo) = if let Some(reason) = invalid {
        (Scalar::missing(reason), StereoBandReading::missing(reason))
    } else {
        let mut spectra = PairSpectrum::new(size);
        let mut total = CrossPower::default();
        for start in (0..regular).map(|n| n * hop).chain(last) {
            cancel.check()?;
            spectra.sum(
                &input.buffer.channels,
                start..start + size,
                std::slice::from_ref(&bins),
                std::slice::from_mut(&mut total),
            );
        }
        let mean = (total.left + total.right) * 0.5 / count as f64;
        let stereo = match channel_reason {
            Some(reason) => StereoBandReading::missing(reason),
            None => total.read(count, count >= AVERAGING_WINDOWS),
        };
        (Scalar::at_floor(power_db(mean), NEG_INF_DB), stereo)
    };
    Ok(BandEvidence {
        source,
        passage,
        window,
        taper: "symmetric_hann",
        extra_window_start_frame: last.map(|start| input.first_frame + start),
        band,
        floor_dbfs: NEG_INF_DB,
        channel_mean_dbfs,
        stereo,
    })
}
