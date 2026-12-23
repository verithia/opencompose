//! Read-only typed project inspection, context, validation and DSL comparison.

use crate::commands;
use crate::state::AppState;
use crate::tool_registry::ToolId;
use crate::tool_registry::arguments::{
    ArgumentError, ToolArguments, empty_arguments, typed_arguments,
};
use serde_json::{Value, json};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum View {
    Full,
    Summary,
    Targets,
    Placements,
    ActiveRange,
    CoincidentTriggers,
    Instruments,
    Outputs,
    Routes,
    Events,
    Automation,
    Points,
}

fn view_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
    <View as schemars::JsonSchema>::json_schema(generator)
}

#[derive(Debug, Default, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "view_schema")]
    pub view: Option<View>,
    /// Revision returned by summary. Required on every page.
    pub expected_revision: Option<u64>,
    /// Content epoch returned by summary. Required on every page, including inside a batch.
    pub expected_content_epoch: Option<u64>,
    /// Optional owner ID. Track for placements/active_range, clip for instruments or points, instrument for events, instrument or sample clip or bus for outputs and routes.
    pub owner_id: Option<u64>,
    /// Optional 1-indexed inclusive start bar for active_range, coincident_triggers, or placements.
    #[schemars(range(min = 1))]
    pub start_bar: Option<u32>,
    /// Optional 1-indexed exclusive end bar for active_range, coincident_triggers, or placements.
    #[schemars(range(min = 2))]
    pub end_bar: Option<u32>,
    /// Zero-based offset in the filtered result. Continue with next_offset.
    pub offset: Option<u32>,
    /// Maximum rows on a page. Defaults to 20. The byte budget may return fewer.
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<u32>,
}

impl ToolArguments for GetArgs {
    const ID: ToolId = ToolId::ProjectGet;

    fn decode(value: &Value) -> Result<Self, ArgumentError> {
        // The original no-argument HTTP tool accepts non-object payloads.
        if !value.is_object() {
            return Ok(Self::default());
        }
        <Self as serde::Deserialize>::deserialize(value)
            .map_err(|error| ArgumentError::decode::<Self>(value, error))
    }
}

