//! Bounded agent access to the same instrument schema used by the editor.
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tool_registry::ToolId;
use crate::tool_registry::arguments::ToolArguments;

pub(crate) mod discovery;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    #[schemars(
        description = "builtin.open_synth, builtin.sampler, or builtin.drumkit; omit for mixer effects"
    )]
    instrument: Option<String>,
    #[schemars(description = "Mixer device id or DSL keyword, such as delay or de_esser")]
    device: Option<String>,
    #[schemars(
        description = "OpenSynth preset name or authored preset selector, such as preset(lead)"
    )]
    preset: Option<String>,
    #[schemars(
        description = "Mixer chain owner such as master, bus:echo, preset:lead or score track:0"
    )]
    target: Option<String>,
    #[schemars(description = "Zero-based insert index on target")]
    effect_index: Option<usize>,
    #[schemars(description = "Preset output for an insert query, default main")]
    output: Option<String>,
    #[schemars(description = "Exact parameter key, including indexed keys such as mod.3.amount")]
    key: Option<String>,
    #[schemars(
        description = "Task: attack, brightness, decay, ducking, glide, macro, sibilance, time or width"
    )]
    intent: Option<String>,
    #[schemars(description = "Include enumeration choices on ranked discovery pages")]
    options: Option<bool>,
    #[schemars(description = "Expected revision for further pages of a preset or insert query")]
    expected_revision: Option<u64>,
    #[schemars(description = "Expected content epoch for another page of the same project state")]
    expected_content_epoch: Option<u64>,
    #[schemars(description = "Project parameter key prefix, e.g. osc.a. or filter.")]
    prefix: Option<String>,
    #[schemars(description = "Case-insensitive schema text filter")]
    query: Option<String>,
    #[schemars(description = "Exact group id from returned groups")]
    group: Option<String>,
    #[schemars(description = "Page offset, default 0")]
    offset: Option<usize>,
    #[schemars(description = "Entries per page, default 8, maximum 64")]
    limit: Option<usize>,
}

impl ToolArguments for Query {
    const ID: ToolId = ToolId::DevicesCatalog;
    const FIELD_ORDER: &'static [&'static str] =
        &["instrument", "prefix", "query", "group", "offset", "limit"];
}

#[cfg(test)]
pub(crate) fn catalog(args: &Value) -> Result<Value, String> {
    let request = Query::decode(args).map_err(|error| error.to_string())?;
    catalog_request(&request, None)
}

