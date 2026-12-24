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
mod projection;
pub(crate) use projection::TOO_LARGE as RESULT_TOO_LARGE;

mod targets;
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
        }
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
            | AudioReferenceAttach
            | AudioClipTransients
            | ImportAlignedStems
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

pub(crate) fn dispatch_with_changes(
    state: &AppState,
    id: ToolId,
    args: &Value,
    caller: &str,
    attach_changes: bool,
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
            | ToolId::ClipOperation
            | ToolId::Undo
            | ToolId::Redo
    ) {
        return None;
    }
    let expected = RevisionGuard::decode(id, args)
        .ok()
        .and_then(|g| g.expected());
    Some(execute(state,inner,id,args,caller,expected,attach_changes).unwrap_or_else(|error|json!({
        "ok":false,"valid":false,"code":error.code,"error":error.message,"diagnostic":error,"skill":"dsl-subtree-paths",
        "expected_revision":expected,"actual_revision":state.lock_inner().revision,"path":args["path"],"placement_id":args["placement_id"]
    }).into()))
}

fn execute(
    state: &AppState,
    mut inner: std::sync::MutexGuard<'_, AppStateInner>,
    id: ToolId,
    args: &Value,
    caller: &str,
    expected: Option<u64>,
    attach_changes: bool,
) -> Result<Dispatched, Issue> {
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
        ToolId::Undo | ToolId::Redo => {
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

    let mut created_targets = None;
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
            input.stage_replacement(&args.path, &args.dsl)?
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
                args.after.as_deref(),
                &args.dsl,
            )?;
            created_targets = Some(created);
            candidate
        }
        ToolId::ClipOperation => {
            let request = ClipOperation::decode(args).map_err(invalid)?;
            request.check(input.stamp.revision, input.stamp.epoch, provisional_edit)?;
            let operation = request.placement_operation(&input.document.project)?;
            let session = input.document.session.take();
            match operation.stage(
                std::mem::take(&mut input.document.project),
                session.as_ref(),
                &input.source,
            )? {
                PlacementEdit::Prepared(next) => *next,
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
    let mode = if id == ToolId::ClipOperation {
        CommitMode::Structured
    } else {
        CommitMode::Source
    };
    let base = crate::commands::DocumentBase::capture(&inner);
    let previous = input.commit(&mut inner, next, caller, mode)?;
    let mut receipt = MutationReceipt::of(&inner);
    receipt.path = args["path"].as_str().filter(|_| id == ToolId::ProjectEdit);
    receipt.publish = previous.is_some() && inner.transaction.is_none();
    receipt.warnings = warnings;
    receipt.placement_id = args["placement_id"]
        .as_u64()
        .filter(|_| id == ToolId::ClipOperation);
    receipt.created = created_targets;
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
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created: Option<Vec<targets::Hit>>,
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
            path: None,
            created: None,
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
