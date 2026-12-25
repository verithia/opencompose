//! Shared snapshots, undo-aware resync, and string-to-AST parsing helpers.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use oc_dsl::ast::{self, *};

mod score_automation;
pub(crate) use score_automation::ScoreAutomationSource;

/// One complete edit base for scoped edits and project replacement.
/// An inverse edit can restore the revision without restoring the content
/// epoch. A save can change the file base without changing the revision.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentBase {
    document_start: u64,
    pub(crate) revision: u64,
    pub(crate) content_epoch: u64,
    save_epoch: u64,
    workspace_epoch: Option<u64>,
}

impl DocumentBase {
    pub(crate) fn from_snapshot(snap: &ProjectSnapshot) -> Self {
        Self {
            document_start: snap.document_start,
            revision: snap.revision,
            content_epoch: snap.content_epoch,
            save_epoch: snap.save_epoch,
            workspace_epoch: Some(snap.workspace_epoch),
        }
    }

    pub(crate) fn capture(inner: &crate::state::AppStateInner) -> Self {
        Self {
            document_start: inner.document_start,
            revision: inner.revision,
            content_epoch: inner.content_epoch,
            save_epoch: inner.save_epoch,
            workspace_epoch: Some(inner.workspace_epoch),
        }
    }

    /// One provisional edit advances content but keeps the batch's document
    /// and published revision.
    pub(crate) fn after_provisional_edit(self) -> Self {
        Self {
            content_epoch: self.content_epoch.wrapping_add(1),
            ..self
        }
    }

    pub(super) fn same_document(self, other: Self) -> bool {
        self.document_start == other.document_start && self.workspace_epoch == other.workspace_epoch
    }

    pub(super) fn matches(self, inner: &crate::state::AppStateInner) -> bool {
        let mut current = Self::capture(inner);
        if self.workspace_epoch.is_none() {
            current.workspace_epoch = None;
        }
        self == current
    }
}

/// A worker must resolve media against the folder opened with the document.
/// Capture cheaply under the app lock and check on the worker before reading.
#[derive(Clone, Debug)]
pub(crate) struct ProjectMedia {
    pub(crate) path: Option<PathBuf>,
    origin: Option<crate::project_ownership::ProjectOrigin>,
}

impl ProjectMedia {
    pub(super) const MISSING_FOLDER: &'static str = "The original project folder changed or is inaccessible. Restore it or grant access before playing or rendering relative media.";
    pub(super) const UNAVAILABLE_DESTINATION: &'static str = "The original project folder changed or is inaccessible. Restore it or grant access before writing project media.";

    pub(crate) fn capture(inner: &crate::state::AppStateInner) -> Self {
        Self {
            path: inner.file_path.clone(),
            origin: inner.project_origin.clone(),
        }
    }

    /// No directory authority is passed to probes on a changed or inaccessible root.
    pub(crate) fn root(&self) -> Option<&Path> {
        let path = self.path.as_deref()?;
        if self
            .origin
            .as_ref()
            .is_some_and(|origin| !origin.recover_resource_directory(path))
        {
            return None;
        }
        path.parent().map(nonempty_root)
    }

    /// Distinguish an unsaved document from a saved document whose folder is unavailable.
    pub(crate) fn destination_root(&self) -> Result<Option<&Path>, String> {
        match self.path {
            Some(_) => self
                .root()
                .map(Some)
                .ok_or_else(|| Self::UNAVAILABLE_DESTINATION.into()),
            None => Ok(None),
        }
    }

    /// Resolve a destination path without replacing the recorded folder authority.
    pub(crate) fn canonical_destination_root(&self) -> Result<Option<PathBuf>, String> {
        let Some(root) = self.destination_root()? else {
            return Ok(None);
        };
        let canonical = root
            .canonicalize()
            .map_err(|_| Self::UNAVAILABLE_DESTINATION)?;
        self.destination_root()?;
        Ok(Some(canonical))
    }

    /// Only the selected score can require a missing directory. Inspect its
    /// declarations on the refusal path so ordinary playback stays constant-cost.
    pub(crate) fn for_score(&self, project: &Project) -> Result<Option<&Path>, String> {
        let root = self.root();
        if root.is_none()
            && self.origin.is_some()
            && oc_dsl::media::declarations(project).iter().any(|media| {
                // Preparation may already have joined a relative sample to
                // the captured folder before the load reached this worker.
                let asset = Path::new(&media.path);
                asset.is_relative()
                    || self
                        .path
                        .as_deref()
                        .and_then(Path::parent)
                        .is_some_and(|parent| asset.starts_with(nonempty_root(parent)))
            })
        {
            return Err(Self::MISSING_FOLDER.into());
        }
        Ok(root)
    }

