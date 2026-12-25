//! Explicit side-effect policy over the shared registry. New tools are
//! unavailable until their path, worker and transaction behavior is known.
use super::{Deserialize, Error, Result, Serialize, SessionMeta, Value, json};
use crate::ai::agent_loop::gate::{Need, gate};
use crate::tool_registry::{self, ToolId, ToolSpec};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Call {
    tool: String,
    args: Value,
}

impl Call {
    pub(super) fn identity(&self) -> Option<ToolId> {
        ToolId::parse(&self.tool.replace('.', "_"))
    }
}

const MAX_WRITE_ARGS_BYTES: usize = 1024 * 1024;

pub(super) fn check_envelope(calls: &[Call]) -> Result<()> {
    struct Budget(usize);
    impl std::io::Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or(std::io::ErrorKind::InvalidData)?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    if calls.is_empty() || calls.len() > 16 {
        return Err(Error::Arguments);
    }
    let mut budget = Budget(MAX_WRITE_ARGS_BYTES);
    for call in calls
        .iter()
        .filter(|call| call.identity().is_some_and(|id| id.metadata().mutation))
    {
        serde_json::to_writer(&mut budget, &call.args).map_err(|_| Error::TooLarge)?;
    }
    Ok(())
}

pub(super) struct Checked {
    pub id: ToolId,
    pub args: Value,
}

pub(super) fn access(id: ToolId, meta: &SessionMeta, clips: bool, edits: bool) -> Result<()> {
    use ToolId::*;
    if (clips && !crate::agent_tools::clips::allowed(id))
        || (!clips && matches!(id, ClipOperation | ProjectInsert))
    {
        return Err(Error::Unavailable);
    }
    let offered = if matches!(id, ProjectEdit | ProjectInsert) {
        EditSubtree
    } else {
        id
    };
    if meta
        .tool_surface
        .as_ref()
        .is_some_and(|surface| !surface.names.iter().any(|name| name == offered.name()))
    {
        return Err(Error::Unavailable);
    }
    if gate(id.name(), meta.permission, &[]).need != Need::None {
        return Err(Error::ApprovalRequired);
    }
    let effects = id.effects();
    if (effects.document_write || effects.workspace_write) && !edits {
        return Err(Error::Unavailable);
    }
    // Standalone starts use authored projects. Keep the score-only operations
    // together for the legacy desktop route.
    if !clips && score_tool(id) {
        return Ok(());
    }
    match id {
        ProjectGet | ProjectDsl | ProjectContext | ProjectValidate | ProjectExtract
        | ProjectDiff | ProjectSearch | PictureTimecode | ListSkills | ReadSkill
        | DevicesCatalog | DevicePresetsList | UndoState | UndoHistory | ContentLibraries
        | SoundfontsList | SampleSearch | SamplePull | AnalyzeNotes | AudioAnalyze
        | AudioCompare | AudioReferenceAttach | AudioClipTransients | SeparateStems
        | RenderRange | AuditionRange | AuditionClipSource | ImportAlignedStems
        | ProjectSetTempo | ProjectSetName | ProjectEdit | ProjectInsert | ClipOperation | Undo
        | Redo | TempoMapSet | PictureClockSet | TimeSignatureSet => Ok(()),
        _ => Err(Error::Unavailable),
    }
}

fn score_tool(id: ToolId) -> bool {
    use ToolId::*;
    matches!(
        id,
        TracksList
            | SectionsList
            | PresetsList
            | AudioClipsList
            | TracksAdd
            | TracksCreate
            | TracksDuplicate
            | TracksRename
            | TracksMix
            | TracksMute
            | TracksPreset
            | TracksOutput
            | TracksSendAdd
            | TracksSendRemove
            | SectionsAdd
            | SectionsSet
            | PresetsRename
            | PresetsDuplicate
            | PresetsSetParam
            | PresetsSetParams
            | DevicePresetApply
            | EffectsAdd
            | EffectsSetBypass
            | EffectsSetParam
            | BusesAdd
            | BusesRoutes
            | BusesMix
            | AudioClipSetPlacement
            | AudioClipSetPlayback
            | AudioClipEditRange
    )
}

fn excluded(id: ToolId) -> &'static [&'static str] {
    use ToolId::*;
    match id {
        ContentLibraries => &["catalogue"],
        SoundfontsList => &["path"],
        SamplePull => &["dest"],
        AnalyzeNotes => &["project"],
        AudioCompare => &["listen", "listening_only", "channel", "clip_sample_rate"],
        AuditionRange => &["path"],
        _ => &[],
    }
}

