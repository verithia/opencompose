//! Toolbar changes to the starting clock of a clip document. The text owns all
//! positions, so their written bars and time expressions survive a meter edit.
use super::{
    clip_reply::EditReply,
    shared::{DocumentBase, run_blocking},
};
use crate::state::{AppState, AppStateInner, UndoEdit, UndoScope, clip_document::Candidate};
use oc_dsl::authored::{ClockEdit, Project};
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
        let properties = previous.properties();
        // A map point at the origin takes precedence. Changing the hidden
        // base value would appear to succeed without changing the clock.
        let (mapped, unchanged) = match self.edit {
            ClockEdit::Tempo { tempo } => {
                let clock = oc_dsl::timing::ProjectClock::new(&properties)
                    .map_err(ClipClockError::Invalid)?;
                let mapped = properties.tempo_map.first().is_some_and(|point| {
                    point.offset_quarters == 0.0
                        && clock.quarter_notes_at(&point.position) == Ok(0.0)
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
        };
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::install_clip_project;

    const SONG: &str = "// intro\n@project \"Dawn\"\n  tempo: 94.00 // first\n    @8:1 115\n  time_signature: 4/4\n@preset keys | source: builtin, plugin: \"builtin.open_synth\"\n@clip line\n  - voice | preset: keys\n    C4 q\n@track Keys\n  clip: line [1:1 - 2:1] // keep\n";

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
}
