//! Clip workspace tools delegate complete proposals and placement gestures
//! to the same staged publication as the desktop editor.
use super::warnings::WarningPage;
use crate::{
    ai::agent_loop::{Dispatched, ReviewedWrite},
    commands::{clip_operation::ClipOperation, clip_reply::ScopedClipEdit},
    state::{
        AppState, AppStateInner, PreviousDocument, UndoEdit, UndoScope,
        clip_document::{Candidate, ClipDocument, Issue, PlaybackGap, placement::PlacementEdit},
    },
    tool_registry::{
        ToolId,
        arguments::{RevisionGuard, ToolArguments},
    },
};
use serde_json::{Value, json};

use crate::state::clip_document::inspection::TargetInput;

mod inspect;
mod preset_check;
pub(crate) use inspect::playback_gap;
mod projection;
pub(crate) use projection::TOO_LARGE as RESULT_TOO_LARGE;

mod targets;
pub(crate) mod trials;
#[cfg(test)]
pub(crate) use targets::{BEFORE_WALK, WALKS};

fn edit() -> UndoEdit {
    UndoEdit::new("Clip document edit", UndoScope::Project)
}

/// The exact published source and document installation a clip edit addresses.
#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocumentBase {
    document_start: u64,
    revision: u64,
    content_epoch: u64,
    source_sha256: String,
}

