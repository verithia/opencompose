//! Keep cancellation and device admission at the worker boundary.
use super::{
    CancelToken, Error, Path, PlacementId, Prepared, Project, TrackId, requires_media_root,
};
use oc_dsl::authored::lowering::{PreviewLowerError, ResolvedPreview};

/// Project an immutable snapshot off the realtime thread, without rendering PCM.
pub fn prepare(
    input: &Project,
    tracks: &[TrackId],
    placements: &[PlacementId],
    root: Option<&Path>,
    cancel: Option<&CancelToken>,
) -> Result<Option<Prepared>, Error> {
    let check = || {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    };
    check()?;
    let Some(selection) = ResolvedPreview::resolve(input, tracks, placements)? else {
        return Ok(None);
    };
    check()?;
    let window_seconds = selection.window_seconds()?;
    let (plan, score) = selection.lower().map_err(|err| match err {
        PreviewLowerError::SplitBus(id) => Error::SplitBus(id),
        PreviewLowerError::SplitUses(id) => Error::SplitUses(id),
        PreviewLowerError::Lower(err) => Error::Lower(err),
    })?;
    check()?;
    if let Some(score) = &score
        && requires_media_root(score)?
        && !root.is_some_and(Path::is_absolute)
    {
        return Err(Error::ResourceRoot);
    }
    check()?;
    Ok(Some(Prepared {
        plan,
        score,
        window_seconds,
    }))
}
