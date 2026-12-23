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
    match id {
        ProjectGet
        | ProjectDsl
        | ProjectContext
        | ProjectValidate
        | ProjectExtract
        | ProjectDiff
        | ProjectSearch
        | PictureTimecode
        | TracksList
        | SectionsList
        | PresetsList
        | ListSkills
        | ReadSkill
        | DevicesCatalog
        | DevicePresetsList
        | UndoState
        | UndoHistory
        | AudioClipsList
        | ContentLibraries
        | SoundfontsList
        | SampleSearch
        | SamplePull
        | AnalyzeNotes
        | AudioAnalyze
        | AudioCompare
        | AudioReferenceAttach
        | AudioClipTransients
        | SeparateStems
        | RenderRange
        | AuditionRange
        | AuditionClipSource
        | ImportAlignedStems
        | ProjectSetTempo
        | ProjectSetName
        | ProjectEdit
        | ProjectInsert
        | ClipOperation
        | Undo
        | Redo
        | TempoMapSet
        | PictureClockSet
        | TimeSignatureSet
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
        | AudioClipEditRange => Ok(()),
        _ => Err(Error::Unavailable),
    }
}

fn excluded(id: ToolId) -> &'static [&'static str] {
    use ToolId::*;
    match id {
        ContentLibraries => &["catalogue"],
        SoundfontsList => &["path", "bank", "query", "offset", "limit"],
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
    match spec.id {
        ToolId::ClipOperation => {
            value["inputSchema"]["properties"]["expected_content_epoch"]["description"] = json!(
                "Use the same content_epoch from project_get for all calls in a clip_operation-only batch. After a source replacement, read the placement IDs and epoch again."
            );
        }
        ToolId::ContentLibraries | ToolId::SoundfontsList => {
            value["description"] = json!(
                "List registered local content without discovery, index lookup or file inspection."
            )
        }
        ToolId::AudioAnalyze | ToolId::AnalyzeNotes | ToolId::AudioCompare => {
            for key in &["path", "reference", "candidate"] {
                if let Some(field) = value["inputSchema"]["properties"].get_mut(*key) {
                    field["description"] = json!(
                        "Retained source_render from an audition or audio_reference_attach in this conversation."
                    );
                }
            }
            if spec.id == ToolId::AudioCompare {
                // Keep description truthful to the session schema: `listen`,
                // `listening_only`, `channel`, and `clip_sample_rate` are
                // excluded in terminal sessions.
                value["description"] = json!(
                    "Compare two retained conversation audio files (reference and candidate from audition_range or audio_reference_attach): LUFS delta, per-octave and body deltas, envelope and waveform correlation, max sample difference, level-matched log-mel error, tilt, crest/attack, bass harmonics and headline score. For a passage, specify duration (up to 30 seconds) and independent reference_start and candidate_start in source seconds. A passage must fit both files. Passage comparisons resample the candidate to the reference rate by default and report comparison_sample_rate. Set allow_mismatch=false to require equal rates and frame counts. Whole-file comparisons are strict by default."
                );
                value["inputSchema"]["description"] = value["description"].clone();
            }
        }
        ToolId::AuditionRange => {
            value["description"] = json!(
                "Render a window and return a bounded listening clip plus an optional source_render for analysis of the full window. The original render, retained file and inline audio have separate format and span metadata. Supports tracks, exclude_tracks, clip_id, placement_id (auto-windowing when start/end are omitted), instrument_id, output_id, and dry. If truncated is true, continue contiguous listening from next_start_s."
            );
            value["inputSchema"]["description"] = value["description"].clone();
        }
        ToolId::RenderRange => {
            if let Some(field) = value["inputSchema"]["properties"].get_mut("path") {
                field["description"] = json!("Output WAV path inside the bound project workspace.");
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
    meta: &SessionMeta,
    clips: bool,
    edits: bool,
    revision: u64,
) -> Result<Vec<Checked>> {
    let catalog = tool_registry::catalog();
    let batch = calls.len() > 1;
    calls
        .into_iter()
        .map(|call| {
            let id = call.identity().ok_or(Error::Unavailable)?;
            let args = call.args;
            access(id, meta, clips, edits)?;
            let spec = catalog
                .iter()
                .find(|def| def.id == id)
                .ok_or(Error::Unavailable)?;
            if batch && (!spec.mutation || matches!(id, ToolId::Undo | ToolId::Redo)) {
                return Err(Error::InvalidArgs);
            }
            if excluded(id).iter().any(|key| args.get(*key).is_some()) {
                return Err(Error::Unavailable);
            }
            let mut spec = ToolSpec {
                id,
                description: spec.description,
                schema: spec.schema.clone(),
            };
            crate::agent_tools::clips::scope_schema(id, clips, &mut spec.schema);
            if spec.mutation && args.get("expected_revision").is_none() {
                return Err(Error::RevisionRequired);
            }
            tool_registry::validate_args(&spec, &args).map_err(|_| Error::InvalidArgs)?;
            if spec.mutation {
                let expected = args["expected_revision"]
                    .as_u64()
                    .ok_or(Error::RevisionRequired)?;
                if expected != revision {
                    return Err(Error::Stale);
                }
            }
            Ok(Checked { id, args })
        })
        .collect()
}