    /// Recheck the saved authority only for sources read through that directory.
    /// Previously captured absolute media carries its own source identity.
    pub(crate) fn matches_clip(&self, witness: &oc_engine::eager::ClipMediaWitness) -> bool {
        (!witness.requires_project_root() || self.clip_resource_root().is_some())
            && witness.is_current()
    }

    pub(crate) fn clip_resource_root(&self) -> Option<oc_engine::eager::ClipResourceRoot<'_>> {
        let path = self.path.as_deref()?;
        Some(oc_engine::eager::ClipResourceRoot {
            path: nonempty_root(path.parent()?),
            directory: self.origin.as_ref()?.pinned_resource_directory(path)?,
        })
    }

    /// Speculation may use an already pinned folder. Recovering a file-only
    /// grant belongs to an explicit playback or render request.
    pub(crate) fn eager_root(&self) -> Option<Option<&Path>> {
        match self.path.as_deref() {
            None => Some(None),
            Some(_) => self.clip_resource_root().map(|root| Some(root.path)),
        }
    }
}

fn nonempty_root(root: &Path) -> &Path {
    if root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        root
    }
}

/// Directory the project's relative media paths resolve against.
pub fn project_root(inner: &crate::state::AppStateInner) -> Option<PathBuf> {
    inner
        .file_path
        .as_deref()
        .and_then(Path::parent)
        .map(nonempty_root)
        .map(Path::to_path_buf)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Project document and its UI state.
pub struct ProjectSnapshot {
    #[serde(skip)]
    pub(super) edit_patch: Option<Box<super::clip_reply::Patch>>,
    #[serde(default)]
    pub document_start: u64,
    #[serde(default)]
    pub save_epoch: u64,
    #[serde(default)]
    pub content_epoch: u64,
    #[serde(default)]
    pub workspace_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_scope: Option<super::workspace::WorkspaceScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumed_version: Option<String>,
    #[serde(default)]
    pub transaction_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authored: Option<crate::state::clip_document::ClipDocument>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clip_solo_tracks: Vec<oc_dsl::authored::TrackId>,
    pub project: ast::Project,
    #[serde(default)]
    pub resolved_clock: Option<oc_dsl::timing::ClockProjection>,
    pub dsl_source: String,
    pub file_path: Option<String>,
    pub dirty: bool,
    pub track_count: usize,
    pub revision: u64,
    /// Ephemeral admission authority; absent only when no new identity can be reserved.
    #[serde(default)]
    pub parameter_target_stamp: Option<crate::state::ParameterTargetStamp>,
    /// Written arrangement length, known before the first playback.
    pub duration_seconds: f64,
    /// The recovery copy or previous version a restore applied, when this
    /// snapshot answers a restore.
    #[serde(default)]
    pub restored_from: Option<String>,
    /// Present while the transport rests where this or an earlier edit put
    /// it, because the arrangement now ends before the old cursor.
    #[serde(default)]
    pub settled_transport: Option<crate::audio::SettledTransport>,
    /// The oldest build report that still describes this document. A load
    /// the edit replaced reports a smaller generation, even in a reply that
    /// was already on its way.
    #[serde(default)]
    pub build_generation: u64,
}

/// Check the observed target authority under the same lock as membership minting.
pub(crate) fn require_parameter_admission(
    inner: &crate::state::AppStateInner,
    expected: &crate::state::ParameterTargetStamp,
) -> Result<(), String> {
    inner.require_score()?;
    inner.refuse_in_preview()?;
    inner
        .undo
        .require_parameter_target_stamp(expected)
        .map_err(|error| error.to_string())
}

/// Run a blocking command body on the blocking pool. The webview thread only
/// parses the request and the reply, so it keeps painting while the work runs.
pub(crate) async fn run_blocking<T, F>(work: F) -> Result<T, String>
where
    T: std::marker::Send + 'static,
    F: FnOnce() -> Result<T, String> + std::marker::Send + 'static,
{
    // Debug builds attribute whole-document work to the submitting test.
    let probe = oc_dsl::probe::carry();
    tauri::async_runtime::spawn_blocking(move || probe.run(work))
        .await
        .map_err(|error| format!("Background task failed: {error}"))?
}

pub(crate) fn snapshot(inner: &crate::state::AppStateInner) -> ProjectSnapshot {
    let mut snapshot = snapshot_for_publication(inner);
    snapshot.edit_patch = inner
        .score_edit_reply
        .take()
        .and_then(|receipt| receipt.publication.matches(inner).then_some(receipt.patch));
    snapshot
}

/// A publication baseline does not consume a desktop command's edit receipt.
pub(crate) fn snapshot_for_publication(inner: &crate::state::AppStateInner) -> ProjectSnapshot {
    snapshot_view(
        inner,
        published_score(inner, &inner.project),
        inner.authored.as_ref(),
        &inner.dsl_source,
    )
}

pub(crate) fn snapshot_view(
    inner: &crate::state::AppStateInner,
    project: &Project,
    authored: Option<&crate::state::clip_document::ClipDocument>,
    source: &str,
) -> ProjectSnapshot {
    snapshot_projection(inner, project, authored, source, None, None)
}

pub(super) fn snapshot_projection(
    inner: &crate::state::AppStateInner,
    project: &Project,
    authored: Option<&crate::state::clip_document::ClipDocument>,
    source: &str,
    patch: Option<&super::clip_reply::Patch>,
    installed_duration: Option<f64>,
) -> ProjectSnapshot {
    SnapshotMetadata::capture(inner, project, authored, installed_duration)
        .project(project, authored, source, patch)
}

/// Keep one resolved clock for unchanged timing inputs across editor replies.
pub(crate) struct SnapshotClock {
    tempo: f64,
    meter: ast::TimeSignature,
    tempo_map: Vec<ast::TempoPoint>,
    meter_map: Vec<ast::TimeSigPoint>,
    projection: Option<oc_dsl::timing::ClockProjection>,
}

impl SnapshotClock {
    fn capture(
        inner: &crate::state::AppStateInner,
        properties: &ast::ProjectProperties,
    ) -> Option<oc_dsl::timing::ClockProjection> {
        let mut cached = inner.snapshot_clock.borrow_mut();
        if let Some(clock) = &*cached
            && clock.tempo == properties.tempo
            && clock.meter == properties.time_signature
            && clock.tempo_map.len() == properties.tempo_map.len()
            && clock.meter_map.len() == properties.time_sig_map.len()
            && clock
                .tempo_map
                .iter()
                .zip(&properties.tempo_map)
                .all(|(a, b)| {
                    a.bpm == b.bpm
                        && a.offset_quarters == b.offset_quarters
                        && a.position.same_spelling(&b.position)
                })
            && clock
                .meter_map
                .iter()
                .zip(&properties.time_sig_map)
                .all(|(a, b)| {
                    a.numerator == b.numerator
                        && a.denominator == b.denominator
                        && a.position.same_spelling(&b.position)
                })
        {
            return clock.projection.clone();
        }
        let projection = oc_dsl::timing::ProjectClock::new(properties)
            .ok()
            .map(oc_dsl::timing::ProjectClock::into_projection);
        *cached = Some(Self {
            tempo: properties.tempo,
            meter: properties.time_signature,
            tempo_map: properties.tempo_map.clone(),
            meter_map: properties.time_sig_map.clone(),
            projection: projection.clone(),
        });
        projection
    }
}

/// Capture the live fields once. The document trees can then be projected
/// from an owned publication view after releasing the document lock.
pub(super) struct SnapshotMetadata {
    stamp: DocumentBase,
    transaction_id: Option<u64>,
    clip_solo_tracks: Vec<oc_dsl::authored::TrackId>,
    track_count: usize,
    file_path: Option<String>,
    dirty: bool,
    parameter_target_stamp: Option<crate::state::ParameterTargetStamp>,
    settled_transport: Option<crate::audio::SettledTransport>,
    build_generation: u64,
    installed_duration: Option<f64>,
    authored_revision: Option<u64>,
    resolved_clock: Option<oc_dsl::timing::ClockProjection>,
}

impl SnapshotMetadata {
    pub(super) fn capture(
        inner: &crate::state::AppStateInner,
        project: &Project,
        authored: Option<&crate::state::clip_document::ClipDocument>,
        installed_duration: Option<f64>,
    ) -> Self {
        Self {
            stamp: DocumentBase::capture(inner),
            transaction_id: inner.transaction.as_ref().map(|tx| tx.id),
            clip_solo_tracks: inner
                .audio
                .clip_track_solo
                .as_ref()
                .map_or_else(Vec::new, |solo| solo.tracks.clone()),
            track_count: authored.map_or(project.tracks.len(), |doc| doc.project.tracks.len()),
            file_path: inner.file_path.as_ref().map(|p| p.display().to_string()),
            dirty: inner.dirty,
            parameter_target_stamp: inner.undo.parameter_target_stamp().cloned(),
            settled_transport: inner.audio.settled_transport(project),
            build_generation: inner.audio.build_floor(),
            // A legacy mixer gesture can publish its original score.
            installed_duration: std::ptr::eq(project, &inner.project)
                .then(|| {
                    installed_duration.or_else(|| {
                        inner
                            .score_automation_source
                            .as_ref()
                            .filter(|index| index.matches(&inner.dsl_source))
                            .map(|index| index.duration)
                    })
                })
                .flatten(),
            authored_revision: authored.map(|doc| doc.project.revision),
            resolved_clock: SnapshotClock::capture(inner, &project.properties),
        }
    }

    pub(super) fn project(
        self,
        project: &Project,
        authored: Option<&crate::state::clip_document::ClipDocument>,
        source: &str,
        patch: Option<&super::clip_reply::Patch>,
    ) -> ProjectSnapshot {
        ProjectSnapshot {
            edit_patch: None,
            document_start: self.stamp.document_start,
            save_epoch: self.stamp.save_epoch,
            content_epoch: self.stamp.content_epoch,
            workspace_epoch: self.stamp.workspace_epoch.expect("captured workspace"),
            workspace_scope: None,
            assumed_version: None,
            transaction_id: self.transaction_id,
            authored: authored.map(|doc| {
                let mut view = patch.map_or_else(|| doc.clone(), |p| p.authored_view(doc));
                if let Some(revision) = self.authored_revision {
                    view.project.revision = revision;
                }
                view
            }),
            clip_solo_tracks: self.clip_solo_tracks,
            resolved_clock: self.resolved_clock,
            project: patch.map_or_else(|| project.clone(), |p| p.score_view(project)),
            dsl_source: patch
                .map_or(source, |p| &source[p.source.clone()])
                .to_owned(),
            file_path: self.file_path,
            dirty: self.dirty,
            track_count: self.track_count,
            revision: self.stamp.revision,
            parameter_target_stamp: self.parameter_target_stamp,
            duration_seconds: self.installed_duration.unwrap_or_else(|| {
                crate::project_extent::arrangement_seconds(project).unwrap_or(0.0)
            }),
            restored_from: None,
            settled_transport: self.settled_transport,
            build_generation: self.build_generation,
        }
    }
}

pub(crate) fn published_score<'a>(
    inner: &'a crate::state::AppStateInner,
    fallback: &'a Project,
) -> &'a Project {
    // A legacy mixer touch previews values in the live score. The document
    // stamp and DSL still name the score the touch began from.
    inner
        .mixer_touch
        .as_ref()
        .map_or(fallback, |touch| &touch.old_project)
}