pub(crate) fn catalog_request(
    q: &Query,
    state: Option<&crate::state::AppState>,
) -> Result<Value, String> {
    use oc_device_schema::sampler::SAMPLER_PLUGIN_ID;
    use oc_engine::dsp::schema::synth;
    if q.device.is_some()
        || q.key.is_some()
        || q.intent.is_some()
        || q.preset.is_some()
        || q.target.is_some()
    {
        return discovery::query(q, state);
    }
    if q.effect_index.is_some()
        || q.output.is_some()
        || q.expected_revision.is_some()
        || q.expected_content_epoch.is_some()
        || q.options.is_some()
    {
        return Err("Use these fields with a ranked device, preset or insert query".into());
    }
    let Some(instrument) = q.instrument.as_deref() else {
        if q.prefix.is_some()
            || q.query.is_some()
            || q.group.is_some()
            || q.offset.is_some()
            || q.limit.is_some()
        {
            return Err(
                "catalog filters need an instrument: call {\"instrument\":\"builtin.open_synth\",\"prefix\":\"filter\"} for synth parameters, or {} with no arguments for mixer devices"
                    .into(),
            );
        }
        return Ok(discovery::mixer_index());
    };
    match instrument {
        synth::SYNTH_PLUGIN_ID => {}
        SAMPLER_PLUGIN_ID | oc_dsl::DRUMKIT_PLUGIN_ID => {
            if [&q.prefix, &q.query, &q.group].iter().any(|filter| filter.is_some())
                || q.offset.is_some()
                || q.limit.is_some()
            {
                return Err("Sampler and drum kit metadata are small unfiltered lists. Specify only instrument.".into());
            }
            return Ok(if instrument == SAMPLER_PLUGIN_ID {
                json!({
                    "instrument": instrument,
                    "source_keys": oc_device_schema::sampler::SOURCE_KEYS,
                    "usage": "Use a builtin preset with one source key in params. Inline SFZ text, an SFZ path, and a single sample path are accepted in the listed precedence. SFZ regions reference WAV or FLAC files.",
                    "sfz_envelope_release_shape": oc_device_schema::sampler::RELEASE_SHAPE,
                })
            } else {
                use oc_synth::drumkit::VoiceKind;
                let default_pads: Vec<_> = oc_dsl::instruments::DEFAULT_DRUM_PADS
                    .iter()
                    .map(|&(name, note, voice)| json!({"name": name, "midi_note": note, "voice": voice}))
                    .collect();
                let gm_voices: Vec<_> = (0..=127)
                    .filter_map(|note| VoiceKind::from_note(note)
                        .map(|voice| json!({"midi_note": note, "voice": voice.as_str()})))
                    .collect();
                json!({
                    "instrument": instrument,
                    "default_pads": default_pads,
                    "voices": VoiceKind::NAMES,
                    "gm_voice_fallbacks": gm_voices,
                    "usage": "Declare explicit pads in an authored @kit before referring to them in clips. Each pad can use a synthesized voice or a sample file. The default_pads are the score-mode fallback kit.",
                })
            });
        }
        _ => return Err("Supported instruments: builtin.open_synth, builtin.sampler, builtin.drumkit. Omit instrument for mixer devices.".into()),
    }
    let limit = q.limit.unwrap_or(8);
    if !(1..=64).contains(&limit) {
        return Err("limit must be between 1 and 64".into());
    }
    for filter in [&q.prefix, &q.query, &q.group].into_iter().flatten() {
        if filter.len() > 128 {
            return Err("Catalog filters must be at most 128 bytes".into());
        }
    }
    let catalog = synth::synth_catalog();
    if let Some(group) = &q.group
        && !catalog.groups.iter().any(|g| g.id == group)
    {
        return Err(format!(
            "Unknown group '{group}'; query instrument without group to list available groups"
        ));
    }
    let prefix = q.prefix.as_deref().unwrap_or("");
    let query = q.query.as_deref().unwrap_or("").to_lowercase();
    let matches = |group: &str, value: &Value| {
        q.group.as_deref().is_none_or(|g| g == group)
            && (query.is_empty() || value.to_string().to_lowercase().contains(&query) || {
                let mut ids = std::collections::BTreeSet::new();
                collect(value, &mut ids);
                ids.iter().filter_map(|id| synth::find_enum(id)).any(|e| {
                    serde_json::to_string(e)
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(&query)
                })
            })
    };
    // The controls that carry the sound come first, so a model that reads one
    // page starts with the ten to twenty parameters that matter.
    let mut ordered: Vec<&synth::SynthParam> = catalog.params.iter().collect();
    if prefix.is_empty() && query.is_empty() && q.group.is_none() {
        ordered.sort_by_key(|param| !catalog.primary.contains(&param.canonical()));
    }
    let mut entries = Vec::new();
    for param in ordered {
        let value = json!({"type":"parameter", "schema":param});
        if param
            .ids
            .iter()
            .chain(param.aliases.iter())
            .any(|id| id.starts_with(prefix))
            && matches(param.group, &value)
        {
            entries.push(value);
        }
    }
    for family in catalog.families {
        let key_matches = family.prefix.starts_with(prefix)
            || (family.first..=family.last).any(|index| {
                family.fields.iter().any(|field| {
                    let key = if field.suffix.is_empty() {
                        format!("{}{index}", family.prefix)
                    } else {
                        format!("{}{index}.{}", family.prefix, field.suffix)
                    };
                    key.starts_with(prefix)
                })
            });
        let value = json!({"type":"family", "schema":family});
        if key_matches && matches(family.group, &value) {
            entries.push(value);
        }
    }
    for effect in catalog.fx_types {
        let value = json!({"type":"synth_fx", "schema":effect});
        let key_matches = prefix.is_empty()
            || "fx.".starts_with(prefix)
            || catalog.families.iter().filter(|f| f.id == "fx").any(|f| {
                (f.first..=f.last).any(|slot| {
                    format!("fx.{slot}.type").starts_with(prefix)
                        || effect
                            .params
                            .iter()
                            .any(|p| format!("fx.{slot}.{}", p.key).starts_with(prefix))
                })
            });
        if key_matches && matches("fx", &value) {
            entries.push(value);
        }
    }
    let total = entries.len();
    let offset = q.offset.unwrap_or(0).min(total);
    let end = offset.saturating_add(limit).min(total);
    let page = &entries[offset..end];
    let mut enum_ids = std::collections::BTreeSet::new();
    fn collect(value: &Value, ids: &mut std::collections::BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    if (key == "enumId" || key == "enum_id")
                        && let Some(id) = value.as_str()
                    {
                        ids.insert(id.to_owned());
                    }
                    collect(value, ids);
                }
            }
            Value::Array(values) => {
                for value in values {
                    collect(value, ids);
                }
            }
            _ => {}
        }
    }
    for entry in page {
        collect(entry, &mut enum_ids);
    }
    let enums: Vec<_> = enum_ids
        .iter()
        .filter_map(|id| synth::find_enum(id))
        .map(compact_enum_json)
        .collect();
    Ok(
        json!({"instrument":instrument, "version":catalog.version, "groups":catalog.groups,
        "primary":catalog.primary,
        "entries":page, "enums":enums, "total":total, "offset":offset, "limit":limit,
        "next_offset": if end < total { Some(end) } else { None },
        "usage":"Concrete parameter ids/aliases and indexed family fields are project keys; In clip mode, use project_extract to read the authored preset and edit_subtree to apply changes. In score mode, use presets_set_params. Status distinguishes working, partial, noOp and unreachable controls. Defaults are schema defaults, not current preset values."}),
    )
}

