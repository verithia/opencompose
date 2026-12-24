//! Resolve insert defaults while the source preset is available.
//! No plugin discovery, sample reads or audio processing belong in a library scan.

use super::{PROBE_RATE, SoundPreset};
use crate::dsp::{schema_bridge::device_for_effect, try_create_effect, typed_builtin_value};
use oc_dsl::ast::{Effect, EffectType, ParamValue};
use oc_dsl::media::{PluginStateEncoding, plugin_state_parameter};
use oc_dsp::schema::{ParamKind, ParamSchema, ParamUnit, transfer_curve::TransferCurve};

/// Check external dependencies before opening a bundle or resolving its inserts.
/// Bypassing a slot does not remove its dependencies.
pub fn validate_portable_inserts(preset: &SoundPreset) -> Result<(), String> {
    for (index, effect) in preset.effects.iter().enumerate() {
        let owner = || insert_name(preset, index);
        if let Some(source) = &effect.sidechain_source {
            return Err(format!(
                "{} uses external sidechain '{source}'. Remove the sidechain source or use the insert's internal detector before sharing this preset.",
                owner()
            ));
        }
        for (key, value) in &effect.params {
            if let EffectType::Plugin(id) = &effect.effect_type {
                // A state alias can be shadowed in the source host. Do not even
                // ship a shadowed local path to another host in the record.
                if matches!(
                    plugin_state_parameter(key),
                    Some((
                        _,
                        PluginStateEncoding::File | PluginStateEncoding::ImportedVst3Resource
                    ))
                ) {
                    return Err(format!(
                        "{} uses a local state file for '{id}' ({key}). Embed the state or remove the insert before sharing this preset.",
                        owner()
                    ));
                }
            } else if key == "curve_file" {
                return Err(format!(
                    "{} needs a curve_file. Supply an inline curve before sharing this preset.",
                    owner()
                ));
            }
            if key == crate::idle_gate::SMART_DISABLE_PARAM && !matches!(value, ParamValue::Bool(_))
            {
                return Err(format!("{} needs a boolean {key} setting.", owner()));
            }
        }
    }
    Ok(())
}

fn insert_name(preset: &SoundPreset, index: usize) -> String {
    let label = preset.effects[index]
        .effect_type
        .device_id()
        .unwrap_or("plugin");
    format!("Insert {} ({label}) in preset '{}'", index + 1, preset.name)
}

/// Called on the unpublished library copy. Leave controls written by the
/// musician intact and fill only the ones the instance actually omitted.
pub(super) fn materialize_inserts(preset: &mut SoundPreset) -> Result<(), String> {
    validate_portable_inserts(preset)?;
    for index in 0..preset.effects.len() {
        if let Err(error) = capture_insert(&mut preset.effects[index]) {
            return Err(format!("{}: {error}", insert_name(preset, index)));
        }
    }
    Ok(())
}

fn capture_insert(effect: &mut Effect) -> Result<(), String> {
    let kind = &effect.effect_type;
    if matches!(kind, EffectType::Plugin(_)) {
        // External identities and their inline state travel verbatim.
        // Only the destination host can check plugin availability and ABI.
        return Ok(());
    }
    let schema = device_for_effect(kind).ok_or("Missing built-in device schema")?;
    // Use the checked factory, including linked settings, aliases and selectors.
    // A UI default can use different units from the processor's stored value.
    let original = try_create_effect(kind, &effect.params, PROBE_RATE)?;
    let explicit = effect.params.len();
    for param in schema.params {
        if effect.params[..explicit]
            .iter()
            .any(|(key, _)| param.id == key || param.aliases.contains(&key.as_str()))
        {
            continue;
        }
        let raw = original
            .get_param(param.id)
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("Cannot read control '{}'", param.id))?;
        let value = stored_value(kind, param, raw).ok_or_else(|| {
            format!(
                "Cannot represent control '{}' in a standalone preset",
                param.id
            )
        })?;
        effect.params.push((param.id.into(), value));
    }
    if matches!(kind, EffectType::TransferShaper)
        && !effect.params.iter().any(|(key, _)| key == "curve")
    {
        let curve = serde_json::to_string(&TransferCurve::default()).map_err(|e| e.to_string())?;
        effect
            .params
            .push(("curve".into(), ParamValue::String(curve)));
    }
    if effect.params.len() == explicit {
        return Ok(());
    }
    // A valid setting may still reset a linked control. Verify the resolved
    // result after all appended values have passed through the actual setters.
    let restored = try_create_effect(kind, &effect.params, PROBE_RATE)?;
    for param in schema.params {
        let unchanged = original
            .get_param(param.id)
            .zip(restored.get_param(param.id))
            .is_some_and(|(before, after)| {
                before.is_finite()
                    && after.is_finite()
                    && (after - before).abs() <= 1e-8 * before.abs().max(1.0)
            });
        if !unchanged {
            return Err(format!(
                "Cannot preserve the resolved value of '{}' in a standalone preset",
                param.id
            ));
        }
    }
    Ok(())
}

