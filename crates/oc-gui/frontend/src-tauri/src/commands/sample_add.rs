//! Capture placement once, prepare the source without the document lock, and
//! accept the project-owned media only when the placement can commit.
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use oc_dsl::{
    ast::{Project, TimeRange},
    authored::{self, ClipId, PlacementId, TrackId},
    position::Position,
    timing::ProjectClock,
    units::Rational,
};
use oc_sample::store::SampleReceipt;
use serde_json::{Value, json};

use super::clip_reply::EditReply;
use super::sample_market::{
    SampleCommandError, grid_end, plain_audio_clip, run_sample, sample_track, unique_clip_name,
    unique_name,
};
use super::shared::{DocumentBase, ProjectMedia, project_root, resync_with_undo, snapshot};
use super::{clip_create, clip_scoped::Ids};
use crate::samples::credit;
use crate::samples::local::{self, LocalSampleError, LocalSampleRefusal, ProjectCopy};
use crate::state::{
    AppState, AppStateInner, UndoEdit, UndoScope,
    clip_document::{
        Candidate, Issue,
        splice::{append_definitions, append_placement},
    },
};
use tauri::Manager;

/// The shortest placement spans a sixteenth, even for a very short one-shot.
const MIN_CLIP_QUARTERS: f64 = 0.25;

impl From<Issue> for SampleCommandError {
    fn from(error: Issue) -> Self {
        Self {
            code: Some(error.code),
            message: error.message,
        }
    }
}

fn stale() -> SampleCommandError {
    SampleCommandError {
        code: Some("sample_add_stale"),
        message: "The project changed while preparing the sample. Try adding it again.".into(),
    }
}

enum Target {
    Score {
        project: Project,
        track: Option<String>,
    },
    Authored {
        project: authored::Project,
        source: oc_dsl::authored::Shared<String>,
        track: Option<TrackId>,
    },
}

struct Ticket {
    base: DocumentBase,
    root: PathBuf,
    media: ProjectMedia,
    target: Option<Target>,
    clock: ProjectClock,
    frame: u64,
    rate: u32,
    start: Option<Rational>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementTarget {
    track_id: Option<TrackId>,
    start: String,
}

impl Ticket {
    fn capture(
        inner: &AppStateInner,
        track: Option<&str>,
        expected: Option<DocumentBase>,
        placement: Option<&PlacementTarget>,
    ) -> Result<Self, SampleCommandError> {
        let base = DocumentBase::capture(inner);
        if expected.is_some_and(|expected| !expected.matches(inner))
            || (placement.is_some() && expected.is_none())
        {
            return Err(stale());
        }
        base.check(inner)?;
        let media = ProjectMedia::capture(inner);
        let root = project_root(inner).ok_or_else(|| {
            LocalSampleError::refused(
                LocalSampleRefusal::ProjectUnsaved,
                "Save the project first: a sample needs a media folder.",
            )
        })?;
        let (target, clock, start) = if let Some(document) = &inner.authored {
            let project = &document.project;
            let (track, start) = if let Some(placement) = placement {
                if placement
                    .track_id
                    .is_some_and(|id| !project.tracks.iter().any(|row| row.id == id))
                {
                    return Err(stale());
                }
                (
                    placement.track_id,
                    Some(clip_create::musical_start(project, &placement.start)?),
                )
            } else {
                let track = track.and_then(|name| {
                    project
                        .tracks
                        .iter()
                        .find(|row| row.name == name)
                        .map(|row| row.id)
                });
                (track, None)
            };
            (
                Target::Authored {
                    project: project.clone(),
                    source: inner.dsl_source.clone(),
                    track,
                },
                ProjectClock::new(&project.properties())?,
                start,
            )
        } else {
            if placement.is_some() {
                return Err(stale());
            }
            let track = track
                .filter(|name| inner.project.tracks.iter().any(|row| row.name == *name))
                .map(str::to_owned);
            (
                Target::Score {
                    project: inner.project.clone(),
                    track,
                },
                ProjectClock::new(&inner.project.properties)?,
                None,
            )
        };
        Ok(Self {
            base,
            root,
            media,
            target: Some(target),
            clock,
            frame: inner.audio.timeline_cursor_frame(),
            rate: inner.audio.sample_rate,
            start,
        })
    }

    fn check(&self, inner: &AppStateInner) -> Result<(), SampleCommandError> {
        if !self.base.matches(inner) || inner.file_path != self.media.path {
            return Err(stale());
        }
        self.base.check(inner)?;
        Ok(())
    }

