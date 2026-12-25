//! Adapt published app documents and settled listening positions to the engine worker.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::audio::AuditionWorker;
use oc_dsl::authored::ClipId;
use oc_dsl::timing::ProjectClock;
use oc_engine::eager::{ClipMediaWitness, EagerAuditions, EagerInput, EagerTarget};

use super::AppStateInner;
use crate::audio::PlaybackState;
use crate::commands::shared::ProjectMedia;

type Output = (oc_audio::audio_io::StreamSpec, Option<String>);
struct PrimedClip {
    revision: u64,
    output: Output,
    worker: AuditionWorker,
    media: ClipMediaWitness,
}

// Bound reparsing and lowering before the worker allocates an offline graph.
const MAX_SOURCE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AuditionPosition {
    Playhead,
    Quarter(f64),
    QuarterRange { start: f64, end: f64 },
    SecondsRange { start: f64, end: f64 },
}

impl AuditionPosition {
    fn key(self) -> [u64; 3] {
        match self {
            Self::Playhead => [0, 0, 0],
            Self::Quarter(value) => [1, value.to_bits(), 0],
            Self::QuarterRange { start, end } => [2, start.to_bits(), end.to_bits()],
            Self::SecondsRange { start, end } => [3, start.to_bits(), end.to_bits()],
        }
    }

    fn resolve(
        self,
        properties: &oc_dsl::ast::ProjectProperties,
        rate: u32,
        frame: u64,
    ) -> Option<EagerTarget> {
        let sample = |seconds| crate::commands::range_sample(seconds, rate);
        let range = |start, end| EagerTarget::Range {
            start_sample: sample(start),
            end_sample: sample(end),
        };
        Some(match self {
            Self::Playhead => EagerTarget::Cursor(frame),
            Self::Quarter(quarter) => {
                let clock = ProjectClock::new(properties).ok()?;
                EagerTarget::Cursor(sample(clock.seconds_at_quarter(quarter).ok()?))
            }
            Self::QuarterRange { start, end } => {
                let clock = ProjectClock::new(properties).ok()?;
                range(
                    clock.seconds_at_quarter(start).ok()?,
                    clock.seconds_at_quarter(end).ok()?,
                )
            }
            Self::SecondsRange { start, end } => range(start, end),
        })
    }
}

pub(crate) struct EagerDocument {
    state: Weak<Mutex<AppStateInner>>,
    pub(crate) worker: Arc<EagerAuditions>,
    authority: Arc<EagerAuthority>,
    enabled: bool,
    desktop: bool,
    position: AuditionPosition,
    focus: Option<ClipId>,
    replay_pending: bool,
    #[cfg(test)]
    pub(crate) capture_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// The document and the actual negotiated audio format qualify the same
/// preparation. Both authorities publish changes under the app state lock.
pub(crate) struct EagerAuthority {
    pub(crate) worker: Arc<EagerAuditions>,
    revision: AtomicU64,
    primed: Mutex<Option<PrimedClip>>,
}

impl EagerAuthority {
    pub(super) fn new(worker: Arc<EagerAuditions>) -> Self {
        Self {
            worker,
            revision: AtomicU64::new(0),
            primed: Mutex::new(None),
        }
    }

    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    fn discard_clip(&self) {
        let retired = self.primed.lock().unwrap().take();
        drop(retired);
    }

    fn advance_revision(&self) -> u64 {
        self.discard_clip();
        self.revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    fn advance(&self) {
        self.worker.set_revision(self.advance_revision());
    }

    pub(crate) fn resources_changed(&self) {
        self.worker.clear();
        self.advance();
    }
}

impl EagerDocument {
    pub(super) fn new(state: Weak<Mutex<AppStateInner>>, authority: Arc<EagerAuthority>) -> Self {
        Self {
            state,
            worker: Arc::clone(&authority.worker),
            authority,
            enabled: false,
            desktop: false,
            position: AuditionPosition::Playhead,
            focus: None,
            replay_pending: false,
            #[cfg(test)]
            capture_hook: None,
        }
    }

