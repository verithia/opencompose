//! OpenSynth parameter changes shared by the desktop and authored agent tools.
use super::{
    Issue, MacroLearnResult, MacroLearnStatus, ParameterIdentity, PresetDefinition, Value,
    authored_to_param_value, is_opensynth_preset, param_identity, param_value_to_authored,
    upsert_opensynth_param, upsert_param,
};
use oc_synth::synth::{
    MAX_MOD_ROUTES, macro_mod_source, mod_destination_value, mod_source_value,
    random::randomize_params,
};

type PresetParams = Vec<(ParameterIdentity, Value)>;

pub(crate) fn randomized_preset_params(
    preset: &PresetDefinition,
    seed: u64,
) -> Result<PresetParams, Issue> {
    if !is_opensynth_preset(preset) {
        return Err(Issue::refusal(
            "clip.preset_kind",
            "Randomisation requires an OpenSynth preset.",
        ));
    }
    let current = preset.playback_parameters().unwrap_or_else(|_| {
        preset
            .params
            .iter()
            .filter_map(|(key, value)| {
                authored_to_param_value(value).map(|value| (key.canonical_text(), value))
            })
            .collect()
    });
    let mut out = Vec::new();
    for (key, value) in randomize_params(&current, seed) {
        upsert_opensynth_param(
            &mut out,
            param_identity(&key)?,
            param_value_to_authored(&value)?,
        );
    }
    Ok(out)
}

pub(crate) struct PresetMacroLearn {
    pub params: Option<PresetParams>,
    pub result: MacroLearnResult,
}

pub(crate) fn macro_learn_preset_params(
    preset: &PresetDefinition,
    macro_index: usize,
    control: &str,
    root: Option<&std::path::Path>,
) -> Result<PresetMacroLearn, Issue> {
    if !is_opensynth_preset(preset) {
        return Err(Issue::refusal(
            "clip.preset_kind",
            "Macro learn requires an OpenSynth preset.",
        ));
    }
    let source = macro_index
        .checked_sub(1)
        .and_then(macro_mod_source)
        .map(|source| usize::from(mod_source_value(source)))
        .ok_or_else(|| {
            Issue::refusal(
                "clip.invalid_param",
                format!("Macro {macro_index} out of range (1..=8)."),
            )
        })?;
    let Some(destination) = oc_engine::dsp::schema::synth::learn_destination(control) else {
        return Ok(PresetMacroLearn {
            params: None,
            result: MacroLearnResult {
                status: MacroLearnStatus::Unsupported,
                slot: None,
                destination: None,
                source: None,
            },
        });
    };
    let mut routes = modulation_routes(&preset.params);
    let mut inherited_active = [false; MAX_MOD_ROUTES];
    if preset.declares_synth_patch()
        && let Ok(playback_params) = preset.playback_parameters()
    {
        // Strip unrelated media assets (wavetables, samples, convolution IRs)
        // so reading inherited `mod_routes` never decodes audio files.
        let route_params = crate::commands::synth::mod_route_inspection_params(&playback_params);
        if let Ok(loaded) = crate::live_synth::patch(&route_params, root) {
            for (index, route) in loaded.mod_routes.iter().enumerate().take(MAX_MOD_ROUTES) {
                if route.amount.abs() >= 0.0001 {
                    inherited_active[index] = true;
                    if !routes[index].has_params {
                        routes[index].source = Some(usize::from(mod_source_value(route.source)));
                        routes[index].destination =
                            mod_destination_value(route.destination).map(usize::from);
                        routes[index].amount = Some(route.amount);
                        routes[index].has_params = true;
                    }
                }
            }
        }
    }
    let existing = routes.iter().position(|route| {
        route.source.unwrap_or(0) == source
            && route.destination.unwrap_or(0) == destination
            && route.amount.is_some_and(|amount| amount.abs() >= 0.0001)
    });
    let free = routes.iter().position(|route| {
        !route.has_params || route.amount.is_some_and(|amount| amount.abs() < 0.0001)
    });
    let (status, slot, params) = if let Some(index) = existing {
        let slot = index + 1;
        let mut params = preset.params.clone();
        if inherited_active[index] {
            // Mute an inherited route explicitly instead of deleting the override,
            // otherwise the state file's route would reappear on load.
            upsert_opensynth_param(
                &mut params,
                param_identity(&format!("mod.{slot}.amount"))?,
                Value::Number(0.0),
            );
        } else {
            clear_mod_slot(&mut params, slot);
        }
        (MacroLearnStatus::Unbound, Some(slot), Some(params))
    } else if let Some(index) = free {
        let slot = index + 1;
        let mut params = preset.params.clone();
        // Clear any residual zeroed route attributes before writing the fresh binding.
        clear_mod_slot(&mut params, slot);
        for (field, value) in [
            ("source", source as f64),
            ("destination", destination as f64),
            ("amount", 0.5),
        ] {
            let key = param_identity(&format!("mod.{slot}.{field}"))?;
            upsert_param(&mut params, key, Value::Number(value));
        }
        (MacroLearnStatus::Bound, Some(slot), Some(params))
    } else {
        (MacroLearnStatus::Full, None, None)
    };
    Ok(PresetMacroLearn {
        params,
        result: MacroLearnResult {
            status,
            slot,
            destination: Some(destination),
            source: Some(source),
        },
    })
}

