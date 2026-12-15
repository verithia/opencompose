//! Clip workspace tools delegate complete proposals and placement gestures
//! to the same staged publication as the desktop editor.
use crate::{
    state::{
        AppState, AppStateInner, UndoEdit, UndoScope,
        clip_document::{Candidate, ClipDocument, Issue},
    },
    tool_registry::{
        ToolId,
        arguments::{ProjectRevision, RevisionGuard, ToolArguments, typed_arguments},
    },
};
use oc_dsl::{
    authored::{
        self,
        ops::{Edit, Editor, Scope},
    },
    position::{PositionContext, parse_position},
};
use serde_json::{Value, json};

mod inspect;
mod splice;
mod targets;
pub(crate) use splice::isolate;
pub(crate) use targets::replacement;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Move,
    MakeUnique,
    Mute,
    Unmute,
}

fn action_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
    <Action as schemars::JsonSchema>::json_schema(generator)
}

typed_arguments! {
    pub struct ClipOperation => ClipOperation {
        #[schemars(schema_with="action_schema")]
        pub action:Action,
        /// Current placement ID from project_get.
        pub placement_id:u64,
        /// Destination track ID for move.
        pub track_id:Option<u64>,
        /// Project position for move, such as 3:1.
        pub start:Option<String>,
        /// New clip name for make_unique.
        pub name:Option<String>,
        /// Current content_epoch from project_get. Required after an edit inside a transaction.
        pub expected_content_epoch:Option<u64>,
        pub expected_revision:ProjectRevision,
    }
}

fn edit() -> UndoEdit {
    UndoEdit::new("Clip document edit", UndoScope::Project)
}

impl ClipOperation {
    pub(crate) fn capture(
        &self,
        inner: &AppStateInner,
    ) -> Result<(authored::Project, String), Issue> {
        let project = &inner
            .authored
            .as_ref()
            .ok_or_else(|| Issue::refusal("clip.workspace", "Open a clip project first."))?
            .project;
        self.check(
            inner.revision,
            inner.content_epoch,
            inner.clip_batch_edited(),
        )?;
        Ok((project.clone(), inner.dsl_source.clone()))
    }

    fn check(
        &self,
        revision: u64,
        content_epoch: u64,
        provisional_edit: bool,
    ) -> Result<(), Issue> {
        if self.expected_revision.0 != revision
            || self
                .expected_content_epoch
                .is_some_and(|epoch| epoch != content_epoch)
            || (self.expected_content_epoch.is_none() && provisional_edit)
        {
            return Err(Issue::refusal(
                "clip.stale",
                "Refresh project_get and pass the current expected_content_epoch.",
            ));
        }
        Ok(())
    }

    pub(crate) fn stage(
        &self,
        mut project: authored::Project,
        source: &str,
    ) -> Result<Candidate, Issue> {
        let id = authored::PlacementId(self.placement_id);
        let op = match (&self.action, self.track_id, &self.start, &self.name) {
            (Action::Move, Some(track), Some(start), None) => Edit::Move {
                id,
                to: authored::TrackId(track),
                start: parse_position(start, PositionContext::Project, Some(&project.properties()))
                    .map_err(|error| Issue::refusal("clip.position", error.to_string()))?,
                scope: Scope::Single,
            },
            (Action::Mute | Action::Unmute, None, None, None) => {
                let muted = matches!(self.action, Action::Mute);
                let (index, placement) = project
                    .tracks
                    .iter_mut()
                    .flat_map(|row| &mut row.placements)
                    .enumerate()
                    .find(|(_, p)| p.id == id)
                    .ok_or_else(splice::missing)?;
                if placement.muted != muted {
                    placement.muted = muted;
                    project.revision = project.revision.checked_add(1).ok_or_else(|| {
                        Issue::refusal("clip.operation", "Placement revision overflow.")
                    })?;
                }
                return Candidate::from_edit(project, |_| splice::set_mute(source, index, muted));
            }
            (Action::MakeUnique, None, None, Some(name)) => Edit::MakeClipUnique {
                id,
                name: name.clone(),
            },
            _ => {
                return Err(Issue::refusal(
                    "clip.arguments",
                    "Supply track_id and start for move, name for make_unique, and none of these for mute or unmute.",
                ));
            }
        };
        let fail = |error: authored::ops::EditError| match error {
            authored::ops::EditError::Validation(f) => Issue::from(*f),
            authored::ops::EditError::Source(d) => Issue::from(*d),
            other => Issue::refusal("clip.operation", other.to_string()),
        };
        let editor = Editor::new(project, 1).map_err(fail)?;
        let mut gesture = editor.begin();
        gesture.push(op).map_err(fail)?;
        let next = editor.preview(&gesture).map_err(fail)?;
        let index = |doc: &authored::Project| {
            doc.tracks
                .iter()
                .flat_map(|row| &row.placements)
                .position(|placement| placement.id == id)
                .ok_or_else(splice::missing)
        };
        let before = index(editor.project())?;
        let after = index(&next)?;
        Candidate::from_edit(next, |canonical| match self.action {
            Action::Move => splice::move_placement(source, &canonical, before, after),
            Action::MakeUnique => isolate(source, &canonical, before),
            Action::Mute | Action::Unmute => Err(splice::missing()),
        })
    }
}

