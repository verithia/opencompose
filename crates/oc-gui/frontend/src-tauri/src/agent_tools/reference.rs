//! Read-only production references; no project state or GUI is required.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::tool_registry::ToolId;
use crate::tool_registry::arguments::{ArgumentError, ToolArguments, empty_arguments};

empty_arguments! { ListSkillsArgs => ListSkills }

#[derive(Debug, Deserialize, JsonSchema)]
/// Read one skill body by exact id from list_skills. For id production-curriculum, pass topic to get a genre, scene, or technique exercise, or omit it to browse fields. Returns Markdown and referenced panel tools.
pub struct ReadSkillArgs {
    /// Exact skill id from list_skills
    pub id: String,
    /// Optional for production-curriculum only. Field, genre, scene, or production technique
    pub topic: Option<String>,
}
impl ToolArguments for ReadSkillArgs {
    const ID: ToolId = ToolId::ReadSkill;
}

#[derive(Debug)]
/// Decoded request for reference-material tools.
pub enum Request {
    List(ListSkillsArgs),
    Read(ReadSkillArgs),
}
impl Request {
    /// Decode a tool call into a request.
    pub fn decode(id: ToolId, args: &Value) -> Option<Result<Self, ArgumentError>> {
        match id {
            ListSkillsArgs::ID => Some(ListSkillsArgs::decode(args).map(Self::List)),
            ReadSkillArgs::ID => Some(ReadSkillArgs::decode(args).map(Self::Read)),
            _ => None,
        }
    }
}
/// Execute a decoded reference request.
pub fn execute(request: Request) -> Result<Value, String> {
    match request {
        Request::List(_) => Ok(crate::ai::skills::list_value()),
        Request::Read(args) => crate::ai::skills::read_value(&args.id, args.topic.as_deref()),
    }
}
/// Decode and execute one reference call.
pub fn dispatch(id: ToolId, args: &Value) -> Option<Result<Value, String>> {
    Request::decode(id, args)
        .map(|request| request.map_err(|error| error.to_string()).and_then(execute))
}

/// A shared recipe may mention score operations or tools switched off for
/// this conversation. Restrict the returned copy, never the stored skill.
pub(crate) fn scope_clip_skill(skill: &mut Value, selection: Option<&[String]>) {
    let tools = crate::agent_tools::clips::panel_tools(selection, true);
    let names = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    filter_clip_tools(skill, &names);
}

/// The terminal has no panel-local subtree editor. Supply instructions
/// only for the tools admitted by this conversation and host.
pub(crate) fn terminal_clip_skill(skill: &mut Value, names: &std::collections::BTreeSet<&str>) {
    if skill["id"] == "diagnose-a-sound"
        && let Some(body) = skill["body"].as_str()
        && let Some((shared, paired)) = body.split_once("## Paired playback in the panel\n")
        && let Some((_, finish)) = paired.split_once("## Finish the decision\n")
    {
        skill["body"] = Value::String(format!("{shared}## Finish the decision\n{finish}"));
    }
    if skill["id"] == "dsl-subtree-paths" {
        if let Some(body) = skill["body"].as_str() {
            let mut text = body
                .split("## Change one use")
                .next()
                .unwrap_or_default()
                .to_owned();
            if names.contains("query") {
                text.push_str("Use query with op placements or events and a selector. Page with document_start, expected_revision and expected_content_epoch from the first reply.\n");
                if names.contains("edit") {
                    text.push_str("Use edit on the same base and selector for transform_notes or transform_points. A definition affects all uses. To isolate one repeat, use placement(id).pass(n) with make_unique: true. Use transform.readback_selector from the committed receipt to query the new placement.\n");
                }
            }
            if names.contains("clip_operation") {
                text.push_str("Use clip_operation with placement_id, expected_revision and expected_content_epoch. Use mute or unmute for one placement, including its repeats. Choose move with track_id and start, trim with edge and position, or make_unique with a fresh name. Duplicate advances by the full repeated length unless delta_quarters is set. After a split or duplicate use readback_selector for the new placement. Refresh IDs after reopening.\n");
            }
            if names.contains("project_validate") {
                text.push_str("Validate the replacement path and dsl with project_validate.\n");
            }
            if names.contains("project_edit") {
                if names.contains("project_extract") {
                    text.push_str("For project_edit pass path, dsl, expected_revision and the base returned by project_extract.\n");
                }
                if names.contains("project_dsl") {
                    text.push_str("Alternatively, pass the exact project_dsl text as expected_dsl. Choose one form per call.\n");
                }
                if let Some(tools) = skill["tools"].as_array_mut() {
                    tools.push(serde_json::json!("project_edit"));
                    if names.contains("project_dsl") {
                        tools.push(serde_json::json!("project_dsl"));
                    }
                }
            }
            skill["body"] = Value::String(text.trim_end().to_owned());
        }
        if let Some(tools) = skill["tools"].as_array_mut() {
            tools.retain(|tool| tool.as_str().is_some_and(|name| names.contains(name)));
        }
    }
    if names.contains("project_edit") {
        if let Some(tools) = skill["tools"].as_array_mut() {
            for tool in tools {
                if tool == "edit_subtree" {
                    *tool = serde_json::json!("project_edit");
                }
            }
        }
        if let Some(body) = skill["body"]
            .as_str()
            .filter(|body| body.contains("edit_subtree"))
        {
            skill["body"] = Value::String(body.replace("edit_subtree", "project_edit"));
        }
    }
    filter_clip_tools(skill, names);
}

