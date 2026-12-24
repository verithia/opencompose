//! Terminal and desktop views of one versioned OpenSynth factory bank.

use std::{collections::HashMap, sync::LazyLock};

use oc_engine::preset::{PresetBackend, PresetLibrary};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::agent_tools::device::DevicePresetsListArgs;

type Params = Vec<(String, Option<String>)>;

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

fn preset_source(patch: &Patch) -> String {
    let mut positions = HashMap::new();
    let mut values = Vec::new();
    for (key, value) in BANK.init.iter().chain(&BANK.reset).chain(&patch.params) {
        let index = *positions.entry(key).or_insert(values.len());
        if index == values.len() {
            values.push((key, value));
        } else {
            values[index].1 = value;
        }
    }
    let params = values
        .into_iter()
        .filter_map(|(key, value)| Some(format!("{key}: {}", value.as_deref()?)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "@preset {} | source: builtin, plugin: \"builtin.open_synth\"\n  params: {{{params}}}\n",
        json!(patch.name)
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
    if !(1..=24).contains(&limit) || query.len() > 128 {
        return Err("Choose a page length of 1 to 24 and a search of at most 128 bytes.".into());
    }
    let query = query.trim().to_lowercase();
    let matches = |name: &str, category: &str| {
        name.to_lowercase().contains(&query) || category.to_lowercase().contains(&query)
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
                item["usage"] = json!(
                    "In an editable terminal clip session, insert the declaration with project_insert or replace a preset using project_extract and project_edit. The desktop panel can use edit_subtree. Keep the target name during replacement so existing references continue to resolve."
                );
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
            items.push(json!({
                "id": preset.id, "name": preset.name, "source": "user",
                "category": category,
                "usage": "Load this library patch through the desktop patch browser. Save As collects its state and assets into the project for reuse in a terminal session.",
            }));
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

    #[test]
    fn every_factory_id_resolves_to_an_authored_preset() {
        assert_eq!(BANK.patches.len(), 66);
        let mut ids = std::collections::HashSet::new();
        for patch in &BANK.patches {
            assert!(ids.insert(factory_id(patch)));
            let source = preset_source(patch);
            Candidate::parse(format!("@project\n{source}"))
                .unwrap_or_else(|issue| panic!("{}: {issue:?}", patch.id));
        }
        let glass = BANK
            .patches
            .iter()
            .find(|patch| patch.id == "glass-pad")
            .unwrap();
        let source = preset_source(glass);
        assert!(source.contains("mod.1.amount: 0.2"));
        assert!(source.contains("mod.64.amount: 0"));
        assert!(source.contains("macro.8: 0"));
        assert!(source.contains("fx.count: 0"));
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
                params: vec![],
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
        assert!(user["items"][0].get("preset_source").is_none());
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