    pub(crate) fn configure(&mut self, desktop: bool) {
        self.enabled = true;
        self.desktop = desktop;
        self.worker.set_revision(self.revision());
    }

    pub(crate) fn revision(&self) -> u64 {
        self.authority.revision()
    }

    pub(super) fn edited(&mut self) {
        if self.enabled {
            self.authority.advance();
            if let Some(id) = self.focus {
                self.schedule_clip(id);
            } else {
                self.schedule(self.position);
            }
        }
    }

    pub(crate) fn replaced(&mut self) {
        if self.enabled {
            self.authority.resources_changed();
            self.focus = None;
            self.replay_pending = false;
            self.position = AuditionPosition::Playhead;
            if self.desktop {
                self.schedule(self.position);
            }
        }
    }

    pub(crate) fn resources_changed(&mut self) {
        if self.enabled {
            self.authority.resources_changed();
        }
    }

    pub(crate) fn close(&mut self) {
        self.focus = None;
        self.enabled = false;
        self.authority.advance_revision();
        self.worker.clear();
    }

    pub(crate) fn focus_clip(&mut self, id: Option<ClipId>) {
        if !self.enabled || self.focus == id {
            return;
        }
        self.focus = id;
        self.replay_pending = false;
        self.authority.discard_clip();
        if let Some(id) = id {
            self.schedule_clip(id);
        } else {
            self.worker.cancel();
            self.schedule(self.position);
        }
    }

    /// An audition consumes its producer. Rearm once on stop or drain,
    /// never on pause or on each subsequent transport poll.
    pub(crate) fn preview_started(&mut self, id: Option<ClipId>) {
        self.replay_pending = id.is_some() && self.focus == id;
    }

    pub(crate) fn preview_finished(&mut self) {
        if std::mem::take(&mut self.replay_pending)
            && let Some(id) = self.focus
        {
            self.schedule_clip(id);
        }
    }

    pub(crate) fn output_changed(&mut self) {
        self.authority.discard_clip();
        self.replay_pending = false;
        if let Some(id) = self.focus {
            self.worker.cancel();
            self.schedule_clip(id);
        }
    }

    pub(crate) fn has_focus(&self) -> bool {
        self.focus.is_some()
    }

    fn schedule_clip(&self, id: ClipId) {
        let revision = self.revision();
        let state = self.state.clone();
        self.worker
            .schedule_clip_stream(revision, id, move |cancel| {
                crate::commands::schedule_clip_preview(state, id, revision, cancel)
            });
    }

    pub(crate) fn clip_is_current(&self, id: ClipId, revision: u64) -> bool {
        self.enabled && self.focus == Some(id) && self.revision() == revision
    }

    pub(crate) fn store_clip(
        &mut self,
        output: Output,
        worker: AuditionWorker,
        media: ClipMediaWitness,
    ) {
        *self.authority.primed.lock().unwrap() = Some(PrimedClip {
            revision: self.revision(),
            output,
            worker,
            media,
        });
    }

    pub(crate) fn take_clip(
        &mut self,
        id: ClipId,
        output: &Output,
    ) -> Option<(AuditionWorker, ClipMediaWitness)> {
        if self.focus != Some(id) {
            return None;
        }
        let ready = self.authority.primed.lock().unwrap().take()?;
        (self.clip_is_current(id, ready.revision) && ready.output == *output)
            .then_some((ready.worker, ready.media))
    }

    pub(crate) fn pause(&mut self) {
        self.position = AuditionPosition::Playhead;
        self.worker.cancel();
    }

    pub(crate) fn listen(&mut self, position: AuditionPosition) {
        if self.enabled {
            self.position = position;
            self.schedule(position);
        }
    }

