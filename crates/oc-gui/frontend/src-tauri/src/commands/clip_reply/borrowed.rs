//! An attended agent retains the last complete publication as the base of
//! its next turn. Build the wire view from references, not a second baseline.
#[cfg(test)]
use super::ProjectSnapshot;
use super::{DocumentBase, EditReply, Patch, Slots, source::PublishedEdits};
use crate::commands::shared::SnapshotMetadata;
use crate::state::clip_document::ClipDocument;
use oc_dsl::{ast, authored};

impl Slots {
    fn selected<T: Clone>(&self, values: &[T]) -> Vec<T> {
        self.changed.iter().map(|&i| values[i].clone()).collect()
    }
}

impl Patch {
    pub(in crate::commands) fn authored_view(&self, doc: &ClipDocument) -> ClipDocument {
        let columns = self.authored.as_ref().expect("matching document types");
        let project = &doc.project;
        let mut rows = self.placements.iter().peekable();
        let tracks = columns
            .tracks
            .changed
            .iter()
            .map(|&i| {
                let row = &project.tracks[i];
                let Some((_, slots)) = rows.next_if(|(index, _)| *index == i) else {
                    return row.clone();
                };
                oc_dsl::authored::Shared::new(authored::TrackRow {
                    id: row.id,
                    name: row.name.clone(),
                    color: row.color.clone(),
                    muted: row.muted,
                    placements: slots.selected(&row.placements),
                })
            })
            .collect();
        let mut result = ClipDocument {
            canonical_digest: None,
            project: authored::Project {
                revision: project.revision,
                version: project.version.clone(),
                name: project.name.clone(),
                clock: Default::default(),
                export: project.export,
                sections: Vec::new(),
                markers: Vec::new(),
                placement_groups: Vec::new(),
                master: None,
                controls: Default::default(),
                length_spellings: Default::default(),
                identity_high_water: project.identity_high_water,
                tracks,
                presets: columns.presets.selected(&project.presets),
                buses: columns.buses.selected(&project.buses),
                clips: columns.definitions.selected(&project.clips),
            },
            inspection_targets: Default::default(),
            session: None,
            playback_gap: doc.playback_gap.clone(),
            dormant_hosted_automation: if self.reuse_dormant {
                vec![]
            } else {
                doc.dormant_hosted_automation.clone()
            },
        };
        columns.headers.copy_authored(project, &mut result.project);
        result
    }

    pub(in crate::commands) fn score_view(&self, project: &ast::Project) -> ast::Project {
        let mut result = ast::Project {
            name: project.name.clone(),
            ocp_version: project.ocp_version.clone(),
            properties: Default::default(),
            master: None,
            sections: Vec::new(),
            markers: Vec::new(),
            groups: Vec::new(),
            tracks: self.score.tracks.selected(&project.tracks),
            presets: self.score.presets.selected(&project.presets),
            buses: self.score.buses.selected(&project.buses),
            patterns: self.score.definitions.selected(&project.patterns),
        };
        self.score.headers.copy_score(project, &mut result);
        result.clear_audio_clips();
        result
    }
}

impl EditReply {
    pub(in crate::commands) fn revision(&self) -> u64 {
        self.snapshot.revision
    }

    pub(in crate::commands) fn relocated_score(
        base: DocumentBase,
        score: &ast::Project,
        source: &str,
        inner: &crate::state::AppStateInner,
    ) -> Self {
        debug_assert!(inner.authored.is_none());
        Self::project(
            base,
            Some(super::View {
                authored: None,
                score,
                source,
            }),
            inner,
            None,
            None,
        )
    }

    pub(in crate::commands) fn saved_source(
        base: DocumentBase,
        score: &ast::Project,
        authored: Option<&ClipDocument>,
        source: &str,
        inner: &crate::state::AppStateInner,
    ) -> Self {
        Self::project(
            base,
            Some(super::View {
                authored,
                score,
                source,
            }),
            inner,
            None,
            None,
        )
    }

