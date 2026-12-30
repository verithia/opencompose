//! Edit sampled audio at the placement the user selected. A repeated
//! occurrence is isolated only when the edit actually changes its sound.
use super::clip_scoped::{self, Base, Scope};
use crate::state::{AppState, clip_document::Issue};
use oc_dsl::authored::{
    ClipContent, ClipDefinition, ClipId, Interval, Level, Placement, PlacementId, PreparedClock,
    SampleClip,
};
use oc_dsl::position::Position;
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize, schemars::JsonSchema)]
#[schemars(rename = "SamplePlaybackChanges")]
#[serde(deny_unknown_fields)]
pub(crate) struct Changes {
    gain_db: Option<f64>,
    speed: Option<f64>,
    stretch: Option<f64>,
    reverse: Option<bool>,
    invert: Option<bool>,
    pitch_st: Option<f64>,
    keep_pitch: Option<bool>,
    /// Absent keeps the authored tempo; `null` clears it back to unset.
    #[serde(default, deserialize_with = "present")]
    #[schemars(schema_with = "tempo_schema")]
    source_tempo: Option<Option<f64>>,
    tempo_follow: Option<bool>,
    formant: Option<f64>,
    preserve_formants: Option<bool>,
    bypass_processing: Option<bool>,
}

// The registry omits null on ordinary optional fields. Here it explicitly
// clears the source tempo, which differs from keeping the existing value.
fn tempo_schema(_: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
    use schemars::schema::{InstanceType, SchemaObject, SingleOrVec};
    SchemaObject {
        instance_type: Some(SingleOrVec::Vec(vec![
            InstanceType::Number,
            InstanceType::Null,
        ])),
        ..Default::default()
    }
    .into()
}

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<f64>>, D::Error> {
    Option::<f64>::deserialize(d).map(Some)
}

impl Changes {
    pub(super) fn apply(self, content: &mut ClipContent) -> Result<(), Issue> {
        let ClipContent::Sample(sample) = content else {
            return Err(Issue::refusal(
                "clip.sample_target",
                "Select a sample clip or a sample placement.",
            ));
        };
        self.update(sample);
        Ok(())
    }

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

#[derive(Default)]
struct SampleTiming {
    end: Option<Position>,
    warning: Option<Issue>,
}

impl Changes {
    /// A sample edit measures the source only when timing can change. Both
    /// fit and advisory checks use the exact pass clock and playback mapping.
    fn timing(
        self,
        clock: &PreparedClock,
        item: &Placement,
        pass: Option<u32>,
        definition: &ClipDefinition,
        fit: bool,
        media: Option<&super::shared::ProjectMedia>,
    ) -> Result<SampleTiming, Issue> {
        let check = self.speed.is_some()
            || self.stretch.is_some()
            || self.tempo_follow.is_some()
            || self.source_tempo.is_some()
            || self.bypass_processing.is_some();
        if !fit && !check {
            return Ok(SampleTiming::default());
        }
        let invalid = || {
            Issue::refusal(
                "clip.sample_bounds",
                "The selected sample pass has invalid timing.",
            )
        };
        let span = clock.placement_span(item).map_err(|_| invalid())?;
        if fit && pass.is_none() && span.pass_count().map_err(|_| invalid())? > 1 {
            return Err(Issue::refusal(
                "clip.sample_repeat",
                "Select a single .pass(n) to fit a repeated sample without moving other passes.",
            ));
        }
        let window = clock
            .pass_window(item, span, pass.unwrap_or(1))
            .map_err(|_| invalid())?;
        let ClipContent::Sample(original) = &definition.content else {
            return Err(Issue::refusal(
                "clip.sample_target",
                "Select a sample placement.",
            ));
        };
        let mut sample = original.clone();
        self.update(&mut sample);
        let audio = clock
            .sample_pass_audio(item, window, &sample, &definition.name)
            .map_err(|err| Issue::refusal("clip.playback", err.to_string()))?;
        let root = media.and_then(|m| m.root());
        let Ok(duration) = oc_engine::audio_clip::probe_content_seconds(&audio, root) else {
            let issue = Issue::refusal(
                "clip.sample_duration",
                "The source or its frame count is unavailable. Check the sample and playback settings before fitting.",
            );
            if fit {
                return Err(issue);
            }
            return Ok(SampleTiming {
                end: None,
                warning: Some(issue),
            });
        };
        let content = duration - audio.offset_seconds;
        let available = clock.seconds_at(window.end).ok_or_else(invalid)?
            - clock.seconds_at(window.start).ok_or_else(invalid)?;
        if (content - available).abs() <= 1e-7 {
            return Ok(SampleTiming::default());
        }
        if fit {
            let end = clock.processed_end(window, duration).map_err(|_| {
                Issue::refusal(
                    "clip.sample_bounds",
                    "No playable sample remains after this offset.",
                )
            })?;
            return Ok(SampleTiming {
                end: Some(end),
                warning: None,
            });
        }
        let relation = if content > available {
            "longer"
        } else {
            "shorter"
        };
        let warning = Issue::refusal(
            "clip.sample_length",
            format!(
                "The processed sample is {relation} than the selected pass ({:.4} s available after offset, {available:.4} s placed). Placement length kept.",
                content.max(0.0)
            ),
        );
        Ok(SampleTiming {
            end: None,
            warning: Some(warning),
        })
    }

