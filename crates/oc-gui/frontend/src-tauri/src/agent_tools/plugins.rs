//! Typed arguments for the simple external-plugin tools.

use schemars::JsonSchema;
use serde::Deserialize;

use crate::tool_registry::ToolId;
use crate::tool_registry::arguments::ToolArguments;

#[derive(Debug, Deserialize, JsonSchema)]
/// Scan installed CLAP/VST2/VST3/AU plugins (metadata only). Set rescan=true to retry bundles an earlier scan quarantined.
pub struct PluginsScanArgs {
    #[schemars(
        description = "Set true to retry bundles an earlier scan quarantined; false reads the published inventory"
    )]
    pub rescan: Option<bool>,
}

impl ToolArguments for PluginsScanArgs {
    const ID: ToolId = ToolId::PluginsScan;
    const FIELD_ORDER: &'static [&'static str] = &["rescan"];
}

macro_rules! preset_tool {
    ($request:ident, $id:ident) => {
        #[derive(Debug, Deserialize, JsonSchema)]
        pub struct $request {
            #[schemars(description = "Preset name")]
            pub preset: String,
        }

        impl ToolArguments for $request {
            const ID: ToolId = ToolId::$id;
            const FIELD_ORDER: &'static [&'static str] = &["preset"];
        }
    };
}

preset_tool!(PluginsLoadArgs, PluginsLoad);
preset_tool!(PluginsOpenGuiArgs, PluginsOpenGui);
preset_tool!(PluginsCloseGuiArgs, PluginsCloseGui);
preset_tool!(PluginsHasGuiArgs, PluginsHasGui);

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PluginsParamsArgs {
    #[schemars(description = "Preset name")]
    pub preset: String,
    #[schemars(description = "Exact native parameter ID from a listing")]
    pub id: Option<u32>,
    #[schemars(
        description = "Task: attack, brightness, decay, ducking, glide, macro, sibilance, time or width"
    )]
    pub intent: Option<String>,
    #[schemars(description = "Case-insensitive name or module filter")]
    pub query: Option<String>,
    #[schemars(description = "Include reported read-only controls in the listing")]
    pub include_read_only: Option<bool>,
    #[schemars(description = "Page offset from next_offset")]
    pub offset: Option<usize>,
    #[schemars(description = "Entries per page, default 8, maximum 64")]
    pub limit: Option<usize>,
    #[schemars(description = "Expected revision for a further page")]
    pub expected_revision: Option<u64>,
    #[schemars(description = "Expected content epoch for a further page")]
    pub expected_content_epoch: Option<u64>,
}

impl ToolArguments for PluginsParamsArgs {
    const ID: ToolId = ToolId::PluginsParams;
    const FIELD_ORDER: &'static [&'static str] = &["preset"];
}