    pub(crate) fn published(
        base: DocumentBase,
        previous: Option<&crate::state::PreviousDocument>,
        inner: &crate::state::AppStateInner,
    ) -> Self {
        let Some(doc) = previous else {
            return Self::project(
                base,
                None,
                inner,
                Some(PublishedEdits::unchanged(&inner.dsl_source)),
                None,
            );
        };
        let Some(score) = doc.score_for(base, inner) else {
            return crate::commands::shared::snapshot_for_publication(inner).into();
        };
        Self::project(
            base,
            Some(super::View {
                authored: doc.authored.as_ref(),
                score,
                source: &doc.source,
            }),
            inner,
            PublishedEdits::capture(base, doc, inner),
            doc.duration_for(base, inner),
        )
    }

    #[cfg(test)]
    pub(crate) fn since_snapshot(
        before: Option<&ProjectSnapshot>,
        inner: &crate::state::AppStateInner,
    ) -> Self {
        let Some(before) = before.filter(|old| {
            old.document_start == inner.document_start
                && old.workspace_epoch == inner.workspace_epoch
                && old.authored.is_some() == inner.authored.is_some()
        }) else {
            return crate::commands::shared::snapshot_for_publication(inner).into();
        };
        Self::project(
            DocumentBase::from_snapshot(before),
            Some(before.into()),
            inner,
            None,
            None,
        )
    }

    pub(super) fn project(
        base: DocumentBase,
        previous: Option<super::View<'_>>,
        inner: &crate::state::AppStateInner,
        source_edits: Option<PublishedEdits<'_>>,
        installed_duration: Option<f64>,
    ) -> Self {
        let score = crate::commands::shared::published_score(inner, &inner.project);
        let current = super::View {
            authored: inner.authored.as_ref(),
            score,
            source: &inner.dsl_source,
        };
        let before = previous.unwrap_or(current);
        let metadata =
            SnapshotMetadata::capture(inner, score, current.authored, installed_duration);
        Self::project_views(metadata, Some((base, before)), current, source_edits)
    }

