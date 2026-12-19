//! Edit sampled audio at the placement the user selected. A repeated
//! occurrence is isolated only when the edit actually changes its sound.
use super::clip_scoped::{self, Base, Scope, target};
use crate::state::{AppState, clip_document::Issue};
use oc_dsl::authored::{ClipContent, ClipId, Interval, Level, PlacementId, SampleClip};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SampleSettings {
    base: Base,
    placement_id: Option<PlacementId>,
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
    /// Absent keeps the authored tempo; `null` clears it back to unset.
    #[serde(default, deserialize_with = "present")]
    source_tempo: Option<Option<f64>>,
    tempo_follow: Option<bool>,
    formant: Option<f64>,
    preserve_formants: Option<bool>,
    bypass_processing: Option<bool>,
}

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<f64>>, D::Error> {
    Option::<f64>::deserialize(d).map(Some)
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
        if let Some(tempo) = self.source_tempo {
            sample.source_tempo = tempo;
        }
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
    apply(&state, request).await
}

pub(super) async fn apply(
    state: &AppState,
    request: SampleSettings,
) -> Result<super::clip_reply::EditReply, Issue> {
    clip_scoped::edit(
        state,
        request.base,
        clip_scoped::Target::request(request.placement_id, Some(request.clip_id), request.scope)?,
        "Edit sample settings",
        move |project, id, ids, _| {
            let ClipContent::Sample(sample) =
                &mut ids.selected_definition_mut(project, id)?.content
            else {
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