pub(crate) struct ScoreEditReceipt {
    publication: DocumentBase,
    patch: Box<super::clip_reply::Patch>,
}

pub(crate) struct StagedScoreEdit(Option<Box<super::clip_reply::Patch>>);

pub(super) fn stage_score_edit_reply(
    inner: &crate::state::AppStateInner,
    old: &Project,
    new: &Project,
    source: &str,
) -> StagedScoreEdit {
    let patch = if inner.authored.is_none() && inner.transaction.is_none() {
        super::clip_reply::Patch::score(
            DocumentBase::capture(inner),
            published_score(inner, old),
            &inner.dsl_source,
            new,
            source,
        )
    } else {
        None
    };
    StagedScoreEdit(patch)
}

/// Capture the exact previous publication before replacing its source. The
/// history caller already owns the old score, so this makes no extra score copy.
pub(crate) fn replace_score_edit_source(
    inner: &mut crate::state::AppStateInner,
    old: &Project,
    source: String,
) -> StagedScoreEdit {
    let patch = stage_score_edit_reply(inner, old, &inner.project, &source);
    inner.dsl_source = source.into();
    patch
}

pub(crate) fn finish_score_edit_reply(
    inner: &crate::state::AppStateInner,
    staged: StagedScoreEdit,
) {
    inner
        .score_edit_reply
        .replace(staged.0.map(|patch| ScoreEditReceipt {
            publication: DocumentBase::capture(inner),
            patch,
        }));
}