#[derive(Clone, Copy, Default)]
struct ModSlotState {
    source: Option<usize>,
    destination: Option<usize>,
    amount: Option<f64>,
    has_params: bool,
}

fn parse_mod_slot(text: &str) -> Option<usize> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<usize>()
        .ok()
        .filter(|slot| (1..=MAX_MOD_ROUTES).contains(slot))
}

fn clear_mod_slot(params: &mut PresetParams, slot: usize) {
    params.retain(|(key, _)| {
        !matches!(
            key.schema_path(),
            Some([kind, index, _]) if kind == "mod" && parse_mod_slot(index) == Some(slot)
        )
    });
}

fn decode_enum_index(enum_id: &str, value: &Value) -> Option<usize> {
    if let Some(number) = authored_to_param_value(value).and_then(|pv| pv.as_f64()) {
        return (number.is_finite() && number >= 0.0).then_some(number.round() as usize);
    }
    let label = match value {
        Value::Symbol(text) | Value::Text(text) => text.trim(),
        _ => return None,
    };
    if let Ok(number) = label.parse::<f64>() {
        return (number.is_finite() && number >= 0.0).then_some(number.round() as usize);
    }
    let enumeration = oc_engine::dsp::schema::synth::find_enum(enum_id)?;
    let normalize = |text: &str| {
        text.chars()
            .filter(|ch| !matches!(ch, ' ' | '_' | '-'))
            .map(|ch| ch.to_ascii_lowercase())
            .collect::<String>()
    };
    let exact = enumeration
        .options
        .iter()
        .find(|option| option.label.eq_ignore_ascii_case(label));
    if let Some(option) = exact {
        return Some(option.id);
    }
    let needle = normalize(label);
    enumeration
        .options
        .iter()
        .find(|option| normalize(option.label) == needle)
        .map(|option| option.id)
}