fn describe(spec: &ToolSpec, meta: &SessionMeta, clips: bool, edits: bool) -> Value {
    let mut value = spec.panel_wire();
    crate::agent_tools::project_query::scope_schema(&mut value, clips);
    crate::agent_tools::clips::scope_schema(spec.id, clips, &mut value["inputSchema"]);
    let decision = access(spec.id, meta, clips, edits);
    value["available"] = json!(decision.is_ok());
    value["reason"] = json!(decision.err());
    if spec.mutation {
        let required = value["inputSchema"]
            .as_object_mut()
            .unwrap()
            .entry("required")
            .or_insert(json!([]));
        if let Some(keys) = required.as_array_mut()
            && !keys.iter().any(|k| k == "expected_revision")
        {
            keys.push(json!("expected_revision"));
        }
    }
    for key in excluded(spec.id) {
        value["inputSchema"]["properties"]
            .as_object_mut()
            .unwrap()
            .remove(*key);
    }
    if spec.id == ToolId::AuditionClipSource {
        value["description"] = value["inputSchema"]["description"].clone();
    }
    match spec.id {
        ToolId::ClipOperation => {
            value["inputSchema"]["properties"]["expected_content_epoch"]["description"] = json!(
                "Use the same content_epoch from project_get for all calls in a clip_operation-only batch. After a source replacement, read the placement IDs and epoch again."
            );
        }
        ToolId::ContentLibraries => {
            value["description"] =
                json!("List registered local content and the bundled SoundFont if present.");
            value["inputSchema"]["description"] = value["description"].clone();
        }
        ToolId::SoundfontsList => {
            value["description"] = json!(
                "List installed SoundFonts and the bundled bank. Use a listed id to inspect program names with optional bank, query, offset and limit. A preset with source: soundfont and no file uses the configured default bank. For an authored clip preset, inspect bank 0 and use a program number from that bank."
            );
            value["inputSchema"]["description"] = value["description"].clone();
            value["inputSchema"]["properties"]["bank"]["description"] = json!(
                "Optional bank filter when inspecting an id. Bank 0 is the standard melodic bank."
            );
        }
        ToolId::SamplePull => {
            value["description"] = json!(
                "Pull a sample by provider and id from sample_search. Online pulls keep audio and attribution in the bound project's media/samples folder and report reused when a current download matches verified existing media and its receipt. Local pulls copy audio from the configured sound folders into media/local-samples. Accept a restricted licence only after informing the user of its terms."
            );
            value["inputSchema"]["description"] = value["description"].clone();
        }
        ToolId::SeparateStems => {
            let properties = &mut value["inputSchema"]["properties"];
            properties["path"]["description"] = json!(
                "Workspace-contained audio input or a retained audio file from this conversation."
            );
            properties["out_dir"]["description"] = json!(
                "Existing directory in the bound workspace for a fresh run subfolder. Defaults to the workspace root."
            );
        }
        ToolId::AudioAnalyze | ToolId::AnalyzeNotes | ToolId::AudioCompare => {
            for key in &["path", "reference", "candidate"] {
                if let Some(field) = value["inputSchema"]["properties"].get_mut(*key) {
                    field["description"] = json!(
                        "Retained source_render from an audition, a render with retain_audio, or audio_reference_attach in this conversation."
                    );
                }
            }
            if spec.id == ToolId::AnalyzeNotes {
                value["description"] = json!(
                    "Transcribe a monophonic passage from retained conversation audio into note events with file-relative timing, pitch, and confidence. Use start and duration to select a passage and tempo_bpm and time_signature when the grid is known. Review octave ambiguity and timing warnings before using the notes."
                );
                value["inputSchema"]["description"] = value["description"].clone();
            }
            if spec.id == ToolId::AudioCompare {
                // Keep description truthful to the session schema: `listen`,
                // `listening_only`, `channel`, and `clip_sample_rate` are
                // excluded in terminal sessions.
                value["description"] = json!(
                    "Compare two retained conversation audio files (reference and candidate from audition_range, render_range with retain_audio, or audio_reference_attach): LUFS delta, per-octave and body deltas, envelope and waveform correlation, max sample difference, level-matched log-mel error, tilt, crest/attack, bass harmonics and headline score. For a passage, specify duration (up to 30 seconds) and independent reference_start and candidate_start in source seconds. A passage must fit both files. Passage comparisons resample the candidate to the reference rate by default and report comparison_sample_rate. Set allow_mismatch=false to require equal rates and frame counts. Whole-file comparisons are strict by default. Use measurement_validity (oc.audio_measurement_validity.v1) to check aligned frames, band coverage and exact or bounded deltas. Its score reports eligible weight and uses supported terms. The top-level score retains the historical definition. Set alignment=project_clock with two retained synchronized WAVs generated by render_range with stems=true, float_wav=true and retain_audio=true. Use source_render for the mix and retained_sources for the available stems. This compares the complete native frame span with zero applied shift and reports the measured lag separately. Use source_render_format to check the retained file's rate, channels and frame count."
                );
                value["inputSchema"]["description"] = value["description"].clone();
            }
        }
        ToolId::AuditionRange => {
            value["description"] = json!(
                "Render a window and return a bounded listening clip plus an optional source_render for analysis of the full window. The original render, retained file and inline audio have separate format and span metadata. Supports tracks, exclude_tracks, clip_id, placement_id (auto-windowing when start/end are omitted), instrument_id, output_id, dry, preRoll, and bus. A bus tap uses the whole graph without target or track selectors. If truncated is true, continue contiguous listening from next_start_s."
            );
            value["inputSchema"]["description"] = value["description"].clone();
        }
        ToolId::RenderRange => {
            value["inputSchema"]["properties"]["retain_audio"] = json!({
                "type": "boolean",
                "description": "Retain the rendered mix in this conversation for direct audio analysis. The response returns source_render if archive limits permit. A synchronized float WAV capture also returns up to 16 retained_sources and a retention_limited flag. Defaults to false."
            });
            if let Some(field) = value["inputSchema"]["properties"].get_mut("path") {
                field["description"] = json!(
                    "Output path inside the bound workspace. Create the parent directory first."
                );
            }
        }
        _ => {}
    }
    value
}

