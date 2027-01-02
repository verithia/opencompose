//! Terminal and desktop views of one versioned OpenSynth factory bank.

use std::{collections::HashMap, sync::LazyLock};

use oc_dsl::ast::ParamValue;
use oc_engine::preset::{PresetBackend, PresetLibrary, SoundPreset};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::agent_tools::device::DevicePresetsListArgs;

type Params = Vec<(String, Option<String>)>;

const TERMINAL_PRESET_USAGE: &str = "In an editable terminal clip session, insert the declaration with project_insert or replace a preset using project_extract and project_edit. The desktop panel can use edit_subtree. Keep the target name during replacement so existing references continue to resolve.";

#[derive(Deserialize)]
struct Bank {
    version: u32,
    init: Params,
    reset: Params,
    patches: Vec<Patch>,
}

#[derive(Deserialize)]
struct Patch {
    id: String,
    name: String,
    category: Option<String>,
    description: Option<String>,
    params: Params,
}

static BANK: LazyLock<Bank> = LazyLock::new(|| {
    let bank: Bank = serde_json::from_str(include_str!("../../src/data/openSynthFactory.json"))
        .expect("embedded OpenSynth factory bank");
    assert_eq!(bank.version, 1);
    bank
});

fn factory_id(patch: &Patch) -> String {
    format!("factory:{}", patch.id)
}

fn merged_factory_params(patch: &Patch) -> Vec<(&str, &str)> {
    let mut positions = HashMap::new();
    let mut values: Vec<(&str, Option<&str>)> = Vec::new();
    for (key, value) in BANK.init.iter().chain(&BANK.reset).chain(&patch.params) {
        let index = *positions.entry(key.as_str()).or_insert(values.len());
        if index == values.len() {
            values.push((key.as_str(), value.as_deref()));
        } else {
            values[index].1 = value.as_deref();
        }
    }
    values
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)))
        .collect()
}

fn lfo_division_for_sync_div(merged: &[(&str, &str)], key: &str) -> f64 {
    let prefix = key.strip_suffix(".sync_div").unwrap_or("lfo");
    let division_key = format!("{prefix}.division");
    merged
        .iter()
        .rev()
        .find(|(k, _)| *k == division_key)
        .and_then(|(_, v)| v.parse::<f64>().ok())
        .unwrap_or(2.0)
}

fn is_default_synth_value(
    key: &str,
    raw: &str,
    has_active_fx: bool,
    merged: &[(&str, &str)],
) -> bool {
    if key == "fx.count" {
        return !has_active_fx && raw.parse::<f64>().ok() == Some(0.0);
    }
    if key.starts_with("fx.") {
        return !has_active_fx;
    }
    if key.ends_with(".sync_div") {
        // Dropping `sync_div: 22` (1/4) is only equivalent when the fallback
        // `division` is also `2` (1/4); otherwise `sync_div` overrides it.
        return raw.parse::<f64>().ok() == Some(22.0)
            && (lfo_division_for_sync_div(merged, key) - 2.0).abs() <= 1e-12;
    }
    let Some(domain) = oc_device_schema::synth::numeric_domain(key) else {
        return false;
    };
    let Ok(parsed) = raw.parse::<f64>() else {
        return false;
    };
    parsed.is_finite() && (parsed - domain.default).abs() <= 1e-12
}