    fn directory(&self) -> Result<PathBuf, LocalSampleError> {
        let unavailable = |message| {
            LocalSampleError::refused(LocalSampleRefusal::DestinationUnavailable, message)
        };
        self.media
            .canonical_destination_root()
            .map_err(unavailable)?
            .ok_or_else(|| unavailable(ProjectMedia::UNAVAILABLE_DESTINATION.into()))
    }

    fn check_directory(&self, directory: &Path) -> Result<(), LocalSampleError> {
        if self.directory()? != directory {
            return Err(LocalSampleError::refused(
                LocalSampleRefusal::DestinationUnavailable,
                ProjectMedia::UNAVAILABLE_DESTINATION,
            ));
        }
        Ok(())
    }

    fn range(&self, seconds: f64) -> Result<TimeRange, String> {
        if !seconds.is_finite() || seconds <= 0.0 {
            return Err("The sample has no playable duration.".into());
        }
        if let Some(start) = self.start {
            let q = start.to_f64();
            let origin = self.clock.seconds_at_quarter(q)?;
            let end = self
                .clock
                .quarter_at_seconds(origin + seconds)?
                .max(q + MIN_CLIP_QUARTERS);
            let meter = self
                .clock
                .meter_at_bar(self.clock.bar_beat_floor_at_quarter(q)?.bar)?;
            return Ok(TimeRange {
                start: Position::from_quarters(start),
                end: grid_end(&self.clock, end, meter.denominator.into())?,
            });
        }
        let position = self.clock.position_at_sample(self.frame, self.rate)?;
        let start = self.clock.bar_beat_floor_at_quarter(position.quarter)?;
        // Walk the tempo map instead of converting duration at one tempo.
        let end_frame = self
            .frame
            .saturating_add((seconds * f64::from(self.rate)) as u64);
        let destination = self.clock.position_at_sample(end_frame, self.rate)?;
        let end = grid_end(
            &self.clock,
            destination
                .quarter
                .max(position.quarter + MIN_CLIP_QUARTERS),
            position.signature.denominator.into(),
        )?;
        Ok(TimeRange { start, end })
    }

    fn authored_position(&self, position: Position) -> Result<Position, String> {
        if !position.is_legacy() || position.subdivision == 0 {
            return Ok(position);
        }
        // Authored positions represent their notated subdivision as an exact residual.
        let meter = self.clock.meter_at_bar(position.bar)?;
        let residual = Rational::new(
            i128::from(position.subdivision),
            i128::from(meter.denominator),
        )
        .map_err(|error| error.to_string())?;
        Ok(Position::anchored_quarters(
            position.bar,
            position.beat,
            residual,
        ))
    }

