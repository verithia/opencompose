//! An attended agent retains the last complete publication as the base of
//! its next turn. Build the wire view from references, not a second baseline.
use super::{DocumentBase, EditReply, Patch, ProjectSnapshot, Slots};
use crate::state::clip_document::ClipDocument;
use oc_dsl::{ast, authored};

impl Slots {
    fn selected<T: Clone>(&self, values: &[T]) -> Vec<T> {
        self.changed.iter().map(|&i| values[i].clone()).collect()
    }
}

impl Patch {
    fn authored_view(&self, doc: &ClipDocument) -> ClipDocument {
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
                authored::TrackRow {
                    id: row.id,
                    name: row.name.clone(),
                    color: row.color.clone(),
                    muted: row.muted,
                    placements: slots.selected(&row.placements),
                }
            })
            .collect();
        let mut result = ClipDocument {
            canonical_digest: None,
            project: authored::Project {
                revision: project.revision,
                version: project.version.clone(),
                name: project.name.clone(),
                clock: project.clock.clone(),
                export: project.export,
                sections: project.sections.clone(),
                markers: project.markers.clone(),
                placement_groups: project.placement_groups.clone(),
                master: project.master.clone(),
                controls: project.controls.clone(),
                length_spellings: project.length_spellings.clone(),
                identity_high_water: project.identity_high_water,
                tracks,
                presets: columns.presets.selected(&project.presets),
                buses: columns.buses.selected(&project.buses),
                clips: columns.definitions.selected(&project.clips),
            },
            inspection_targets: Default::default(),
            playback_gap: doc.playback_gap.clone(),
            dormant_hosted_automation: if self.reuse_dormant {
                vec![]
            } else {
                doc.dormant_hosted_automation.clone()
            },
        };
        columns.headers.omit_authored(&mut result.project);
        result
    }

    fn score_view(&self, project: &ast::Project) -> ast::Project {
        let mut result = ast::Project {
            name: project.name.clone(),
            ocp_version: project.ocp_version.clone(),
            properties: project.properties.clone(),
            master: project.master.clone(),
            sections: project.sections.clone(),
            markers: project.markers.clone(),
            groups: project.groups.clone(),
            tracks: self.score.tracks.selected(&project.tracks),
            presets: self.score.presets.selected(&project.presets),
            buses: self.score.buses.selected(&project.buses),
            patterns: self.score.definitions.selected(&project.patterns),
        };
        self.score.headers.omit_score(&mut result);
        result.clear_audio_clips();
        result
    }
}

impl EditReply {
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
            transaction_id: after.transaction_id,
            authored: after.authored.as_ref().map(|doc| patch.authored_view(doc)),
            clip_solo_tracks: after.clip_solo_tracks.clone(),
            project: patch.score_view(&after.project),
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