/// Immutable, revision-bound input for source parsing and gesture preparation.
/// All expensive syntax, validation and lowering work runs after releasing the
/// document mutex. Publishing requires the very same working copy.
pub(crate) struct ClipInput {
    pub document: ClipDocument,
    pub source: String,
    revision: u64,
    epoch: u64,
    transaction: Option<u64>,
}

impl ClipInput {
    pub fn capture(inner: &AppStateInner) -> Option<Self> {
        Some(Self {
            document: inner.authored.clone()?,
            source: inner.dsl_source.clone(),
            revision: inner.revision,
            epoch: inner.content_epoch,
            transaction: inner.transaction.as_ref().map(|tx| tx.id),
        })
    }

    pub fn extract(&self, path: &str) -> Result<Value, Issue> {
        let region = targets::locate(&self.document.project, &self.source, path)?;
        Ok(
            json!({"content_epoch":self.epoch,"revision":self.revision,"path":path,"owner":region.owner,
                  "dsl_text":self.source[region.bytes],"playback_gap":self.document.playback_gap}),
        )
    }

    pub(crate) fn commit(
        self,
        inner: &mut AppStateInner,
        next: Candidate,
        owner: &str,
    ) -> Result<(), Issue> {
        if inner.authored.is_none()
            || self.revision != inner.revision
            || self.epoch != inner.content_epoch
            || self.transaction != inner.transaction.as_ref().map(|tx| tx.id)
            || self.source != inner.dsl_source
        {
            return Err(Issue::refusal(
                "clip.stale",
                "The working copy changed. Read the current document and retry.",
            ));
        }
        inner
            .commit_clip(next, edit(), self.revision, Some(owner))
            .map_err(|message| Issue::refusal("clip.refused", message))
    }
}

pub(crate) fn panel_tools(selection: Option<&[String]>, clips: bool) -> Vec<Value> {
    let mut tools = crate::tool_registry::panel_tools_for(selection);
    if clips {
        tools.retain(|tool| tool["name"].as_str().is_some_and(offers));
    }
    for tool in &mut tools {
        super::project_query::scope_schema(tool, clips);
    }
    tools
}

pub(crate) fn offers(name: &str) -> bool {
    // Panel edits are batched. Redo is available only outside a clip batch.
    name == "read_toolcall"
        || ToolId::parse(name).is_some_and(|id| id != ToolId::Redo && allowed(id))
}

pub(crate) fn allowed(id: ToolId) -> bool {
    use ToolId::*;
    matches!(
        id,
        ProjectGet
            | ProjectNew
            | ProjectOpen
            | ProjectSave
            | ProjectDsl
            | ProjectValidate
            | ProjectExtract
            | ProjectEdit
            | ProjectDiff
            | ProjectContext
            | ProjectSearch
            | ClipOperation
            | Undo
            | Redo
            | UndoState
            | UndoHistory
            | TransactionBegin
            | TransactionCommit
            | TransactionRollback
            | ListSkills
            | ReadSkill
            | AskUser
            | PlanUpdate
            | EditSubtree
            | DevicesCatalog
            | DevicePresetsList
            | SampleSearch
            | SamplePull
            | ContentLibraries
            | SoundfontsList
            | PluginSearch
            | AnalyzeNotes
            | SeparateStems
            | AudioAnalyze
            | AudioCompare
            | RenderRange
            | RenderOffline
            | RenderStems
            | AuditionRange
            | TransportPlay
            | TransportPause
            | TransportStop
            | TransportSeek
            | TransportState
            | MeterSnapshot
            | SystemCapabilities
            | SessionsList
            | SessionsNew
            | SessionsLoad
            | SessionsRename
            | SessionsDelete
            | SessionsCompact
    )
}