pub(crate) struct StagedScoreAutomation {
    base: DocumentBase,
    track: usize,
    lane: usize,
    previous_lanes: usize,
    value: serde_json::Value,
    preset: Option<usize>,
    source: StagedAutomationSource,
}

enum StagedAutomationSource {
    Indexed(score_automation::SourcePublication),
    Canonical(String),
}

pub(crate) fn stage_score_automation_reply(
    inner: &mut crate::state::AppStateInner,
    edit: &crate::state::ScoreAutomationEdit,
) -> Result<StagedScoreAutomation, String> {
    let clips = &inner.project.tracks[edit.track_index].clips;
    let first_lane = clips
        .iter()
        .as_slice()
        .partition_point(|clip| clip.as_automation().is_none());
    let previous_lanes = clips.len() - first_lane;
    let lane = edit
        .lane_slot
        .map_or(previous_lanes, |slot| slot - first_lane);
    let value = serde_json::to_value(&edit.lane).map_err(|error| error.to_string())?;
    let source = if let Some(source) = ScoreAutomationSource::stage(inner, edit, lane)? {
        StagedAutomationSource::Indexed(source)
    } else {
        use oc_dsl::serializer::{AutomationSourceEdit, serialize_automation_edit};
        let source = serialize_automation_edit(
            &inner.project,
            AutomationSourceEdit {
                track_index: edit.track_index,
                lane_index: lane,
                lane: &edit.lane,
                preset: edit.preset.as_ref().map(|(index, preset)| (*index, preset)),
            },
        );
        if source.len() > oc_dsl::source_map::SourceLimits::default().max_source_bytes() {
            return Err("Source exceeds the document byte limit".into());
        }
        StagedAutomationSource::Canonical(source)
    };
    Ok(StagedScoreAutomation {
        base: DocumentBase::capture(inner),
        track: edit.track_index,
        lane,
        previous_lanes,
        value,
        preset: edit.preset.as_ref().map(|(index, _)| *index),
        source,
    })
}

