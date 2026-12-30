//! Toolbar changes to the starting clock of a clip document. The text owns all
//! positions, so their written bars and time expressions survive a meter edit.
use super::{
    clip_reply::EditReply,
    shared::{DocumentBase, run_blocking},
};
use crate::state::clip_document::{selector::marker_index, splice};
use crate::state::{AppState, AppStateInner, UndoEdit, UndoScope, clip_document::Candidate};
use oc_dsl::authored::{self, ClockEdit, FormOwner, Project};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipClockRequest {
    document_start: u64,
    revision: u64,
    content_epoch: u64,
    save_epoch: u64,
    edit: ClockEdit,
}

#[derive(Debug, Serialize)]
#[serde(tag = "code", content = "message", rename_all = "snake_case")]
pub enum ClipClockError {
    Stale,
    Mapped,
    Invalid(String),
}

pub(crate) fn base_status(
    previous: &Project,
    edit: ClockEdit,
) -> Result<(bool, bool), ClipClockError> {
    let properties = previous.properties();
    // A map point at the origin takes precedence. Changing the hidden
    // base value would appear to succeed without changing the clock.
    Ok(match edit {
        ClockEdit::Tempo { tempo } => {
            let clock =
                oc_dsl::timing::ProjectClock::new(&properties).map_err(ClipClockError::Invalid)?;
            let mapped = properties.tempo_map.first().is_some_and(|point| {
                point.offset_quarters == 0.0 && clock.quarter_notes_at(&point.position) == Ok(0.0)
            });
            (mapped, tempo == properties.tempo)
        }
        ClockEdit::Meter {
            numerator,
            denominator,
        } => (
            properties
                .time_sig_map
                .first()
                .is_some_and(|point| point.position.bar == 1),
            properties.time_signature.numerator == numerator
                && properties.time_signature.denominator == denominator,
        ),
    })
}

impl ClipClockRequest {
    fn check(&self, inner: &AppStateInner) -> Result<(), ClipClockError> {
        if inner.authored.is_none()
            || inner.document_start != self.document_start
            || inner.revision != self.revision
            || inner.content_epoch != self.content_epoch
            || inner.save_epoch != self.save_epoch
        {
            return Err(ClipClockError::Stale);
        }
        inner.refuse_in_preview().map_err(ClipClockError::Invalid)?;
        inner
            .refuse_in_transaction()
            .map_err(ClipClockError::Invalid)
    }

    fn stage(
        &self,
        previous: &Project,
        source: oc_dsl::authored::Shared<String>,
    ) -> Result<Candidate, ClipClockError> {
        let (mapped, unchanged) = base_status(previous, self.edit)?;
        if mapped {
            return Err(ClipClockError::Mapped);
        }
        let mut project = previous.clone();
        let source = source.into_inner();
        let next = if unchanged {
            source
        } else {
            self.edit.apply(&mut project.clock);
            self.edit
                .splice(source)
                .map_err(|error| ClipClockError::Invalid(error.to_string()))?
        };
        Candidate::from_edit(project, |_| Ok(next))
            .map_err(|error| ClipClockError::Invalid(error.message))
    }

    fn publish(
        &self,
        inner: &mut AppStateInner,
        next: Candidate,
    ) -> Result<EditReply, ClipClockError> {
        self.check(inner)?;
        let label = match self.edit {
            ClockEdit::Tempo { .. } => "tempo",
            ClockEdit::Meter { .. } => "time signature",
        };
        let base = DocumentBase::capture(inner);
        let previous = inner
            .commit_playable_clip(
                next,
                UndoEdit::new(label, UndoScope::Transport),
                self.revision,
                None,
                PartialEq::eq,
            )
            .map_err(|issue| ClipClockError::Invalid(issue.message))?;
        Ok(EditReply::published(base, previous.as_ref(), inner))
    }
}