    pub(super) fn project_views(
        metadata: SnapshotMetadata,
        before: Option<(DocumentBase, super::View<'_>)>,
        after: super::View<'_>,
        source_edits: Option<PublishedEdits<'_>>,
    ) -> Self {
        let patch = before.map(|(base, before)| Patch::diff(base, before, after, source_edits));
        let snapshot =
            metadata.project(after.score, after.authored, after.source, patch.as_deref());
        Self {
            snapshot,
            edit_patch: patch,
        }
    }

    #[cfg(test)]
    pub(crate) fn between_borrowed(
        base: DocumentBase,
        before: &ProjectSnapshot,
        after: &ProjectSnapshot,
    ) -> Self {
        let Some(patch) = Patch::between(base, before, after) else {
            return after.clone().into();
        };
        let snapshot = ProjectSnapshot {
            edit_patch: None,
            document_start: after.document_start,
            save_epoch: after.save_epoch,
            content_epoch: after.content_epoch,
            workspace_epoch: after.workspace_epoch,
            workspace_scope: after.workspace_scope.clone(),
            assumed_version: after.assumed_version.clone(),
            transaction_id: after.transaction_id,
            authored: after.authored.as_ref().map(|doc| patch.authored_view(doc)),
            clip_solo_tracks: after.clip_solo_tracks.clone(),
            project: patch.score_view(&after.project),
            resolved_clock: after.resolved_clock.clone(),
            dsl_source: after.dsl_source[patch.source.clone()].into(),
            file_path: after.file_path.clone(),
            dirty: after.dirty,
            track_count: after.track_count,
            revision: after.revision,
            parameter_target_stamp: after.parameter_target_stamp.clone(),
            duration_seconds: after.duration_seconds,
            restored_from: after.restored_from.clone(),
            settled_transport: after.settled_transport.clone(),
            build_generation: after.build_generation,
        };
        Self {
            snapshot,
            edit_patch: Some(patch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::shared::snapshot_view;
    use crate::state::{
        AppState,
        clip_document::{Candidate, source_edits},
    };

    #[test]
    fn external_replies_reuse_only_the_same_document_and_workspace() {
        let state = AppState::new();
        let mut inner = state.lock_inner();
        let old = crate::commands::shared::snapshot_for_publication(&inner);
        inner.project.properties.tempo = 93.0;
        inner.bump_revision();
        let wire = |inner: &crate::state::AppStateInner| {
            serde_json::to_value(EditReply::since_snapshot(Some(&old), inner)).unwrap()
        };
        let full = crate::commands::shared::snapshot_for_publication(&inner);
        let expected = EditReply::between(DocumentBase::from_snapshot(&old), &old, full);
        assert_eq!(wire(&inner), serde_json::to_value(expected).unwrap());
        assert!(wire(&inner)["edit_patch"].is_object());
        inner.workspace_epoch += 1;
        assert!(wire(&inner).get("edit_patch").is_none());
        inner.workspace_epoch = old.workspace_epoch;
        inner.document_start += 1;
        assert!(wire(&inner).get("edit_patch").is_none());
    }

    #[test]
    fn authored_clip_replies_preserve_both_signs_of_pan() {
        use crate::state::{UndoEdit, UndoScope, clip_document::SourcePatch};
        use oc_dsl::authored::{AuthoredRoutes, ClipContent, EditOwner};
        use serde_json::json;

        for (fields, output) in [
            ("  - voice | preset: p, pan: -0\n    C4 q\n", false),
            (
                "  - voice | preset: p\n    C4 q\n  - voice.out2 | routes: [master: {pan: -0}]\n",
                true,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let state = AppState::new();
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            let preset = if output {
                r#"@preset p | source: clap, plugin: "instrument""#
            } else {
                r#"@preset p | source: builtin, plugin: "builtin.open_synth""#
            };
            let source =
                format!("{preset}\n@clip melody\n{fields}@track row\n  clip: melody [0 - 1]\n");
            crate::commands::install_clip_project(
                &mut inner,
                dir.path().join("SignedPan.ocp"),
                Candidate::parse(source).unwrap(),
                true,
            )
            .unwrap();
            for (old, next, value) in [("-0", "0", 0.0f64), ("0", "-0", -0.0f64)] {
                let base = DocumentBase::capture(&inner);
                let current = inner.authored.as_ref().unwrap();
                let mut project = current.project.clone();
                let ClipContent::Instrument(clip) = &mut project.clips[0].make_mut().content else {
                    panic!("expected an instrument clip");
                };
                let pan = if output {
                    let AuthoredRoutes::Explicit(routes) = &mut clip.outputs[0].mix.routes else {
                        panic!("expected explicit routes");
                    };
                    &mut routes[0].pan
                } else {
                    &mut clip.instruments[0].main_mix.as_mut().unwrap().pan
                };
                assert_eq!(pan.unwrap().to_bits(), (-value).to_bits());
                *pan = Some(value);
                let prefix = "pan: ";
                let at = inner.dsl_source.find(&format!("{prefix}{old}")).unwrap() + prefix.len();
                let patch = SourcePatch::new(
                    &inner.dsl_source,
                    vec![(at..at + old.len(), next.to_owned())],
                )
                .unwrap();
                let candidate = Candidate::from_subtree(
                    &project,
                    current.session.as_ref().unwrap(),
                    &patch,
                    EditOwner::Clip(0),
                    None,
                )
                .unwrap()
                .unwrap();
                let previous = inner
                    .commit_clip(
                        candidate,
                        UndoEdit::new("Set pan", UndoScope::Project),
                        base.revision,
                        None,
                    )
                    .unwrap()
                    .unwrap();
                assert!(previous.source_edits_for(base, &inner).is_some());
                for reply in [
                    EditReply::published(base, Some(&previous), &inner),
                    EditReply::project(
                        base,
                        Some(super::super::View {
                            authored: previous.authored.as_ref(),
                            score: previous.score_for(base, &inner).unwrap(),
                            source: &previous.source,
                        }),
                        &inner,
                        None,
                        None,
                    ),
                ] {
                    let wire = serde_json::to_value(reply).unwrap();
                    let definitions = &wire["edit_patch"]["authored"]["definitions"];
                    assert_eq!(definitions["changed"], json!([]));
                    assert_eq!(definitions["edits"].as_array().unwrap().len(), 1);
                    let edit = definitions["edits"][0].to_string();
                    let number = serde_json::to_string(&value).unwrap();
                    let leaf = format!(r#"["pan",{{"Set":{number}}}]"#);
                    assert!(edit.contains(&leaf), "{edit}");
                    assert!(edit.contains(if output {
                        r#""routes""#
                    } else {
                        r#""main_mix""#
                    }));
                    assert!(!edit.contains(r#""events""#), "{edit}");
                    if !output {
                        assert_eq!(inner.project.tracks[0].mix.pan.to_bits(), value.to_bits());
                        let tracks = &wire["edit_patch"]["score"]["tracks"];
                        assert_eq!(tracks["changed"], json!([]));
                        assert!(tracks["edits"].to_string().contains(&leaf), "{tracks}");
                    }
                }
            }
        }
    }

    #[test]
    fn authored_bus_patches_without_a_local_receipt_preserve_pan_sign() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        crate::commands::install_clip_project(
            &mut inner,
            dir.path().join("BusPan.ocp"),
            Candidate::parse("@bus room | pan: -0\n".into()).unwrap(),
            true,
        )
        .unwrap();
        let before = crate::commands::shared::snapshot_for_publication(&inner);
        let mut after = before.clone();
        after.authored.as_mut().unwrap().project.buses[0]
            .make_mut()
            .mix
            .pan = Some(0.0);
        let base = DocumentBase::from_snapshot(&before);
        let wire =
            serde_json::to_value(EditReply::between_borrowed(base, &before, &after)).unwrap();
        let buses = &wire["edit_patch"]["authored"]["buses"];
        assert!(
            buses["edits"]
                .to_string()
                .contains(r#"["pan",{"Set":0.0}]"#),
            "{buses}"
        );
    }

    #[test]
    fn placement_moves_reuse_only_their_publication_extent() {
        use crate::{
            commands::{install_clip_project, shared::snapshot_for_publication},
            project_extent::take_extent_calls,
            state::{
                AppStateInner, UndoEdit, UndoScope, clip_document::placement::PlacementOperation,
            },
        };
        use oc_dsl::{
            authored::ops::{Edit, Scope},
            position::Position,
            timing::ProjectClock,
            units::Rational,
        };

        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let song = concat!(
            "@project Song\n  tempo: 120\n    @2:1 60\n",
            "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
            "@clip melody | length: w\n  - voice | preset: p\n    C4 w\n",
            "@track row\n  clip: melody [0 - 4], name: retained\n",
            "  clip: melody [8 - 12], name: moving\n",
        );
        install_clip_project(
            &mut inner,
            dir.path().join("Move.ocp"),
            Candidate::parse(song.into()).unwrap(),
            true,
        )
        .unwrap();
        // Opening defers warm-up, which establishes the cursor's original
        // arrangement end. With automatic preload disabled this runs no worker.
        let installed = inner.project.clone();
        inner.audio.preload_project(&installed);
        let clock = ProjectClock::new(&installed.properties).unwrap();
        inner.audio.seek(10.0, &clock).unwrap();
        take_extent_calls();

        let move_to = |inner: &mut AppStateInner, quarter| {
            let base = DocumentBase::capture(inner);
            let doc = inner.authored.as_ref().unwrap();
            let row = &doc.project.tracks[0];
            let operation = PlacementOperation::Gesture(Edit::Move {
                id: row.placements[1].id,
                to: row.id,
                start: Position::from_quarters(Rational::from_i128(quarter)),
                scope: Scope::Single,
            });
            let next = operation
                .stage(doc.project.clone(), doc.session.as_ref(), &inner.dsl_source)
                .unwrap()
                .into_candidate();
            let previous = inner
                .commit_playable_clip(
                    next,
                    UndoEdit::new("Move placement", UndoScope::Project),
                    base.revision,
                    None,
                    PartialEq::eq,
                )
                .unwrap()
                .unwrap();
            let reply = EditReply::published(base, Some(&previous), inner);
            assert!(reply.edit_patch.is_some());
            assert_eq!(take_extent_calls(), 1);
            assert_eq!(
                reply.snapshot.duration_seconds,
                snapshot_for_publication(inner).duration_seconds
            );
            assert_eq!(take_extent_calls(), 1);
            (base, previous, reply.snapshot)
        };

        let (first_base, first_previous, earlier) = move_to(&mut inner, 4);
        assert_eq!(earlier.duration_seconds, 6.0);
        assert_eq!(
            earlier
                .settled_transport
                .expect("the move shortens the arrangement past the cursor")
                .position_seconds,
            6.0
        );
        let earlier_score = inner.project.clone();
        let (later_base, later_previous, later) = move_to(&mut inner, 12);
        assert_eq!(later.duration_seconds, 14.0);
        assert!(later.settled_transport.is_none());

        let stale = EditReply::published(first_base, Some(&first_previous), &inner);
        assert_eq!(take_extent_calls(), 1);
        assert_eq!(stale.snapshot.duration_seconds, later.duration_seconds);

        inner.mixer_touch = Some(crate::state::MixerTouch {
            target: "master".into(),
            old_project: earlier_score,
        });
        let displaced = EditReply::published(later_base, Some(&later_previous), &inner);
        assert_eq!(take_extent_calls(), 1);
        assert_eq!(
            displaced.snapshot.duration_seconds,
            earlier.duration_seconds
        );
    }

    #[test]
    fn clip_transaction_replies_share_only_the_immediate_source_edit() {
        use crate::state::{UndoEdit, UndoScope};

        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let source = concat!(
            "@project \"Text\"\n",
            "// first comment\n",
            "// second comment: début 🎻\n",
            "// This shared line is long enough to survive an edit on both sides.\n",
            "// last comment: fin 🎹\n",
        );
        crate::commands::install_clip_project(
            &mut inner,
            dir.path().join("Text.ocp"),
            Candidate::parse(source.into()).unwrap(),
            true,
        )
        .unwrap();
        inner
            .begin_transaction("Text edits".into(), "editor".into())
            .unwrap();
        let first = source.replace("first comment", "edited first comment");
        let next = first
            .replace("début 🎻", &"répétition 🎵 ".repeat(8))
            .replace("fin 🎹", "fini 🪗");
        let first_base = DocumentBase::capture(&inner);
        let commit = |inner: &mut crate::state::AppStateInner, source: &str| {
            let candidate =
                Candidate::parse_edit(source.to_owned(), &inner.authored.as_ref().unwrap().project)
                    .unwrap();
            inner
                .commit_clip(
                    candidate,
                    UndoEdit::new("Text edit", UndoScope::Project),
                    inner.revision,
                    Some("editor"),
                )
                .unwrap()
                .unwrap()
        };

        let first_previous = commit(&mut inner, &first);
        assert!(
            first_previous
                .source_edits_for(first_base, &inner)
                .is_some()
        );
        let step_base = DocumentBase::capture(&inner);
        let step_previous = commit(&mut inner, &next);
        let step_ranges = source_edits(&first, &next);
        assert!(step_ranges.len() > 1);
        assert_eq!(
            step_previous.source_edits_for(step_base, &inner),
            Some(step_ranges.as_slice())
        );
        assert!(
            first_previous
                .source_edits_for(first_base, &inner)
                .is_none()
        );

        let reply = EditReply::published(step_base, Some(&step_previous), &inner);
        let fallback = EditReply::project(
            step_base,
            Some(super::super::View {
                authored: step_previous.authored.as_ref(),
                score: step_previous.score_for(step_base, &inner).unwrap(),
                source: &step_previous.source,
            }),
            &inner,
            None,
            None,
        );
        assert_eq!(
            serde_json::to_value(reply).unwrap(),
            serde_json::to_value(fallback).unwrap()
        );

        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, first);
        commit(&mut inner, &next);
        inner.commit_transaction().unwrap();
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, next);
    }

    #[test]
    fn borrowed_reply_preserves_header_wire_values() {
        let state = AppState::new();
        let inner = state.lock_inner();
        let snapshot = |source: &str| {
            let candidate = Candidate::parse(source.into()).unwrap();
            snapshot_view(
                &inner,
                candidate.prepared_score(),
                Some(&candidate.document),
                &candidate.source,
            )
        };
        let empty = snapshot("@project \"Headers\"\n");
        let marked = snapshot("@project \"Headers\"\n@marker Intro @2:1\n");
        let renamed = snapshot("@project \"Headers\"\n@marker Verse @2:1\n");

        for (before, after) in [
            (&empty, &marked),
            (&marked, &marked),
            (&marked, &renamed),
            (&marked, &empty),
        ] {
            let base = DocumentBase::from_snapshot(before);
            let borrowed = EditReply::between_borrowed(base, before, after);
            let owned = EditReply::between(base, before, after.clone());
            let borrowed = serde_json::to_value(borrowed).unwrap();
            assert!(borrowed["edit_patch"].is_object());
            assert_eq!(borrowed, serde_json::to_value(owned).unwrap());
        }
    }
}