pub(crate) fn finish_score_automation_reply(
    inner: &mut crate::state::AppStateInner,
    staged: StagedScoreAutomation,
) {
    use super::clip_reply::{Patch, ScoreAutomationPatch, source::TextPatch};
    let (text, audio_count) = match staged.source {
        StagedAutomationSource::Indexed(mut source) => {
            inner.dsl_source = std::mem::take(&mut source.source).into();
            let text = TextPatch::score_fragments(std::mem::take(&mut source.edits));
            let index = inner
                .score_automation_source
                .as_mut()
                .expect("staged indexed source");
            index.commit(source, inner.dsl_source.clone());
            (text, index.audio_count)
        }
        StagedAutomationSource::Canonical(source) => {
            // A replaced or externally assigned score may have no bound source index.
            let text = TextPatch::score(&inner.project, &inner.dsl_source, &source);
            inner.dsl_source = source.into();
            inner.score_automation_source = None;
            (text, inner.project.audio_clip_count())
        }
    };
    let patch = Patch::score_automation(
        staged.base,
        &inner.project,
        ScoreAutomationPatch {
            track: staged.track,
            lane: staged.lane,
            previous_lanes: staged.previous_lanes,
            value: staged.value,
            preset: staged.preset,
            audio_count,
            text,
        },
    );
    inner.dirty = true;
    inner.bump_revision();
    finish_score_edit_reply(inner, StagedScoreEdit(Some(patch)));
}

pub(super) fn score_automation_reply(
    inner: &crate::state::AppStateInner,
) -> super::clip_reply::EditReply {
    let Some(receipt) = inner
        .score_edit_reply
        .take()
        .filter(|receipt| receipt.publication.matches(inner))
    else {
        return score_automation_close(inner);
    };
    let duration = inner
        .score_automation_source
        .as_ref()
        .filter(|index| index.matches(&inner.dsl_source))
        .map(|index| index.duration);
    super::clip_reply::EditReply::projected_score(inner, receipt.patch, duration)
}

pub(super) fn score_automation_close(
    inner: &crate::state::AppStateInner,
) -> super::clip_reply::EditReply {
    let base = DocumentBase::capture(inner);
    if let Some(index) = inner
        .score_automation_source
        .as_ref()
        .filter(|index| index.matches(&inner.dsl_source))
    {
        let patch = super::clip_reply::Patch::unchanged_score(
            base,
            &inner.project,
            index.audio_count,
            index.current_units,
        );
        return super::clip_reply::EditReply::projected_score(inner, patch, Some(index.duration));
    }
    super::clip_reply::EditReply::published(base, None, inner)
}

/// Which audio state the edit invalidates.
enum AudioSync {
    /// Structure changed: the render thread must rebuild its sources.
    Full,
    /// Mixer-only: patch the live graph, never rebuild instruments.
    Mixer,
    /// FX-chain-only: patch the affected chains, never the instruments.
    Chain,
    /// Attempt to retain the playing graph for a saved rack control.
    RackMacro(crate::render_thread::RackMacroEdit),
}

enum PresetValidation {
    Changed,
    #[cfg(test)]
    Historical,
}

struct ResyncOptions {
    audio: AudioSync,
    presets: PresetValidation,
    source: Option<String>,
}

impl From<AudioSync> for ResyncOptions {
    fn from(audio: AudioSync) -> Self {
        Self {
            audio,
            presets: PresetValidation::Changed,
            source: None,
        }
    }
}

