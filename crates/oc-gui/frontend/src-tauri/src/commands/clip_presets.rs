//! Authored `@preset` and `@kit` parameter editing, SoundFont program / sample
//! file updates, OpenSynth patch loading, randomization, and macro learn.
use super::{
    clip_effects::{authored_to_param_value, param_identity, param_value_to_authored},
    clip_reply::EditReply,
    clip_scoped::{Base, Ids, edit_staged, target},
    shared::{
        check_replacement_state, parse_effect_type, parse_param_value, replacement_state_path,
    },
    synth::{MacroLearnResult, MacroLearnStatus},
};
use crate::state::{
    AppState,
    clip_document::{Candidate, ClipSession, Issue},
};
use oc_dsl::{
    address::{ParameterIdentity, SchemaPath},
    ast::{ParamValue, Pitch},
    authored::{
        Effect, EffectId, Layer, Level, OutputEffects, OutputSelector, Pad, PresetDefinition,
        PresetSource, Project, Value,
    },
    units::ExactDecimal,
};
use serde::{Deserialize, Serialize};
use tauri::State;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EffectInput {
    pub(crate) effect_type: String,
    #[serde(default)]
    pub(crate) label: Option<String>,
    #[serde(default)]
    pub(crate) bypass: bool,
    #[serde(default)]
    pub(crate) params: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) base: Base,
    pub(crate) preset_name: String,
    pub(crate) action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    SetParams {
        params: Vec<(String, Option<String>)>,
        #[serde(default)]
        replace_synth: bool,
        #[serde(default)]
        effects: Option<Vec<EffectInput>>,
        #[serde(default)]
        #[allow(dead_code)]
        patch_label: Option<String>,
    },
    SetProgram {
        program: u8,
    },
    SetFile {
        file: Option<String>,
    },
    Randomize {
        seed: u64,
    },
    MacroLearn {
        macro_index: usize,
        control: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MacroLearnEditReply {
    pub(crate) reply: EditReply,
    pub(crate) result: MacroLearnResult,
}

fn upsert_param(params: &mut Vec<(ParameterIdentity, Value)>, key: ParameterIdentity, val: Value) {
    if let Some((_, existing)) = params.iter_mut().find(|(k, _)| k == &key) {
        *existing = val;
    } else {
        params.push((key, val));
    }
}

fn remove_param(params: &mut Vec<(ParameterIdentity, Value)>, key: &ParameterIdentity) {
    params.retain(|(k, _)| k != key);
}

fn midi_note_to_pitch(note: u8) -> Pitch {
    Pitch::from_midi(note.min(127)).expect("7-bit midi note")
}

fn parse_kit_param(
    kit_max_voices: &mut Option<u32>,
    pads: &mut Vec<Pad>,
    layers: &mut Vec<Layer>,
    extra_params: &mut Vec<(ParameterIdentity, Value)>,
    key: &str,
    raw: Option<&str>,
) -> Result<(), Issue> {
    if key == "kit.max_voices" {
        *kit_max_voices = match raw {
            None => None,
            Some(text) => {
                let parsed = parse_param_value(text)
                    .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                parsed.as_f64().map(|v| v.round().clamp(1.0, 64.0) as u32)
            }
        };
        return Ok(());
    }

    if let Some(rest) = key.strip_prefix("pad.")
        && let Some((pad_name, field)) = rest.split_once('.')
        && !pad_name.is_empty()
    {
        match field {
            "note" => {
                if let Some(text) = raw {
                    let parsed = parse_param_value(text)
                        .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                    let midi = parsed
                        .as_f64()
                        .ok_or_else(|| {
                            Issue::refusal("clip.invalid_param", "Pad note must be numeric.")
                        })?
                        .round()
                        .clamp(0.0, 127.0) as u8;
                    let pitch = midi_note_to_pitch(midi);
                    if let Some(pad) = pads.iter_mut().find(|p| p.name == pad_name) {
                        pad.note = pitch;
                    } else {
                        pads.push(Pad {
                            name: pad_name.to_owned(),
                            note: pitch,
                            gain: None,
                            decay: None,
                            one_shot: None,
                            choke: None,
                        });
                    }
                } else {
                    pads.retain(|p| p.name != pad_name);
                    layers.retain(|l| l.pad != pad_name);
                }
                return Ok(());
            }
            "gain" => {
                if let Some(pad) = pads.iter_mut().find(|p| p.name == pad_name) {
                    pad.gain = match raw {
                        None => None,
                        Some(text) => {
                            let parsed = parse_param_value(text)
                                .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                            parsed.as_f64().map(Level::Db)
                        }
                    };
                }
                return Ok(());
            }
            "decay" => {
                if let Some(pad) = pads.iter_mut().find(|p| p.name == pad_name) {
                    pad.decay = match raw {
                        None => None,
                        Some(text) => {
                            let parsed = parse_param_value(text)
                                .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                            parsed.as_f64().and_then(|v| {
                                let formatted = format!("{v:.6}");
                                let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
                                ExactDecimal::parse_decimal(if trimmed.is_empty() {
                                    "0"
                                } else {
                                    trimmed
                                })
                                .ok()
                            })
                        }
                    };
                }
                return Ok(());
            }
            "one_shot" => {
                if let Some(pad) = pads.iter_mut().find(|p| p.name == pad_name) {
                    pad.one_shot = match raw {
                        None => None,
                        Some(text) => match parse_param_value(text)
                            .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?
                        {
                            ParamValue::Bool(b) => Some(b),
                            other => other.as_f64().map(|v| v != 0.0),
                        },
                    };
                }
                return Ok(());
            }
            "choke" => {
                if let Some(pad) = pads.iter_mut().find(|p| p.name == pad_name) {
                    pad.choke = match raw {
                        None => None,
                        Some(text) => {
                            let parsed = parse_param_value(text)
                                .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                            let group = parsed.as_f64().unwrap_or(0.0).round().max(0.0) as u32;
                            (group > 0).then_some(group)
                        }
                    };
                }
                return Ok(());
            }
            _ => {
                // Keep extra pad parameters (pan, tune_semitones, tune_cents,
                // release, reverse, voice) on `preset.params` so lowering preserves them.
            }
        }
    }

    if let Some(rest) = key.strip_prefix("layer.") {
        let mut segs = rest.split('.');
        if let (Some(pad_name), Some(idx_str), Some(field), None) =
            (segs.next(), segs.next(), segs.next(), segs.next())
            && let Ok(idx) = idx_str.parse::<usize>()
            && matches!(field, "sample" | "low" | "high")
        {
            let matching_indices: Vec<usize> = layers
                .iter()
                .enumerate()
                .filter_map(|(i, l)| (l.pad == pad_name).then_some(i))
                .collect();
            match field {
                "sample" => {
                    if let Some(text) = raw {
                        let sample = match parse_param_value(text)
                            .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?
                        {
                            ParamValue::String(s) => s.trim_matches('"').to_owned(),
                            _ => text.trim_matches('"').to_owned(),
                        };
                        if let Some(&layer_pos) = matching_indices.get(idx) {
                            layers[layer_pos].sample = sample;
                        } else {
                            layers.push(Layer {
                                pad: pad_name.to_owned(),
                                low: 1,
                                high: 127,
                                sample,
                            });
                        }
                    } else if let Some(&layer_pos) = matching_indices.get(idx) {
                        layers.remove(layer_pos);
                    }
                    return Ok(());
                }
                "low" => {
                    if let (Some(text), Some(&layer_pos)) = (raw, matching_indices.get(idx)) {
                        let parsed = parse_param_value(text)
                            .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                        if let Some(v) = parsed.as_f64() {
                            layers[layer_pos].low = v.round().clamp(1.0, 127.0) as u8;
                        }
                    }
                    return Ok(());
                }
                "high" => {
                    if let (Some(text), Some(&layer_pos)) = (raw, matching_indices.get(idx)) {
                        let parsed = parse_param_value(text)
                            .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                        if let Some(v) = parsed.as_f64() {
                            layers[layer_pos].high = v.round().clamp(1.0, 127.0) as u8;
                        }
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    let id = param_identity(key)?;
    match raw {
        None => remove_param(extra_params, &id),
        Some(text) => {
            let parsed =
                parse_param_value(text).map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
            let val = param_value_to_authored(&parsed)?;
            upsert_param(extra_params, id, val);
        }
    }
    Ok(())
}

fn build_effects(
    project: &Project,
    proof: Option<&oc_dsl::authored::SessionProof>,
    inputs: &[EffectInput],
) -> Result<Vec<Effect>, Issue> {
    let anchor = project
        .definitions()
        .next()
        .map(|c| c.id)
        .unwrap_or(oc_dsl::authored::ClipId(1));
    let mut ids = Ids::for_project(project, anchor, proof)?;
    let mut out = Vec::with_capacity(inputs.len());
    for entry in inputs {
        let device = parse_effect_type(&entry.effect_type)
            .map_err(|msg| Issue::refusal("clip.fx_device", msg))?;
        let mut attributes = Vec::new();
        if entry.bypass {
            attributes.push((param_identity("bypass")?, Value::Bool(true)));
        }
        for (name, raw) in &entry.params {
            if name == "bypass" {
                continue;
            }
            let parsed =
                parse_param_value(raw).map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
            let key = param_identity(name)?;
            let val = param_value_to_authored(&parsed)?;
            upsert_attr(&mut attributes, key, val);
        }
        out.push(Effect {
            id: EffectId(ids.next()?),
            label: entry.label.clone(),
            device,
            attributes,
        });
    }
    Ok(out)
}

fn upsert_attr(
    attributes: &mut Vec<(ParameterIdentity, Value)>,
    key: ParameterIdentity,
    val: Value,
) {
    if let Some((_, existing)) = attributes.iter_mut().find(|(k, _)| k == &key) {
        *existing = val;
    } else {
        attributes.push((key, val));
    }
}

pub(super) fn is_opensynth_preset(preset: &PresetDefinition) -> bool {
    matches!(
        &preset.source,
        PresetSource::Device { plugin, .. } if plugin.as_deref() == Some(oc_synth::synth::PLUGIN_ID)
    )
}

pub(super) fn stage(
    mut project: Project,
    session: Option<&ClipSession>,
    request: Request,
) -> Result<(Option<Candidate>, Option<MacroLearnResult>), Issue> {
    let proof = session.map(|session| &**session);
    let pos = project
        .presets
        .iter()
        .position(|p| p.name == request.preset_name)
        .ok_or_else(target)?;

    let mut learn_result = None;
    match request.action {
        Action::SetParams {
            params,
            replace_synth,
            effects,
            patch_label: _,
        } => {
            let built_effects = match effects.as_deref() {
                Some(inputs) => Some(build_effects(&project, proof, inputs)?),
                None => None,
            };
            let preset = project.presets[pos].make_mut();
            let check_mpe = is_opensynth_preset(preset)
                && (replace_synth
                    || params.iter().any(|(name, _)| {
                        let name = name.trim();
                        oc_synth::synth::MpeConfig::is_parameter(name)
                            || super::synth::is_provenance_file(name)
                    }));
            match &mut preset.source {
                PresetSource::Kit {
                    max_voices,
                    pads,
                    layers,
                } => {
                    for (key, value) in &params {
                        parse_kit_param(
                            max_voices,
                            pads,
                            layers,
                            &mut preset.params,
                            key,
                            value.as_deref(),
                        )?;
                    }
                }
                PresetSource::Device { .. } => {
                    if replace_synth {
                        preset.params.clear();
                    }
                    for (key, value) in &params {
                        let id = param_identity(key)?;
                        match value.as_deref() {
                            None => remove_param(&mut preset.params, &id),
                            Some(raw) => {
                                let parsed = parse_param_value(raw)
                                    .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                                let val = param_value_to_authored(&parsed)?;
                                upsert_param(&mut preset.params, id, val);
                            }
                        }
                    }
                }
            }
            if check_mpe {
                let params: Vec<_> = preset
                    .params
                    .iter()
                    .filter_map(|(key, value)| {
                        authored_to_param_value(value).map(|value| (key.canonical_text(), value))
                    })
                    .collect();
                oc_synth::synth::validate_project_mpe_params(&params)
                    .map_err(|error| Issue::refusal("clip.invalid_param", error.to_string()))?;
            }
            if let Some(chain) = built_effects {
                if let Some(group) = preset
                    .effects
                    .iter_mut()
                    .find(|g| g.selector.is_main_port())
                {
                    group.chain = chain;
                } else if !chain.is_empty() {
                    preset.effects.push(OutputEffects {
                        selector: OutputSelector::Main,
                        chain,
                    });
                }
            }
        }
        Action::SetProgram { program } => {
            let preset = project.presets[pos].make_mut();
            let PresetSource::Device { program: slot, .. } = &mut preset.source else {
                return Err(Issue::refusal(
                    "clip.preset_kind",
                    "Program number applies only to device presets.",
                ));
            };
            if *slot == Some(program) {
                return Ok((None, None));
            }
            *slot = Some(program);
        }
        Action::SetFile { file } => {
            let preset = project.presets[pos].make_mut();
            let PresetSource::Device { file: slot, .. } = &mut preset.source else {
                return Err(Issue::refusal(
                    "clip.preset_kind",
                    "File path applies only to device presets.",
                ));
            };
            if *slot == file {
                return Ok((None, None));
            }
            *slot = file;
        }
        Action::Randomize { seed } => {
            if !is_opensynth_preset(&project.presets[pos]) {
                return Err(Issue::refusal(
                    "clip.preset_kind",
                    "Randomisation requires an OpenSynth preset.",
                ));
            }
            let current_params: Vec<(String, ParamValue)> = project.presets[pos]
                .params
                .iter()
                .filter_map(|(k, v)| authored_to_param_value(v).map(|pv| (k.canonical_text(), pv)))
                .collect();
            let next_params = oc_synth::synth::random::randomize_params(&current_params, seed);
            let preset = project.presets[pos].make_mut();
            preset.params.clear();
            for (k, pv) in &next_params {
                let id = param_identity(k)?;
                let val = param_value_to_authored(pv)?;
                preset.params.push((id, val));
            }
        }
        Action::MacroLearn {
            macro_index,
            control,
        } => {
            if !is_opensynth_preset(&project.presets[pos]) {
                return Err(Issue::refusal(
                    "clip.preset_kind",
                    "Macro learn requires an OpenSynth preset.",
                ));
            }
            if !(1..=8).contains(&macro_index) {
                return Err(Issue::refusal(
                    "clip.invalid_param",
                    format!("Macro {macro_index} out of range (1..=8)."),
                ));
            }
            let Some(destination) = oc_engine::dsp::schema::synth::learn_destination(&control)
            else {
                return Ok((
                    None,
                    Some(MacroLearnResult {
                        status: MacroLearnStatus::Unsupported,
                        slot: None,
                        destination: None,
                        source: None,
                    }),
                ));
            };
            let source = oc_synth::synth::macro_mod_source(macro_index - 1).ok_or_else(|| {
                Issue::refusal(
                    "clip.invalid_param",
                    format!("Macro {macro_index} out of range (1..=8)."),
                )
            })?;
            let source_id = usize::from(oc_synth::synth::mod_source_value(source));
            let preset = project.presets[pos].make_mut();

            // Scan slots 1..=64 for an existing binding or first free slot.
            let mut existing_slot = None;
            let mut free_slot = None;
            for slot in 1..=oc_synth::synth::MAX_MOD_ROUTES {
                let s_key = format!("mod.{slot}.source");
                let d_key = format!("mod.{slot}.destination");
                let src_val = preset
                    .params
                    .iter()
                    .find(|(k, _)| k.canonical_text() == s_key)
                    .and_then(|(_, v)| authored_to_param_value(v))
                    .and_then(|pv| pv.as_f64())
                    .map(|n| n.round() as usize)
                    .unwrap_or(0);
                let dst_val = preset
                    .params
                    .iter()
                    .find(|(k, _)| k.canonical_text() == d_key)
                    .and_then(|(_, v)| authored_to_param_value(v))
                    .and_then(|pv| pv.as_f64())
                    .map(|n| n.round() as usize)
                    .unwrap_or(0);
                if src_val == source_id && dst_val == destination {
                    existing_slot = Some(slot);
                    break;
                }
                if free_slot.is_none() && src_val == 0 && dst_val == 0 {
                    free_slot = Some(slot);
                }
            }

            if let Some(slot) = existing_slot {
                for suffix in ["source", "destination", "amount", "bipolar", "aux"] {
                    let key = ParameterIdentity::SchemaPath(
                        SchemaPath::new(vec!["mod".into(), slot.to_string(), suffix.into()])
                            .map_err(|_| target())?,
                    );
                    remove_param(&mut preset.params, &key);
                }
                learn_result = Some(MacroLearnResult {
                    status: MacroLearnStatus::Unbound,
                    slot: Some(slot),
                    destination: Some(destination),
                    source: Some(source_id),
                });
            } else if let Some(slot) = free_slot {
                for (suffix, val) in [
                    ("source", Value::Number(source_id as f64)),
                    ("destination", Value::Number(destination as f64)),
                    ("amount", Value::Number(0.5)),
                ] {
                    let key = ParameterIdentity::SchemaPath(
                        SchemaPath::new(vec!["mod".into(), slot.to_string(), suffix.into()])
                            .map_err(|_| target())?,
                    );
                    upsert_param(&mut preset.params, key, val);
                }
                learn_result = Some(MacroLearnResult {
                    status: MacroLearnStatus::Bound,
                    slot: Some(slot),
                    destination: Some(destination),
                    source: Some(source_id),
                });
            } else {
                return Ok((
                    None,
                    Some(MacroLearnResult {
                        status: MacroLearnStatus::Full,
                        slot: None,
                        destination: Some(destination),
                        source: Some(source_id),
                    }),
                ));
            }
        }
    }

    let candidate = Candidate::from_edit_reusing(project, proof, |canonical| {
        Ok(canonical.source.text.to_owned())
    })?;
    Ok((Some(candidate), learn_result))
}

pub(crate) async fn apply(state: &AppState, request: Request) -> Result<EditReply, Issue> {
    let label = match &request.action {
        Action::SetParams { .. } => "Edit preset parameters",
        Action::SetProgram { .. } => "Set preset program",
        Action::SetFile { .. } => "Set preset file",
        Action::Randomize { .. } => "Randomize preset",
        Action::MacroLearn { .. } => "Macro learn",
    };
    let base = request.base;
    edit_staged(
        state,
        base,
        label,
        move |project, session, _, root| {
            if let Action::SetParams {
                params,
                replace_synth: true,
                ..
            } = &request.action
                && let Some(path) = replacement_state_path(params)
            {
                check_replacement_state(path, root)
                    .map_err(|error| Issue::refusal("clip.patch_state", error))?;
            }
            stage(project, session, request).map(|(candidate, _)| candidate)
        },
        |_| Ok(()),
    )
    .await
}

#[tauri::command]
pub(crate) async fn clip_edit_preset(
    request: Request,
    state: State<'_, AppState>,
) -> Result<EditReply, Issue> {
    apply(&state, request).await
}

#[tauri::command]
pub(crate) async fn clip_macro_learn(
    base: Base,
    preset_name: String,
    macro_index: usize,
    control: String,
    state: State<'_, AppState>,
) -> Result<MacroLearnEditReply, Issue> {
    let result_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let capture = std::sync::Arc::clone(&result_slot);
    let reply = edit_staged(
        &state,
        base,
        "Macro learn",
        move |project, session, _, _| {
            let (candidate, res) = stage(
                project,
                session,
                Request {
                    base,
                    preset_name,
                    action: Action::MacroLearn {
                        macro_index,
                        control,
                    },
                },
            )?;
            *capture.lock().unwrap_or_else(|e| e.into_inner()) = res;
            Ok(candidate)
        },
        |_| Ok(()),
    )
    .await?;
    let result = result_slot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or(MacroLearnResult {
            status: MacroLearnStatus::Unsupported,
            slot: None,
            destination: None,
            source: None,
        });
    Ok(MacroLearnEditReply { reply, result })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_state(source: &str) -> (tempfile::TempDir, AppState, Base) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("preset-test.ocp");
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            crate::commands::install_clip_project(
                &mut inner,
                path,
                Candidate::parse(source.into()).expect("parse fixture"),
                true,
            )
            .expect("install fixture");
        }
        let base = Base::capture(&state.lock_inner());
        (dir, state, base)
    }

    #[tokio::test]
    async fn authored_mpe_edit_refuses_overlap_without_publishing_the_candidate() {
        let source = r#"@project "MPE Test"
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {mpe.lower_first: 2, mpe.lower_last: 8, mpe.upper_first: 9, mpe.upper_last: 15}
@track T1
  @clip c [0 - 4]
    - v | preset: lead
      C4 q
"#;
        let (_dir, state, base) = open_state(source);
        let (before, undo) = {
            let inner = state.lock_inner();
            (inner.dsl_source.clone(), inner.undo.undo_entries().len())
        };
        let result = apply(
            &state,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::SetParams {
                    params: vec![("mpe.lower_last".into(), Some("9".into()))],
                    replace_synth: false,
                    effects: None,
                    patch_label: None,
                },
            },
        )
        .await;
        let error = result
            .err()
            .expect("overlapping MPE preset must be refused");
        assert_eq!(error.code, "clip.invalid_param");
        assert!(error.message.contains("MPE lower and upper zones"));
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, before);
        assert_eq!(inner.undo.undo_entries().len(), undo);
    }

    #[tokio::test]
    async fn whole_patch_load_with_an_unsupported_state_preserves_authored_source_and_undo() {
        let source = r#"@ocp "0.1.0"
@project "Preset Test"
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 2000Hz}
"#;
        let (dir, state, base) = open_state(source);
        let library = oc_engine::preset::PresetLibrary::at(dir.path());
        let preset = crate::commands::patch::capture_sound_preset(
            &state.lock_inner(),
            "lead",
            "Library lead",
            None,
            vec![],
        )
        .unwrap();
        library.save_project_patch(&preset, None, false).unwrap();
        let saved = library.scan().presets.pop().unwrap();
        let (_, ParamValue::String(path)) = saved
            .params
            .iter()
            .find(|(key, _)| key == "open_synth_state_file")
            .unwrap()
        else {
            panic!("library patch must store a native voice");
        };
        let path = std::path::Path::new(path);
        let mut document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        document["version"] = 1.into();
        std::fs::write(path, serde_json::to_vec(&document).unwrap()).unwrap();
        let before = {
            let inner = state.lock_inner();
            (inner.dsl_source.clone(), inner.undo.undo_entries().len())
        };
        let relative = path.strip_prefix(dir.path()).unwrap().to_str().unwrap();
        let result = apply(
            &state,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::SetParams {
                    params: vec![("open_synth_state_file".into(), Some(relative.into()))],
                    replace_synth: true,
                    effects: Some(vec![]),
                    patch_label: Some(saved.name),
                },
            },
        )
        .await;
        let Err(issue) = result else {
            panic!("an unsupported native patch must not be published");
        };
        assert_eq!(issue.code, "clip.patch_state");
        assert!(
            issue
                .message
                .contains("unsupported OpenSynth document version"),
            "{issue:?}"
        );
        let inner = state.lock_inner();
        assert_eq!(Base::capture(&inner), base);
        assert_eq!(inner.dsl_source, before.0);
        assert_eq!(inner.undo.undo_entries().len(), before.1);
    }

    #[tokio::test]
    async fn authored_preset_edits_opensynth_params_kit_pads_and_randomize() {
        let source = r#"@project "Preset Test"
  tempo: 120
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 2000Hz}
@kit drums | max_voices: 16
  pad kick | note: C2
@track T1
  @clip c [0 - 4]
    - v | preset: lead
      C4 q
"#;
        let (_dir, state, base) = open_state(source);

        // Edit OpenSynth parameter.
        apply(
            &state,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::SetParams {
                    params: vec![
                        ("filter.cutoff".into(), Some("4500Hz".into())),
                        ("osc.a.unison".into(), Some("4".into())),
                    ],
                    replace_synth: false,
                    effects: None,
                    patch_label: None,
                },
            },
        )
        .await
        .expect("set opensynth params");

        // Edit Kit pad note + decay + layer sample.
        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                preset_name: "drums".into(),
                action: Action::SetParams {
                    params: vec![
                        ("pad.snare.note".into(), Some("38".into())),
                        ("pad.snare.decay".into(), Some("0.35s".into())),
                        ("layer.snare.0.sample".into(), Some("\"snare.wav\"".into())),
                    ],
                    replace_synth: false,
                    effects: None,
                    patch_label: None,
                },
            },
        )
        .await
        .expect("set kit pad params");

        // Randomize OpenSynth preset.
        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::Randomize { seed: 42 },
            },
        )
        .await
        .expect("randomize preset");

        let inner = state.lock_inner();
        let authored = inner.authored.as_ref().unwrap();
        let drums = authored
            .project
            .presets
            .iter()
            .find(|p| p.name == "drums")
            .unwrap();
        let PresetSource::Kit { pads, layers, .. } = &drums.source else {
            panic!("expected kit");
        };
        assert_eq!(pads.len(), 2);
        assert_eq!(pads[1].name, "snare");
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].sample, "snare.wav");
    }

    #[tokio::test]
    async fn authored_macro_learn_binds_unbinds_and_reports_unsupported() {
        let source = r#"@project "Macro Test"
  tempo: 120
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 2000Hz}
@track T1
  @clip c [0 - 4]
    - v | preset: lead
      C4 q