    pub(super) fn batch(
        self,
        document: &crate::state::clip_document::ClipDocument,
        source: &str,
        selector: &str,
        make_unique: bool,
        fit_placement: bool,
        media: Option<&super::shared::ProjectMedia>,
    ) -> Result<super::clip_local::BatchTransform, Issue> {
        use crate::state::clip_document::{
            ClipSession,
            selector::{ResolvedRoot, Selector},
        };
        use clip_scoped::{pass, target};
        let scope = || {
            Issue::refusal(
                "clip.scope",
                "Select a whole sample clip, placement or pass. Only placements and passes support make_unique or fit_placement.",
            )
        };
        if !fit_placement && self == Self::default() {
            return Err(Issue::refusal(
                "clip.arguments",
                "Supply a sample playback field.",
            ));
        }
        let parsed = Selector::parse(selector)?;
        let resolved = parsed.resolve(document)?;
        if resolved.range.is_some() || resolved.instrument_id().is_some() {
            return Err(scope());
        }
        let session = document.session.as_ref().ok_or_else(target)?;
        let project = &document.project;
        let apply =
            move |project: &mut oc_dsl::authored::Project, id, ids: &mut clip_scoped::Ids| {
                self.apply(&mut ids.selected_definition_mut(project, id)?.content)
            };
        let (placement, patches) = match resolved.root {
            ResolvedRoot::Clip(slot) if !make_unique && !fit_placement => {
                let clip = slot.get(project).ok_or_else(target)?.id;
                let patches = clip_scoped::batch_patches(
                    project.clone(),
                    session,
                    source,
                    clip,
                    None,
                    apply,
                )?;
                (None, patches)
            }
            ResolvedRoot::Placement {
                row,
                slot,
                id,
                pass,
            } => {
                let definition = ClipSession::placed_clip_slot(Some(session), project, row, slot)
                    .and_then(|s| s.get(project))
                    .ok_or_else(target)?;
                let track = &project.tracks[row];
                let timing = self.timing(
                    resolved.clock(),
                    &track.placements[slot],
                    pass,
                    definition,
                    fit_placement,
                    media,
                )?;
                let request = pass::Request {
                    id,
                    pass: pass.and_then(|n| std::num::NonZeroU64::new(u64::from(n))),
                    make_unique,
                };
                let mut patches = pass::batch_patches(
                    project.clone(),
                    session,
                    source,
                    definition.id,
                    request,
                    timing.end,
                    apply,
                )?;
                patches.warnings.extend(timing.warning);
                (Some((track.id, id)), patches)
            }
            _ => return Err(scope()),
        };
        Ok(super::clip_local::BatchTransform { placement, patches })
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
            request
                .changes
                .apply(&mut ids.selected_definition_mut(project, id)?.content)
        },
    )
    .await
}

#[cfg(test)]
mod tests;
