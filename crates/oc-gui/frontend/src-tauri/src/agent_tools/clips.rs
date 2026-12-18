//! Clip workspace tools delegate complete proposals and placement gestures
//! to the same staged publication as the desktop editor.
use super::warnings::WarningPage;
use crate::{
    state::{
        AppState, AppStateInner, UndoEdit, UndoScope,
        clip_document::{Candidate, ClipDocument, ClipSession, Issue, PlaybackGap},
    },
    tool_registry::{
        ToolId,
        arguments::{ProjectRevision, RevisionGuard, ToolArguments, typed_arguments},
    },
};
use oc_dsl::{
    authored::{
        self,
        ops::{Boundary, Edit, Editor, Scope},
    },
    position::{PositionContext, parse_position},
};
use serde_json::{Value, json};

mod inspect;
mod projection;
pub(crate) use projection::TOO_LARGE as RESULT_TOO_LARGE;

mod splice;
mod targets;
pub(crate) use splice::{MixOwner, copy_control_targets, mix_patch, mix_property};
pub(crate) use splice::{
    append_definitions, append_placement, insert_track, isolate, labels, set_mute, track_metadata,
};
pub(crate) use targets::TargetIndex;
#[cfg(test)]
pub(crate) use targets::{BEFORE_WALK, WALKS};

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Move,
    MakeUnique,
    Mute,
    Unmute,
    Trim,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Start,
    End,
}

fn action_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
    <Action as schemars::JsonSchema>::json_schema(generator)
}

fn edge_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
    <Edge as schemars::JsonSchema>::json_schema(generator)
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
        /// Placement boundary for trim.
        #[serde(default)]
        #[schemars(schema_with="edge_schema")]
        pub edge:Option<Edge>,
        /// Project position of the trimmed boundary, such as 3:1.
        pub position:Option<String>,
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

/// A repeated mute has no candidate to lower, install or journal.
pub(crate) enum PlacementEdit {
    Prepared(Box<Candidate>),
    Unchanged(Vec<Issue>),
}

impl PlacementEdit {
    fn prepared(next: Candidate) -> Self {
        Self::Prepared(Box::new(next))
    }

    #[cfg(test)]
    pub(crate) fn into_candidate(self) -> Candidate {
        match self {
            Self::Prepared(next) => *next,
            Self::Unchanged(_) => panic!("expected a changed placement"),
        }
    }
}