fn filter_clip_tools(skill: &mut Value, names: &std::collections::BTreeSet<&str>) {
    let mut unavailable = std::collections::BTreeSet::new();
    if let Some(tools) = skill.get_mut("tools").and_then(Value::as_array_mut) {
        tools.retain(|tool| match tool.as_str() {
            Some(name) if names.contains(name) => true,
            Some(name) => {
                unavailable.insert(name.to_owned());
                false
            }
            None => false,
        });
    }
    if let Some(body) = skill["body"].as_str() {
        // A tool mentioned in prose can be absent from the frontmatter.
        for word in body.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')) {
            if !names.contains(word) && crate::tool_registry::is_panel_tool(word) {
                unavailable.insert(word.to_owned());
            }
        }
        if !unavailable.is_empty() {
            let skipped = unavailable.into_iter().collect::<Vec<_>>().join(", ");
            skill["body"] = Value::String(format!(
                "Clip project. Skip steps that require {skipped}. These tools are unavailable in this session.\n\n{body}"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clip_references_match_the_active_registry_and_preserve_score_copies() {
        let tools = crate::agent_tools::clips::panel_tools(None, true);
        let names = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        for skill in crate::ai::skills::list() {
            let mut result = dispatch(ToolId::ReadSkill, &json!({"id":skill.id}))
                .unwrap()
                .unwrap();
            let before = result.clone();
            filter_clip_tools(&mut result, &names);
            let remaining = result["tools"].as_array().unwrap();
            assert!(!remaining.is_empty(), "{}", skill.id);
            if matches!(
                skill.id.as_str(),
                "select-samples-by-role" | "route-groups-and-returns"
            ) {
                assert_eq!(before, result, "{}", skill.id);
                assert!(remaining.contains(&json!("audio_compare")));
            }
            for tool in before["tools"].as_array().unwrap() {
                assert_eq!(
                    remaining.contains(tool),
                    names.contains(tool.as_str().unwrap()),
                    "{}",
                    skill.id
                );
            }
        }
        let read = || {
            dispatch(ToolId::ReadSkill, &json!({"id":"dsl-subtree-paths"}))
                .unwrap()
                .unwrap()
        };
        let mut skill = read();
        skill["body"] = Value::String("Consult tracks_list.".into());
        scope_clip_skill(&mut skill, Some(&["dsl-edit".into()]));
        let tools = skill["tools"].as_array().unwrap();
        assert!(tools.contains(&json!("edit_subtree")));
        assert!(tools.contains(&json!("clip_operation")));
        assert!(!tools.contains(&json!("audition_range")));
        let body = skill["body"].as_str().unwrap();
        assert_eq!(body.matches("Skip steps").count(), 1);
        assert!(body.contains("audition_range, tracks_list"));
        assert!(
            read()["tools"]
                .as_array()
                .unwrap()
                .contains(&json!("audition_range"))
        );
    }

    #[test]
    fn terminal_instrument_skill_uses_the_external_subtree_payload() {
        let mut skill = dispatch(ToolId::ReadSkill, &json!({"id":"playable-instruments"}))
            .unwrap()
            .unwrap();
        let names = [
            "project_get",
            "project_extract",
            "project_validate",
            "project_edit",
            "devices_catalog",
            "audition_range",
        ]
        .into_iter()
        .collect();
        terminal_clip_skill(&mut skill, &names);

        let body = skill["body"].as_str().unwrap();
        assert!(body.contains("`project_edit` externally with `path`, `dsl`, `base`"));
        assert!(!body.contains("`new_dsl`"));
        let tools = skill["tools"].as_array().unwrap();
        assert!(tools.contains(&json!("project_edit")));
        assert!(!tools.contains(&json!("edit_subtree")));
        assert!(!tools.contains(&json!("presets_set_params")));
    }

    #[test]
    fn terminal_diagnosis_uses_retained_audio_and_omits_panel_paired_args() {
        let request = json!({"id":"diagnose-a-sound"});
        let original = dispatch(ToolId::ReadSkill, &request).unwrap().unwrap();
        let mut panel = original.clone();
        scope_clip_skill(&mut panel, None);
        assert!(
            panel["body"]
                .as_str()
                .unwrap()
                .contains("\"listening_only\":true")
        );

        let names = [
            "audio_compare",
            "audio_analyze",
            "audition_clip_source",
            "render_range",
        ]
        .into_iter()
        .collect();
        let mut terminal = original;
        terminal_clip_skill(&mut terminal, &names);
        let body = terminal["body"].as_str().unwrap();
        assert!(body.contains("retain_audio: true") && body.contains("source_render"));
        assert!(body.contains("## Finish the decision"));
        assert!(!body.contains("listening_only") && !body.contains("clip_sample_rate"));
        assert!(
            terminal["tools"]
                .as_array()
                .unwrap()
                .iter()
                .all(|tool| { tool.as_str().is_some_and(|name| names.contains(name)) })
        );
    }

    #[test]
    fn typed_reference_requests_preserve_external_optional_and_unknown_fields() {
        let args = ReadSkillArgs::decode(
            &json!({"id":"dsl-subtree-paths", "topic":null, "legacy_extension":true}),
        )
        .unwrap();
        assert!(args.topic.is_none());
        let body = execute(Request::Read(args)).unwrap();
        assert_eq!(body["id"], "dsl-subtree-paths");
        assert!(body["body"].as_str().is_some_and(|body| !body.is_empty()));
        let missing = ReadSkillArgs::decode(&json!({})).unwrap_err();
        assert_eq!(missing.tool, ToolId::ReadSkill);
        assert_eq!(
            missing.code,
            crate::tool_registry::arguments::ArgumentErrorCode::Missing
        );
        assert_eq!(missing.field.as_deref(), Some("id"));
        assert_eq!(missing.to_string(), "missing argument 'id'");
        let invalid = ReadSkillArgs::decode(&json!({"id":42})).unwrap_err();
        assert_eq!(
            invalid.code,
            crate::tool_registry::arguments::ArgumentErrorCode::InvalidType
        );
        assert_eq!(invalid.field.as_deref(), Some("id"));
        assert!(invalid.to_string().starts_with("argument 'id': "));
        assert!(ReadSkillArgs::decode(&json!({"id":42})).is_err());
        assert!(ReadSkillArgs::decode(&json!({"id":"dsl-subtree-paths", "topic":42})).is_err());
        let topic = dispatch(
            ToolId::ReadSkill,
            &json!({"id":"production-curriculum", "topic":"Singeli"}),
        )
        .unwrap()
        .unwrap();
        assert_eq!(topic["title"], "Singeli");
        assert!(
            dispatch(
                ToolId::ReadSkill,
                &json!({"id":"writing-notes", "topic":"Singeli"})
            )
            .unwrap()
            .is_err()
        );
    }

    #[test]
    fn no_argument_reference_requests_keep_legacy_payload_compatibility() {
        for payload in [Value::Null, json!([]), json!({"ignored":true})] {
            assert!(
                dispatch(ToolId::ListSkills, &payload)
                    .unwrap()
                    .unwrap()
                    .is_array()
            );
        }
        assert!(dispatch(ToolId::TransportPlay, &json!({})).is_none());
    }

    #[test]
    fn panel_schema_stays_strict_while_external_decoder_keeps_legacy_extensions() {
        let spec = crate::tool_registry::panel_tool("read_skill").unwrap();
        for invalid in [
            json!({"id":"dsl-subtree-paths", "topic":null}),
            json!({"id":"dsl-subtree-paths", "legacy_extension":true}),
        ] {
            assert!(crate::tool_registry::validate_args(&spec, &invalid).is_err());
            assert!(ReadSkillArgs::decode(&invalid).is_ok());
        }
        assert_eq!(
            spec.schema,
            crate::tool_registry::arguments::schema::<ReadSkillArgs>()
        );
    }
}