pub(crate) fn scope_schema(id: ToolId, clips: bool, schema: &mut Value) {
    if matches!(id, ToolId::AudioClipTransients | ToolId::AuditionClipSource) {
        let excluded = if clips { "clip_index" } else { "clip_id" };
        schema["properties"]
            .as_object_mut()
            .expect("argument schema")
            .remove(excluded);
        schema["oneOf"]
            .as_array_mut()
            .expect("selector schema")
            .retain(|selector| selector["required"][0] != excluded);
        if id == ToolId::AuditionClipSource {
            let clip = if clips { "clip_id" } else { "clip_index" };
            schema["description"] = json!(format!(
                "Hear a bounded window from one clip source or retained conversation audio file. Supply exactly one of {clip} or path. Times are relative to the source file. Returns inline WAV and the actual range heard."
            ));
            schema["properties"]["path"]["description"] = json!(
                "Exact retained source_render path from this conversation. Omit when supplying a clip selector."
            );
        }
        return;
    }
    if !matches!(id, ToolId::ProjectEdit | ToolId::ProjectInsert) {
        return;
    }
    if clips {
        schema["oneOf"] = json!([{"required":["base"]},{"required":["expected_dsl"]}]);
        let required = schema["required"].as_array_mut().expect("argument schema");
        if !required.iter().any(|key| key == "expected_revision") {
            required.push(json!("expected_revision"));
        }
    } else {
        schema["properties"]
            .as_object_mut()
            .expect("argument schema")
            .remove("base");
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ClipStamp {
    revision: u64,
    epoch: u64,
    document_start: u64,
    transaction: Option<u64>,
    workspace_epoch: u64,
}

fn target_index_unavailable() -> Issue {
    Issue::refusal("clip.stale", "Read the current document and retry.")
}

impl ClipStamp {
    fn capture(inner: &AppStateInner) -> Self {
        Self {
            revision: inner.revision,
            epoch: inner.content_epoch,
            document_start: inner.document_start,
            transaction: inner.transaction.as_ref().map(|batch| batch.id),
            workspace_epoch: inner.workspace_epoch,
        }
    }

    fn check_read_base(&self, document_start: u64, revision: u64, epoch: u64) -> Result<(), Issue> {
        if (self.document_start, self.revision, self.epoch) != (document_start, revision, epoch) {
            return Err(Issue::refusal(
                "clip.stale",
                "The selector base changed. Repeat query before continuing.",
            ));
        }
        Ok(())
    }

    fn current(self, inner: &AppStateInner) -> Result<(), Issue> {
        if inner.authored.is_none() || self != Self::capture(inner) {
            return Err(Issue::refusal(
                "clip.stale",
                "The working copy changed. Read the current document and retry.",
            ));
        }
        Ok(())
    }
}

/// Immutable, revision-bound input for source parsing and gesture preparation.
/// All expensive syntax, validation and lowering work runs after releasing the
/// document mutex. Publishing requires the very same working copy.
pub(crate) struct ClipInput {
    pub document: ClipDocument,
    pub source: crate::state::clip_document::EditSource,
    stamp: ClipStamp,
    published_epoch: u64,
    dirty: bool,
}

impl ClipInput {
    pub fn capture(inner: &AppStateInner) -> Option<Self> {
        Some(Self {
            document: inner.authored.clone()?,
            source: crate::state::clip_document::EditSource::capture(inner),
            stamp: ClipStamp::capture(inner),
            published_epoch: inner.published_content_epoch(),
            dirty: inner.dirty,
        })
    }

    fn document_base(&self) -> Option<DocumentBase> {
        if self.stamp.epoch != self.published_epoch {
            return None;
        }
        self.staged_base()
    }

    pub(crate) fn staged_base(&self) -> Option<DocumentBase> {
        Some(DocumentBase {
            document_start: self.stamp.document_start,
            revision: self.stamp.revision,
            content_epoch: self.stamp.epoch,
            source_sha256: self.source.source_sha256()?,
        })
    }

    fn active_base(&self) -> Option<DocumentBase> {
        if self.stamp.transaction.is_some() {
            self.staged_base()
        } else {
            self.document_base()
        }
    }

    fn with_base(&self, mut result: Value) -> Value {
        if let Some(base) = self.active_base() {
            result["base"] = json!(base);
        }
        result
    }

    fn current(&self, inner: &AppStateInner) -> Result<(), Issue> {
        self.stamp.current(inner)
    }

    pub fn extract(&self, path: &str) -> Result<Value, Issue> {
        let region = targets::locate(&self.document, &self.source, path)?;
        Ok(self.with_base(
            json!({"content_epoch":self.stamp.epoch,"revision":self.stamp.revision,"path":path,"owner":region.owner,
                  "dsl_text":self.source[region.bytes],"playback_gap":self.document.playback_gap}),
        ))
    }

    pub(crate) fn stage_replacement(&self, path: &str, dsl: &str) -> Result<Candidate, Issue> {
        targets::replacement_in_session(&self.document, &self.source, path, dsl)
            .map(|(candidate, _)| candidate)
    }

    fn check_publication(&self, inner: &AppStateInner) -> Result<(), Issue> {
        self.current(inner)?;
        if !self.source.still_installed(inner) {
            return Err(Issue::refusal(
                "clip.stale",
                "The source changed. Read the current document and retry.",
            ));
        }
        Ok(())
    }

    pub(crate) fn commit(
        self,
        inner: &mut AppStateInner,
        next: Candidate,
        owner: &str,
        mode: CommitMode,
    ) -> Result<Option<PreviousDocument>, Issue> {
        self.check_publication(inner)?;
        if matches!(mode, CommitMode::Structured) {
            // current() above verified the live revision and content epoch
            // under the same lock. Keep source replacement available for repair.
            return inner.commit_playable_clip(
                next,
                edit(),
                inner.revision,
                Some(owner),
                PartialEq::eq,
            );
        }
        inner
            .commit_clip(next, edit(), self.stamp.revision, Some(owner))
            .map_err(|message| Issue::refusal("clip.refused", message))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum CommitMode {
    Source,
    Structured,
}

pub(crate) fn panel_tools(selection: Option<&[String]>, clips: bool) -> Vec<Value> {
    let mut tools = crate::tool_registry::panel_tools_for(selection);
    if clips {
        tools.retain(|tool| tool["name"].as_str().is_some_and(offers));
    } else {
        tools.retain(|tool| {
            let id = tool["name"].as_str().and_then(ToolId::parse);
            !id.is_some_and(|id| {
                matches!(id, ToolId::ClipQuery | ToolId::ClipEdit) || id.is_trial()
            })
        });
    }
    for tool in &mut tools {
        super::project_query::scope_schema(tool, clips);
        if let Some(id) = tool["name"].as_str().and_then(ToolId::parse)
            && matches!(id, ToolId::AudioClipTransients | ToolId::AuditionClipSource)
        {
            scope_schema(id, clips, &mut tool["inputSchema"]);
            if id == ToolId::AuditionClipSource {
                tool["description"] = tool["inputSchema"]["description"].clone();
            }
        }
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
            | ProjectInsert
            | ProjectDiff
            | ProjectContext
            | ProjectSearch
            | ClipQuery
            | ClipEdit
            | ClipOperation
            | TrialPrepare
            | TrialCompare
            | TrialAdopt
            | TrialDiscard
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
            | AudioReferenceAttach
            | AudioClipTransients
            | ImportAlignedStems
            | MidiImportHandoff
            | MidiExportHandoff
            | RenderRange
            | RenderCompatReport
            | RenderOffline
            | RenderStems
            | AuditionRange
            | AuditionClipSource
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

#[cfg(test)]
pub(crate) fn dispatch(state: &AppState, id: ToolId, args: &Value, caller: &str) -> Option<Value> {
    dispatch_with_changes(state, id, args, caller, false).map(|dispatched| dispatched.value)
}

#[cfg(test)]
pub(crate) fn dispatch_with_changes(
    state: &AppState,
    id: ToolId,
    args: &Value,
    caller: &str,
    attach_changes: bool,
) -> Option<Dispatched> {
    dispatch_controlled(state, id, args, caller, attach_changes, None)
}

pub(crate) fn dispatch_controlled(
    state: &AppState,
    id: ToolId,
    args: &Value,
    caller: &str,
    attach_changes: bool,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Option<Dispatched> {
    let inner = state.lock_inner();
    inner.authored.as_ref()?;
    if !allowed(id) {
        return Some(
            json!({"ok":false,"code":"clip.unsupported","error":"This tool is unavailable for clip projects. Use project_extract and project_validate.","tool":id.name(),"skill":"dsl-subtree-paths"}).into(),
        );
    }
    if !matches!(
        id,
        ToolId::ProjectGet
            | ToolId::ProjectDsl
            | ToolId::ProjectValidate
            | ToolId::ProjectExtract
            | ToolId::ProjectEdit
            | ToolId::ProjectInsert
            | ToolId::ProjectContext
            | ToolId::ProjectSearch
            | ToolId::ClipQuery
            | ToolId::ClipEdit
            | ToolId::ClipOperation
            | ToolId::Undo
            | ToolId::Redo
    ) {
        return None;
    }
    Some(execute(state,inner,id,args,caller,attach_changes,cancel).unwrap_or_else(|error|json!({
        "ok":false,"valid":false,"code":error.code,"error":error.message,"diagnostic":error,"skill":"dsl-subtree-paths",
        "expected_revision":args["expected_revision"].as_u64(),"actual_revision":state.lock_inner().revision,"path":args["path"],"placement_id":args["placement_id"]
    }).into()))
}

fn execute<'a>(
    state: &'a AppState,
    mut inner: std::sync::MutexGuard<'a, AppStateInner>,
    id: ToolId,
    args: &Value,
    caller: &str,
    attach_changes: bool,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Dispatched, Issue> {
    let expected = RevisionGuard::decode(id, args)
        .ok()
        .and_then(|g| g.expected());
    use super::{
        project_mutation::{EditArgs, InsertArgs},
        project_query as query,
        search::SearchArgs,
    };
    let invalid = |error: crate::tool_registry::arguments::ArgumentError| {
        Issue::refusal("clip.arguments", error.to_string())
    };
    let denied = |message: String| Issue::refusal("clip.refused", message);
    if id.metadata().mutation {
        if expected.is_none() {
            return Err(Issue::refusal(
                "clip.revision_required",
                "Pass expected_revision from project_get.",
            ));
        }
        if expected != Some(inner.revision)
            && !(id == ToolId::ClipEdit
                && crate::commands::clip_local::has_query_base(args)
                && expected.is_some_and(|base| base < inner.revision))
        {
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
        ToolId::Undo | ToolId::Redo => {
            let author = crate::edit_history::Author::from_caller(caller);
            inner
                .check_tool_history(id == ToolId::Undo, &author)
                .map_err(|message| Issue::refusal("clip.history", message))?;
            if id == ToolId::Redo {
                let level = inner.undo.applied_level() + 1;
                inner = state
                    .verify_forward_history(inner, level)
                    .map_err(|message| Issue::refusal("clip.history_media", message))?;
                if cancel.is_some_and(|token| token.load(std::sync::atomic::Ordering::Acquire)) {
                    return Err(Issue::refusal("clip.cancelled", "Redo was cancelled."));
                }
            }
            let base = crate::commands::DocumentBase::capture(&inner);
            let (_, previous) = if id == ToolId::Undo {
                inner.undo_with_previous()
            } else {
                inner.redo_with_previous()
            }
            .map_err(denied)?;
            return Ok(Dispatched {
                value: json!(MutationReceipt::of(&inner)),
                changes: attach_changes
                    .then(|| clip_changes(&inner, &previous))
                    .flatten(),
                written: None,
                clip_edit: ScopedClipEdit::capture(base, previous, &inner),
            });
        }
        _ => {}
    };
    if id == ToolId::ProjectGet {
        let request = query::GetArgs::decode(args).map_err(invalid)?;
        let view = request
            .check(inner.revision, inner.content_epoch)
            .map_err(|error| Issue::refusal(error.code, error.message))?;
        if view == query::View::Targets {
            let stamp = ClipStamp::capture(&inner);
            let targets = TargetInput::capture(inner.authored.as_ref().unwrap());
            drop(inner);
            let index = targets.index().ok_or_else(target_index_unavailable)?;
            let inner = state.lock_inner();
            stamp.current(&inner)?;
            return inspect::read(
                &inner,
                inner.authored.as_ref().unwrap(),
                view,
                &request,
                Some(index),
            )
            .map(Dispatched::from);
        }
        if view != query::View::Full {
            return inspect::read(
                &inner,
                inner.authored.as_ref().unwrap(),
                view,
                &request,
                None,
            )
            .map(Dispatched::from);
        }
    }
    if id == ToolId::ProjectSearch {
        let args = SearchArgs::decode(args).map_err(invalid)?;
        let stamp = ClipStamp::capture(&inner);
        let targets = TargetInput::capture(inner.authored.as_ref().unwrap());
        drop(inner);
        let result = inspect::search(
            || targets.index().ok_or_else(target_index_unavailable),
            args,
            stamp.revision,
            stamp.epoch,
        )?;
        stamp.current(&state.lock_inner())?;
        return Ok(result.into());
    }
    if id == ToolId::ClipQuery {
        use crate::commands::clip_local::{QueryArgs, QueryOp};
        let request = QueryArgs::decode(args).map_err(invalid)?;
        inspect::selection::check_base(ClipStamp::capture(&inner), &request)?;
        if matches!(request.op, QueryOp::EffectiveAutomation) != request.at.is_some() {
            return Err(Issue::refusal(
                "clip.arguments",
                "Supply an exact project position with at only for effective_automation.",
            ));
        }
        if matches!(request.op, QueryOp::PresetLibrary) {
            let offset = request.offset.unwrap_or_default();
            let limit = request.limit.unwrap_or(24);
            let source = request.source_project.as_deref().filter(|_| {
                request.selector == "project" && request.cursor.is_none() && request.preset.is_none()
                    && !request.resolved && (1..=64).contains(&limit)
                    && (offset == 0 || request.source_sha256.is_some())
            }).ok_or_else(|| Issue::refusal(
                "clip.arguments",
                "Choose a workspace project with source_project and selector=project. For another page, echo source_sha256 and next_offset as offset.",
            ))?;
            let stamp = ClipStamp::capture(&inner);
            let workspace =
                crate::commands::scoped_workspace(&inner, None).ok_or_else(preset_workspace)?;
            let media = crate::commands::shared::ProjectMedia::capture(&inner);
            drop(inner);
            let catalog = crate::commands::clip_instruments::external::workspace_catalog(
                &workspace,
                &media,
                source,
                request.source_sha256.as_deref(),
                offset,
                limit,
            )?;
            let mut reply = json!(catalog);
            reply["ok"] = json!(true);
            reply["document_start"] = json!(stamp.document_start);
            reply["revision"] = json!(stamp.revision);
            reply["content_epoch"] = json!(stamp.epoch);
            let inner = state.lock_inner();
            stamp.current(&inner)?;
            if crate::commands::scoped_workspace(&inner, None).as_deref() != Some(&workspace) {
                return Err(preset_workspace());
            }
            return Ok(reply.into());
        }
        if request.source_project.is_some() || request.source_sha256.is_some() {
            return Err(Issue::refusal(
                "clip.arguments",
                "Only preset_library accepts source_project or source_sha256.",
            ));
        }
        if matches!(request.op, QueryOp::PresetCheck) {
            let Some(preset) = request.preset.as_deref().filter(|_| {
                request.cursor.is_none()
                    && request.limit.is_none()
                    && request.offset.unwrap_or_default() == 0
                    && !request.resolved
            }) else {
                return Err(Issue::refusal(
                    "clip.arguments",
                    "Supply preset(name) without paging or resolved for preset_check.",
                ));
            };
            let stamp = ClipStamp::capture(&inner);
            let inspection = preset_check::capture(&inner, &request.selector, preset)?;
            drop(inner);
            let result = inspection.read()?;
            stamp.current(&state.lock_inner())?;
            return Ok(result.into());
        }
        if request.preset.is_some() {
            return Err(Issue::refusal(
                "clip.arguments",
                "Only preset_check accepts preset.",
            ));
        }
        let input = ClipInput::capture(&inner).unwrap();
        use inspect::selection::ReceiverRead;
        if matches!(request.op, QueryOp::EffectiveAutomation) {
            return inspect::selection::read(
                &input,
                request,
                Some(ReceiverRead::Effective(
                    &inner.project,
                    inner.audio.sample_rate,
                )),
            )
            .map(Dispatched::from);
        }
        let route_facts = matches!(request.op, QueryOp::IncomingRoutes)
            .then(|| crate::state::clip_document::RouteFactsRead::capture(&inner));
        drop(inner);
        let result = inspect::selection::read(
            &input,
            request,
            route_facts.as_ref().map(ReceiverRead::Routes),
        )?;
        let inner = state.lock_inner();
        input.current(&inner)?;
        if let Some(facts) = route_facts {
            facts.check(&inner)?;
        }
        return Ok(result.into());
    }
    let media =
        (id == ToolId::ClipEdit).then(|| crate::commands::shared::ProjectMedia::capture(&inner));
    let print_rate = inner
        .project
        .properties
        .export
        .as_ref()
        .and_then(|p| p.sample_rate)
        .unwrap_or(inner.audio.sample_rate);
    let provisional_edit = inner.clip_batch_edited();
    let mut input = ClipInput::capture(&inner).unwrap();
    drop(inner);
    let inspected = match id {
        ToolId::ProjectGet => Some(projection::full(&input)?),
        ToolId::ProjectDsl => Some(input.with_base(json!({
            "content_epoch":input.stamp.epoch,"revision":input.stamp.revision,"dsl":&*input.source
        }))),
        ToolId::ProjectExtract => {
            Some(input.extract(&query::ExtractArgs::decode(args).map_err(invalid)?.path)?)
        }
        ToolId::ProjectContext => {
            Some(input.extract(&query::ContextArgs::decode(args).map_err(invalid)?.path)?)
        }
        _ => None,
    };
    if let Some(result) = inspected {
        let current = state.lock_inner();
        input.current(&current)?;
        if id == ToolId::ProjectGet && input.dirty != current.dirty {
            return Err(Issue::refusal(
                "clip.stale",
                "The save status changed. Read the current document and retry.",
            ));
        }
        return Ok(result.into());
    }

    let mut variation_seeds = Vec::new();
    let mut macro_results = Vec::new();
    let mut copied_preset = None;
    let mut preset_copy_workspace = None;
    let mut preset_route_facts = None;
    let mut transform = None;
    let mut declaration_count = None;
    let mut transform_count = None;
    let mut staged_media = None;
    let mut print = None;
    let mut created_count = None;
    let mut created_targets = None;
    let mut placement_change = None;
    let next = match id {
        ToolId::ProjectValidate => {
            let args = query::ValidateArgs::decode(args).map_err(invalid)?;
            let next = input.stage_replacement(&args.path, &args.dsl)?;
            let mut reply = json!({"ok":true,"valid":true,"content_epoch":input.stamp.epoch,
                "revision":input.stamp.revision,"warnings":[],"playback_gap":next.document.playback_gap});
            WarningPage::issues(
                &next.warnings,
                args.warning_offset.unwrap_or_default() as usize,
            )
            .attach(&mut reply);
            input.current(&state.lock_inner())?;
            return Ok(reply.into());
        }
        ToolId::ProjectEdit => {
            let args = EditArgs::decode(args).map_err(invalid)?;
            match (args.base, args.expected_dsl.as_deref()) {
                (Some(base), None) if input.active_base().as_ref() == Some(&base) => {}
                (None, Some(source)) if source == &*input.source => {}
                (Some(_), Some(_)) => {
                    return Err(Issue::refusal(
                        "clip.arguments",
                        "Pass either base or expected_dsl.",
                    ));
                }
                _ => {
                    return Err(Issue::refusal(
                        "clip.source_changed",
                        "Pass the current inspection base or exact project_dsl text.",
                    ));
                }
            }
            let (candidate, _, created) = targets::replacement_with_created(
                &input.document,
                &input.source,
                &args.path,
                &args.dsl,
            )?;
            if !created.is_empty() {
                created_targets = Some(created);
            }
            candidate
        }
        ToolId::ProjectInsert => {
            let args = InsertArgs::decode(args).map_err(invalid)?;
            match (args.base, args.expected_dsl.as_deref()) {
                (Some(base), None) if input.active_base().as_ref() == Some(&base) => {}
                (None, Some(source)) if source == &*input.source => {}
                (Some(_), Some(_)) => {
                    return Err(Issue::refusal(
                        "clip.arguments",
                        "Pass either base or expected_dsl.",
                    ));
                }
                _ => {
                    return Err(Issue::refusal(
                        "clip.source_changed",
                        "Pass the current inspection base or exact project_dsl text.",
                    ));
                }
            }
            let (candidate, created) = targets::insert_in_session(
                &input.document,
                &input.source,
                args.before.as_deref(),
                args.after.as_deref(),
                &args.dsl,
            )?;
            created_targets = Some(created);
            candidate
        }
        ToolId::ClipEdit => {
            if args["op"] == "batch"
                && !crate::tool_registry::arguments::within_write_budget([args])
            {
                return Err(Issue::refusal(
                    "clip.arguments",
                    "Batch arguments exceed 1 MiB.",
                ));
            }
            let request = crate::commands::clip_local::EditArgs::decode(args).map_err(invalid)?;
            variation_seeds = request.variation_seeds();
            // A query witness allows a re-resolution only on this installation.
            // Stage checks the entire matched set before touching any owner.
            if !crate::commands::clip_local::has_query_base(args)
                || request.document_start != input.stamp.document_start
                || request.expected_content_epoch > input.stamp.epoch
            {
                input.stamp.check_read_base(
                    request.document_start,
                    request.expected_revision.0,
                    request.expected_content_epoch,
                )?;
            }
            let (candidate, warnings) = if let Some(changes) = request.declarations()? {
                request.check_batch_base(
                    changes,
                    &input.document,
                    &input.source,
                    request.expected_revision.0 != input.stamp.revision
                        || request.expected_content_epoch != input.stamp.epoch,
                    |selector, stamp, expected, insert, stale| {
                        targets::check_declaration_base(
                            &input.document,
                            &input.source,
                            selector,
                            stamp,
                            expected,
                            insert,
                            stale,
                        )
                    },
                )?;
                use crate::commands::{
                    clip_instruments::{external, isolate},
                    clip_local::DeclarationChange,
                };
                let batch = if let [
                    DeclarationChange::CopyPreset {
                        source_project,
                        preset,
                        selector,
                        source_sha256,
                        make_unique,
                        pad_map,
                        replace_effects,
                    },
                ] = changes
                {
                    if (selector.is_some() && source_sha256.is_none())
                        || (selector.is_none()
                            && (*make_unique || !pad_map.is_empty() || *replace_effects))
                    {
                        return Err(Issue::refusal(
                            "clip.arguments",
                            "For copy-and-bind, supply an instrument selector and source_sha256 from preset_library.",
                        ));
                    }
                    let (workspace, facts) = {
                        let current = state.lock_inner();
                        input.current(&current)?;
                        (
                            crate::commands::scoped_workspace(&current, None)
                                .ok_or_else(preset_workspace)?,
                            crate::state::clip_document::RouteFactsRead::capture(&current),
                        )
                    };
                    let prepared = external::prepare_copy(
                        &workspace,
                        &input.document,
                        media.as_ref().unwrap(),
                        source_project,
                        preset,
                        request.dry_run,
                        external::CopyOptions {
                            source_sha256: source_sha256.as_deref(),
                            keep_destination_effects: selector.is_some() && !replace_effects,
                        },
                    )?;
                    preset_copy_workspace = Some(workspace);
                    copied_preset = Some(CopiedPreset {
                        name: prepared.preset_name,
                        asset_count: prepared.asset_count,
                        plugin_dependencies_unverified: prepared
                            .plugin_dependencies_unverified
                            .then_some(true),
                    });
                    staged_media = prepared.media;
                    if let Some(selector) = selector {
                        let candidate = isolate::bind_imported(
                            &input.document,
                            &input.source,
                            prepared.preset,
                            isolate::BindOptions {
                                selector,
                                make_unique: *make_unique,
                                pad_map,
                                replace_effects: *replace_effects,
                            },
                            facts.capabilities(),
                        )?;
                        preset_route_facts = Some(facts);
                        targets::Batch::staged(candidate, &copied_preset.as_ref().unwrap().name)?
                    } else {
                        targets::declarations(
                            &input.document,
                            &input.source,
                            &prepared.changes,
                            media.as_ref(),
                        )?
                    }
                } else if let [
                    DeclarationChange::MakePresetUnique {
                        selector,
                        name,
                        make_unique,
                        copy_automation,
                    },
                    rest @ ..,
                ] = changes
                {
                    let facts = {
                        let inner = state.lock_inner();
                        input.current(&inner)?;
                        crate::state::clip_document::RouteFactsRead::capture(&inner)
                    };
                    let candidate = isolate::make_unique(
                        &input.document,
                        &input.source,
                        selector,
                        name,
                        *make_unique,
                        *copy_automation,
                        facts.capabilities(),
                    )?;
                    preset_route_facts = Some(facts);
                    if rest.is_empty() {
                        targets::Batch::staged(candidate, name)?
                    } else {
                        targets::finish_preset_unique(candidate, name, rest, media.as_ref())?
                    }
                } else if let Some(prepared) = crate::commands::clip_print::prepare(
                    state,
                    &input.document,
                    media.as_ref().unwrap(),
                    changes,
                    print_rate,
                    request.dry_run,
                )? {
                    staged_media = prepared.media;
                    print = Some(prepared.receipt);
                    targets::declarations(
                        &input.document,
                        &input.source,
                        &prepared.changes,
                        media.as_ref(),
                    )?
                } else {
                    targets::declarations(&input.document, &input.source, changes, media.as_ref())?
                };
                if let Some(gap) = batch
                    .candidate
                    .as_ref()
                    .and_then(|c| c.document.playback_gap.as_ref())
                    && !input
                        .document
                        .playback_gap
                        .as_ref()
                        .is_some_and(|prior| prior.same_cause(gap))
                {
                    return Err(Issue::refusal("clip.playback", gap.message.clone()));
                }
                declaration_count = Some(changes.len() - batch.transform_count);
                transform_count = Some(batch.transform_count);
                macro_results = batch.macro_results;
                created_count = Some(batch.created_total);
                if !request.dry_run && !batch.created.is_empty() {
                    created_targets = Some(batch.created);
                }
                let warnings = if request.dry_run {
                    batch
                        .candidate
                        .as_ref()
                        .map(|c| c.warnings.clone())
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                (batch.candidate, warnings)
            } else {
                let staged = request.stage(&mut input.document, &input.source)?;
                transform = Some(staged.summary);
                (staged.candidate, staged.warnings)
            };
            if let Some(next) = candidate.filter(|_| !request.dry_run) {
                next
            } else {
                let inner = state.lock_inner();
                input.check_publication(&inner)?;
                inner.refuse_in_preview().map_err(denied)?;
                check_preset_workspace(&inner, preset_copy_workspace.as_deref())?;
                if let Some(facts) = &preset_route_facts {
                    facts.check(&inner)?;
                }
                let mut receipt = MutationReceipt::of(&inner);
                receipt.publish = false;
                receipt.variation_seeds = variation_seeds;
                receipt.macro_results = macro_results;
                receipt.copied_preset = copied_preset;
                receipt.transform = transform;
                receipt.declaration_count = declaration_count;
                receipt.print = print;
                receipt.transform_count = transform_count;
                receipt.created_count = created_count;
                receipt.warnings = WarningPage::issues(&warnings, 0);
                return Ok(json!(receipt).into());
            }
        }
        ToolId::ClipOperation => {
            let request = ClipOperation::decode(args).map_err(invalid)?;
            request.check(input.stamp.revision, input.stamp.epoch, provisional_edit)?;
            let operation = request
                .placement_operation(&input.document.project, input.document.session.as_ref())?;
            let session = input.document.session.take();
            match operation.stage(
                std::mem::take(&mut input.document.project),
                session.as_ref(),
                &input.source,
            )? {
                PlacementEdit::Prepared(next) => {
                    placement_change = Some(PlacementChange::resolve(&request, &next.document)?);
                    *next
                }
                PlacementEdit::Unchanged(warnings) => {
                    let inner = state.lock_inner();
                    input.check_publication(&inner)?;
                    inner.refuse_in_preview().map_err(denied)?;
                    let mut receipt = MutationReceipt::of(&inner);
                    receipt.publish = false;
                    receipt.placement_id = Some(request.placement_id);
                    receipt.warnings = WarningPage::issues(&warnings, 0);
                    return Ok(json!(receipt).into());
                }
            }
        }
        _ => unreachable!(),
    };
    let warnings = WarningPage::issues(&next.warnings, 0);
    let mut inner = state.lock_inner();
    let mode = if matches!(id, ToolId::ClipOperation | ToolId::ClipEdit) {
        CommitMode::Structured
    } else {
        CommitMode::Source
    };
    let base = crate::commands::DocumentBase::capture(&inner);
    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
        return Err(denied("Edit cancelled before publication.".into()));
    }
    if let Some(asset) = &staged_media {
        asset.check_publication(&inner).map_err(denied)?;
    }
    check_preset_workspace(&inner, preset_copy_workspace.as_deref())?;
    if let Some(facts) = &preset_route_facts {
        facts.check(&inner)?;
    }
    let previous = input.commit(&mut inner, next, caller, mode)?;
    if previous.is_some()
        && let Some(asset) = staged_media
    {
        asset.register(&mut inner);
    }
    let mut receipt = MutationReceipt::of(&inner);
    receipt.path = args["path"].as_str().filter(|_| id == ToolId::ProjectEdit);
    receipt.publish = previous.is_some() && inner.transaction.is_none();
    receipt.warnings = warnings;
    receipt.placement_id = args["placement_id"]
        .as_u64()
        .filter(|_| id == ToolId::ClipOperation);
    receipt.variation_seeds = variation_seeds;
    receipt.macro_results = macro_results;
    receipt.copied_preset = copied_preset;
    receipt.transform = transform;
    receipt.created = created_targets;
    receipt.placement_change = placement_change;
    receipt.declaration_count = declaration_count;
    receipt.print = print;
    receipt.transform_count = transform_count;
    receipt.created_count = created_count;
    Ok(Dispatched {
        value: json!(receipt),
        written: previous
            .as_ref()
            .filter(|_| attach_changes)
            .and_then(|previous| ReviewedWrite::capture(&inner, caller, &previous.source)),
        changes: previous
            .as_ref()
            .filter(|_| attach_changes)
            .and_then(|previous| clip_changes(&inner, previous)),
        clip_edit: previous.and_then(|previous| ScopedClipEdit::capture(base, previous, &inner)),
    })
}

fn clip_changes(
    inner: &AppStateInner,
    previous: &PreviousDocument,
) -> Option<oc_dsl::change::ChangeSet> {
    inner
        .authored
        .as_ref()?
        .changes_from(previous.authored.as_ref()?)
}

fn preset_workspace() -> Issue {
    Issue::refusal(
        "clip.workspace",
        "Open a workspace before accessing its preset library.",
    )
}

fn check_preset_workspace(
    inner: &AppStateInner,
    expected: Option<&std::path::Path>,
) -> Result<(), Issue> {
    if let Some(expected) = expected
        && crate::commands::scoped_workspace(inner, None).as_deref() != Some(expected)
    {
        return Err(preset_workspace());
    }
    Ok(())
}

/// Read back identities on the staged tree. Row ordinals and parser IDs
/// from a reparse cannot identify a newly allocated right half or copy.
#[derive(serde::Serialize)]
struct PlacementChange {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    created_placements: Vec<oc_dsl::authored::PlacementId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_clip_id: Option<oc_dsl::authored::ClipId>,
    readback_selector: String,
}

impl PlacementChange {
    fn resolve(request: &ClipOperation, document: &ClipDocument) -> Result<Self, Issue> {
        use crate::{
            commands::clip_operation::Action,
            state::clip_document::{ClipSession, selector::PlacementReadback},
        };
        use oc_dsl::authored::PlacementId;
        let original = PlacementId(request.placement_id);
        let missing = || Issue::refusal("clip.target", "Cannot identify the resulting placement.");
        let project = &document.project;
        let mut created_clip_id = None;
        let created = match request.action {
            Action::Duplicate | Action::Split | Action::MakeUnique => {
                let (row, slot) =
                    ClipSession::placement_slot(document.session.as_ref(), project, original)
                        .ok_or_else(missing)?;
                let placements = &project.tracks[row].placements;
                match request.action {
                    Action::Duplicate => Some(placements.last().ok_or_else(missing)?.id),
                    Action::Split => Some(placements.get(slot + 1).ok_or_else(missing)?.id),
                    _ => {
                        created_clip_id = Some(
                            ClipSession::placed_clip_slot(
                                document.session.as_ref(),
                                project,
                                row,
                                slot,
                            )
                            .ok_or_else(missing)?
                            .id(),
                        );
                        None
                    }
                }
            }
            _ => None,
        };
        Ok(Self {
            readback_selector: PlacementReadback::default()
                .bind(created.unwrap_or(original))
                .ok_or_else(missing)?,
            created_clip_id,
            created_placements: created.into_iter().collect(),
        })
    }
}

#[derive(serde::Serialize)]
struct CopiedPreset {
    name: String,
    asset_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    plugin_dependencies_unverified: Option<bool>,
}

#[derive(serde::Serialize)]
struct MutationReceipt<'a> {
    ok: bool,
    content_epoch: u64,
    revision: u64,
    provisional: bool,
    track_count: usize,
    playback_gap: &'a Option<PlaybackGap>,
    publish: bool,
    #[serde(flatten)]
    warnings: WarningPage,
    #[serde(skip_serializing_if = "Option::is_none")]
    placement_id: Option<u64>,
    #[serde(flatten)]
    placement_change: Option<PlacementChange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created: Option<Vec<targets::Hit>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transform: Option<crate::commands::clip_local::TransformSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    variation_seeds: Vec<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    macro_results: Vec<crate::commands::MacroLearnResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    copied_preset: Option<CopiedPreset>,
    #[serde(skip_serializing_if = "Option::is_none")]
    declaration_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    print: Option<crate::commands::clip_print::Receipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transform_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_count: Option<usize>,
}

impl<'a> MutationReceipt<'a> {
    fn of(inner: &'a AppStateInner) -> Self {
        let document = inner.authored.as_ref().unwrap();
        Self {
            ok: true,
            content_epoch: inner.content_epoch,
            revision: inner.revision,
            provisional: inner.transaction.is_some(),
            track_count: document.project.tracks.len(),
            playback_gap: &document.playback_gap,
            publish: inner.transaction.is_none(),
            warnings: WarningPage::default(),
            placement_id: None,
            placement_change: None,
            path: None,
            created: None,
            transform: None,
            variation_seeds: Vec::new(),
            macro_results: Vec::new(),
            copied_preset: None,
            declaration_count: None,
            print: None,
            transform_count: None,
            created_count: None,
        }
    }
}

pub(crate) struct PreparedProposal {
    input: ClipInput,
    next: Candidate,
    original: std::ops::Range<usize>,
    owner: String,
}

pub(crate) fn prepare_proposal(
    state: &AppState,
    path: &str,
    dsl: &str,
    expected: &crate::ai::agent_loop::Document,
    owner: &str,
) -> Result<PreparedProposal, Issue> {
    let input = {
        let inner = state.lock_inner();
        if !expected.matches_clip(&inner, owner) {
            return Err(stale_proposal());
        }
        ClipInput::capture(&inner).ok_or_else(stale_proposal)?
    };
    let (next, original) =
        targets::replacement_in_session(&input.document, &input.source, path, dsl)?;
    Ok(PreparedProposal {
        input,
        next,
        original,
        owner: owner.to_owned(),
    })
}

fn stale_proposal() -> Issue {
    Issue::refusal("clip.stale", "The project changed during approval.")
}

impl PreparedProposal {
    pub(crate) fn original_text(&self) -> String {
        self.input.source[self.original.clone()].to_owned()
    }

    pub(crate) fn apply(
        self,
        state: &AppState,
        expected: &crate::ai::agent_loop::Document,
    ) -> Result<crate::ai::agent_loop::Edited, String> {
        use crate::ai::agent_loop::{Document, Edited};
        let Self {
            mut input,
            next,
            owner,
            ..
        } = self;
        let warnings = WarningPage::clip_edit(&next.warnings);
        let playback_gap = next.document.playback_gap.clone();
        let mut inner = state.lock_inner();
        if expected.transaction_id.is_none() || !expected.matches_clip(&inner, &owner) {
            return Err(stale_proposal().message);
        }
        // The turn opens its batch only after approval. The original stamp
        // still checks the document, source, revision and epoch at commit.
        if input.stamp.transaction.is_none() {
            input.stamp.transaction = expected.transaction_id;
        }
        let base = crate::commands::DocumentBase::capture(&inner);
        let previous = input
            .commit(&mut inner, next, &owner, CommitMode::Source)
            .map_err(|error| error.message)?;
        Ok(Edited {
            document: Document::capture(&inner),
            warnings,
            playback_gap,
            changes: previous
                .as_ref()
                .and_then(|previous| clip_changes(&inner, previous)),
            clip_edit: previous
                .and_then(|previous| ScopedClipEdit::capture(base, previous, &inner)),
        })
    }
}

#[cfg(test)]
pub(crate) fn apply_proposal(
    state: &AppState,
    path: &str,
    dsl: &str,
    expected: &crate::ai::agent_loop::Document,
    owner: &str,
) -> Result<crate::ai::agent_loop::Edited, String> {
    prepare_proposal(state, path, dsl, expected, owner)
        .map_err(|error| error.message)?
        .apply(state, expected)
}