    fn candidate(
        &mut self,
        path: &Path,
        name: &str,
        seconds: f64,
    ) -> Result<(Placement, String, Option<PlacementId>), SampleCommandError> {
        let range = self.range(seconds)?;
        let file = path
            .strip_prefix(&self.root)
            .map_err(|_| stale())?
            .to_string_lossy()
            .replace('\\', "/");
        match self.target.take().ok_or_else(stale)? {
            Target::Score { mut project, track } => {
                let track = track.unwrap_or_else(|| {
                    let name = unique_name("Samples", |name| {
                        project.tracks.iter().any(|row| row.name == name)
                    });
                    project.tracks.push(sample_track(&name));
                    name
                });
                project.add_audio_clip(plain_audio_clip(
                    unique_clip_name(&project, name),
                    track.clone(),
                    file,
                    range,
                ))?;
                oc_dsl::validate(&project)
                    .map_err(|errors| format!("Invalid sample clip: {errors:?}"))?;
                Ok((Placement::Score(Box::new(project)), track, None))
            }
            Target::Authored {
                mut project,
                source,
                track,
            } => {
                let mut ids = Ids::for_project(&project, ClipId(0), None)?;
                let row = clip_create::row(&mut project, &mut ids, track, "Samples")?;
                let name = unique_name(sample_name(name), |name| {
                    project.definitions().any(|clip| clip.name == name)
                });
                let clip = authored::ClipDefinition {
                    id: ClipId(ids.next()?),
                    name,
                    color: None,
                    authored_length: None,
                    content: sample_content(file, Default::default()),
                };
                let placement = PlacementId(ids.next()?);
                let reference = authored::ClipReference {
                    id: Some(clip.id),
                    name: clip.name.clone(),
                };
                let clips = project.clips.len();
                let presets = project.presets.len();
                project.clips.push(clip.into());
                let track = project.tracks[row].make_mut();
                track.placements.push(clip_create::placement(
                    placement,
                    authored::PlacedContent::Shared(reference),
                    authored::ProjectRange {
                        start: self.authored_position(range.start)?,
                        end: self.authored_position(range.end)?,
                    },
                ));
                let track = track.name.clone();
                project.revision = project.revision.checked_add(1).ok_or_else(stale)?;
                let next = Candidate::from_edit(project, |canonical| {
                    let placed = append_placement(&source, canonical, row)?;
                    append_definitions(placed, canonical, presets, clips, false)
                })?;
                Ok((Placement::Authored(Box::new(next)), track, Some(placement)))
            }
        }
    }
}

pub(super) fn sample_name(name: &str) -> &str {
    let name = name.trim();
    if name.is_empty() { "sample" } else { name }
}

enum Placement {
    Score(Box<Project>),
    Authored(Box<Candidate>),
}

impl Placement {
    fn publish(
        self,
        base: DocumentBase,
        inner: &mut AppStateInner,
    ) -> Result<EditReply, SampleCommandError> {
        match self {
            Self::Authored(next) => Ok(base.publish(inner, Some(*next), "add sample")?),
            Self::Score(next) => {
                let old = std::mem::replace(&mut inner.project, *next);
                resync_with_undo(inner, old, UndoEdit::new("add sample", UndoScope::Project))?;
                Ok(snapshot(inner).into())
            }
        }
    }
}

pub(super) enum Input {
    Local(PathBuf),
    Market {
        _store: tempfile::TempDir,
        receipt: Box<SampleReceipt>,
    },
}

impl Input {
    fn copy(&self, ticket: &Ticket, root: &Path) -> Result<ProjectCopy, SampleCommandError> {
        let check = || ticket.check_directory(root);
        match self {
            Self::Local(path) => Ok(local::copy_with_credit_checked(path, root, None, check)?),
            Self::Market { receipt, .. } => {
                let credit_bytes = credit::encode(receipt)?;
                let copy = local::copy_with_credit_checked(
                    Path::new(&receipt.path),
                    root,
                    Some(&credit_bytes),
                    check,
                )?;
                let fingerprint = copy.fingerprint();
                if fingerprint.length != receipt.bytes
                    || !credit::matches_audio(&credit_bytes, fingerprint)
                {
                    return Err("The downloaded sample changed before it could be placed."
                        .to_owned()
                        .into());
                }
                Ok(copy)
            }
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Local(path) => path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default(),
            Self::Market { receipt, .. } => receipt.name.clone(),
        }
    }
}

struct Prepared {
    ticket: Ticket,
    input: Input,
    directory: PathBuf,
    copy: ProjectCopy,
    candidate: Placement,
    track: String,
    /// Track names need not be unique, so the reply names the placement.
    placement: Option<PlacementId>,
    file: String,
}

struct Pending {
    id: u64,
    stage: Prepared,
    /// Dropping the sender retires the watchdog immediately on completion.
    _watch: tokio::sync::oneshot::Sender<()>,
}

#[derive(Default)]
struct Handoff(Mutex<Option<Pending>>);

impl Handoff {
    fn take(&self, ticket: u64) -> Option<Prepared> {
        let mut pending = self.0.lock().unwrap_or_else(|error| error.into_inner());
        pending
            .take_if(|item| item.id == ticket)
            .map(|item| item.stage)
    }