pub(crate) fn dispatch(state: &AppState, id: ToolId, args: &Value, caller: &str) -> Option<Value> {
    let inner = state.lock_inner();
    inner.authored.as_ref()?;
    if !allowed(id) {
        return Some(
            json!({"ok":false,"code":"clip.unsupported","error":"This tool is unavailable for clip projects. Use project_extract and project_validate.","tool":id.name(),"skill":"dsl-subtree-paths"}),
        );
    }
    if !matches!(
        id,
        ToolId::ProjectGet
            | ToolId::ProjectDsl
            | ToolId::ProjectValidate
            | ToolId::ProjectExtract
            | ToolId::ProjectEdit
            | ToolId::ProjectContext
            | ToolId::ProjectSearch
            | ToolId::ClipOperation
            | ToolId::Undo
            | ToolId::Redo
    ) {
        return None;
    }
    let expected = RevisionGuard::decode(id, args)
        .ok()
        .and_then(|g| g.expected());
    let value=execute(state,inner,id,args,caller,expected).unwrap_or_else(|error|json!({
        "ok":false,"valid":false,"code":error.code,"error":error.message,"diagnostic":error,"skill":"dsl-subtree-paths",
        "expected_revision":expected,"actual_revision":state.lock_inner().revision,"path":args["path"],"placement_id":args["placement_id"]
    }));
    Some(value)
}

fn execute(
    state: &AppState,
    mut inner: std::sync::MutexGuard<'_, AppStateInner>,
    id: ToolId,
    args: &Value,
    caller: &str,
    expected: Option<u64>,
) -> Result<Value, Issue> {
    use super::{project_mutation::EditArgs, project_query as query, search::SearchArgs};
    let invalid = |error: crate::tool_registry::arguments::ArgumentError| {
        Issue::refusal("clip.arguments", error.to_string())
    };
    let denied = |message: String| Issue::refusal("clip.refused", message);
    let doc = inner.authored.as_ref().unwrap();
    let project = &doc.project;
    if id.metadata().mutation {
        if expected.is_none() {
            return Err(Issue::refusal(
                "clip.revision_required",
                "Pass expected_revision from project_get.",
            ));
        }
        if expected != Some(inner.revision) {
            return Err(Issue::refusal(
                "clip.stale",
                "Read the current document and retry.",
            ));
        }
        if inner
            .transaction
            .as_ref()
            .is_some_and(|batch| batch.owner != caller)
        {
            return Err(Issue::refusal(
                "clip.batch_owner",
                "Another editor owns the transaction.",
            ));
        }
    }
    match id {
        ToolId::ProjectGet => {
            let request = query::GetArgs::decode(args).map_err(invalid)?;
            let view = request.check(inner.revision, inner.content_epoch).map_err(|code| {
                Issue::refusal(code, "Read project_get with view summary and pass its revision and content_epoch to each valid page.")
            })?;
            if view != query::View::Full {
                return inspect::read(&inner, doc, view, &request);
            }
            let authored = serde_json::to_value(doc).map_err(|_| Issue::refusal(
                "clip.snapshot_range",
                "A value cannot be represented exactly in the full JSON snapshot. Use summary and the target pages, or request project_dsl for exact text.",
            ))?;
            let mut reply = json!({"content_epoch":inner.content_epoch,"revision":inner.revision,"workspace":"clips","authored":null,"targets":targets::targets(project),"dirty":inner.dirty,"track_count":project.tracks.len()});
            reply["authored"] = authored;
            return Ok(reply);
        }
        ToolId::ProjectDsl => {
            return Ok(
                json!({"content_epoch":inner.content_epoch,"revision":inner.revision,"dsl":inner.dsl_source}),
            );
        }
        ToolId::ProjectSearch => {
            let args = SearchArgs::decode(args).map_err(invalid)?;
            let kinds = args
                .kinds
                .as_ref()
                .map(|kinds| {
                    kinds
                        .iter()
                        .map(|k| {
                            k.clip_name().ok_or_else(|| {
                                Issue::refusal("clip.search", "Choose a clip project search kind.")
                            })
                        })
                        .collect::<Result<std::collections::HashSet<_>, _>>()
                })
                .transpose()?;
            if args.query.is_empty() || args.query.chars().count() > oc_dsl::search::MAX_QUERY_CHARS
            {
                return Err(Issue::refusal("clip.search", "Use a short search query."));
            }
            let key = args.query.to_lowercase();
            let limit = args
                .limit
                .map_or(oc_dsl::search::DEFAULT_LIMIT, |n| n as usize)
                .clamp(1, oc_dsl::search::MAX_LIMIT);
            let mut hits = Vec::new();
            let mut truncated = false;
            let mut remaining = crate::ai::agent_loop::wire::MAX_SENT_CHARS - 512;
            targets::visit(project, |kind, id, name, count, parent| {
                if truncated || kinds.as_ref().is_some_and(|kinds| !kinds.contains(kind)) {
                    return;
                }
                let path = format!("{kind}:{id}");
                if name.to_lowercase().contains(&key) || path.contains(&key) {
                    let hit = json!({"kind":kind,"id":id,"path":path,"name":inspect::label(name),
                        "affected_placements":targets::direct_uses(kind, parent, count)});
                    let bytes = hit.to_string().len() + 1;
                    if hits.len() == limit || bytes > remaining {
                        truncated = true;
                        return;
                    }
                    remaining -= bytes;
                    hits.push(hit);
                }
            });
            return Ok(
                json!({"content_epoch":inner.content_epoch,"revision":inner.revision,"results":hits,"count":hits.len(),"truncated":truncated}),
            );
        }
        ToolId::Undo | ToolId::Redo => {
            if id == ToolId::Undo {
                inner.undo_step()
            } else {
                inner.redo_step()
            }
            .map_err(denied)?;
            return Ok(result(&inner));
        }
        _ => {}
    };
    let provisional_edit = inner.clip_batch_edited();
    let mut input = ClipInput::capture(&inner).unwrap();
    drop(inner);
    let next = match id {
        ToolId::ProjectExtract => {
            return input.extract(&query::ExtractArgs::decode(args).map_err(invalid)?.path);
        }
        ToolId::ProjectContext => {
            return input.extract(&query::ContextArgs::decode(args).map_err(invalid)?.path);
        }
        ToolId::ProjectValidate => {
            let args = query::ValidateArgs::decode(args).map_err(invalid)?;
            let next = replacement(
                &input.document.project,
                &input.source,
                &args.path,
                &args.dsl,
            )?;
            return Ok(
                json!({"ok":true,"valid":true,"content_epoch":input.epoch,"revision":input.revision,"warnings":next.warnings,"playback_gap":next.document.playback_gap}),
            );
        }
        ToolId::ProjectEdit => {
            let args = EditArgs::decode(args).map_err(invalid)?;
            if args.expected_dsl.as_deref() != Some(&input.source) {
                return Err(Issue::refusal(
                    "clip.source_changed",
                    "Supply the exact current project_dsl text as expected_dsl.",
                ));
            }
            replacement(
                &input.document.project,
                &input.source,
                &args.path,
                &args.dsl,
            )?
        }
        ToolId::ClipOperation => {
            let request = ClipOperation::decode(args).map_err(invalid)?;
            request.check(input.revision, input.epoch, provisional_edit)?;
            request.stage(std::mem::take(&mut input.document.project), &input.source)?
        }
        _ => unreachable!(),
    };
    let mut inner = state.lock_inner();
    let changed = inner.dsl_source != next.source;
    let warnings = next.warnings.clone();
    input.commit(&mut inner, next, caller)?;
    let mut result = result(&inner);
    result["publish"] = json!(changed && inner.transaction.is_none());
    result["warnings"] = json!(warnings);
    if id == ToolId::ClipOperation {
        result["placement_id"] = args["placement_id"].clone();
    }
    Ok(result)
}