/// A stored snapshot keeps its exact legacy parameters while new edits validate.
/// Tests use it to restore a saved document the way an older recall did.
#[cfg(test)]
pub(crate) fn resync_restored_with_undo(
    inner: &mut crate::state::AppStateInner,
    old_project: ast::Project,
    edit: crate::state::UndoEdit,
) -> Result<(), String> {
    resync(
        inner,
        old_project,
        edit,
        ResyncOptions {
            audio: AudioSync::Full,
            presets: PresetValidation::Historical,
            source: None,
        },
    )
}

/// Re-serialize DSL from AST after any mutation that changes audio content.
/// Pushes to undo stack by diffing against the pre-mutation snapshot.
/// `old_project` is the project state BEFORE the mutation was applied; `edit`
/// carries the caller's name, scopes and merge request.
pub(crate) fn resync_with_undo(
    inner: &mut crate::state::AppStateInner,
    old_project: ast::Project,
    edit: crate::state::UndoEdit,
) -> Result<(), String> {
    resync(inner, old_project, edit, AudioSync::Full.into())
}

pub(crate) fn resync_score_source_with_undo(
    inner: &mut crate::state::AppStateInner,
    old_project: ast::Project,
    source: Option<String>,
    edit: crate::state::UndoEdit,
) -> Result<(), String> {
    resync(
        inner,
        old_project,
        edit,
        ResyncOptions {
            source,
            ..AudioSync::Full.into()
        },
    )
}

pub(crate) fn resync_preset_parameter_with_undo(
    inner: &mut crate::state::AppStateInner,
    old_project: ast::Project,
    edit: crate::state::UndoEdit,
    preset: &str,
    parameter: &str,
) -> Result<(), String> {
    let audio = crate::render_thread::RackMacroEdit::from_saved(&inner.project, preset, parameter)
        .map_or(AudioSync::Full, AudioSync::RackMacro);
    resync(inner, old_project, edit, audio.into())
}

/// Publish a document edit only when the project it produces still validates.
///
/// `mutate` runs on a copy of the project. A refusal returns the validator's
/// own sentences and leaves the project, the revision, `dirty` and the undo
/// history exactly as they were; a success is one undo entry, like a direct
/// [`resync_with_undo`].
pub(crate) fn commit_validated_edit<F>(
    inner: &mut crate::state::AppStateInner,
    edit: crate::state::UndoEdit,
    mutate: F,
) -> Result<(), String>
where
    F: FnOnce(&mut ast::Project) -> Result<(), String>,
{
    let mut next = inner.project.clone();
    mutate(&mut next)?;
    oc_dsl::validate(&next).map_err(|errors| validation_text(&errors))?;
    let old = std::mem::replace(&mut inner.project, next);
    resync_with_undo(inner, old, edit)
}

