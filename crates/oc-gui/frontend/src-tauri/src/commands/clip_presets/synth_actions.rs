//! OpenSynth parameter changes shared by the desktop and authored agent tools.
use super::{
    Issue, MacroLearnResult, MacroLearnStatus, ParameterIdentity, PresetDefinition, Value,
    authored_to_param_value, is_opensynth_preset, param_identity, param_value_to_authored,
    remove_param, upsert_param,
};
use oc_synth::synth::{
    MAX_MOD_ROUTES, macro_mod_source, mod_source_value, random::randomize_params,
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
    let current: Vec<_> = preset
        .params
        .iter()
        .filter_map(|(key, value)| {
            authored_to_param_value(value).map(|value| (key.canonical_text(), value))
        })
        .collect();
    randomize_params(&current, seed)
        .into_iter()
        .map(|(key, value)| Ok((param_identity(&key)?, param_value_to_authored(&value)?)))
        .collect()
}

pub(crate) struct PresetMacroLearn {
    pub params: Option<PresetParams>,
    pub result: MacroLearnResult,
}

pub(crate) fn macro_learn_preset_params(
    preset: &PresetDefinition,
    macro_index: usize,
    control: &str,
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
    let routes = modulation_routes(&preset.params);
    let existing = routes
        .iter()
        .position(|&route| route == (source, destination));
    let free = routes.iter().position(|&route| route == (0, 0));
    let (status, slot, params) = if let Some(index) = existing {
        let slot = index + 1;
        let mut params = preset.params.clone();
        for field in ["source", "destination", "amount", "bipolar", "aux"] {
            remove_param(
                &mut params,
                &param_identity(&format!("mod.{slot}.{field}"))?,
            );
        }
        (MacroLearnStatus::Unbound, Some(slot), Some(params))
    } else if let Some(index) = free {
        let slot = index + 1;
        let mut params = preset.params.clone();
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

fn modulation_routes(params: &[(ParameterIdentity, Value)]) -> [(usize, usize); MAX_MOD_ROUTES] {
    let mut routes = [(0, 0); MAX_MOD_ROUTES];
    for (key, value) in params {
        let Some([kind, slot, field]) = key.schema_path() else {
            continue;
        };
        if kind != "mod" || slot.starts_with('0') || !slot.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some(route) = slot
            .parse::<usize>()
            .ok()
            .and_then(|slot| slot.checked_sub(1))
            .and_then(|index| routes.get_mut(index))
        else {
            continue;
        };
        let field = match field.as_str() {
            "source" => &mut route.0,
            "destination" => &mut route.1,
            _ => continue,
        };
        *field = authored_to_param_value(value)
            .and_then(|value| value.as_f64())
            .map_or(0, |value| value.round() as usize);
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
        let full = macro_learn_preset_params(&preset, 1, control).unwrap();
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
        let learned = macro_learn_preset_params(&preset, 1, control).unwrap();
        assert_eq!(learned.result.status, MacroLearnStatus::Unbound);
        assert_eq!(learned.result.slot, Some(slot));
        assert_eq!(learned.params.unwrap(), preset.params[..slot - 1]);
    }
}