    fn offer(self: &Arc<Self>, id: u64, stage: Prepared) {
        let (watch, finished) = tokio::sync::oneshot::channel();
        *self.0.lock().unwrap_or_else(|error| error.into_inner()) = Some(Pending {
            id,
            stage,
            _watch: watch,
        });
        // Only the round trip to the panel is timed. A lost webview must
        // not reserve a project directory indefinitely. Drop the reversible
        // copy off the async worker because rollback can read the file.
        let slot = Arc::downgrade(self);
        tauri::async_runtime::spawn(async move {
            if tokio::time::timeout(std::time::Duration::from_secs(30), finished)
                .await
                .is_err()
                && let Some(slot) = slot.upgrade()
            {
                tauri::async_runtime::spawn_blocking(move || drop(slot.take(id)));
            }
        });
    }
}

/// One reversible placement may await the panel's final draft check.
#[derive(Default)]
pub(crate) struct SampleAddSlot {
    serial: AtomicU64,
    preparing: Mutex<()>,
    pending: Arc<Handoff>,
}

pub(super) fn prepare(
    state: &AppState,
    track: Option<&str>,
    base: Option<DocumentBase>,
    resolve: impl FnOnce() -> Result<Input, SampleCommandError>,
) -> Result<Value, SampleCommandError> {
    prepare_targeted(state, track, base, None, resolve)
}

pub(super) fn prepare_targeted(
    state: &AppState,
    track: Option<&str>,
    base: Option<DocumentBase>,
    placement: Option<&PlacementTarget>,
    resolve: impl FnOnce() -> Result<Input, SampleCommandError>,
) -> Result<Value, SampleCommandError> {
    let slot = &state.sample_add;
    let _preparing = slot.preparing.try_lock().map_err(|_| SampleCommandError {
        code: Some("sample_add_busy"),
        message: "Wait for the current sample to finish preparing.".into(),
    })?;
    let mut ticket = Ticket::capture(&state.lock_inner(), track, base, placement)?;
    let previous = slot
        .pending
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    drop(previous);
    let directory = ticket.directory()?;
    let input = resolve()?;
    ticket.check(&state.lock_inner())?;
    ticket.check_directory(&directory)?;
    let copy = input.copy(&ticket, &directory)?;
    ticket.check_directory(&directory)?;
    let seconds = copy.duration()?;
    let logical_path = ticket
        .root
        .join(copy.path.strip_prefix(&directory).map_err(|_| stale())?);
    let (candidate, track, placement) = ticket.candidate(&logical_path, &input.name(), seconds)?;
    let file = logical_path.to_string_lossy().into_owned();
    ticket.check(&state.lock_inner())?;
    let id = slot.serial.fetch_add(1, Ordering::Relaxed) + 1;
    slot.pending.offer(
        id,
        Prepared {
            ticket,
            input,
            directory,
            copy,
            candidate,
            track,
            placement,
            file,
        },
    );
    Ok(json!({ "ticket": id.to_string() }))
}

fn publish(
    state: &AppState,
    Prepared {
        ticket,
        input,
        directory,
        copy,
        candidate,
        track,
        placement,
        file,
    }: Prepared,
) -> Result<Value, SampleCommandError> {
    ticket.check(&state.lock_inner())?;
    ticket.check_directory(&directory)?;
    copy.accept()?;
    let snapshot = {
        let mut inner = state.lock_inner();
        ticket.check(&inner)?;
        copy.check_before_publish()?;
        let changed = candidate.publish(ticket.base, &mut inner)?;
        copy.keep();
        changed
    };
    Ok(match input {
        Input::Local(_) => {
            json!({ "status": "ok", "track": track, "placement_id": placement, "file": file,
                "snapshot": snapshot })
        }
        Input::Market { mut receipt, .. } => {
            let provider_name =
                oc_sample::registry::spec(&receipt.provider).map_or("", |spec| spec.label);
            receipt.file = Path::new(&file)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            receipt.path = file;
            json!({ "status": "ok", "provider": receipt.provider, "provider_name": provider_name,
                "receipt": receipt, "track": track, "placement_id": placement, "snapshot": snapshot })
        }
    })
}

fn finish(
    state: &AppState,
    ticket: &str,
    publish_sample: bool,
) -> Result<Value, SampleCommandError> {
    let prepared = ticket
        .parse()
        .ok()
        .and_then(|id| state.sample_add.pending.take(id));
    if !publish_sample {
        return Ok(json!({ "status": "cancelled" }));
    }
    publish(state, prepared.ok_or_else(stale)?)
}

#[tauri::command]
pub(crate) async fn sample_add_finish(
    app: tauri::AppHandle,
    ticket: String,
    publish_sample: bool,
) -> Result<Value, SampleCommandError> {
    run_sample(move || finish(&app.state::<AppState>(), &ticket, publish_sample)).await
}

#[cfg(test)]
pub(super) fn place_existing(
    inner: &mut AppStateInner,
    path: &Path,
    name: &str,
    seconds: f64,
    requested: Option<&str>,
) -> Result<(super::shared::ProjectSnapshot, String), String> {
    let mut ticket =
        Ticket::capture(inner, requested, None, None).map_err(|error| error.message)?;
    let (candidate, track, _) = ticket
        .candidate(path, name, seconds)
        .map_err(|error| error.message)?;
    candidate
        .publish(ticket.base, inner)
        .map_err(|error| error.message)?;
    Ok((snapshot(inner), track))
}

#[cfg(test)]
mod tests;

pub(super) fn sample_content(file: String, mix: authored::OutputMix) -> authored::ClipContent {
    authored::ClipContent::Sample(Box::new(authored::SampleClip {
        stereo_balance: false,
        sample: file,
        source_range: None,
        mix,
        gain: None,
        gain_envelope: vec![],
        speed: None,
        stretch: None,
        reverse: None,
        invert: None,
        warp: vec![],
        pitch: None,
        keep_pitch: None,
        tempo_follow: None,
        source_tempo: None,
        formant: None,
        preserve_formants: None,
        bypass_processing: None,
        tune: None,
        harmonies: vec![],
    }))
}
