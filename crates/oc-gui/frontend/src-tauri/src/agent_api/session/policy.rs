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

pub(super) struct Checked {
    pub id: ToolId,
    pub args: Value,
}

pub(super) fn access(id: ToolId, meta: &SessionMeta, clips: bool, edits: bool) -> Result<()> {
    use ToolId::*;
    if (clips && !crate::agent_tools::clips::allowed(id)) || (!clips && id == ClipOperation) {
        return Err(Error::Unavailable);
    }
    let offered = if id == ProjectEdit { EditSubtree } else { id };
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
    if id.metadata().mutation && !edits {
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
        | AnalyzeNotes
        | AudioAnalyze
        | AudioCompare
        | AuditionRange
        | ProjectSetTempo
        | ProjectSetName
        | ProjectEdit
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
                    field["description"] =
                        json!("Retained source_render from an audition in this conversation.");
                }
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
            tool_registry::validate_args(spec, &args).map_err(|_| Error::InvalidArgs)?;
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