fn modulation_routes(params: &[(ParameterIdentity, Value)]) -> [ModSlotState; MAX_MOD_ROUTES] {
    let mut routes = [ModSlotState::default(); MAX_MOD_ROUTES];
    for (key, value) in params {
        let Some([kind, slot, field]) = key.schema_path() else {
            continue;
        };
        let Some(slot) = (kind == "mod").then(|| parse_mod_slot(slot)).flatten() else {
            continue;
        };
        let Some(route) = slot.checked_sub(1).and_then(|index| routes.get_mut(index)) else {
            continue;
        };
        route.has_params = true;
        match field.as_str() {
            "source" => route.source = decode_enum_index("modSource", value),
            "destination" => route.destination = decode_enum_index("modDestination", value),
            "amount" => {
                route.amount = authored_to_param_value(value).and_then(|pv| match pv {
                    oc_dsl::ast::ParamValue::Percentage(p) if (0.0..=100.0).contains(&p) => {
                        Some(-1.0 + (p / 100.0) * 2.0)
                    }
                    other => other.as_f64(),
                });
            }
            _ => {}
        }
    }
    routes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macro_learn_refuses_to_reuse_occupied_slots_and_clears_only_the_matching_route() {
        let project = oc_dsl::authored::parse(
            "@preset lead | source: builtin, plugin: \"builtin.open_synth\"",
        )
        .unwrap();
        let mut preset = project.presets[0].as_ref().clone();
        for slot in 1..=MAX_MOD_ROUTES {
            preset.params.push((
                param_identity(&format!("mod.{slot}.source")).unwrap(),
                Value::Number(1.0),
            ));
        }
        let control = "filter.cutoff";
        let full = macro_learn_preset_params(&preset, 1, control, None).unwrap();
        assert_eq!(full.result.status, MacroLearnStatus::Full);
        assert!(full.params.is_none());

        let slot = MAX_MOD_ROUTES;
        for (field, value) in [
            ("source", Value::Number(full.result.source.unwrap() as f64)),
            (
                "destination",
                Value::Number(full.result.destination.unwrap() as f64),
            ),
            ("amount", Value::Number(0.5)),
            ("bipolar", Value::Bool(true)),
            ("aux", Value::Number(2.0)),
        ] {
            let key = param_identity(&format!("mod.{slot}.{field}")).unwrap();
            upsert_param(&mut preset.params, key, value);
        }
        let learned = macro_learn_preset_params(&preset, 1, control, None).unwrap();
        assert_eq!(learned.result.status, MacroLearnStatus::Unbound);
        assert_eq!(learned.result.slot, Some(slot));
        assert_eq!(learned.params.unwrap(), preset.params[..slot - 1]);
    }

    #[test]
    fn macro_learn_protects_active_slot_zero_zero_reuses_zeroed_slots_and_decodes_enum_names() {
        let project = oc_dsl::authored::parse(
            "@preset lead | source: builtin, plugin: \"builtin.open_synth\"",
        )
        .unwrap();
        let mut preset = project.presets[0].as_ref().clone();

        // Slot 1: active LFO 1 (0) -> Osc A Pitch (0) with non-zero amount.
        // Slot 2: previously removed route (amount = 0) with stale attributes.
        // Slot 3: active symbolic route Macro 2 -> Filter Cutoff.
        for (key, value) in [
            ("mod.1.source", Value::Number(0.0)),
            ("mod.1.destination", Value::Number(0.0)),
            ("mod.1.amount", Value::Number(0.5)),
            ("mod.2.source", Value::Number(18.0)),
            ("mod.2.destination", Value::Number(4.0)),
            ("mod.2.amount", Value::Number(0.0)),
            ("mod.2.curve", Value::Number(0.4)),
            ("mod.2.bipolar", Value::Bool(true)),
            ("mod.3.source", Value::Text("Macro 2".into())),
            ("mod.3.destination", Value::Text("Filter Cutoff".into())),
            ("mod.3.amount", Value::Number(0.4)),
        ] {
            upsert_param(&mut preset.params, param_identity(key).unwrap(), value);
        }

        // Macro 1 -> filter.cutoff must NOT overwrite active slot 1 (0, 0) and
        // must NOT falsely unbind zeroed slot 2; it should reuse slot 2 cleanly.
        let bound = macro_learn_preset_params(&preset, 1, "filter.cutoff", None).unwrap();
        assert_eq!(bound.result.status, MacroLearnStatus::Bound);
        assert_eq!(bound.result.slot, Some(2));
        let next_params = bound.params.expect("bound params");
        assert!(
            next_params
                .iter()
                .any(|(k, v)| k.canonical_text() == "mod.1.amount" && *v == Value::Number(0.5)),
            "active slot 1 (0, 0) must stay untouched"
        );
        assert!(
            !next_params
                .iter()
                .any(|(k, _)| k.canonical_text() == "mod.2.curve"
                    || k.canonical_text() == "mod.2.bipolar"),
            "reusing zeroed slot 2 must clear stale route attributes"
        );

        // Macro 2 -> filter.cutoff matches symbolic slot 3 and unbinds it.
        preset.params = next_params;
        let unbound = macro_learn_preset_params(&preset, 2, "filter.cutoff", None).unwrap();
        assert_eq!(unbound.result.status, MacroLearnStatus::Unbound);
        assert_eq!(unbound.result.slot, Some(3));
        assert!(
            !unbound
                .params
                .expect("unbound params")
                .iter()
                .any(|(k, _)| k.canonical_text().starts_with("mod.3.")),
            "unbinding symbolic slot 3 must remove all mod.3.* keys"
        );
    }
}