fn preset_source(patch: &Patch) -> String {
    let merged = merged_factory_params(patch);
    let has_active_fx = merged
        .iter()
        .rev()
        .find(|(key, _)| *key == "fx.count")
        .and_then(|(_, value)| value.parse::<f64>().ok())
        .is_some_and(|count| count > 0.0);
    let params = merged
        .iter()
        .filter(|(key, value)| !is_default_synth_value(key, value, has_active_fx, &merged))
        .map(|(key, value)| format!("{key}: {value}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "@preset {} | source: builtin, plugin: \"builtin.open_synth\"\n  params: {{{params}}}\n",
        json!(patch.name)
    )
}

fn format_ocp_param_value(value: &ParamValue) -> String {
    match value {
        ParamValue::Number(n) => format!("{n}"),
        ParamValue::Db(n) => format!("{n}dB"),
        ParamValue::Percentage(n) => format!("{n}%"),
        ParamValue::Frequency(n) => format!("{n}Hz"),
        ParamValue::Cents(n) => format!("{n}ct"),
        ParamValue::Time(n) => format!("{n}s"),
        ParamValue::String(s) => json!(s).to_string(),
        ParamValue::Bool(b) => b.to_string(),
        ParamValue::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(|n| format!("{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn user_preset_is_inlineable(preset: &SoundPreset) -> bool {
    if !preset.effects.is_empty() {
        return false;
    }
    let mut state_file: Option<&str> = None;
    for (key, value) in &preset.params {
        if key == "open_synth_state_file" {
            let ParamValue::String(path) = value else {
                return false;
            };
            if state_file.replace(path.as_str()).is_some() {
                return false;
            }
        } else if oc_synth::synth::is_project_asset_key(key) {
            return false;
        }
    }
    let Some(path) = state_file else {
        return true;
    };
    let state_param = vec![(
        "open_synth_state_file".to_owned(),
        ParamValue::String(path.to_owned()),
    )];
    // `PresetLibrary::save` always freezes a snapshot of the base `SynthPatch`
    // into `open_synth_state_file`. A user patch is safely inlineable as `.ocp`
    // text only when that frozen base is the unmodified default patch, so the
    // inline `preset.params` reproduce the full patch without external files.
    oc_synth::synth::load_project_patch(&state_param, None).is_ok_and(|base| {
        serde_json::to_value(&base).ok()
            == serde_json::to_value(oc_synth::synth::SynthPatch::default()).ok()
    })
}

fn user_preset_source(preset: &SoundPreset) -> String {
    let params = preset
        .params
        .iter()
        .filter(|(key, _)| !oc_synth::synth::is_project_asset_key(key))
        .map(|(key, value)| format!("{key}: {}", format_ocp_param_value(value)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "@preset {} | source: builtin, plugin: \"builtin.open_synth\"\n  params: {{{params}}}\n",
        json!(preset.name)
    )
}

pub(crate) fn list(
    request: &DevicePresetsListArgs,
    library: &PresetLibrary,
) -> Result<Value, String> {
    let (factory, user) = match request.source.as_deref() {
        None | Some("all") => (true, true),
        Some("factory") => (true, false),
        Some("user") => (false, true),
        _ => return Err("Choose factory, user or all as the preset source.".into()),
    };
    let limit = request.limit.unwrap_or(12);
    let query = request.query.as_deref().unwrap_or("");
    let tag = request.tag.as_deref().unwrap_or("");
    if !(1..=24).contains(&limit) || query.len() > 128 || tag.len() > 64 {
        return Err("Choose a page length of 1 to 24 and a search of at most 128 bytes.".into());
    }
    let query = query.trim().to_lowercase();
    let tag = tag.trim().to_lowercase();
    let matches = |name: &str, category: &str| {
        let query_ok =
            name.to_lowercase().contains(&query) || category.to_lowercase().contains(&query);
        let tag_ok = tag.is_empty() || category.eq_ignore_ascii_case(&tag);
        query_ok && tag_ok
    };
    let mut items = Vec::new();
    if factory {
        for patch in &BANK.patches {
            let id = factory_id(patch);
            if request.id.as_ref().is_some_and(|wanted| wanted != &id)
                || !matches(&patch.name, patch.category.as_deref().unwrap_or(""))
            {
                continue;
            }
            let mut item = json!({
                "id": id, "name": patch.name, "source": "factory",
                "category": patch.category, "description": patch.description,
            });
            if request.id.is_some() {
                item["preset_source"] = json!(preset_source(patch));
                item["usage"] = json!(TERMINAL_PRESET_USAGE);
            }
            items.push(item);
        }
    }
    let mut scan_truncated = false;
    let mut user_warning_count = 0;
    if user
        && !request
            .id
            .as_deref()
            .is_some_and(|id| id.starts_with("factory:"))
    {
        let scan = library.scan_for_catalog();
        scan_truncated = scan.truncated;
        user_warning_count = scan.warnings.len();
        for preset in scan.presets {
            if !matches!(&preset.backend, PresetBackend::BuiltinPlugin { plugin_id }
                if plugin_id == oc_device_schema::synth::SYNTH_PLUGIN_ID)
                || request
                    .id
                    .as_ref()
                    .is_some_and(|wanted| wanted != &preset.id)
                || preset.id.len() > 256
            {
                continue;
            }
            let category = serde_json::to_value(&preset.category).unwrap_or(Value::Null);
            if !matches(&preset.name, category.as_str().unwrap_or("")) {
                continue;
            }
            let mut item = json!({
                "id": preset.id, "name": preset.name, "source": "user",
                "category": category,
            });
            if request.id.is_some() {
                if user_preset_is_inlineable(&preset) {
                    item["preset_source"] = json!(user_preset_source(&preset));
                    item["usage"] = json!(TERMINAL_PRESET_USAGE);
                } else {
                    item["has_external_assets"] = json!(true);
                    item["usage"] = json!(
                        "Load this library patch through the desktop patch browser. Save As collects its state and assets into the project for reuse in a terminal session."
                    );
                }
            } else {
                item["usage"] = json!(
                    "Pass this preset id to inspect its inline `.ocp` declaration, or load it through the desktop patch browser."
                );
            }
            items.push(item);
        }
    }
    let total = items.len();
    let offset = request.offset.unwrap_or_default().min(total);
    let end = offset.saturating_add(limit).min(total);
    Ok(json!({
        "device": oc_device_schema::synth::SYNTH_PLUGIN_ID,
        "version": BANK.version,
        "items": &items[offset..end],
        "total": total,
        "offset": offset,
        "limit": limit,
        "next_offset": (end < total).then_some(end),
        "user_scan_truncated": scan_truncated,
        "user_warning_count": user_warning_count,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{state::clip_document::Candidate, tool_registry::arguments::ToolArguments};
    use oc_engine::preset::{PresetCategory, PresetTier, SoundPreset};
    use oc_synth::synth::load_project_patch;

    #[test]
    fn every_factory_id_resolves_to_an_equivalent_compact_preset() {
        assert_eq!(BANK.patches.len(), 66);
        let mut ids = std::collections::HashSet::new();
        for patch in &BANK.patches {
            assert!(ids.insert(factory_id(patch)));
            let source = preset_source(patch);
            Candidate::parse(format!("@project\n{source}"))
                .unwrap_or_else(|issue| panic!("{}: {issue:?}", patch.id));
            let compact_project = oc_dsl::parse(&format!("@project\n{source}")).unwrap();
            let full_params: String = merged_factory_params(patch)
                .into_iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(", ");
            let full_project = oc_dsl::parse(&format!(
                "@project\n@preset {} | source: builtin, plugin: \"builtin.open_synth\"\n  params: {{{full_params}}}\n",
                json!(patch.name)
            ))
            .unwrap();
            let mut compact_synth = load_project_patch(&compact_project.presets[0].params, None)
                .unwrap_or_else(|e| panic!("compact {}: {e}", patch.id));
            let mut full_synth = load_project_patch(&full_project.presets[0].params, None)
                .unwrap_or_else(|e| panic!("full {}: {e}", patch.id));
            // Normalize default no-op fields that `BANK.init`/`BANK.reset` pad explicitly:
            // - `sync_div = Some(22)` (1/4) with `division = 2` (1/4) equals `None`.
            // - Trailing zero-amount default `mod_routes` / `fx_mod_routes` are inert.
            for synth in [&mut compact_synth, &mut full_synth] {
                if synth.lfo_division == 2 && synth.lfo_sync_div == Some(22) {
                    synth.lfo_sync_div = None;
                }
                for lfo in &mut synth.extra_lfos {
                    if lfo.division == 2 && lfo.sync_div == Some(22) {
                        lfo.sync_div = None;
                    }
                }
                while synth.mod_routes.last().is_some_and(|r| r.amount == 0.0) {
                    synth.mod_routes.pop();
                }
                while synth.fx_mod_routes.last().is_some_and(|r| r.amount == 0.0) {
                    synth.fx_mod_routes.pop();
                }
            }
            assert_eq!(
                serde_json::to_value(&compact_synth).unwrap(),
                serde_json::to_value(&full_synth).unwrap(),
                "compact delta diverged from full patch for {}",
                patch.id
            );
        }
        let glass = BANK
            .patches
            .iter()
            .find(|patch| patch.id == "glass-pad")
            .unwrap();
        let source = preset_source(glass);
        assert!(source.contains("mod.1.amount: 0.2"));
        assert!(!source.contains("mod.64.amount: 0"));
        assert!(!source.contains("macro.8: 0"));
        assert!(!source.contains("fx.count: 0"));
        assert!(!source.contains("open_synth_state_file"));
    }

    #[test]
    fn library_discovery_uses_bounded_profile_metadata_without_exporting_assets() {
        let dir = tempfile::tempdir().unwrap();
        let library = PresetLibrary::at(dir.path());
        library
            .save(&SoundPreset {
                id: String::new(),
                name: "Fixture Patch".into(),
                category: PresetCategory::Synth,
                tags: vec![],
                backend: PresetBackend::BuiltinPlugin {
                    plugin_id: "builtin.open_synth".into(),
                },
                tier: PresetTier::Project,
                patch: None,
                params: vec![("filter.cutoff".into(), ParamValue::Frequency(1200.0))],
                effects: vec![],
            })
            .unwrap();
        let state_path = dir.path().join("state.json");
        let asset_patch = oc_synth::synth::SynthPatch {
            filter_cutoff: 880.0,
            ..Default::default()
        };
        std::fs::write(
            &state_path,
            json!({
                "version": oc_synth::synth::document::PatchDocument::PORTABLE_VERSION,
                "name": "Asset Patch",
                "author": "Test",
                "category": "Synth",
                "use_policy": "open",
                "patch": asset_patch,
            })
            .to_string(),
        )
        .unwrap();
        library
            .save(&SoundPreset {
                id: String::new(),
                name: "Asset Patch".into(),
                category: PresetCategory::Synth,
                tags: vec![],
                backend: PresetBackend::BuiltinPlugin {
                    plugin_id: "builtin.open_synth".into(),
                },
                tier: PresetTier::Project,
                patch: None,
                params: vec![(
                    "open_synth_state_file".into(),
                    ParamValue::String(state_path.display().to_string()),
                )],
                effects: vec![],
            })
            .unwrap();
        let bad = dir.path().join("too-big.ocp-preset");
        std::fs::File::create(bad)
            .unwrap()
            .set_len(128 * 1024 + 1)
            .unwrap();
        let decode = |value| DevicePresetsListArgs::decode(&value).unwrap();
        let user = list(
            &decode(json!({"source":"user","id":"library:Fixture Patch"})),
            &library,
        )
        .unwrap();
        assert_eq!(user["items"][0]["source"], "user");
        assert_eq!(user["items"][0]["name"], "Fixture Patch");
        assert_eq!(user["user_warning_count"], 1);
        assert!(!user.to_string().contains(&dir.path().display().to_string()));
        let user_source = user["items"][0]["preset_source"].as_str().unwrap();
        assert!(user_source.contains("filter.cutoff: 1200Hz"));
        Candidate::parse(format!("@project\n{user_source}")).unwrap();

        let asset_user = list(
            &decode(json!({"source":"user","id":"library:Asset Patch"})),
            &library,
        )
        .unwrap();
        assert_eq!(asset_user["items"][0]["has_external_assets"], true);
        assert!(asset_user["items"][0].get("preset_source").is_none());
        assert!(
            !asset_user
                .to_string()
                .contains(&dir.path().display().to_string())
        );

        let first = list(&decode(json!({"source":"factory","limit":1})), &library).unwrap();
        assert_eq!(first["items"][0]["id"], "factory:init");
        assert_eq!(first["next_offset"], 1);
        assert_eq!(first["user_warning_count"], 0);
        let next = list(
            &decode(json!({"source":"factory","limit":1,"offset":1})),
            &library,
        )
        .unwrap();
        assert_eq!(next["items"][0]["id"], "factory:neon-bass");
    }
}