"#;
        let (_dir, state, base) = open_state(source);

        // Bind macro 1 to filter.cutoff.
        let (project, session) = {
            let inner = state.lock_inner();
            let authored = inner.authored.as_ref().unwrap();
            (authored.project.clone(), authored.session.clone())
        };
        let (cand, bound) = stage(
            project,
            session.as_ref(),
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::MacroLearn {
                    macro_index: 1,
                    control: "filter.cutoff".into(),
                },
            },
        )
        .expect("bind macro 1");
        let bound = bound.expect("bound result");
        assert_eq!(bound.status, MacroLearnStatus::Bound);
        assert_eq!(bound.slot, Some(1));
        let bound_project = cand.expect("candidate").document.project;

        // Same macro + control unbinds cleanly.
        let (cand2, unbound) = stage(
            bound_project.clone(),
            None,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::MacroLearn {
                    macro_index: 1,
                    control: "filter.cutoff".into(),
                },
            },
        )
        .expect("unbind macro 1");
        let unbound = unbound.expect("unbound result");
        assert_eq!(unbound.status, MacroLearnStatus::Unbound);
        assert_eq!(unbound.slot, Some(1));
        assert!(cand2.is_some());

        // Unsupported control returns Unsupported with no document change.
        let (cand3, unsupported) = stage(
            bound_project,
            None,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::MacroLearn {
                    macro_index: 1,
                    control: "nonexistent.param".into(),
                },
            },
        )
        .expect("unsupported macro learn");
        assert!(cand3.is_none());
        assert_eq!(
            unsupported.expect("unsupported result").status,
            MacroLearnStatus::Unsupported
        );
    }
}