pub(super) fn catalog(
    meta: &SessionMeta,
    clips: bool,
    edits: bool,
    name: Option<&str>,
) -> Result<Value> {
    let catalog = tool_registry::catalog();
    if let Some(name) = name {
        let spec = catalog
            .iter()
            .find(|spec| spec.name == name)
            .ok_or(Error::Unavailable)?;
        return Ok(json!({"ok":true,"tool":describe(spec,meta,clips,edits)}));
    }
    Ok(
        json!({"ok":true,"tools":catalog.iter().map(|spec|describe(spec,meta,clips,edits)).collect::<Vec<_>>()}),
    )
}

pub(super) fn check(
    calls: Vec<Call>,
    batch: bool,
    meta: &SessionMeta,
    clips: bool,
    edits: bool,
    revision: u64,
) -> std::result::Result<Vec<Checked>, Value> {
    let catalog = tool_registry::catalog();
    calls
        .into_iter()
        .enumerate()
        .map(|(index, call)| {
            let refusal = |mut reply: Value| {
                if batch {
                    reply["index"] = json!(index);
                }
                reply
            };
            let fail = |error: Error| refusal(error.reply());
            let id = call.identity().ok_or_else(|| fail(Error::Unavailable))?;
            let args = call.args;
            access(id, meta, clips, edits).map_err(fail)?;
            let spec = catalog
                .iter()
                .find(|def| def.id == id)
                .ok_or_else(|| fail(Error::Unavailable))?;
            let invalid = |reason: &str, message: String, field: Option<String>| {
                refusal(json!({
                    "ok": false, "code": Error::InvalidArgs, "stage": "validation",
                    "tool": id.name(), "reason": reason, "message": message, "field": field
                }))
            };
            if batch && (!spec.mutation || matches!(id, ToolId::Undo | ToolId::Redo)) {
                return Err(invalid(
                    "batch_edit_required",
                    "Batch accepts project edits only. Use a single call for reads, undo, or redo."
                        .into(),
                    None,
                ));
            }
            if let Some(field) = excluded(id).iter().find(|key| args.get(**key).is_some()) {
                let mut reply = fail(Error::Unavailable);
                reply["stage"] = json!("validation");
                reply["reason"] = json!("session_field_unavailable");
                reply["field"] = json!(field);
                reply["message"] = if id == ToolId::SamplePull {
                    json!("Omit dest to use the bound project's sample directories.")
                } else {
                    json!("Omit the field for this session tool.")
                };
                return Err(reply);
            }
            let spec = ToolSpec {
                id,
                description: spec.description,
                schema: describe(spec, meta, clips, edits)["inputSchema"].take(),
            };
            if spec.mutation && args.is_object() && args.get("expected_revision").is_none() {
                let mut reply = fail(Error::RevisionRequired);
                reply["field"] = json!("expected_revision");
                reply["message"] =
                    json!("Supply the current project revision in expected_revision.");
                return Err(reply);
            }
            tool_registry::validate_args_detailed(&spec, &args)
                .map_err(|err| invalid(err.reason, err.to_string(), err.field))?;
            if spec.mutation {
                let expected = args["expected_revision"].as_u64().ok_or_else(|| {
                    invalid(
                        "revision_type",
                        "expected_revision must be a nonnegative integer.".into(),
                        Some("expected_revision".to_owned()),
                    )
                })?;
                if expected != revision {
                    return Err(fail(Error::Stale));
                }
            }
            Ok(Checked { id, args })
        })
        .collect()
}
