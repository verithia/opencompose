//! Isolated audition of authored placements. Streaming callers use [`prepare`]
//! off the audio thread. [`render`] is a one-shot offline range operation.
use crate::{
    render_cache::{RangeRenderRequest, RenderCache},
    render_cancel::CancelToken,
};
use oc_dsl::authored::{
    BusId, ClipId, PlacementId, Project, TrackId,
    lowering::LowerError,
    preview::{Plan, PreviewError},
};
use std::path::Path;

mod projection;
pub use projection::prepare;

/// Bound the stereo f32 response to 128 MiB, including silent responses.
pub const MAX_FRAMES: usize = 16 * 1024 * 1024;

/// Absolute frame bounds in the original timeline, with no cursor restart.
pub struct Window<'a> {
    pub start_sample: u64,
    pub frames: usize,
    pub sample_rate: u32,
    pub resource_root: Option<&'a Path>,
    pub cancel: Option<CancelToken>,
}

#[derive(Debug)]
pub struct Preview {
    pub plan: Plan,
    /// Interleaved stereo, exactly the requested number of frames.
    pub audio: Vec<f32>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Selection(#[from] PreviewError),
    #[error("preview requires two independent input mixes for bus {0:?}")]
    SplitBus(BusId),
    #[error("preview requires separate send histories for uses of clip {0:?}")]
    SplitUses(ClipId),
    #[error("preview requires a source or processor outside the built-in preview path")]
    Device,
    #[error("relative preview media needs the project resource root")]
    ResourceRoot,
    #[error("invalid or oversized preview window")]
    Window,
    #[error("preview cancelled")]
    Cancelled,
    #[error(transparent)]
    Lower(#[from] LowerError),
    #[error("preview rendering failed: {0}")]
    Render(String),
}

impl Window<'_> {
    fn check_cancelled(&self) -> Result<(), Error> {
        if self.cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn end(&self) -> Result<u64, Error> {
        if !(1..=MAX_FRAMES).contains(&self.frames)
            || crate::encode::validate_sample_rate(self.sample_rate).is_err()
        {
            return Err(Error::Window);
        }
        self.start_sample
            .checked_add(self.frames as u64)
            .filter(|end| *end <= usize::MAX as u64 / 2)
            .ok_or(Error::Window)
    }
}

/// Check a lowered clip score before starting a worker without a host.
pub fn check_devices(score: &oc_dsl::ast::Project) -> Result<(), Error> {
    requires_media_root(score).map(|_| ())
}

// A hosted source can substitute silence or default state on a warning.
// Only self-contained instruments and inserts can use the preview worker.
fn requires_media_root(score: &oc_dsl::ast::Project) -> Result<bool, Error> {
    if score.presets.iter().any(|p| {
        p.source.as_deref() != Some("builtin")
            || !matches!(
                p.plugin.as_deref(),
                Some(
                    oc_synth::synth::PLUGIN_ID | oc_synth::drumkit::PLUGIN_ID | "builtin.test_tone"
                )
            )
            || p.file.is_some()
            || p.state.is_some()
            || p.create_from.is_some()
    }) || score
        .buses
        .iter()
        .flat_map(|bus| &bus.effects)
        .chain(score.master.iter().flat_map(|master| &master.effects))
        .chain(score.tracks.iter().flat_map(|track| &track.effects))
        .chain(score.presets.iter().flat_map(|preset| &preset.effects))
        .any(|fx| fx.effect_type.device_id().is_none())
    {
        return Err(Error::Device);
    }
    // Patch loaders include imported preset files and content directories
    // beyond the ordinary media declarations. Check overrides as well.
    if score
        .presets
        .iter()
        .flat_map(|p| &p.params)
        .chain(
            score
                .tracks
                .iter()
                .filter_map(|t| t.engine_params.as_ref())
                .flatten(),
        )
        .any(|(key, _)| oc_synth::synth::PROJECT_ASSET_KEYS.contains(&key.as_str()))
    {
        return Err(Error::Device);
    }
    // The drum sampler resolves optional pad layers against the same root
    // as timeline samples. Keep unrelated preset and insert assets gated.
    let mut relative = false;
    for media in oc_dsl::media::declarations(score) {
        use oc_dsl::source_map::SourceOwner;
        match media.subject.owner {
            SourceOwner::AudioClip(_) => {}
            SourceOwner::Preset(i)
                if media.optional
                    && score.presets[i].plugin.as_deref() == Some(oc_synth::drumkit::PLUGIN_ID) => {
            }
            _ => return Err(Error::Device),
        }
        relative |= Path::new(&media.path).is_relative();
    }
    Ok(relative)
}

/// A private score for one streaming worker. An absent score here
/// explicitly requests silence, unlike the outer None which clears preview.
pub struct Prepared {
    pub plan: Plan,
    pub score: Option<oc_dsl::ast::Project>,
    /// Absolute requested-source time bounds, in seconds.
    pub window_seconds: Option<(f64, f64)>,
}

/// Resolve and render one immutable snapshot. Only an empty selection returns
/// None. An inaudible selection returns explicit silence and its actual roles.
/// The caller must recheck document and preview generations before publication.
pub fn render(
    input: &Project,
    tracks: &[TrackId],
    placements: &[PlacementId],
    window: Window<'_>,
) -> Result<Option<Preview>, Error> {
    // Refuse an invalid PCM range before resolving sources or inspecting media.
    let end_sample = window.end()?;
    let Some(Prepared { plan, score, .. }) = prepare(
        input,
        tracks,
        placements,
        window.resource_root,
        window.cancel.as_ref(),
    )?
    else {
        return Ok(None);
    };
    window.check_cancelled()?;
    let audio = if let Some(score) = score {
        let mut cache = RenderCache::new();
        cache.set_pattern_previews(false);
        cache.set_resource_root(window.resource_root.map(Path::to_path_buf));
        if let Some(cancel) = &window.cancel {
            cache.set_cancel_token(cancel.clone());
        }
        // All tracks in this score belong to this preview, including keys.
        // Re-selecting source indices would remove detector inputs.
        let result = cache.render_range(
            &score,
            Path::new(""),
            window.sample_rate,
            &mut Default::default(),
            RangeRenderRequest {
                start_sample: window.start_sample,
                end_sample,
                tracks: None,
                stems: false,
            },
        );
        result.map(|output| output.audio).map_err(Error::Render)
    } else {
        Ok(vec![0.0; window.frames * 2])
    };
    window.check_cancelled()?;
    Ok(Some(Preview {
        plan,
        audio: audio?,
    }))
}