#[tauri::command]
pub async fn clip_clock(
    request: ClipClockRequest,
    state: tauri::State<'_, AppState>,
) -> Result<EditReply, ClipClockError> {
    let (previous, source) = {
        let inner = state.lock_inner();
        request.check(&inner)?;
        let document = inner.authored.as_ref().ok_or(ClipClockError::Stale)?;
        (document.project.clone(), inner.dsl_source.clone())
    };
    let next = run_blocking(move || Ok(request.stage(&previous, source)))
        .await
        .map_err(ClipClockError::Invalid)??;
    request.publish(&mut state.lock_inner(), next)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipClockMapRequest {
    base: super::clip_scoped::Base,
    change: ClockMapChange,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ClockMapChange {
    TempoMap {
        points: Vec<oc_dsl::ast::TempoPoint>,
    },
    TimeSigMap {
        points: Vec<oc_dsl::ast::TimeSigPoint>,
    },
}

#[tauri::command]
pub async fn clip_set_clock_map(
    request: ClipClockMapRequest,
    state: tauri::State<'_, AppState>,
) -> Result<EditReply, crate::state::clip_document::Issue> {
    clip_set_clock_map_inner(&state, request).await
}

async fn clip_set_clock_map_inner(
    state: &AppState,
    request: ClipClockMapRequest,
) -> Result<EditReply, crate::state::clip_document::Issue> {
    use crate::state::clip_document::Issue;
    let label = match &request.change {
        ClockMapChange::TempoMap { .. } => "Edit tempo map",
        ClockMapChange::TimeSigMap { .. } => "Edit time signature map",
    };
    super::clip_scoped::edit_staged(
        state,
        request.base,
        label,
        move |mut project, session, source, _| {
            let proof = session.map(|s| &**s);
            match request.change {
                ClockMapChange::TempoMap { mut points } => {
                    let clock = oc_dsl::timing::ProjectClock::new(&project.properties())
                        .map_err(|message| Issue::refusal("clip.position", message))?;
                    for p in &mut points {
                        if !p.bpm.is_finite() || !(20.0..=999.0).contains(&p.bpm) {
                            return Err(Issue::refusal(
                                "clip.tempo_range",
                                "Tempo map BPM must be between 20 and 999.",
                            ));
                        }
                        if p.position.exact().is_none() && p.position.subdivision != 0 {
                            clock
                                .quarter_notes_at(&p.position)
                                .map_err(|message| Issue::refusal("clip.position", message))?;
                            let meter = clock
                                .meter_at_bar(p.position.bar)
                                .map_err(|message| Issue::refusal("clip.position", message))?;
                            let residual = oc_dsl::units::Rational::new(
                                i128::from(p.position.subdivision),
                                i128::from(meter.denominator),
                            )
                            .map_err(|error| Issue::refusal("clip.position", error.to_string()))?;
                            p.position = oc_dsl::position::Position::anchored_quarters(
                                p.position.bar,
                                p.position.beat,
                                residual,
                            );
                        }
                    }
                    if project.clock.tempo_map == points {
                        return Ok(None);
                    }
                    project.clock.tempo_map = points;
                }
                ClockMapChange::TimeSigMap { points } => {
                    for p in &points {
                        if p.numerator == 0
                            || p.numerator > 32
                            || !p.denominator.is_power_of_two()
                            || p.denominator > 64
                        {
                            return Err(Issue::refusal(
                                "clip.meter_range",
                                "Invalid time signature in map.",
                            ));
                        }
                    }
                    if project.clock.time_sig_map == points {
                        return Ok(None);
                    }
                    project.clock.time_sig_map = points;
                }
            }
            let header = session
                .and_then(|s| s.readback(source))
                .and_then(|r| r.form_range(FormOwner::Header));
            let previous = header.clone().map_or(source, |range| &source[range]);
            let updated = authored::splice_project_clock(previous, project.clock.clone())
                .map_err(Issue::from)?;
            let text = if let Some(range) = header {
                let replacement = updated
                    .trim_end()
                    .replace("\r\n", "\n")
                    .replace('\n', splice::newline(source));
                splice::render_splices(source, vec![(range, replacement)])?
            } else {
                updated
            };
            Candidate::from_splice_reusing(project, proof, text).map(Some)
        },
        |_| Ok(()),
    )
    .await
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipMarkerRequest {
    base: super::clip_scoped::Base,
    action: MarkerAction,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum MarkerAction {
    Add {
        name: String,
        position: oc_dsl::ast::BarBeat,
    },
    Move {
        name: String,
        position: oc_dsl::ast::BarBeat,
    },
    Rename {
        name: String,
        new_name: String,
    },
    Remove {
        name: String,
    },
}

fn bar_beat_to_position(
    bb: &oc_dsl::ast::BarBeat,
    project: &Project,
) -> Result<oc_dsl::position::Position, crate::state::clip_document::Issue> {
    // Legacy subdivisions must use the meter-aware writer. Decimal beat
    // spellings are invalid, and a snapped triplet can carry its own DSL text.
    let properties = project.properties();
    let text = bb.canonical_project_text(Some(&properties));
    oc_dsl::position::parse_position(
        &text,
        oc_dsl::position::PositionContext::Project,
        Some(&properties),
    )
    .map_err(|e| crate::state::clip_document::Issue::refusal("clip.position", e.to_string()))
}

#[tauri::command]
pub async fn clip_edit_markers(
    request: ClipMarkerRequest,
    state: tauri::State<'_, AppState>,
) -> Result<EditReply, crate::state::clip_document::Issue> {
    clip_edit_markers_inner(&state, request).await
}

async fn clip_edit_markers_inner(
    state: &AppState,
    request: ClipMarkerRequest,
) -> Result<EditReply, crate::state::clip_document::Issue> {
    use crate::state::clip_document::Issue;
    let label = match &request.action {
        MarkerAction::Add { .. } => "Add marker",
        MarkerAction::Move { .. } => "Move marker",
        MarkerAction::Rename { .. } => "Rename marker",
        MarkerAction::Remove { .. } => "Remove marker",
    };
    super::clip_scoped::edit_staged(
        state,
        request.base,
        label,
        move |mut project, session, source, _| {
            let proof = session.map(|s| &**s);
            let index = match &request.action {
                MarkerAction::Add { .. } => project.markers.len(),
                MarkerAction::Move { name, .. }
                | MarkerAction::Rename { name, .. }
                | MarkerAction::Remove { name } => marker_index(&project, session, name)?,
            };
            let target = if index < project.markers.len() {
                Some(
                    session
                        .and_then(|s| s.readback(source))
                        .and_then(|r| r.form_range(FormOwner::Marker(index)))
                        .ok_or_else(super::clip_scoped::target)?,
                )
            } else {
                None
            };
            let remove = matches!(request.action, MarkerAction::Remove { .. });
            match request.action {
                MarkerAction::Add { name, position } => {
                    let trimmed = name.trim();
                    if trimmed.is_empty() {
                        return Err(Issue::refusal(
                            "clip.marker_name",
                            "Marker name cannot be empty.",
                        ));
                    }
                    if project.markers.iter().any(|m| m.name == trimmed) {
                        return Err(Issue::refusal(
                            "clip.marker_exists",
                            format!("A marker named '{trimmed}' already exists."),
                        ));
                    }
                    let pos = bar_beat_to_position(&position, &project)?;
                    project.markers.push(oc_dsl::authored::Marker {
                        name: trimmed.to_owned(),
                        position: pos,
                    });
                }
                MarkerAction::Move { position, .. } => {
                    let pos = bar_beat_to_position(&position, &project)?;
                    let marker = &mut project.markers[index];
                    if marker.position == pos {
                        return Ok(None);
                    }
                    marker.position = pos;
                }
                MarkerAction::Rename { name, new_name } => {
                    let trimmed = new_name.trim();
                    if trimmed.is_empty() {
                        return Err(Issue::refusal(
                            "clip.marker_name",
                            "Marker name cannot be empty.",
                        ));
                    }
                    if name == trimmed {
                        return Ok(None);
                    }
                    if project.markers.iter().any(|m| m.name == trimmed) {
                        return Err(Issue::refusal(
                            "clip.marker_exists",
                            format!("A marker named '{trimmed}' already exists."),
                        ));
                    }
                    let marker = &mut project.markers[index];
                    marker.name = trimmed.to_owned();
                }
                MarkerAction::Remove { .. } => {
                    project.markers.remove(index);
                }
            }
            let block = if remove {
                String::new()
            } else {
                authored::serialize_marker(&project.markers[index])
            };
            let text = if let Some(range) = target {
                splice::render_splices(source, vec![(range, block)])?
            } else {
                let mut text = source.to_owned();
                splice::append_canonical_block(&mut text, &block, splice::newline(source))?;
                text
            };
            Candidate::from_splice_reusing(project, proof, text).map(Some)
        },
        |_| Ok(()),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::install_clip_project;

    const SONG: &str = r#"// intro
@project "Dawn"
  tempo: 94.00 // first
    @8:1 115
  time_signature: 4/4
@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line
  - voice | preset: keys
    @0 C4 q
@track Keys
  clip: line [1:1 - 2:1] // keep
"#;

    fn opened() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            let mut candidate = Candidate::parse(SONG.into()).unwrap();
            // An editor-created row need not have its parser-assigned identity.
            candidate.document.project.tracks[0].make_mut().id = oc_dsl::authored::TrackId(900);
            install_clip_project(&mut inner, dir.path().join("Song.ocp"), candidate, true).unwrap();
        }
        (dir, state)
    }

    fn request(inner: &AppStateInner, edit: ClockEdit) -> ClipClockRequest {
        ClipClockRequest {
            revision: inner.revision,
            content_epoch: inner.content_epoch,
            save_epoch: inner.save_epoch,
            document_start: inner.document_start,
            edit,
        }
    }

    fn stage(inner: &AppStateInner, request: ClipClockRequest) -> Candidate {
        request
            .stage(
                &inner.authored.as_ref().unwrap().project,
                inner.dsl_source.clone(),
            )
            .unwrap()
    }

    #[test]
    fn clip_clock_commits_source_and_projection_together_and_undo_restores_text() {
        let (_dir, state) = opened();
        let mut inner = state.lock_inner();
        let tempo = request(&inner, ClockEdit::Tempo { tempo: 94.0 });
        let unchanged = stage(&inner, tempo);
        let unchanged = tempo.publish(&mut inner, unchanged).unwrap();
        let wire = serde_json::to_value(unchanged).unwrap();
        assert_eq!(wire["edit_patch"]["prefix"], SONG.encode_utf16().count());
        assert_eq!(wire["dsl_source"], "");
        assert_eq!(
            wire["edit_patch"]["authored"]["tracks"]["changed"],
            serde_json::json!([])
        );
        assert_eq!(inner.dsl_source, SONG);
        assert_eq!(inner.undo.applied_level(), 0);

        let tempo = request(&inner, ClockEdit::Tempo { tempo: 999.0 });
        let next = stage(&inner, tempo);
        let reply = tempo.publish(&mut inner, next).unwrap();
        let snapshot = crate::commands::snapshot(&inner);
        assert_eq!(snapshot.project.properties.tempo, 999.0);
        assert_eq!(snapshot.project.properties.tempo_map[0].bpm, 115.0);
        assert_eq!(snapshot.dsl_source, SONG.replace("94.00", "999"));
        let wire = serde_json::to_value(reply).unwrap();
        let patch = &wire["edit_patch"];
        assert_eq!(patch["base"]["revision"], tempo.revision);
        let prefix = patch["prefix"].as_u64().unwrap() as usize;
        let suffix = patch["suffix"].as_u64().unwrap() as usize;
        let mut text = SONG.encode_utf16().collect::<Vec<_>>();
        text.splice(
            prefix..text.len() - suffix,
            wire["dsl_source"].as_str().unwrap().encode_utf16(),
        );
        assert_eq!(String::from_utf16(&text).unwrap(), snapshot.dsl_source);
        let meter = request(
            &inner,
            ClockEdit::Meter {
                numerator: 3,
                denominator: 8,
            },
        );
        let next = stage(&inner, meter);
        meter.publish(&mut inner, next).unwrap();
        let changed = crate::commands::snapshot(&inner);
        assert_eq!(
            changed.dsl_source,
            snapshot.dsl_source.replace("4/4", "3/8")
        );
        assert_eq!(changed.authored.unwrap().project.tracks[0].id.0, 900);
        assert_eq!(changed.project.properties.time_signature.numerator, 3);
        assert_eq!(inner.undo.applied_level(), 2);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, snapshot.dsl_source);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, SONG);
        inner.redo_step().unwrap();
        assert_eq!(inner.project.properties.tempo, 999.0);
    }

    #[test]
    fn clip_clock_rechecks_all_publication_stamps_and_rejects_invalid_edits() {
        let (_dir, state) = opened();
        let mut inner = state.lock_inner();
        let valid = request(&inner, ClockEdit::Tempo { tempo: 140.0 });
        for stale in [
            ClipClockRequest {
                revision: valid.revision + 1,
                ..valid
            },
            ClipClockRequest {
                content_epoch: valid.content_epoch + 1,
                ..valid
            },
            ClipClockRequest {
                document_start: valid.document_start + 1,
                ..valid
            },
            ClipClockRequest {
                save_epoch: valid.save_epoch + 1,
                ..valid
            },
        ] {
            let next = stage(&inner, valid);
            assert!(matches!(
                stale.publish(&mut inner, next),
                Err(ClipClockError::Stale)
            ));
        }
        let project = &inner.authored.as_ref().unwrap().project;
        for edit in [
            ClockEdit::Tempo { tempo: 1000.0 },
            ClockEdit::Meter {
                numerator: 3,
                denominator: 3,
            },
        ] {
            assert!(request(&inner, edit).stage(project, SONG.into()).is_err());
        }
        let source = SONG.replace("1:1 - 2:1", "1:4 - 2:1");
        let previous = oc_dsl::authored::parse(&source).unwrap();
        let shorter = request(
            &inner,
            ClockEdit::Meter {
                numerator: 3,
                denominator: 4,
            },
        );
        assert!(shorter.stage(&previous, source.into()).is_err());
        assert_eq!(inner.dsl_source, SONG);
        assert_eq!(inner.undo.applied_level(), 0);
    }

    #[tokio::test]
    async fn resolved_clock_survives_equivalent_forms_map_edits_and_reopen() {
        let (dir, state) = opened();
        let render = |first: &str| {
            SONG.replace("94.00", "120")
                .replace("@8:1 115", &format!("@{first} 60\n    @6 90"))
                .replace("4/4\n", "2/4\n    @2:1 6/8\n")
        };
        let mut candidates = ["2", "2:1"]
            .map(|form| Candidate::parse(render(form)).unwrap())
            .into_iter();
        let absolute = candidates.next().unwrap();
        let anchored = candidates.next().unwrap();
        let projection = |c: &Candidate| {
            let clock =
                oc_dsl::timing::ProjectClock::new(&c.document.project.properties()).unwrap();
            assert_eq!(clock.seconds_at_quarter(4.0), Ok(3.0));
            assert!((clock.quarter_at_seconds(3.1).unwrap() - 4.1).abs() < 1e-12);
            let wire = serde_json::to_value(clock.into_projection()).unwrap();
            assert_eq!(wire["meters"][1]["quarter"], 2.0);
            assert_eq!(wire["tempos"][1]["quarter"], 2.0);
            assert_eq!(wire["tempos"][2]["quarter"], 6.0);
            wire
        };
        let expected = projection(&absolute);
        assert_eq!(expected, projection(&anchored));
        for form in ["2", "1:3"] {
            let source = render(form).replace("2/4\n", "4/4\n");
            let document = Candidate::parse(source).unwrap().document;
            let clock = oc_dsl::timing::ProjectClock::new(&document.project.properties()).unwrap();
            let wire = serde_json::to_value(clock.into_projection()).unwrap();
            assert_eq!(wire["tempos"], expected["tempos"]);
        }
        let path = dir.path().join("Tempo map.ocp");
        let (base, mut points) = {
            let mut inner = state.lock_inner();
            let snapshot = install_clip_project(&mut inner, path, absolute, true).unwrap();
            assert_eq!(
                serde_json::to_value(snapshot.resolved_clock).unwrap(),
                expected
            );
            let points = snapshot.project.properties.tempo_map;
            let points: Vec<oc_dsl::ast::TempoPoint> =
                serde_json::from_value(serde_json::to_value(points).unwrap()).unwrap();
            (super::super::clip_scoped::Base::capture(&inner), points)
        };
        points[0].bpm = 75.0;
        clip_set_clock_map_inner(
            &state,
            ClipClockMapRequest {
                base,
                change: ClockMapChange::TempoMap { points },
            },
        )
        .await
        .unwrap();
        let inner = state.lock_inner();
        assert!(inner.dsl_source.contains("@2 75\n    @6 90"));
        let reopened = Candidate::parse(inner.dsl_source.to_string()).unwrap();
        let clock =
            oc_dsl::timing::ProjectClock::new(&reopened.document.project.properties()).unwrap();
        assert_eq!(clock.tempo_at_quarter(2.0), Ok(75.0));
        assert_eq!(clock.tempo_at_quarter(6.0), Ok(90.0));
    }

    #[test]
    fn clip_clock_never_writes_a_base_hidden_by_an_origin_point() {
        let (_dir, state) = opened();
        let inner = state.lock_inner();
        let text = SONG
            .replace("@8:1 115", "@1:1 115")
            .replace("4/4\n", "4/4\n    @1:1 3/4\n");
        let project = oc_dsl::authored::parse(&text).unwrap();
        for edit in [
            ClockEdit::Tempo { tempo: 140.0 },
            ClockEdit::Meter {
                numerator: 6,
                denominator: 8,
            },
        ] {
            assert!(matches!(
                request(&inner, edit).stage(&project, text.clone().into()),
                Err(ClipClockError::Mapped)
            ));
        }
    }

    #[test]
    fn marker_positions_round_trip_subdivisions_and_exact_grid_text() {
        let (_dir, state) = opened();
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        let mut point = oc_dsl::ast::BarBeat::new(1, 1, 1);
        for (spelling, quarter) in [(None, "1/4"), (Some("1/3q"), "1/3")] {
            point.authored = spelling.map(Into::into);
            let pos = bar_beat_to_position(&point, project).unwrap();
            assert_eq!(
                pos.resolve_musical_exact(Some(&project.properties()))
                    .unwrap()
                    .to_string(),
                quarter
            );
        }
    }

    #[tokio::test]
    async fn clip_clock_map_and_markers_round_trip_and_undo() {
        let (_dir, state) = opened();
        let base = super::super::clip_scoped::Base::capture(&state.lock_inner());
        clip_set_clock_map_inner(
            &state,
            ClipClockMapRequest {
                base,
                change: ClockMapChange::TempoMap {
                    points: vec![
                        oc_dsl::ast::TempoPoint {
                            position: oc_dsl::ast::BarBeat::new(1, 1, 0),
                            offset_quarters: 0.0,
                            bpm: 120.0,
                        },
                        oc_dsl::ast::TempoPoint {
                            position: oc_dsl::ast::BarBeat::new(4, 1, 0),
                            offset_quarters: 0.0,
                            bpm: 140.0,
                        },
                    ],
                },
            },
        )
        .await
        .expect("set tempo map");
        let base = super::super::clip_scoped::Base::capture(&state.lock_inner());
        clip_set_clock_map_inner(
            &state,
            ClipClockMapRequest {
                base,
                change: ClockMapChange::TimeSigMap {
                    points: vec![oc_dsl::ast::TimeSigPoint {
                        position: oc_dsl::ast::BarBeat::new(5, 1, 0),
                        numerator: 3,
                        denominator: 4,
                    }],
                },
            },
        )
        .await
        .expect("set meter map");
        assert_eq!(
            state
                .lock_inner()
                .authored
                .as_ref()
                .unwrap()
                .project
                .clock
                .tempo_map
                .len(),
            2
        );

        let base = super::super::clip_scoped::Base::capture(&state.lock_inner());
        clip_edit_markers_inner(
            &state,
            ClipMarkerRequest {
                base,
                action: MarkerAction::Add {
                    name: "Chorus".into(),
                    position: oc_dsl::ast::BarBeat::new(2, 1, 0),
                },
            },
        )
        .await
        .expect("add marker");
        let base = super::super::clip_scoped::Base::capture(&state.lock_inner());
        clip_edit_markers_inner(
            &state,
            ClipMarkerRequest {
                base,
                action: MarkerAction::Move {
                    name: "Chorus".into(),
                    position: oc_dsl::ast::BarBeat::new(3, 1, 0),
                },
            },
        )
        .await
        .expect("move marker");
        assert!(
            state
                .lock_inner()
                .dsl_source
                .contains("@marker Chorus @3:1")
        );

        let base = super::super::clip_scoped::Base::capture(&state.lock_inner());
        let dup = clip_edit_markers_inner(
            &state,
            ClipMarkerRequest {
                base,
                action: MarkerAction::Add {
                    name: "Chorus".into(),
                    position: oc_dsl::ast::BarBeat::new(3, 1, 0),
                },
            },
        )
        .await
        .unwrap_err();
        assert_eq!(dup.code, "clip.marker_exists");

        let base = super::super::clip_scoped::Base::capture(&state.lock_inner());
        clip_edit_markers_inner(
            &state,
            ClipMarkerRequest {
                base,
                action: MarkerAction::Rename {
                    name: "Chorus".into(),
                    new_name: "Hook".into(),
                },
            },
        )
        .await
        .expect("rename marker");
        assert_eq!(
            state
                .lock_inner()
                .authored
                .as_ref()
                .unwrap()
                .project
                .markers[0]
                .name,
            "Hook"
        );

        let base = super::super::clip_scoped::Base::capture(&state.lock_inner());
        clip_edit_markers_inner(
            &state,
            ClipMarkerRequest {
                base,
                action: MarkerAction::Remove {
                    name: "Hook".into(),
                },
            },
        )
        .await
        .expect("remove marker");
        assert!(
            state
                .lock_inner()
                .authored
                .as_ref()
                .unwrap()
                .project
                .markers
                .is_empty()
        );
        let mut inner = state.lock_inner();
        assert!(inner.dsl_source.starts_with("// intro"));
        assert!(inner.dsl_source.contains("// first"));
        assert!(
            inner
                .dsl_source
                .contains(&SONG[SONG.find("@preset").unwrap()..])
        );
        assert_eq!(inner.undo.applied_level(), 6);
        for _ in 0..6 {
            inner.undo_step().unwrap();
        }
        assert_eq!(inner.dsl_source, SONG);
    }
}