pub(crate) fn is_open_synth_preset(project: &oc_dsl::ast::Project, name: &str) -> bool {
    let mut current = name;
    for _ in 0..=project.presets.len() {
        let Some(preset) = project.presets.iter().find(|p| p.name == current) else {
            return false;
        };
        if let Some(plugin) = preset.plugin.as_deref() {
            return plugin == "builtin.open_synth";
        }
        let Some(parent) = preset.extends.as_deref() else {
            return false;
        };
        current = parent;
    }
    false
}

pub(crate) fn builtin_parameter_hint(project: &oc_dsl::ast::Project, name: &str) -> Option<String> {
    if !is_open_synth_preset(project, name) {
        return None;
    }
    Some(format!(
        "Preset '{name}' uses built-in OpenSynth. Use devices_catalog with its preset name for the authored controls and with key for exact lookup."
    ))
}

pub(crate) use oc_engine::preset::{
    unknown_synth_params, validate_synth_value, validate_synth_value_in_context,
};

/// Project an enum for agent tool output, omitting `NoOp` choices so large
/// tables like `warpMode` stay inside the response wire budget.
fn compact_enum_json(spec: &oc_device_schema::synth::SynthEnum) -> Value {
    let options: Vec<_> = spec
        .options
        .iter()
        .filter(|option| option.status != oc_device_schema::synth::SupportStatus::NoOp)
        .collect();
    let omitted = spec.options.len().saturating_sub(options.len());
    let mut value = json!({
        "id": spec.id,
        "label": spec.label,
        "options": options,
    });
    if omitted > 0 {
        value["omitted_no_op_count"] = json!(omitted);
    }
    value
}