impl ClipOperation {
    pub(crate) fn capture(
        &self,
        inner: &AppStateInner,
    ) -> Result<(authored::Project, crate::state::clip_document::EditSource), Issue> {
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
        Ok((
            project.clone(),
            crate::state::clip_document::EditSource::capture(inner),
        ))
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

    #[cfg(test)]
    pub(crate) fn stage(
        &self,
        project: authored::Project,
        source: &str,
    ) -> Result<Candidate, Issue> {
        self.stage_with::<Deferred>(project, None, source)
            .map(PlacementEdit::into_candidate)
    }

    /// Stage against the installed document, reusing its identity walk.
    pub(crate) fn stage_in_session(
        &self,
        project: authored::Project,
        session: Option<&ClipSession>,
        source: &str,
    ) -> Result<PlacementEdit, Issue> {
        self.stage_with::<Deferred>(project, session, source)
    }

    pub(crate) fn stage_with<P: PreviewPath>(
        &self,
        mut project: authored::Project,
        session: Option<&ClipSession>,
        source: &str,
    ) -> Result<PlacementEdit, Issue> {
        let proof = session.map(|session| &**session);
        let id = authored::PlacementId(self.placement_id);
        let at = |text| {
            parse_position(text, PositionContext::Project, Some(&project.properties()))
                .map_err(|error| Issue::refusal("clip.position", error.to_string()))
        };
        let op = match (
            &self.action,
            self.track_id,
            &self.start,
            &self.name,
            &self.edge,
            &self.position,
        ) {
            (Action::Move, Some(track), Some(start), None, None, None) => Edit::Move {
                id,
                to: authored::TrackId(track),
                start: at(start)?,
                scope: Scope::Single,
            },
            (Action::Trim, None, None, None, Some(edge), Some(position)) => {
                let position = at(position)?;
                Edit::TrimBoundary {
                    id,
                    boundary: match edge {
                        Edge::Start => Boundary::Start(position),
                        Edge::End => Boundary::End(position),
                    },
                }
            }
            (Action::Mute | Action::Unmute, None, None, None, None, None) => {
                let muted = matches!(self.action, Action::Mute);
                let local = session.filter(|session| {
                    P::LOCAL
                        && session.last_id_for(&project).is_some()
                        && session.readback(source).is_some()
                });
                let (row, slot) =
                    ClipSession::placement_slot(local, &project, id).ok_or_else(splice::missing)?;
                let placement = &project.tracks[row].placements[slot];
                if placement.muted == muted {
                    if let Some(warnings) = local.and_then(ClipSession::installed_warnings) {
                        return Ok(PlacementEdit::Unchanged(warnings));
                    }
                    return Candidate::from_splice(project, source.to_owned())
                        .map(PlacementEdit::prepared);
                }
                project.tracks[row].make_mut().placements[slot].muted = muted;
                project.revision = project.revision.checked_add(1).ok_or_else(|| {
                    Issue::refusal("clip.operation", "Placement revision overflow.")
                })?;
                let text = set_mute(
                    source,
                    local.and_then(|s| s.readback(source)),
                    row,
                    slot,
                    muted,
                )?;
                if let Some(session) = local
                    && let Some(next) =
                        Candidate::from_track_patch(&project, session, &text, row, Some(slot))
                {
                    return Ok(PlacementEdit::prepared(next));
                }
                return Candidate::from_splice_reusing(project, proof, text.render(source))
                    .map(PlacementEdit::prepared);
            }
            (Action::MakeUnique, None, None, Some(name), None, None) => Edit::MakeClipUnique {
                id,
                name: name.clone(),
            },
            _ => {
                return Err(Issue::refusal(
                    "clip.arguments",
                    "Supply track_id and start for move, edge and position for trim, or name for make_unique. Mute and unmute take no other action fields.",
                ));
            }
        };
        let editor = Editor::with_proof(project, 1, proof).map_err(Issue::from)?;
        let mut gesture = editor.begin();
        gesture.push(op).map_err(Issue::from)?;
        if P::LOCAL
            && matches!(self.action, Action::Move | Action::Trim)
            && let Some(session) = session
            && let Some(next) = self.local_placement(&editor, &gesture, session, source, id)
        {
            return Ok(PlacementEdit::prepared(next));
        }
        let index = |doc: &authored::Project| {
            doc.tracks
                .iter()
                .flat_map(|row| &row.placements)
                .position(|placement| placement.id == id)
                .ok_or_else(splice::missing)
        };
        P::preview(&editor, &gesture, proof, |next, canonical| {
            // Resolve source ordinals only after the typed operation has
            // accepted the target. Invalid IDs are operation errors.
            let before = index(editor.project())?;
            match self.action {
                Action::Move => splice::move_placement(source, canonical, before, index(next)?),
                Action::Trim => splice::trim_placement(source, editor.project(), canonical, before),
                Action::MakeUnique => {
                    isolate(&authored::parse_document(source)?, canonical, before)
                }
                Action::Mute | Action::Unmute => Err(splice::missing()),
            }
        })
        .map(PlacementEdit::prepared)
    }

    fn local_placement(
        &self,
        editor: &Editor,
        gesture: &authored::ops::Gesture,
        session: &ClipSession,
        source: &str,
        id: authored::PlacementId,
    ) -> Option<Candidate> {
        let original = editor.project();
        session.last_id_for(original)?;
        let readback = session.readback(source)?;
        let (row, slot) = ClipSession::placement_slot(Some(session), original, id)?;
        let before = &original.tracks[row].placements[slot];
        let staged = editor.defer_placement(gesture, session, row, slot).ok()??;
        let next = staged.project();
        if let Some(track) = self.track_id
            && track != original.tracks[row].id.0
        {
            let to = next.tracks.iter().position(|row| row.id.0 == track)?;
            let after = next.tracks[to].placements.last().filter(|p| p.id == id)?;
            let changes =
                splice::move_local_placement(readback, (row, slot), to, next, after).ok()?;
            return Candidate::from_pair_deferred(staged, session, original, row, to, changes);
        }
        let after = next.tracks.get(row)?.placements.get(slot)?;
        if after.id != before.id {
            return None;
        }
        let header = readback.placement_header(row, slot)?;
        let text = splice::edit_local_placement(
            source,
            &header,
            before,
            after,
            next,
            matches!(self.action, Action::Trim),
        )
        .ok()?;
        Candidate::from_local_deferred(staged, session, &text, row, slot)
    }
}

/// How a typed gesture becomes a checked candidate.
pub(crate) trait PreviewPath {
    const LOCAL: bool = false;
    fn preview(
        editor: &Editor,
        gesture: &authored::ops::Gesture,
        previous: Option<&authored::SessionProof>,
        edit: impl FnOnce(&authored::Project, &authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<Candidate, Issue>;
}

/// Validate the reopened edit once and defer the editor's validation to refusals.
pub(crate) struct Deferred;

impl PreviewPath for Deferred {
    const LOCAL: bool = true;

    fn preview(
        editor: &Editor,
        gesture: &authored::ops::Gesture,
        previous: Option<&authored::SessionProof>,
        edit: impl FnOnce(&authored::Project, &authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<Candidate, Issue> {
        Candidate::from_preview(editor, gesture, previous, edit)
    }
}

/// The complete editor path that validates before and after reopening.
#[cfg(test)]
pub(crate) struct Reference;

#[cfg(test)]
impl PreviewPath for Reference {
    fn preview(
        editor: &Editor,
        gesture: &authored::ops::Gesture,
        _: Option<&authored::SessionProof>,
        edit: impl FnOnce(&authored::Project, &authored::Document<'_>) -> Result<String, Issue>,
    ) -> Result<Candidate, Issue> {
        Candidate::from_preview_reference(editor, gesture, edit)
    }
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
    if id != ToolId::ProjectEdit {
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
        Some(DocumentBase {
            document_start: self.stamp.document_start,
            revision: self.stamp.revision,
            content_epoch: self.stamp.epoch,
            source_sha256: self.source.source_sha256()?,
        })
    }

    fn with_base(&self, mut result: Value) -> Value {
        if let Some(base) = self.document_base() {
            result["base"] = json!(base);
        }
        result
    }

    fn current(&self, inner: &AppStateInner) -> Result<(), Issue> {
        self.stamp.current(inner)
    }

    pub fn extract(&self, path: &str) -> Result<Value, Issue> {
        let readback = self
            .document
            .session
            .as_ref()
            .and_then(|s| s.readback(&self.source));
        let region = targets::locate(
            &self.document.project,
            &self.source,
            path,
            readback,
            self.document.session.as_ref(),
        )?;
        Ok(self.with_base(
            json!({"content_epoch":self.stamp.epoch,"revision":self.stamp.revision,"path":path,"owner":region.owner,
                  "dsl_text":self.source[region.bytes],"playback_gap":self.document.playback_gap}),
        ))
    }

    pub(crate) fn stage_replacement(&self, path: &str, dsl: &str) -> Result<Candidate, Issue> {
        targets::replacement_in_session(&self.document, &self.source, path, dsl)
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
    ) -> Result<bool, Issue> {
        self.check_publication(inner)?;
        if matches!(mode, CommitMode::Structured) {
            // current() above verified the live revision and content epoch
            // under the same lock. Keep source replacement available for repair.
            return inner
                .commit_playable_clip(next, edit(), inner.revision, Some(owner), PartialEq::eq)
                .map(|previous| previous.is_some());
        }
        inner
            .commit_clip(next, edit(), self.stamp.revision, Some(owner))
            .map(|previous| previous.is_some())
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
            if id == ToolId::Undo {
                inner.undo_step()
            } else {
                inner.redo_step()
            }
            .map_err(denied)?;
            return Ok(json!(MutationReceipt::of(&inner)));
        }
        _ => {}
    };
    if id == ToolId::ProjectGet {
        let request = query::GetArgs::decode(args).map_err(invalid)?;
        let view = request.check(inner.revision, inner.content_epoch).map_err(|code| {
            Issue::refusal(code, "Read project_get with view summary and pass its revision and content_epoch to each page.")
        })?;
        if view != query::View::Full {
            return inspect::read(&inner, inner.authored.as_ref().unwrap(), view, &request);
        }
    }
    if id == ToolId::ProjectSearch {
        let args = SearchArgs::decode(args).map_err(invalid)?;
        let stamp = ClipStamp::capture(&inner);
        let targets = inner
            .authored
            .as_ref()
            .unwrap()
            .inspection_targets()
            .clone();
        drop(inner);
        let result = inspect::search(&targets, args, stamp.revision, stamp.epoch)?;
        stamp.current(&state.lock_inner())?;
        return Ok(result);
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
        return Ok(result);
    }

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
            return Ok(reply);
        }
        ToolId::ProjectEdit => {
            let args = EditArgs::decode(args).map_err(invalid)?;
            match (args.base, args.expected_dsl.as_deref()) {
                (Some(base), None) if input.document_base().as_ref() == Some(&base) => {}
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
        ToolId::ClipOperation => {
            let request = ClipOperation::decode(args).map_err(invalid)?;
            request.check(input.stamp.revision, input.stamp.epoch, provisional_edit)?;
            let session = input.document.session.take();
            match request.stage_in_session(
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
                    return Ok(json!(receipt));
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
    let changed = input.commit(&mut inner, next, caller, mode)?;
    let mut receipt = MutationReceipt::of(&inner);
    receipt.path = args["path"].as_str().filter(|_| id == ToolId::ProjectEdit);
    receipt.publish = changed && inner.transaction.is_none();
    receipt.warnings = warnings;
    receipt.placement_id = args["placement_id"]
        .as_u64()
        .filter(|_| id == ToolId::ClipOperation);
    Ok(json!(receipt))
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
        }
    }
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
    let next = input.stage_replacement(path, dsl).map_err(|e| e.message)?;
    let warnings = WarningPage::clip_edit(&next.warnings);
    let playback_gap = next.document.playback_gap.clone();
    let changes = next
        .document
        .local_changes_from(&input.document)
        .unwrap_or_else(|| {
            crate::state::clip_document::changes(&input.document.project, &next.document.project)
        });
    let mut inner = state.lock_inner();
    input
        .commit(&mut inner, next, owner, CommitMode::Source)
        .map_err(|error| error.message)?;
    Ok(Edited {
        document: Document::capture(&inner),
        warnings,
        playback_gap,
        changes: (!changes.is_empty()).then_some(changes),
    })
}