/// Round-trip defaults through the same binder as project playback. A percent
/// can be stored as either a fraction or a 0..100 value by the processor.
fn stored_value(kind: &EffectType, param: &ParamSchema, raw: f64) -> Option<ParamValue> {
    use ParamValue as P;
    let matches = |value: &P| {
        typed_builtin_value(kind, param.id, value)
            .is_some_and(|v| (v - raw).abs() <= 1e-10 * raw.abs().max(1.0))
    };
    let typed = match (param.kind, param.unit) {
        (ParamKind::Bool, _) => P::Bool(raw != 0.0),
        (_, ParamUnit::Hz) => P::Frequency(raw),
        (_, ParamUnit::Ms) => P::Time(raw / 1000.0),
        (_, ParamUnit::Seconds) => P::Time(raw),
        (_, ParamUnit::Db) => P::Db(raw),
        (_, ParamUnit::Cents) => P::Cents(raw),
        (_, ParamUnit::Percent) => {
            let percent = P::Percentage(raw * 100.0);
            if matches(&percent) {
                return Some(percent);
            }
            P::Percentage(raw)
        }
        _ => P::Number(raw),
    };
    [typed, P::Number(raw), P::Number(param.default)]
        .into_iter()
        .find(matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert(kind: EffectType) -> Effect {
        Effect {
            effect_type: kind,
            label: Some("room".into()),
            params: vec![],
            sidechain_source: None,
            bypass: false,
        }
    }

    #[test]
    fn every_builtin_insert_captures_once_and_preserves_the_processor_controls() {
        let mut problems = vec![];
        for device in oc_dsp::schema::DEVICES {
            let kind = EffectType::builtin_from_name(device.id).unwrap();
            let mut effect = insert(kind);
            if let Err(error) = capture_insert(&mut effect) {
                problems.push(format!("{}: {error}", device.id));
                continue;
            }
            let saved = effect.clone();
            capture_insert(&mut effect).unwrap();
            assert_eq!(effect, saved, "{}", device.id);
            for rate in [44_100, 48_000] {
                let mut original = try_create_effect(&effect.effect_type, &[], rate).unwrap();
                let mut restored =
                    try_create_effect(&effect.effect_type, &effect.params, rate).unwrap();
                for param in device.params {
                    let a = original.get_param(param.id).unwrap();
                    let b = restored.get_param(param.id).unwrap();
                    if (a - b).abs() > 1e-8 * a.abs().max(1.0) {
                        problems.push(format!(
                            "{}.{} at {rate} Hz: {a} vs {b}",
                            device.id, param.id
                        ));
                    }
                }
                let mut reference = [0.0; 4096];
                reference[0] = 0.65;
                reference[1] = -0.35;
                let mut actual = reference;
                original.process(&mut reference, rate);
                restored.process(&mut actual, rate);
                if actual
                    .iter()
                    .zip(reference)
                    .any(|(a, b)| !a.is_finite() || !b.is_finite() || (a - b).abs() > 1e-5)
                {
                    problems.push(format!(
                        "{} at {rate} Hz changed its impulse response",
                        device.id
                    ));
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[test]
    fn external_id_and_inline_state_survive_but_project_files_cannot_escape() {
        use super::super::{PresetBackend, PresetCategory, PresetTier};
        let mut hosted = insert(EffectType::Plugin("vst3:fixture".into()));
        hosted
            .params
            .push(("vst3_state_hex".into(), ParamValue::String("aa".into())));
        let mut preset = SoundPreset {
            id: "test".into(),
            name: "Lead".into(),
            category: PresetCategory::Lead,
            tags: vec![],
            backend: PresetBackend::BuiltinPlugin {
                plugin_id: oc_synth::synth::PLUGIN_ID.into(),
            },
            tier: PresetTier::Project,
            patch: None,
            params: vec![],
            effects: vec![hosted.clone()],
        };
        materialize_inserts(&mut preset).unwrap();
        assert_eq!(preset.effects, [hosted]);
        preset.effects[0].params.insert(
            0,
            ("vst3.state_file".into(), ParamValue::String("bank".into())),
        );
        let error = materialize_inserts(&mut preset).unwrap_err();
        assert!(error.contains("vst3.state_file") && error.contains("Lead"));
        let mut shaper = insert(EffectType::TransferShaper);
        shaper
            .params
            .push(("curve_file".into(), ParamValue::String("shape".into())));
        preset.effects[0] = shaper;
        assert!(
            materialize_inserts(&mut preset)
                .unwrap_err()
                .contains("inline curve")
        );
    }

    #[test]
    fn explicit_controls_preserve_units_labels_and_aliases() {
        let mut delay = insert(EffectType::Delay);
        delay.params = vec![
            ("time".into(), ParamValue::Time(0.33)),
            ("mix".into(), ParamValue::Percentage(28.0)),
        ];
        delay.bypass = true;
        let explicit = delay.params.clone();
        capture_insert(&mut delay).unwrap();
        assert!(delay.bypass);
        assert_eq!(delay.label.as_deref(), Some("room"));
        assert!(delay.params.starts_with(&explicit));
        assert!(!delay.params.iter().any(|(key, _)| key == "time_l"));
        assert!(delay.params.iter().any(|(key, _)| key == "time_r"));

        let mut hall = insert(EffectType::Reverb);
        hall.params.push(("decay".into(), ParamValue::Time(2.2)));
        capture_insert(&mut hall).unwrap();
        assert_eq!(hall.params[0].1, ParamValue::Time(2.2));
    }
}