/// Validate changed effective parameters without blocking repair of old opaque keys.
pub(crate) fn validate_synth_changes(
    before: &oc_dsl::ast::Project,
    after: &oc_dsl::ast::Project,
) -> Result<(), String> {
    if before.presets == after.presets {
        return Ok(());
    }
    for preset in &after.presets {
        if !is_open_synth_preset(after, &preset.name) {
            continue;
        }
        let old = oc_dsl::preset::resolve_preset(&before.presets, &preset.name)
            .ok()
            .filter(|preset| preset.plugin.as_deref() == Some("builtin.open_synth"));
        let effective = match oc_dsl::preset::resolve_preset(&after.presets, &preset.name) {
            Ok(preset) => preset,
            Err(_) if before.presets.iter().any(|item| item == preset) => continue,
            Err(error) => return Err(error),
        };
        for (key, value) in &effective.params {
            if old.as_ref().is_some_and(|preset| {
                preset
                    .params
                    .iter()
                    .any(|(name, previous)| name == key && previous == value)
            }) {
                continue;
            }
            validate_synth_value_in_context(key, value, &effective.params)
                .map_err(|error| format!("Preset '{}': {error}", preset.name))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exposes_sampler_sources_and_distinguishes_default_pads_from_gm_fallbacks() {
        let sampler = catalog(&json!({"instrument": "builtin.sampler"})).unwrap();
        assert_eq!(
            sampler["source_keys"],
            json!(oc_device_schema::sampler::SOURCE_KEYS)
        );
        let kit = catalog(&json!({"instrument": "builtin.drumkit"})).unwrap();
        assert_eq!(kit["default_pads"].as_array().unwrap().len(), 7);
        assert_eq!(
            kit["default_pads"][0],
            json!({"name":"kick","midi_note":36,"voice":"kick"})
        );
        assert!(
            kit["gm_voice_fallbacks"]
                .as_array()
                .unwrap()
                .contains(&json!({"midi_note":35,"voice":"kick"}))
        );
        assert!(catalog(&json!({"instrument":"builtin.drumkit","offset":1})).is_err());
    }

    #[test]
    fn inherited_synth_edits_reject_unknown_keys_and_allow_legacy_repairs() {
        let before = oc_dsl::parse("@project\n@preset base\n  params: {env.3.decay: 0.2}\n@preset child\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  extends: base\n").unwrap();
        let mut next = before.clone();
        next.presets[0]
            .params
            .push(("env.3.attack".into(), oc_dsl::ast::ParamValue::Number(0.01)));
        assert!(
            validate_synth_changes(&before, &next)
                .unwrap_err()
                .contains("env.3.attack")
        );
        next.presets[0].params =
            vec![("env3.decay".into(), oc_dsl::ast::ParamValue::Number(0.035))];
        validate_synth_changes(&before, &next).unwrap();
        let mut unchanged = before.clone();
        unchanged.properties.tempo = 138.0;
        validate_synth_changes(&before, &unchanged).unwrap();
    }

    #[test]
    fn synth_value_validation_rejects_wrong_units_ranges_and_nonfinite() {
        use oc_dsl::ast::ParamValue as V;
        for value in [
            V::Db(-3.0),
            V::Number(-3.0),
            V::Number(1.1),
            V::Number(f64::NAN),
            V::Percentage(85.0),
        ] {
            let error = validate_synth_value("output.gain", &value).unwrap_err();
            assert!(error.contains("unitless linear value in 0..1"));
            assert!(error.contains("devices_catalog"));
        }
        for (key, value) in [
            ("output.gain", V::Number(0.7)),
            ("amp.attack", V::Time(0.015)),
            ("filter.cutoff", V::Frequency(9500.0)),
            ("osc.a.detune", V::Cents(24.0)),
            ("osc.a.waveform", V::Number(1.0)),
        ] {
            validate_synth_value(key, &value).unwrap();
        }
        assert!(validate_synth_value("osc.a.waveform", &V::Number(1.5)).is_err());
        assert!(validate_synth_value("mod.1.source", &V::Number(10000.0)).is_err());
    }

    #[test]
    fn synth_value_validation_batch_is_atomic_and_preserves_external_plugins() {
        use crate::commands::apply_preset_params;
        let mut project = oc_dsl::parse("@project\n@preset base\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {output.gain: 0.3}\n@preset child\n  extends: base\n@preset external\n  source: vst3\n  plugin: \"test\"\n").unwrap();
        let before = project.clone();
        let error = apply_preset_params(
            &mut project,
            "child",
            vec![
                ("osc.a.unison".into(), Some("7".into())),
                ("output.gain".into(), Some("-3dB".into())),
            ],
        )
        .unwrap_err();
        assert!(error.contains("unitless linear"));
        assert_eq!(
            serde_json::to_value(&project).unwrap(),
            serde_json::to_value(&before).unwrap()
        );
        apply_preset_params(
            &mut project,
            "child",
            vec![("output.gain".into(), Some("0.7".into()))],
        )
        .unwrap();
        apply_preset_params(
            &mut project,
            "external",
            vec![("output.gain".into(), Some("-3dB".into()))],
        )
        .unwrap();
        apply_preset_params(&mut project, "child", vec![("output.gain".into(), None)]).unwrap();
    }

    #[test]
    fn synth_catalog_builtin_error_hint_resolves_inherited_presets() {
        let project = oc_dsl::parse("@project\n@preset base\n  source: builtin\n  plugin: \"builtin.open_synth\"\n@preset child\n  extends: base\n").unwrap();
        let hint = builtin_parameter_hint(&project, "child").unwrap();
        assert!(hint.contains("devices_catalog"));
        assert!(builtin_parameter_hint(&project, "missing").is_none());
    }

    #[test]
    fn the_first_synth_page_starts_with_the_primary_controls() {
        let value = catalog(&json!({"instrument": "builtin.open_synth"})).unwrap();
        let primary: Vec<&str> = value["primary"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap())
            .collect();
        assert!(primary.len() <= 24);
        let first = value["entries"][0]["schema"]["ids"][0].as_str().unwrap();
        assert!(
            primary.contains(&first),
            "first entry {first} is not primary"
        );
    }

    #[test]
    fn mixer_catalog_index_keeps_ids_and_is_small() {
        let value = catalog(&json!({})).unwrap();
        let devices = value["devices"].as_array().unwrap();
        let baseline = oc_engine::dsp::schema::catalog_json();
        assert_eq!(devices.len(), oc_device_schema::catalog().devices.len());
        for (row, device) in devices.iter().zip(oc_device_schema::catalog().devices) {
            assert_eq!(row["id"], device.id);
            assert_eq!(row["parameter_count"], device.params.len());
            assert!(row.get("params").is_none());
        }
        assert!(value.to_string().len() * 10 < baseline.to_string().len());
        assert_eq!(value["assets"], baseline["assets"]);
        assert!(catalog(&json!({"prefix":"osc."})).is_err());
    }
    #[test]
    fn mixer_catalog_dsl_ids_parse_to_the_same_device() {
        let value = catalog(&json!({})).unwrap();
        for device in value["devices"].as_array().unwrap() {
            let keyword = device["dsl_id"].as_str().unwrap();
            let source = format!(
                "@project\n@track test | instrument: piano/acoustic_grand\n  effects:\n    - {keyword}\n"
            );
            let project = oc_dsl::parse(&source).unwrap_or_else(|e| panic!("{keyword}: {e}"));
            assert_eq!(
                project.tracks[0].effects[0].effect_type.device_id(),
                device["id"].as_str()
            );
        }
        let de_esser = value["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == "de-esser")
            .unwrap();
        assert_eq!(de_esser["dsl_id"], "de_esser");
    }

    #[test]
    fn synth_catalog_oscillator_schema_is_authoritative_and_enums_present() {
        let value =
            catalog(&json!({"instrument":"builtin.open_synth","prefix":"osc.a.waveform"})).unwrap();
        let entries = value["entries"].as_array().unwrap();
        assert!(!entries.is_empty());
        let expected = oc_engine::dsp::schema::synth::find_param("osc.a.waveform").unwrap();
        assert_eq!(
            entries[0]["schema"],
            serde_json::to_value(expected).unwrap()
        );
        assert!(!value["enums"].as_array().unwrap().is_empty());
    }
    #[test]
    fn synth_catalog_families_and_paging_are_bounded() {
        let value =
            catalog(&json!({"instrument":"builtin.open_synth","prefix":"mod.1.source"})).unwrap();
        assert_eq!(value["entries"][0]["type"], "family");
        assert!(!value["enums"].as_array().unwrap().is_empty());
        let first = catalog(&json!({"instrument":"builtin.open_synth","limit":1})).unwrap();
        let second =
            catalog(&json!({"instrument":"builtin.open_synth","limit":1,"offset":1})).unwrap();
        assert_eq!(first["entries"].as_array().unwrap().len(), 1);
        assert_eq!(first["next_offset"], 1);
        assert_ne!(first["entries"], second["entries"]);
        assert!(catalog(&json!({"instrument":"builtin.open_synth","limit":65})).is_err());
        assert!(catalog(&json!({"instrument":"other"})).is_err());
        let fx = catalog(&json!({"instrument":"builtin.open_synth","prefix":"fx.16."})).unwrap();
        assert!(
            fx["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["type"] == "synth_fx")
        );
        let saw = catalog(
            &json!({"instrument":"builtin.open_synth","query":"saw","prefix":"osc.a.waveform"}),
        )
        .unwrap();
        assert!(!saw["entries"].as_array().unwrap().is_empty());
    }

    #[test]
    fn fx_validation_rejects_typos_and_checks_active_module_and_units() {
        use oc_dsl::ast::ParamValue as V;
        // Unknown FX fields and out-of-range slots are rejected.
        assert!(validate_synth_value("fx.1.bogus", &V::Number(0.5)).is_err());
        assert!(validate_synth_value("fx.0.mix", &V::Number(0.5)).is_err());
        assert!(validate_synth_value("fx.17.mix", &V::Number(0.5)).is_err());
        // Raw imported foreign keys stay accepted for round-trip compatibility.
        validate_synth_value("fx.1.kParamWet", &V::Number(50.0)).unwrap();
        // Percent suffix works on SynthUnit::Percent FX controls while Fraction still rejects it.
        validate_synth_value("fx.1.width", &V::Percentage(120.0)).unwrap();
        assert!(validate_synth_value("output.gain", &V::Percentage(85.0)).is_err());
        // Millisecond controls accept ParamValue::Time(seconds) converted to ms.
        let comp_ctx = vec![("fx.1.type".into(), V::String("compressor".into()))];
        validate_synth_value_in_context("fx.1.attack", &V::Time(0.010), &comp_ctx).unwrap();
        assert!(
            validate_synth_value_in_context("fx.1.attack", &V::Time(0.500), &comp_ctx).is_err()
        );
        // Context-aware check rejects parameters that belong to another FX type.
        let drive_ctx = vec![("fx.1.type".into(), V::String("drive".into()))];
        assert!(
            validate_synth_value_in_context("fx.1.cutoff", &V::Frequency(1000.0), &drive_ctx)
                .is_err()
        );
        validate_synth_value_in_context("fx.1.drive", &V::Number(0.5), &drive_ctx).unwrap();
        // Loudness trim lives in the schema and accepts dB or bare numbers in range.
        validate_synth_value("output.loudness_trim_db", &V::Db(-3.5)).unwrap();
        assert!(validate_synth_value("output.loudness_trim_db", &V::Db(30.0)).is_err());
    }

    #[test]
    fn warp_mode_catalog_omits_no_op_options_and_fx_key_hint_is_actionable() {
        let value = catalog(&json!({"instrument":"builtin.open_synth","prefix":"osc.a.warp_mode"}))
            .unwrap();
        let warp_enum = value["enums"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "warpMode")
            .unwrap();
        assert!(warp_enum.get("omitted_no_op_count").is_none());
        assert_eq!(warp_enum["options"].as_array().unwrap().len(), 70);
        assert!(
            warp_enum["options"]
                .as_array()
                .unwrap()
                .iter()
                .all(|opt| opt["status"] != "noOp")
        );
        // Discovery query for an FX slot field without a preset gives an actionable hint.
        let err =
            catalog(&json!({"instrument":"builtin.open_synth","key":"fx.1.mix"})).unwrap_err();
        assert!(err.contains("preset"), "{err}");
    }
}