impl View {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Summary => "summary",
            Self::Targets => "targets",
            Self::Placements => "placements",
            Self::ActiveRange => "active_range",
            Self::CoincidentTriggers => "coincident_triggers",
            Self::Instruments => "instruments",
            Self::Outputs => "outputs",
            Self::Routes => "routes",
            Self::Events => "events",
            Self::Automation => "automation",
            Self::Points => "points",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CheckError {
    pub(super) code: &'static str,
    pub(super) message: String,
}

impl std::fmt::Display for CheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<CheckError> for String {
    fn from(error: CheckError) -> Self {
        error.message
    }
}

impl GetArgs {
    pub(super) fn check(&self, revision: u64, epoch: u64) -> Result<View, CheckError> {
        let view = self.view.unwrap_or(View::Full);
        let page = !matches!(view, View::Full | View::Summary);
        if page && (self.expected_revision.is_none() || self.expected_content_epoch.is_none()) {
            return Err(CheckError {
                code: "clip.revision_required",
                message: "Read project_get with view summary and pass its revision and content_epoch to each page.".into(),
            });
        }
        if self.expected_revision.is_some_and(|v| v != revision)
            || self.expected_content_epoch.is_some_and(|v| v != epoch)
        {
            return Err(CheckError {
                code: "clip.stale",
                message: "expected_revision or expected_content_epoch is stale; call project_get with view summary to refresh them.".into(),
            });
        }
        let range_view = matches!(
            view,
            View::ActiveRange | View::CoincidentTriggers | View::Placements
        );
        if !page && (self.limit.is_some() || self.offset.is_some()) {
            return Err(CheckError {
                code: "clip.arguments",
                message: format!(
                    "limit and offset are not valid for view {}; omit them or request a paged view.",
                    view.as_str()
                ),
            });
        }
        if !range_view && (self.start_bar.is_some() || self.end_bar.is_some()) {
            let field = match (self.start_bar.is_some(), self.end_bar.is_some()) {
                (true, true) => "start_bar and end_bar",
                (true, false) => "start_bar",
                (false, true) => "end_bar",
                (false, false) => unreachable!(),
            };
            return Err(CheckError {
                code: "clip.arguments",
                message: format!(
                    "{field} cannot be used with view {}; only active_range, coincident_triggers, and placements accept bar bounds.",
                    view.as_str()
                ),
            });
        }
        if self.start_bar == Some(0) {
            return Err(CheckError {
                code: "clip.arguments",
                message: "start_bar must be >= 1 (bars are 1-indexed).".into(),
            });
        }
        if self
            .end_bar
            .is_some_and(|end| end <= self.start_bar.unwrap_or(1))
        {
            return Err(CheckError {
                code: "clip.arguments",
                message: "end_bar must be greater than start_bar (1-indexed half-open [start_bar, end_bar)).".into(),
            });
        }
        if self.limit.is_some_and(|n| !(1..=50).contains(&n)) {
            return Err(CheckError {
                code: "clip.arguments",
                message: "limit must be between 1 and 50.".into(),
            });
        }
        if self.owner_id.is_some()
            && (!page
                || matches!(
                    view,
                    View::Targets | View::Automation | View::CoincidentTriggers
                ))
        {
            return Err(CheckError {
                code: "clip.arguments",
                message: format!(
                    "owner_id cannot be used with view {}; valid owner-filtered views are placements, active_range, instruments, outputs, routes, events, and points.",
                    view.as_str()
                ),
            });
        }
        Ok(view)
    }
}

/// Keep the general catalog complete and narrow bound clients to their reader.
pub(crate) fn scope_schema(tool: &mut Value, clips: bool) {
    match tool["name"].as_str() {
        Some("project_get") if !clips => {
            tool["description"] = json!(
                "Use view summary for revision and track count. Omit view for the full score snapshot."
            );
            let properties = &mut tool["inputSchema"]["properties"];
            properties["view"]["enum"] = json!([View::Full, View::Summary]);
            if let Some(fields) = properties.as_object_mut() {
                for key in ["owner_id", "start_bar", "end_bar", "offset", "limit"] {
                    fields.remove(key);
                }
            }
        }
        Some("project_search") => super::search::scope_schema(tool, clips),
        _ => {}
    }
}

empty_arguments! {
    DslArgs => ProjectDsl,
}
typed_arguments! {
    /// Build an AI editing context for a DSL path (project, track:bass, ...); path grammar is described by `read_skill dsl-subtree-paths`.
    pub struct ContextArgs => ProjectContext {
        #[schemars(schema_with = "crate::tool_registry::arguments::subtree_path_schema")]
        pub path: String,
        /// Optional user instruction
        pub instruction: Option<String>,
    }
    /// Build a context for generating a new track, phrase, or preset.
    pub struct GenerateContextArgs => ProjectGenerateContext {
        /// track | phrase | preset
        pub what: String,
        /// Optional user instruction
        pub instruction: Option<String>,
    }
    /// Validate a DSL replacement without applying it. In a clip project, inspect playback_gap separately from validity and verify media by rendering. Path grammar is described by `read_skill dsl-subtree-paths`.
    pub struct ValidateArgs => ProjectValidate {
        #[schemars(schema_with = "crate::tool_registry::arguments::subtree_path_schema")]
        pub path: String,
        /// Replacement DSL
        pub dsl: String,
        /// Read another warning page for this exact replacement using next_warning_offset.
        pub warning_offset: Option<u32>,
    }
    /// Extract a DSL subtree without changing the project; path grammar is described by `read_skill dsl-subtree-paths`.
    pub struct ExtractArgs => ProjectExtract {
        #[schemars(schema_with = "crate::tool_registry::arguments::subtree_path_schema")]
        pub path: String,
    }
    /// Line diff between two DSL strings.
    pub struct DiffArgs => ProjectDiff {
        /// Old DSL
        pub old_dsl: String,
        /// New DSL
        pub new_dsl: String,
    }
}

#[derive(Debug)]
/// Decoded request for project queries.
pub enum Request {
    Get(GetArgs),
    Dsl(DslArgs),
    Context(ContextArgs),
    GenerateContext(GenerateContextArgs),
    Validate(ValidateArgs),
    Extract(ExtractArgs),
    Diff(DiffArgs),
}
impl Request {
    /// Decode a tool call into a request.
    pub fn decode(id: ToolId, args: &Value) -> Result<Self, ArgumentError> {
        match id {
            GetArgs::ID => GetArgs::decode(args).map(Self::Get),
            DslArgs::ID => DslArgs::decode(args).map(Self::Dsl),
            ContextArgs::ID => ContextArgs::decode(args).map(Self::Context),
            GenerateContextArgs::ID => GenerateContextArgs::decode(args).map(Self::GenerateContext),
            ValidateArgs::ID => ValidateArgs::decode(args).map(Self::Validate),
            ExtractArgs::ID => ExtractArgs::decode(args).map(Self::Extract),
            DiffArgs::ID => DiffArgs::decode(args).map(Self::Diff),
            _ => Err(ArgumentError::wrong_tool(id)),
        }
    }
}

/// Execute a decoded project query.
pub fn execute(state: &AppState, request: Request) -> Result<Value, String> {
    match request {
        Request::Get(args) => {
            let inner = state.lock_inner();
            match args.check(inner.revision, inner.content_epoch)? {
                View::Full => {
                    let snapshot = commands::snapshot(&inner);
                    drop(inner);
                    serde_json::to_value(snapshot).map_err(|error| error.to_string())
                }
                View::Summary => Ok(json!({"workspace":"score", "view":"summary",
                    "revision":inner.revision, "content_epoch":inner.content_epoch,
                    "dirty":inner.dirty, "track_count":inner.project.tracks.len()})),
                _ => Err("Paging is only available for clip projects.".into()),
            }
        }
        Request::Dsl(_) => {
            let dsl = { state.lock_inner().dsl_source.clone() };
            Ok(json!({"dsl": dsl}))
        }
        Request::Context(args) => {
            let context = {
                let inner = state.lock_inner();
                oc_dsl::ai::build_context(
                    &inner.project,
                    &args.path,
                    &args.instruction.unwrap_or_default(),
                )?
            };
            serde_json::to_value(context).map_err(|error| error.to_string())
        }
        Request::GenerateContext(args) => {
            let context = {
                let inner = state.lock_inner();
                oc_dsl::ai::build_generate_context(
                    &inner.project,
                    &args.what,
                    &args.instruction.unwrap_or_default(),
                )?
            };
            serde_json::to_value(context).map_err(|error| error.to_string())
        }
        Request::Validate(args) => {
            let (result, revision, epoch) = {
                let inner = state.lock_inner();
                (
                    commands::validate_edit_in_project(&inner, args.dsl, args.path),
                    inner.revision,
                    inner.content_epoch,
                )
            };
            let mut reply =
                validation_page(result, args.warning_offset.unwrap_or_default() as usize);
            reply["revision"] = json!(revision);
            reply["content_epoch"] = json!(epoch);
            Ok(reply)
        }
        Request::Extract(args) => {
            let extracted = {
                let inner = state.lock_inner();
                oc_dsl::ops::extract(&inner.project, &args.path)?
            };
            serde_json::to_value(extracted).map_err(|error| error.to_string())
        }
        Request::Diff(args) => serde_json::to_value(commands::diff_dsl(args.old_dsl, args.new_dsl))
            .map_err(|error| error.to_string()),
    }
}

/// A validation answer keeps `valid`/`parsed_dsl` for existing readers and
/// carries `ok` so a caller that branches on it cannot read invalid as success.
/// An invalid answer also carries `error` (the `errors` joined with `"; "`) and,
/// when one explains it, the `skill` id with the prose `hint` that reads it, so a
/// caller that reads `error` sees the failure and its remedy.
pub(crate) fn validation_value(result: oc_dsl::ai::ValidationResult) -> Value {
    validation_page(result, 0)
}
fn validation_page(result: oc_dsl::ai::ValidationResult, offset: usize) -> Value {
    let mut payload = json!({
        "ok": result.valid,
        "valid": result.valid,
        "errors": result.errors,
        "parsed_dsl": result.parsed_dsl,
    });
    if !result.valid {
        let message = result.errors.join("; ");
        payload["error"] = json!(message);
        if let Some(skill) = crate::ai::skill_hints::for_message(&message) {
            payload["skill"] = json!(skill);
            payload["hint"] = json!(crate::ai::skill_hints::hint_text(skill));
        }
    }
    super::warnings::WarningPage::messages(&result.warnings, offset).attach(&mut payload);
    payload
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_registry::arguments::ArgumentErrorCode;

    fn query(state: &AppState, id: ToolId, args: Value) -> Value {
        execute(state, Request::decode(id, &args).unwrap()).unwrap()
    }

    #[test]
    fn project_queries_and_validation_leave_the_document_and_undo_unchanged() {
        let state = AppState::new();
        let before = serde_json::to_value(commands::snapshot(&state.lock_inner())).unwrap();
        let epoch = state.lock_inner().content_epoch;
        let undo = state.lock_inner().undo.undo_entries().len();
        let redo = state.lock_inner().undo.redo_entries().len();
        assert_eq!(query(&state, ToolId::ProjectGet, Value::Null), before);
        let summary = query(&state, ToolId::ProjectGet, json!({"view":"summary"}));
        assert_eq!(summary["workspace"], "score");
        assert_eq!(summary["revision"], before["revision"]);
        assert_eq!(summary["content_epoch"], epoch);
        assert!(summary.get("project").is_none());
        assert_eq!(
            query(&state, ToolId::ProjectDsl, json!({"ignored":true}))["dsl"],
            before["dsl_source"]
        );
        let context = query(
            &state,
            ToolId::ProjectContext,
            json!({"path":"project.properties", "instruction":"Inspect the tempo"}),
        );
        assert_eq!(context["user_instruction"], "Inspect the tempo");
        assert_eq!(context["edit_target"], "project.properties");
        assert!(context["dsl_context"].as_str().unwrap().contains("tempo"));
        let generated = query(
            &state,
            ToolId::ProjectGenerateContext,
            json!({"what":"track", "instruction":null}),
        );
        assert_eq!(generated["user_instruction"], "");
        let extracted = query(
            &state,
            ToolId::ProjectExtract,
            json!({"path":"project.properties"}),
        );
        assert!(extracted["dsl_text"].as_str().unwrap().contains("tempo"));
        let valid = query(
            &state,
            ToolId::ProjectValidate,
            json!({"path":"project.properties", "dsl":"tempo: 132"}),
        );
        assert_eq!(valid["ok"], true);
        assert_eq!(valid["valid"], true);
        assert_eq!(valid["revision"], before["revision"]);
        assert_eq!(valid["content_epoch"], epoch);
        let invalid = query(
            &state,
            ToolId::ProjectValidate,
            json!({"path":"doc", "dsl":"tempo: 132"}),
        );
        assert_eq!(invalid["ok"], false);
        assert_eq!(invalid["valid"], false);
        assert!(!invalid["errors"].as_array().unwrap().is_empty());
        assert!(
            invalid["error"]
                .as_str()
                .is_some_and(|message| !message.is_empty())
        );
        assert_eq!(
            serde_json::to_value(commands::snapshot(&state.lock_inner())).unwrap(),
            before
        );
        let inner = state.lock_inner();
        assert_eq!(inner.content_epoch, epoch);
        assert_eq!(inner.undo.undo_entries().len(), undo);
        assert_eq!(inner.undo.redo_entries().len(), redo);
    }

    #[test]
    fn typed_diff_returns_the_existing_dsl_comparison_shape() {
        let state = AppState::new();
        let old = "tempo: 120\n";
        let new = "tempo: 132\n";
        let diff = query(
            &state,
            ToolId::ProjectDiff,
            json!({"old_dsl":old, "new_dsl":new, "ignored":true}),
        );
        assert_eq!(diff["old_text"], old);
        assert_eq!(diff["new_text"], new);
        assert!(!diff["hunks"].as_array().unwrap().is_empty());
    }

    #[test]
    fn typed_query_failures_keep_the_tool_and_field_identity() {
        for (id, value, field, code) in [
            (
                ToolId::ProjectValidate,
                json!({}),
                "path",
                ArgumentErrorCode::Missing,
            ),
            (
                ToolId::ProjectValidate,
                json!({"path":"project.properties"}),
                "dsl",
                ArgumentErrorCode::Missing,
            ),
            (
                ToolId::ProjectDiff,
                json!({}),
                "old_dsl",
                ArgumentErrorCode::Missing,
            ),
            (
                ToolId::ProjectDiff,
                json!({"old_dsl":"a", "new_dsl":null}),
                "new_dsl",
                ArgumentErrorCode::InvalidType,
            ),
            (
                ToolId::ProjectContext,
                json!({"path":"project", "instruction":42}),
                "instruction",
                ArgumentErrorCode::InvalidType,
            ),
        ] {
            let error = Request::decode(id, &value).unwrap_err();
            assert_eq!(error.tool, id);
            assert_eq!(error.field.as_deref(), Some(field));
            assert_eq!(error.code, code);
        }
        assert!(Request::decode(ToolId::TransportPlay, &json!({})).is_err());
    }

    #[test]
    fn derived_query_schema_preserves_field_order_and_path_metadata() {
        let validate = crate::tool_registry::panel_tool("project_validate").unwrap();
        assert_eq!(validate.schema["required"], json!(["path", "dsl"]));
        assert_eq!(
            validate.schema["properties"]["path"]["description"],
            crate::tool_registry::arguments::SUBTREE_PATH_DESCRIPTION
        );
        let diff = crate::tool_registry::panel_tool("project_diff").unwrap();
        assert_eq!(diff.schema["required"], json!(["old_dsl", "new_dsl"]));
        let context = crate::tool_registry::panel_tool("project_context").unwrap();
        let external =
            json!({"path":"project.properties", "instruction":null, "legacy_extension":true});
        assert!(
            ContextArgs::decode(&external)
                .unwrap()
                .instruction
                .is_none()
        );
        assert!(crate::tool_registry::validate_args(&context, &external).is_err());
        assert!(GetArgs::decode(&json!(["legacy payload"])).is_ok());
        assert!(DslArgs::decode(&Value::Null).is_ok());
    }

    #[test]
    fn project_get_check_reports_specific_view_and_field_errors() {
        // Range bounds on `events` with valid stamps must name the rejected
        // fields, view, and valid views instead of asking for stamps.
        let events_range = GetArgs {
            view: Some(View::Events),
            expected_revision: Some(2),
            expected_content_epoch: Some(5),
            start_bar: Some(43),
            end_bar: Some(50),
            ..Default::default()
        };
        let err = events_range.check(2, 5).unwrap_err();
        assert_eq!(err.code, "clip.arguments");
        assert!(
            err.message.contains("start_bar and end_bar"),
            "{}",
            err.message
        );
        assert!(err.message.contains("events"), "{}", err.message);
        assert!(err.message.contains("active_range"), "{}", err.message);
        assert!(
            err.message.contains("coincident_triggers"),
            "{}",
            err.message
        );
        assert!(err.message.contains("placements"), "{}", err.message);
        assert!(
            !err.message.contains("expected_revision"),
            "{}",
            err.message
        );

        // Missing stamps vs stale stamps stay distinct.
        let missing = GetArgs {
            view: Some(View::Events),
            ..Default::default()
        };
        let err = missing.check(2, 5).unwrap_err();
        assert_eq!(err.code, "clip.revision_required");
        assert!(err.message.contains("summary"), "{}", err.message);

        let stale = GetArgs {
            view: Some(View::Events),
            expected_revision: Some(1),
            expected_content_epoch: Some(5),
            ..Default::default()
        };
        let err = stale.check(2, 5).unwrap_err();
        assert_eq!(err.code, "clip.stale");
        assert!(err.message.contains("stale"), "{}", err.message);

        // `owner_id` on `targets` names the rejected argument and view.
        let bad_owner = GetArgs {
            view: Some(View::Targets),
            expected_revision: Some(2),
            expected_content_epoch: Some(5),
            owner_id: Some(7),
            ..Default::default()
        };
        let err = bad_owner.check(2, 5).unwrap_err();
        assert_eq!(err.code, "clip.arguments");
        assert!(err.message.contains("owner_id"), "{}", err.message);
        assert!(err.message.contains("targets"), "{}", err.message);
    }
}