fn result(inner: &AppStateInner) -> Value {
    let doc = inner.authored.as_ref().unwrap();
    json!({"ok":true,"content_epoch":inner.content_epoch,"revision":inner.revision,"provisional":inner.transaction.is_some(),"track_count":doc.project.tracks.len(),"playback_gap":doc.playback_gap,
    "targets":targets::targets(&doc.project)})
}

pub(crate) fn apply_proposal(
    state: &AppState,
    path: &str,
    dsl: &str,
    expected: &crate::ai::agent_loop::Document,
    owner: &str,
) -> Result<crate::ai::agent_loop::Edited, String> {
    use crate::ai::agent_loop::{Document, Edited};
    let input = {
        let inner = state.lock_inner();
        if expected.revision != inner.revision
            || expected.dsl != inner.dsl_source
            || expected.epoch != Some(inner.content_epoch)
            || !inner
                .transaction
                .as_ref()
                .is_some_and(|tx| Some(tx.id) == expected.transaction_id && tx.owner == owner)
        {
            return Err("The project changed during approval.".into());
        }
        ClipInput::capture(&inner).ok_or("Expected a clip project")?
    };
    let next =
        replacement(&input.document.project, &input.source, path, dsl).map_err(|e| e.message)?;
    let mut warnings: Vec<_> = next.warnings.iter().map(|w| w.message.clone()).collect();
    if let Some(gap) = &next.document.playback_gap {
        warnings.push(gap.message.clone());
    }
    let changes =
        crate::state::clip_document::changes(&input.document.project, &next.document.project);
    let mut inner = state.lock_inner();
    input
        .commit(&mut inner, next, owner)
        .map_err(|error| error.message)?;
    Ok(Edited {
        document: Document::capture(&inner),
        warnings,
        changes: (!changes.is_empty()).then_some(changes),
    })
}