    pub(crate) fn heard(&mut self, start: f64, end: f64, prepared: bool) {
        let position = AuditionPosition::SecondsRange { start, end };
        if !matches!(self.position, AuditionPosition::QuarterRange { .. }) {
            self.position = position;
        }
        if !prepared && self.enabled {
            self.schedule(position);
        }
    }

    pub(crate) fn select(&mut self, start: f64, end: f64) {
        self.listen(AuditionPosition::QuarterRange { start, end });
    }

    pub(crate) fn clear_selection(&mut self) {
        if matches!(self.position, AuditionPosition::QuarterRange { .. }) {
            self.pause();
        }
    }

    fn schedule(&self, position: AuditionPosition) -> bool {
        let state = self.state.clone();
        let revision = self.revision();
        #[cfg(test)]
        let capture_hook = self.capture_hook.clone();
        self.worker
            .schedule_with(revision, position.key(), move || {
                let state = state.upgrade()?;
                let (source, sample_rate, frame, soundfont, media) = {
                    let inner = state.try_lock().ok()?;
                    if inner.eager.revision() != revision
                        || !inner.can_capture_audition()
                        || inner.audio.playback_state == PlaybackState::Playing
                    {
                        return None;
                    }
                    let source = match inner
                        .eager
                        .worker
                        .prepared_score(revision, inner.audio.sample_rate)
                    {
                        Some(score) => ScoreSource::Prepared(score),
                        None => inner.authored.as_ref().map_or_else(
                            || ScoreSource::Score(inner.dsl_source.clone()),
                            |document| ScoreSource::Authored(Box::new(document.project.clone())),
                        ),
                    };
                    (
                        source,
                        inner.audio.sample_rate,
                        inner.audio.timeline_cursor_frame(),
                        inner.audio.soundfont_path.clone().unwrap_or_default(),
                        ProjectMedia::capture(&inner),
                    )
                };
                drop(state);
                #[cfg(test)]
                if let Some(hook) = capture_hook {
                    hook();
                }
                let resource_root = media.eager_root()?.map(ToOwned::to_owned);
                let score = match source {
                    ScoreSource::Prepared(score) => score,
                    ScoreSource::Authored(project) => Arc::new(
                        crate::commands::eager_audition_score(&project, sample_rate)?,
                    ),
                    ScoreSource::Score(source) => {
                        Arc::new(crate::commands::installed_project(&source).ok()?)
                    }
                };
                let target = position.resolve(&score.properties, sample_rate, frame)?;
                Some((
                    EagerInput {
                        revision,
                        project: score,
                        soundfont,
                        resource_root,
                        sample_rate,
                        pre_roll_seconds: 0.0,
                    },
                    target,
                ))
            })
    }
}

enum ScoreSource {
    Prepared(Arc<oc_dsl::ast::Project>),
    Authored(Box<oc_dsl::authored::Project>),
    Score(oc_dsl::authored::Shared<String>),
}

impl AppStateInner {
    pub(crate) fn can_capture_audition(&self) -> bool {
        self.dsl_source.len() <= MAX_SOURCE_BYTES
            && !self.foreign_writer()
            && self.can_prepare_audition()
    }

    pub(crate) fn can_prepare_audition(&self) -> bool {
        self.eager.enabled
            && self.transaction.is_none()
            && !self.previewing()
            && self.mixer_touch.is_none()
            && !self.undo.is_in_gesture()
            && self.require_playback().is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selection_resolves_each_boundary_through_the_current_tempo() {
        let project = oc_dsl::parse("@project\n  tempo: 120\n    @1:3 60\n").unwrap();
        let selection = AuditionPosition::QuarterRange {
            start: 1.0002,
            end: 5.0001,
        };
        assert!(matches!(
            selection.resolve(&project.properties, 8_000, 0),
            Some(EagerTarget::Range {
                start_sample: 4001,
                end_sample: 32001
            })
        ));
    }
}
