//! Edit sampled audio at the placement the user selected. A repeated
//! occurrence is isolated only when the edit actually changes its sound.
use super::{
    clip_scoped::{self, Base, Scope, definition, target},
    shared::ProjectSnapshot,
};
use crate::state::{AppState, clip_document::Issue};
use oc_dsl::authored::{ClipContent, ClipId, Interval, Level, PlacementId, SampleClip};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SampleSettings {
    base: Base,
    placement_id: PlacementId,
    clip_id: ClipId,
    scope: Scope,
    changes: Changes,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Changes {
    gain_db: Option<f64>,
    speed: Option<f64>,
    stretch: Option<f64>,
    reverse: Option<bool>,
    invert: Option<bool>,
    pitch_st: Option<f64>,
    keep_pitch: Option<bool>,
    source_tempo: Option<f64>,
    tempo_follow: Option<bool>,
    formant: Option<f64>,
    preserve_formants: Option<bool>,
    bypass_processing: Option<bool>,
}

impl Changes {
    fn update(self, sample: &mut SampleClip) {
        if let Some(value) = self.gain_db {
            sample.gain = Some(Level::Db(value));
        }
        if let Some(semitones) = self.pitch_st {
            sample.pitch = Some(Interval {
                semitones,
                cents: None,
            });
        }
        sample.speed = self.speed.or(sample.speed);
        sample.stretch = self.stretch.or(sample.stretch);
        sample.reverse = self.reverse.or(sample.reverse);
        sample.invert = self.invert.or(sample.invert);
        sample.keep_pitch = self.keep_pitch.or(sample.keep_pitch);
        sample.source_tempo = self.source_tempo.or(sample.source_tempo);
        sample.tempo_follow = self.tempo_follow.or(sample.tempo_follow);
        sample.formant = self.formant.or(sample.formant);
        sample.preserve_formants = self.preserve_formants.or(sample.preserve_formants);
        sample.bypass_processing = self.bypass_processing.or(sample.bypass_processing);
    }
}

#[tauri::command]
pub(crate) async fn clip_sample_settings(
    request: SampleSettings,
    state: tauri::State<'_, AppState>,
) -> Result<super::clip_reply::EditReply, Issue> {
    apply(&state, request).await.map(Into::into)
}

async fn apply(state: &AppState, request: SampleSettings) -> Result<ProjectSnapshot, Issue> {
    clip_scoped::edit(
        state,
        request.base,
        request.placement_id,
        request.scope,
        "Edit sample settings",
        move |project, id, ids, _| {
            if ids.original != request.clip_id {
                return Err(target());
            }
            let ClipContent::Sample(sample) = &mut definition(project, id)?.content else {
                return Err(target());
            };
            request.changes.update(sample);
            Ok(())
        },
    )
    .await
}

#[cfg(test)]
mod tests;