/// The validator's own sentences, one per line.
pub(crate) fn validation_text(errors: &[oc_dsl::error::ValidationError]) -> String {
    errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Resync for effect-chain edits: only the affected chains are patched, so
/// instruments, sounding voices and the playhead stay as they were.
pub(crate) fn resync_chain_with_undo(
    inner: &mut crate::state::AppStateInner,
    old_project: ast::Project,
    edit: crate::state::UndoEdit,
) -> Result<(), String> {
    resync(inner, old_project, edit, AudioSync::Chain.into())
}

/// The refusal a document edit gets while a preview holds the document.
///
/// The sentence is [`crate::preview::READ_ONLY`], the same one the panel shows,
/// so a refused take and a refused command say the same thing.
pub(crate) fn preview_refusal(inner: &crate::state::AppStateInner) -> Option<String> {
    inner
        .preview
        .is_some()
        .then(|| crate::preview::READ_ONLY.to_string())
}

/// Resync for gain/pan/mute/solo edits: the instruments stay alive.
pub(crate) fn resync_mixer_with_undo(
    inner: &mut crate::state::AppStateInner,
    old_project: ast::Project,
    edit: crate::state::UndoEdit,
) -> Result<(), String> {
    resync(inner, old_project, edit, AudioSync::Mixer.into())
}

fn resync(
    inner: &mut crate::state::AppStateInner,
    old_project: ast::Project,
    edit: crate::state::UndoEdit,
    options: ResyncOptions,
) -> Result<(), String> {
    if let Err(error) = inner.require_score() {
        inner.project = old_project;
        return Err(error);
    }
    // An open edit preview holds two documents. A mutation would land on the
    // side on screen and make the comparison meaningless, so every document
    // edit is refused here, in the command layer, not only in the panel. The
    // caller already edited the AST, so put the previewed side back exactly as
    // the preview stored it: a refused command changes nothing.
    if let Some(session) = inner.preview.as_ref() {
        let project = session.project_for(session.side).clone();
        let dsl_source = session.dsl_for(session.side).to_string();
        inner.project = project;
        inner.dsl_source = dsl_source.into();
        return Err(crate::preview::READ_ONLY.to_string());
    }
    if let Err(error) = oc_dsl::version::check_edit(
        old_project.ocp_version.as_deref(),
        inner.project.ocp_version.as_deref(),
    ) {
        inner.project = old_project;
        return Err(error.to_string());
    }
    if matches!(options.presets, PresetValidation::Changed)
        && let Err(error) =
            crate::device_catalog::validate_synth_changes(&old_project, &inner.project)
    {
        inner.project = old_project;
        return Err(error);
    }
    inner.retire_touches_for_topology_change(&old_project);
    inner.audio.resource_root = inner
        .file_path
        .as_deref()
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf);
    oc_dsl::instruments::apply_defaults(&mut inner.project);
    inner
        .audio
        .invalidate_inherited_live_synth(&old_project, &inner.project);
    let source = options
        .source
        .unwrap_or_else(|| oc_dsl::serialize(&inner.project));
    let patch = replace_score_edit_source(inner, &old_project, source);
    inner.dirty = true;
    match options.audio {
        // Eagerly pre-load the updated project into the render thread so playback
        // starts instantly when the user next presses play.
        AudioSync::Full => {
            inner.audio.mark_dirty();
            inner.audio.preload_project(&inner.project);
        }
        AudioSync::Mixer => inner.audio.apply_mixer_change(&inner.project),
        AudioSync::Chain => inner.audio.apply_chain_change(&inner.project),
        AudioSync::RackMacro(change) => {
            inner.audio.mark_dirty();
            inner
                .audio
                .preload_project_with_macro(&inner.project, Some(change));
        }
    }
    // Split borrow: undo gets &mut, project gets & — no clone needed for `new`.
    // `old_project` is moved into push (avoids a clone for the merge base).
    let project_ref = &inner.project;
    let undo = &mut inner.undo;
    if let Err(reason) = undo.push(old_project, project_ref, edit) {
        // The edit is applied; only its history level is missing.
        log::error!("edit applied but not recorded in the undo history: {reason}");
    }
    inner.bump_revision();
    finish_score_edit_reply(inner, patch);
    Ok(())
}

// ============================================================================
// Parsing helpers (string → AST enums)
// ============================================================================

pub(crate) fn parse_note_name(s: &str) -> Result<NoteName, String> {
    match s {
        "C" => Ok(NoteName::C),
        "D" => Ok(NoteName::D),
        "E" => Ok(NoteName::E),
        "F" => Ok(NoteName::F),
        "G" => Ok(NoteName::G),
        "A" => Ok(NoteName::A),
        "B" => Ok(NoteName::B),
        _ => Err(format!("Invalid note name: {}", s)),
    }
}

pub(crate) fn parse_accidental(s: &str) -> Result<Accidental, String> {
    match s {
        "" | "Natural" => Ok(Accidental::Natural),
        "#" | "Sharp" => Ok(Accidental::Sharp),
        "##" | "DoubleSharp" => Ok(Accidental::DoubleSharp),
        "b" | "Flat" => Ok(Accidental::Flat),
        "bb" | "DoubleFlat" => Ok(Accidental::DoubleFlat),
        _ => Err(format!("Invalid accidental: {}", s)),
    }
}

pub(crate) fn parse_base_duration(s: &str) -> Result<BaseDuration, String> {
    match s {
        "w" | "Whole" => Ok(BaseDuration::Whole),
        "h" | "Half" => Ok(BaseDuration::Half),
        "q" | "Quarter" => Ok(BaseDuration::Quarter),
        "8th" | "Eighth" => Ok(BaseDuration::Eighth),
        "16th" | "Sixteenth" => Ok(BaseDuration::Sixteenth),
        "32nd" | "ThirtySecond" => Ok(BaseDuration::ThirtySecond),
        "64th" | "SixtyFourth" => Ok(BaseDuration::SixtyFourth),
        _ => Err(format!("Invalid duration: {}", s)),
    }
}

pub(crate) enum Target {
    Track(usize),
    Bus(String),
    Master,
}

impl Target {
    /// The clip-pool owner that names the same section.
    pub(crate) fn automation_owner(&self) -> ast::AutomationOwner {
        match self {
            Target::Track(index) => ast::AutomationOwner::Track(*index),
            Target::Bus(name) => ast::AutomationOwner::Bus(name.clone()),
            Target::Master => ast::AutomationOwner::Master,
        }
    }
}