pub(crate) fn parameter_discovery(
    request: PluginsParamsArgs,
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<serde_json::Value, String> {
    use crate::device_catalog::discovery::{
        check_content_epoch, page_limit, parse_intent, validate_text,
    };
    let limit = page_limit(request.limit)?;
    validate_text([&request.intent, &request.query])?;
    let intent = request.intent.as_deref().map(parse_intent).transpose()?;
    let (revision, epoch, has_flags, cached) = {
        let inner = state.lock_inner();
        inner.check_revision(request.expected_revision)?;
        check_content_epoch(&inner, request.expected_content_epoch)?;
        (
            inner.revision,
            inner.content_epoch,
            inner.plugin_instances.contains_key(&request.preset)
                || inner.vst3_plugin_instances.contains_key(&request.preset),
            inner
                .plugin_param_cache
                .get(&request.preset)
                .map(<[_]>::to_vec),
        )
    };
    let (params, value_source) = if let Some(cached) = cached {
        (cached, "cached_readback")
    } else {
        (
            crate::commands::get_plugin_params(request.preset.clone(), state.clone())?,
            "readback",
        )
    };
    let inner = state.lock_inner();
    if (inner.revision, inner.content_epoch) != (revision, epoch) {
        return Err(
            "The project changed while reading plugin parameters. Read the first page again."
                .into(),
        );
    }
    drop(inner);
    let mut result = project_hosted_page(&request, &params, has_flags, intent, limit)?;
    result["preset"] = serde_json::json!(request.preset);
    result["revision"] = serde_json::json!(revision);
    result["content_epoch"] = serde_json::json!(epoch);
    result["value_source"] = serde_json::json!(value_source);
    Ok(result)
}

fn project_hosted_page(
    request: &PluginsParamsArgs,
    params: &[oc_host::clap_instance::PluginParam],
    has_flags: bool,
    intent: Option<oc_device_schema::discovery::Intent>,
    limit: usize,
) -> Result<serde_json::Value, String> {
    let query = request.query.as_deref().unwrap_or_default().to_lowercase();
    let mut ranked: Vec<_> = params
        .iter()
        .filter_map(|param| {
            let writable = has_flags.then(|| param.writable());
            let name = param.name.to_lowercase();
            let module = param.module.to_lowercase();
            if let Some(id) = request.id {
                if id != param.id {
                    return None;
                }
            } else if (!request.include_read_only.unwrap_or_default()
                && has_flags
                && (!param.visible() || writable == Some(false)))
                || (!name.contains(&query) && !module.contains(&query))
            {
                return None;
            }
            let relevance = intent.map_or(0, |intent| {
                intent.relevance(&name).max(intent.relevance(&module))
            });
            Some((std::cmp::Reverse(relevance), param, writable))
        })
        .collect();
    if request.id.is_some() && ranked.is_empty() {
        return Err("The plugin did not report this native parameter ID.".into());
    }
    ranked.sort_unstable_by_key(|(relevance, param, writable)| {
        (*writable == Some(false), *relevance, param.id)
    });
    #[derive(serde::Serialize)]
    struct Control<'a> {
        #[serde(flatten)]
        parameter: &'a oc_host::clap_instance::PluginParam,
        writable: Option<bool>,
    }
    let controls: Vec<_> = ranked
        .into_iter()
        .map(|(_, parameter, writable)| Control {
            parameter,
            writable,
        })
        .collect();
    crate::device_catalog::discovery::bounded_page(
        &controls,
        request.offset.unwrap_or_default(),
        limit,
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Capture plugin state into the project (embedded) or a sidecar file.
pub struct PluginsSaveStateArgs {
    #[schemars(description = "Preset name")]
    pub preset: String,
    #[schemars(description = "embedded | file")]
    pub mode: String,
    #[schemars(description = "Sidecar path when mode=file")]
    pub path: Option<String>,
}

impl ToolArguments for PluginsSaveStateArgs {
    const ID: ToolId = ToolId::PluginsSaveState;
    const FIELD_ORDER: &'static [&'static str] = &["preset", "mode", "path"];
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Return the per-format program capability table: which formats expose a native program list and which selection mechanisms are available. Data only; never loads a plugin.
pub struct PluginsProgramCapabilitiesArgs {}

impl ToolArguments for PluginsProgramCapabilitiesArgs {
    const ID: ToolId = ToolId::PluginsProgramCapabilities;
}

#[derive(Debug, Deserialize, JsonSchema)]
/// List a preset's programs. VST3 plugins expose their own list; other formats return an empty list with the capability that says so. Loads a temporary instance when none is live.
pub struct PluginsProgramsArgs {
    #[schemars(description = "Preset name")]
    pub preset: String,
}

impl ToolArguments for PluginsProgramsArgs {
    const ID: ToolId = ToolId::PluginsPrograms;
    const FIELD_ORDER: &'static [&'static str] = &["preset"];
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Read a preset's current CLAP/VST2/VST3/AU/LV2 state as a portable value: state_hex, bytes, sha256 and truncated. The blob is capped at max_bytes (default 262144, ceiling 3145728); over the cap state_hex is null and truncated is true, never a fragment. Hand the value to `plugins_apply_state`. Loads a temporary AU/VST3/VST2/LV2 instance when the preset is not loaded; a CLAP preset must be loaded first.
pub struct PluginsReadStateArgs {
    #[schemars(description = "Preset name")]
    pub preset: String,
    #[schemars(range(min = 1, max = 3145728))]
    #[schemars(description = "Optional inline cap in encoded bytes (default 262144)")]
    pub max_bytes: Option<u32>,
}

impl ToolArguments for PluginsReadStateArgs {
    const ID: ToolId = ToolId::PluginsReadState;
    const FIELD_ORDER: &'static [&'static str] = &["preset"];
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Write a plugin state value (from `plugins_read_state` or a saved envelope) into the preset. Verifies the envelope's format, plugin identity, version and SHA-256 before writing, clears any state_file and pushes one PluginState undo entry, so the next render uses the applied state.
pub struct PluginsApplyStateArgs {
    #[schemars(description = "Preset name")]
    pub preset: String,
    #[schemars(description = "Hex state envelope from plugins_read_state")]
    pub state_hex: String,
}

impl ToolArguments for PluginsApplyStateArgs {
    const ID: ToolId = ToolId::PluginsApplyState;
    const FIELD_ORDER: &'static [&'static str] = &["preset", "state_hex"];
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Select one program and write its state into the project (embedded by default, or a verified sidecar file). Uses the plugin's program data where available; pass state_file to select a program by state when it is not. Honours the project revision guard and the plugin-state undo scope.
pub struct PluginsSelectProgramArgs {
    #[schemars(description = "Preset name")]
    pub preset: String,
    #[schemars(description = "Program index from plugins_programs; use alone")]
    pub index: Option<u32>,
    #[schemars(description = "Program name from plugins_programs; use alone")]
    pub name: Option<String>,
    #[schemars(description = "State blob for the state-injection fallback; use alone")]
    pub state_file: Option<String>,
    #[schemars(description = "embedded | file (default embedded)")]
    pub mode: Option<String>,
    #[schemars(description = "Sidecar path when mode=file")]
    pub path: Option<String>,
}

impl ToolArguments for PluginsSelectProgramArgs {
    const ID: ToolId = ToolId::PluginsSelectProgram;
    const FIELD_ORDER: &'static [&'static str] =
        &["preset", "index", "name", "state_file", "mode", "path"];
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hosted_discovery_ranks_mixed_case_metadata_with_stable_ids() {
        use oc_host::clap_instance::PluginParam;
        let parameter = |id, name: &str, module: &str, writable| PluginParam {
            id,
            name: name.into(),
            module: module.into(),
            min: 0.,
            max: 1.,
            default: 0.,
            current: 0.4,
            display: "40%".into(),
            flags: PluginParam::access_flags(writable, writable, false, false),
        };
        let inventory = [
            parameter(31, "Unrelated", "Oscillator", true),
            parameter(42, "Bright", "MACRO Group", true),
            parameter(2, "MACRO meter", "Macro", false),
            parameter(18, "MaCrO A", "Performance", true),
        ];
        let request =
            PluginsParamsArgs::decode(&json!({"preset":"lead","intent":"macro"})).unwrap();
        let ranked = project_hosted_page(
            &request,
            &inventory,
            true,
            Some(oc_device_schema::discovery::Intent::Macro),
            1,
        )
        .unwrap();
        assert_eq!(ranked["controls"][0]["id"], 18);
        assert_eq!(ranked["next_offset"], 1);
        assert_eq!(ranked["total"], 3);
        let exact = PluginsParamsArgs::decode(&json!({"preset":"lead","id":2})).unwrap();
        let result = project_hosted_page(&exact, &inventory, true, None, 1).unwrap();
        assert_eq!(result["controls"][0]["writable"], false);
        assert_eq!(result["controls"][0]["display"], "40%");
    }

    #[test]
    fn typed_plugin_state_cap_decodes_an_optional_size() {
        let capped =
            PluginsReadStateArgs::decode(&json!({"preset": "lead", "max_bytes": 1024})).unwrap();
        assert_eq!(capped.preset, "lead");
        assert_eq!(capped.max_bytes, Some(1024));
        let uncapped = PluginsReadStateArgs::decode(&json!({"preset": "lead"})).unwrap();
        assert!(uncapped.max_bytes.is_none());
        assert!(PluginsReadStateArgs::decode(&json!({"preset": 1})).is_err());
    }
}