pub(crate) fn parse_target(s: &str) -> Result<Target, String> {
    if s == "master" {
        return Ok(Target::Master);
    }
    if let Some(idx_str) = s.strip_prefix("track:") {
        let idx: usize = idx_str
            .parse()
            .map_err(|_| format!("Invalid track index: {}", idx_str))?;
        return Ok(Target::Track(idx));
    }
    if let Some(name) = s.strip_prefix("bus:") {
        return Ok(Target::Bus(name.to_string()));
    }
    Err(format!(
        "Invalid target: {}. Use 'track:N', 'bus:name', or 'master'",
        s
    ))
}

pub(crate) fn parse_param_value(param_value: &str) -> Result<ast::ParamValue, String> {
    let trimmed = param_value.trim();
    if trimmed.starts_with('"')
        && let Ok(text) = serde_json::from_str::<String>(trimmed)
    {
        return Ok(ast::ParamValue::String(text));
    }
    let lower = trimmed.to_lowercase();

    if let Some(stripped) = trimmed.strip_suffix("dB")
        && let Ok(n) = stripped.trim().parse::<f64>()
    {
        return Ok(ast::ParamValue::Db(n));
    }
    if let Some(stripped) = trimmed.strip_suffix('%')
        && let Ok(n) = stripped.trim().parse::<f64>()
    {
        return Ok(ast::ParamValue::Percentage(n));
    }
    if let Some(stripped) = lower.strip_suffix("khz")
        && let Ok(n) = stripped.trim().parse::<f64>()
    {
        return Ok(ast::ParamValue::Frequency(n * 1000.0));
    }
    if let Some(stripped) = lower.strip_suffix("hz")
        && let Ok(n) = stripped.trim().parse::<f64>()
    {
        return Ok(ast::ParamValue::Frequency(n));
    }
    if let Some(stripped) = lower.strip_suffix("ms")
        && let Ok(n) = stripped.trim().parse::<f64>()
    {
        return Ok(ast::ParamValue::Time(n / 1000.0));
    }
    if let Some(stripped) = lower.strip_suffix('s')
        && let Ok(n) = stripped.trim().parse::<f64>()
    {
        return Ok(ast::ParamValue::Time(n));
    }
    if let Some(stripped) = lower.strip_suffix("ct")
        && let Ok(n) = stripped.trim().parse::<f64>()
    {
        return Ok(ast::ParamValue::Cents(n));
    }
    if let Ok(n) = trimmed.parse::<f64>() {
        return Ok(ast::ParamValue::Number(n));
    }
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        let body = &trimmed[1..trimmed.len() - 1];
        if body.trim().is_empty() {
            return Ok(ast::ParamValue::Array(Vec::new()));
        }
        let values = body
            .split(',')
            .map(|value| value.trim().parse::<f64>())
            .collect::<Result<Vec<_>, _>>();
        if let Ok(values) = values {
            return Ok(ast::ParamValue::Array(values));
        }
    }
    if lower == "true" {
        return Ok(ast::ParamValue::Bool(true));
    }
    if lower == "false" {
        return Ok(ast::ParamValue::Bool(false));
    }
    Ok(ast::ParamValue::String(param_value.to_string()))
}

/// Find the state path that an incoming whole-patch replacement will write.
pub(super) fn replacement_state_path(params: &[(String, Option<String>)]) -> Option<&str> {
    params
        .iter()
        .rev()
        .find(|(key, _)| key.trim() == "open_synth_state_file")
        .and_then(|(_, raw)| raw.as_deref())
        .filter(|raw| !raw.trim().is_empty())
}

/// Use the same checked native document loader as playback before publishing a patch.
pub(super) fn check_replacement_state(raw: &str, root: Option<&Path>) -> Result<(), String> {
    let value = parse_param_value(raw)?;
    oc_synth::synth::load_project_patch(&[("open_synth_state_file".into(), value)], root)
        .map(|_| ())
}

pub(crate) fn parse_effect_type(s: &str) -> Result<ast::EffectType, String> {
    ast::EffectType::from_name(s).ok_or_else(|| format!("Unknown effect type: {s}"))
}

pub(crate) fn parse_dynamics(s: &str) -> Result<Dynamics, String> {
    match s {
        "ppp" | "PPP" => Ok(Dynamics::PPP),
        "pp" | "PP" => Ok(Dynamics::PP),
        "p" | "P" => Ok(Dynamics::P),
        "mp" | "MP" => Ok(Dynamics::MP),
        "mf" | "MF" => Ok(Dynamics::MF),
        "f" | "F" => Ok(Dynamics::F),
        "ff" | "FF" => Ok(Dynamics::FF),
        "fff" | "FFF" => Ok(Dynamics::FFF),
        _ => Err(format!("Invalid dynamics: {}", s)),
    }
}
